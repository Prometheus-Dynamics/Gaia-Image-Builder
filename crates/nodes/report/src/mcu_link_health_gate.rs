//! `gaia.report.mcu-link-health-gate` & `gaia.check.mcu-link-health-gate`:
//! pure-Rust, zero-external-tool, zero-unsafe multi-transport network &
//! browser-smoke readiness gate (schemas `gaia.mcu-link-health-gate` v1 /
//! `gaia.mcu-link-health-gate-verify` v1).
//!
//! Validates live multi-transport link health (`ethernet`, `usb_ncm`, `wifi`,
//! `usb_uart`) and web-UI browser-smoke telemetry before firmware release
//! signoff. Strictly ingests `AVG / P50 / P90 / P99 / MAX` RTT microseconds
//! while rejecting any forbidden `min` / `min_*` / `*_min` keys anywhere in
//! the JSON input fail-closed.
//!
//! Fails closed when any target violates:
//! - RTT monotonicity (`p50 <= p90 <= p99 <= max`, `avg <= max`, `max > 0`)
//! - `rtt_us.max > max_rtt_us` or `browser_hdr_rtt_us > max_rtt_us` (when `max_rtt_us > 0`)
//! - `loss_permille > max_loss_permille` (or `> 1000`)
//! - `require_zero_crc_errors && crc_errors > 0`
//! - `require_burst_ok && !concurrent_burst_ok`
//! - `api_total == 0 || api_ok_count != api_total`
//!
//! Emits deterministic, host-path-free, zero-timestamp `link-health-gate.json`
//! and `link-health-gate.md`, reproducible byte-for-byte across fresh stores
//! under `PATH=""`.

use crate::mcu_latency_gate::reject_forbidden_min_keys;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const REPORT_NAME: &str = "gaia.report.mcu-link-health-gate";
const CHECK_NAME: &str = "gaia.check.mcu-link-health-gate";
const RECIPE_VERSION: u32 = 1;

const REPORT_FILE: &str = "link-health-gate.json";
const SUMMARY_FILE: &str = "link-health-gate.md";
const VERIFY_FILE: &str = "link-health-gate-verify.json";

/// Schema identifier of [`McuLinkHealthGateReport`].
pub const MCU_LINK_HEALTH_GATE_FORMAT: &str = "gaia.mcu-link-health-gate";
/// Schema version of [`McuLinkHealthGateReport`].
pub const MCU_LINK_HEALTH_GATE_VERSION: u32 = 1;

/// Schema identifier of [`McuLinkHealthGateVerifyReport`].
pub const MCU_LINK_HEALTH_GATE_VERIFY_FORMAT: &str = "gaia.mcu-link-health-gate-verify";
/// Schema version of [`McuLinkHealthGateVerifyReport`].
pub const MCU_LINK_HEALTH_GATE_VERIFY_VERSION: u32 = 1;

/// Physical or logical MCU link transport classification matching Daedalus `LinkTransportKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTransport {
    Ethernet,
    UsbNcm,
    Wifi,
    UsbUart,
}

impl LinkTransport {
    /// Parses a transport label (`ethernet`, `usb_ncm`, `wifi`, `usb_uart`),
    /// accepting case/hyphen variants and failing closed on unknown values.
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "ethernet" => Ok(Self::Ethernet),
            "usb_ncm" => Ok(Self::UsbNcm),
            "wifi" => Ok(Self::Wifi),
            "usb_uart" => Ok(Self::UsbUart),
            other => Err(format!(
                "unsupported link transport `{other}` (expected `ethernet`, `usb_ncm`, `wifi`, or `usb_uart`)"
            )),
        }
    }

    /// Canonical snake_case wire label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ethernet => "ethernet",
            Self::UsbNcm => "usb_ncm",
            Self::Wifi => "wifi",
            Self::UsbUart => "usb_uart",
        }
    }
}

/// Hard network & browser-smoke ceilings enforced by [`evaluate_mcu_link_health_gate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLinkHealthCeilings {
    /// Maximum allowed worst-case RTT (and browser header RTT when present) in microseconds (`0` disables).
    pub max_rtt_us: u64,
    /// Maximum allowed packet/frame loss in permille (`0..=1000`).
    pub max_loss_permille: u64,
    /// When `true`, any `crc_errors > 0` fails the gate.
    pub require_zero_crc_errors: bool,
    /// When `true`, `concurrent_burst_ok == false` fails the gate.
    pub require_burst_ok: bool,
}

impl McuLinkHealthCeilings {
    /// Validates ceiling bounds (`max_loss_permille <= 1000`).
    pub fn validate(&self) -> Result<(), String> {
        if self.max_loss_permille > 1000 {
            return Err(format!(
                "`max_loss_permille` ({}) must be in 0..=1000",
                self.max_loss_permille
            ));
        }
        Ok(())
    }
}

/// Round-trip latency quantiles in microseconds (`AVG / P50 / P90 / P99 / MAX` only — never `min`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkRttStatsUs {
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
}

/// One evaluated multi-transport link & browser-smoke target row, canonically sorted by `label`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLinkHealthRow {
    pub label: String,
    pub transport: LinkTransport,
    pub rtt_us: LinkRttStatsUs,
    pub crc_errors: u64,
    pub loss_permille: u64,
    pub browser_hdr_rtt_us: u64,
    pub api_ok_count: u64,
    pub api_total: u64,
    pub concurrent_burst_ok: bool,
    pub preview_jpeg_bytes: u64,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic multi-transport link & browser-smoke gate report (`link-health-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLinkHealthGateReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub pass: bool,
    pub passed: bool,
    pub verified: bool,
    pub target_count: usize,
    pub passed_targets: usize,
    pub failed_targets: usize,
    pub primary_transport: LinkTransport,
    pub transports: Vec<LinkTransport>,
    pub ceilings: McuLinkHealthCeilings,
    pub worst_rtt_avg_us: u64,
    pub worst_rtt_p50_us: u64,
    pub worst_rtt_p90_us: u64,
    pub worst_rtt_p99_us: u64,
    pub worst_rtt_max_us: u64,
    pub worst_browser_hdr_rtt_us: u64,
    pub worst_loss_permille: u64,
    pub total_crc_errors: u64,
    pub total_api_ok: u64,
    pub total_api_total: u64,
    pub all_burst_ok: bool,
    pub total_preview_jpeg_bytes: u64,
    pub targets: Vec<McuLinkHealthRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Deterministic fail-closed offline verification report (`link-health-gate-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McuLinkHealthGateVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub product: String,
    pub target_count: usize,
    pub primary_transport: LinkTransport,
    pub transports: Vec<LinkTransport>,
    pub worst_rtt_max_us: u64,
    pub worst_browser_hdr_rtt_us: u64,
    pub worst_loss_permille: u64,
    pub total_crc_errors: u64,
    pub total_api_ok: u64,
    pub total_api_total: u64,
    pub all_burst_ok: bool,
    pub total_preview_jpeg_bytes: u64,
    pub ceilings: McuLinkHealthCeilings,
    pub receipt_sha256: String,
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat artifact `{}`: {e}", path.display()))?;
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is not a file or directory",
            path.display()
        ));
    }
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("reading dir `{}`: {e}", dir.display()))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("reading dir entry `{}`: {e}", dir.display()))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let ft = entry
                .file_type()
                .map_err(|e| format!("file_type `{}`: {e}", p.display()))?;
            if ft.is_dir() {
                stack.push(p);
            } else if ft.is_file() {
                files.push(p);
            }
        }
    }
    if files.len() == 1 {
        Ok(files.remove(0))
    } else {
        Err(format!(
            "expected exactly 1 file inside artifact tree `{}`, found {}",
            path.display(),
            files.len()
        ))
    }
}

/// Recursively rejects any forbidden `min` / `min_*` / `*_min` key anywhere in JSON.
pub fn reject_link_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    reject_forbidden_min_keys(val, path)?;
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let low = k.to_ascii_lowercase();
                if low == "min" || low.starts_with("min_") || low.ends_with("_min") {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` metric key `{loc}` (only AVG/P50/P90/P99/MAX are permitted)"
                    ));
                }
                let next = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_link_forbidden_min_keys(v, &next)?;
            }
        }
        Value::Array(items) => {
            for (idx, item) in items.iter().enumerate() {
                let next = format!("{path}[{idx}]");
                reject_link_forbidden_min_keys(item, &next)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Formats microseconds deterministically as compact milliseconds (`9.7ms`) or microseconds (`420us`).
pub fn fmt_rtt_compact(us: u64) -> String {
    if us >= 1000 {
        let tenths_ms = (us + 50) / 100;
        format!("{}.{}ms", tenths_ms / 10, tenths_ms % 10)
    } else {
        format!("{us}us")
    }
}

fn require_u64(
    obj: &serde_json::Map<String, Value>,
    keys: &[&str],
    ctx: &str,
) -> Result<u64, String> {
    for &k in keys {
        if let Some(v) = obj.get(k) {
            return v
                .as_u64()
                .ok_or_else(|| format!("{ctx}.{k} must be a non-negative integer"));
        }
    }
    Err(format!(
        "{ctx} missing required integer field `{}`",
        keys[0]
    ))
}

fn require_bool(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> Result<bool, String> {
    obj.get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| format!("{ctx} missing required boolean field `{key}`"))
}

fn parse_rtt_stats(val: &Value, ctx: &str) -> Result<LinkRttStatsUs, String> {
    let obj = val
        .as_object()
        .ok_or_else(|| format!("{ctx}.rtt_us must be a JSON object"))?;
    let avg_us = require_u64(obj, &["avg", "avg_us"], &format!("{ctx}.rtt_us"))?;
    let p50_us = require_u64(obj, &["p50", "p50_us"], &format!("{ctx}.rtt_us"))?;
    let p90_us = require_u64(obj, &["p90", "p90_us"], &format!("{ctx}.rtt_us"))?;
    let p99_us = require_u64(obj, &["p99", "p99_us"], &format!("{ctx}.rtt_us"))?;
    let max_us = require_u64(obj, &["max", "max_us"], &format!("{ctx}.rtt_us"))?;
    validate_rtt_stats(
        &LinkRttStatsUs {
            avg_us,
            p50_us,
            p90_us,
            p99_us,
            max_us,
        },
        ctx,
    )?;
    Ok(LinkRttStatsUs {
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
    })
}

fn validate_rtt_stats(rtt: &LinkRttStatsUs, ctx: &str) -> Result<(), String> {
    if rtt.max_us == 0 {
        return Err(format!("{ctx}.rtt_us.max must be > 0"));
    }
    if !(rtt.p50_us <= rtt.p90_us && rtt.p90_us <= rtt.p99_us && rtt.p99_us <= rtt.max_us) {
        return Err(format!(
            "{ctx}.rtt_us quantiles must be non-decreasing (p50={} <= p90={} <= p99={} <= max={})",
            rtt.p50_us, rtt.p90_us, rtt.p99_us, rtt.max_us
        ));
    }
    if rtt.avg_us > rtt.max_us {
        return Err(format!(
            "{ctx}.rtt_us avg ({}) must not exceed max ({})",
            rtt.avg_us, rtt.max_us
        ));
    }
    Ok(())
}

fn evaluate_row_violations(row: &McuLinkHealthRow, ceilings: McuLinkHealthCeilings) -> Vec<String> {
    let mut v = Vec::new();
    if ceilings.max_rtt_us > 0 && row.rtt_us.max_us > ceilings.max_rtt_us {
        v.push(format!(
            "target `{}` rtt_us.max {}us exceeds ceiling {}us",
            row.label, row.rtt_us.max_us, ceilings.max_rtt_us
        ));
    }
    if ceilings.max_rtt_us > 0
        && row.browser_hdr_rtt_us > 0
        && row.browser_hdr_rtt_us > ceilings.max_rtt_us
    {
        v.push(format!(
            "target `{}` browser_hdr_rtt_us {}us exceeds ceiling {}us",
            row.label, row.browser_hdr_rtt_us, ceilings.max_rtt_us
        ));
    }
    if row.loss_permille > ceilings.max_loss_permille {
        v.push(format!(
            "target `{}` loss_permille {} exceeds ceiling {}",
            row.label, row.loss_permille, ceilings.max_loss_permille
        ));
    }
    if ceilings.require_zero_crc_errors && row.crc_errors > 0 {
        v.push(format!(
            "target `{}` crc_errors {} violates require_zero_crc_errors",
            row.label, row.crc_errors
        ));
    }
    if ceilings.require_burst_ok && !row.concurrent_burst_ok {
        v.push(format!(
            "target `{}` concurrent_burst_ok is false",
            row.label
        ));
    }
    if row.api_total == 0 {
        v.push(format!("target `{}` api_total must be >= 1", row.label));
    } else if row.api_ok_count != row.api_total {
        v.push(format!(
            "target `{}` api smoke {}/{} failed",
            row.label, row.api_ok_count, row.api_total
        ));
    }
    v
}

/// Evaluates raw transport & browser-smoke JSON into a deterministic [`McuLinkHealthGateReport`]
/// and Markdown summary.
pub fn evaluate_mcu_link_health_gate(
    product: &str,
    input_bytes: &[u8],
    ceilings: McuLinkHealthCeilings,
) -> Result<(McuLinkHealthGateReport, String), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }
    ceilings.validate()?;

    let val: Value = serde_json::from_slice(input_bytes)
        .map_err(|e| format!("parsing link-health input JSON: {e}"))?;
    reject_link_forbidden_min_keys(&val, "")?;

    let raw_targets: Vec<&Value> = if let Some(arr) = val.get("targets").and_then(Value::as_array) {
        arr.iter().collect()
    } else if let Some(arr) = val.as_array() {
        arr.iter().collect()
    } else if val.is_object() {
        vec![&val]
    } else {
        return Err(
            "link-health JSON must be an object with `targets`, a target object, or an array of targets"
                .into(),
        );
    };
    if raw_targets.is_empty() {
        return Err("link-health JSON must contain at least one target".into());
    }

    let mut seen_labels = BTreeSet::new();
    let mut rows = Vec::with_capacity(raw_targets.len());

    for (idx, item) in raw_targets.iter().enumerate() {
        let ctx = format!("targets[{idx}]");
        let obj = item
            .as_object()
            .ok_or_else(|| format!("{ctx} must be a JSON object"))?;
        let transport_raw = obj
            .get("transport")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{ctx} missing required string field `transport`"))?;
        let transport = LinkTransport::parse(transport_raw)?;
        let label = match obj.get("label").and_then(Value::as_str) {
            Some(s) => {
                let t = s.trim();
                if t.is_empty() {
                    return Err(format!("{ctx}.label must not be empty"));
                }
                t.to_string()
            }
            None => transport.as_str().to_string(),
        };
        if !seen_labels.insert(label.clone()) {
            return Err(format!("duplicate target label `{label}`"));
        }

        let rtt_val = obj
            .get("rtt_us")
            .ok_or_else(|| format!("{ctx} missing required object field `rtt_us`"))?;
        let rtt_us = parse_rtt_stats(rtt_val, &ctx)?;
        let crc_errors = require_u64(obj, &["crc_errors"], &ctx)?;
        let loss_permille = require_u64(obj, &["loss_permille"], &ctx)?;
        if loss_permille > 1000 {
            return Err(format!(
                "{ctx}.loss_permille ({loss_permille}) must be in 0..=1000"
            ));
        }
        let browser_hdr_rtt_us = match obj.get("browser_hdr_rtt_us") {
            Some(v) => v.as_u64().ok_or_else(|| {
                format!("{ctx}.browser_hdr_rtt_us must be a non-negative integer")
            })?,
            None => 0,
        };
        let api_ok_count = require_u64(obj, &["api_ok_count"], &ctx)?;
        let api_total = require_u64(obj, &["api_total"], &ctx)?;
        if api_ok_count > api_total {
            return Err(format!(
                "{ctx}.api_ok_count ({api_ok_count}) must not exceed api_total ({api_total})"
            ));
        }
        let concurrent_burst_ok = require_bool(obj, "concurrent_burst_ok", &ctx)?;
        let preview_jpeg_bytes = require_u64(obj, &["preview_jpeg_bytes"], &ctx)?;

        let mut row = McuLinkHealthRow {
            label,
            transport,
            rtt_us,
            crc_errors,
            loss_permille,
            browser_hdr_rtt_us,
            api_ok_count,
            api_total,
            concurrent_burst_ok,
            preview_jpeg_bytes,
            passed: true,
            violations: Vec::new(),
        };
        row.violations = evaluate_row_violations(&row, ceilings);
        row.passed = row.violations.is_empty();
        rows.push(row);
    }

    rows.sort_by(|a, b| a.label.cmp(&b.label));

    let mut transports_set = BTreeSet::new();
    let mut passed_targets = 0usize;
    let mut failed_targets = 0usize;
    let mut worst_rtt_avg_us = 0u64;
    let mut worst_rtt_p50_us = 0u64;
    let mut worst_rtt_p90_us = 0u64;
    let mut worst_rtt_p99_us = 0u64;
    let mut worst_rtt_max_us = 0u64;
    let mut worst_browser_hdr_rtt_us = 0u64;
    let mut worst_loss_permille = 0u64;
    let mut total_crc_errors = 0u64;
    let mut total_api_ok = 0u64;
    let mut total_api_total = 0u64;
    let mut all_burst_ok = true;
    let mut total_preview_jpeg_bytes = 0u64;
    let mut all_violations = Vec::new();

    for r in &rows {
        transports_set.insert(r.transport);
        if r.passed {
            passed_targets += 1;
        } else {
            failed_targets += 1;
        }
        worst_rtt_avg_us = worst_rtt_avg_us.max(r.rtt_us.avg_us);
        worst_rtt_p50_us = worst_rtt_p50_us.max(r.rtt_us.p50_us);
        worst_rtt_p90_us = worst_rtt_p90_us.max(r.rtt_us.p90_us);
        worst_rtt_p99_us = worst_rtt_p99_us.max(r.rtt_us.p99_us);
        worst_rtt_max_us = worst_rtt_max_us.max(r.rtt_us.max_us);
        worst_browser_hdr_rtt_us = worst_browser_hdr_rtt_us.max(r.browser_hdr_rtt_us);
        worst_loss_permille = worst_loss_permille.max(r.loss_permille);
        total_crc_errors = total_crc_errors.saturating_add(r.crc_errors);
        total_api_ok = total_api_ok.saturating_add(r.api_ok_count);
        total_api_total = total_api_total.saturating_add(r.api_total);
        all_burst_ok &= r.concurrent_burst_ok;
        total_preview_jpeg_bytes = total_preview_jpeg_bytes.saturating_add(r.preview_jpeg_bytes);
        all_violations.extend(r.violations.iter().cloned());
    }

    let transports: Vec<LinkTransport> = transports_set.into_iter().collect();
    let primary_transport = transports[0];
    let ok = failed_targets == 0 && all_violations.is_empty();

    let report = McuLinkHealthGateReport {
        format: MCU_LINK_HEALTH_GATE_FORMAT.into(),
        version: MCU_LINK_HEALTH_GATE_VERSION,
        product: product.to_string(),
        pass: ok,
        passed: ok,
        verified: ok,
        target_count: rows.len(),
        passed_targets,
        failed_targets,
        primary_transport,
        transports,
        ceilings,
        worst_rtt_avg_us,
        worst_rtt_p50_us,
        worst_rtt_p90_us,
        worst_rtt_p99_us,
        worst_rtt_max_us,
        worst_browser_hdr_rtt_us,
        worst_loss_permille,
        total_crc_errors,
        total_api_ok,
        total_api_total,
        all_burst_ok,
        total_preview_jpeg_bytes,
        targets: rows,
        violations: all_violations,
    };
    let md = render_mcu_link_health_gate_markdown(&report);
    Ok((report, md))
}

/// Renders a deterministic, host-path-free Markdown summary for [`McuLinkHealthGateReport`].
pub fn render_mcu_link_health_gate_markdown(r: &McuLinkHealthGateReport) -> String {
    let mut out = String::new();
    let badge = if r.pass && r.verified { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Multi-Transport Link & Browser-Smoke Gate (`{}`) — {badge}\n",
        r.product
    );
    let _ = writeln!(
        out,
        "- **Primary Transport:** `{}` | **Targets:** {}/{} passed",
        r.primary_transport.as_str(),
        r.passed_targets,
        r.target_count
    );
    let _ = writeln!(
        out,
        "- **Worst RTT:** MAX {} ({} us) | Browser Header RTT: {} ({} us) | Loss: {} permille | CRC Errors: {}",
        fmt_rtt_compact(r.worst_rtt_max_us),
        r.worst_rtt_max_us,
        fmt_rtt_compact(r.worst_browser_hdr_rtt_us),
        r.worst_browser_hdr_rtt_us,
        r.worst_loss_permille,
        r.total_crc_errors
    );
    let _ = writeln!(
        out,
        "- **API Smoke:** {}/{} | **Concurrent Burst OK:** {} | **Preview JPEG:** {} B\n",
        r.total_api_ok, r.total_api_total, r.all_burst_ok, r.total_preview_jpeg_bytes
    );
    out.push_str("| Target | Transport | RTT AVG / P50 / P90 / P99 / MAX (us) | Header RTT (us) | Loss (permille) | CRC Err | API | Burst | Preview (B) | Status |\n");
    out.push_str("|---|---|---|---:|---:|---:|---:|---|---:|---|\n");
    for t in &r.targets {
        let status = if t.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} / {} / {} / {} / {} | {} | {} | {} | {}/{} | {} | {} | {} |",
            t.label,
            t.transport.as_str(),
            t.rtt_us.avg_us,
            t.rtt_us.p50_us,
            t.rtt_us.p90_us,
            t.rtt_us.p99_us,
            t.rtt_us.max_us,
            t.browser_hdr_rtt_us,
            t.loss_permille,
            t.crc_errors,
            t.api_ok_count,
            t.api_total,
            if t.concurrent_burst_ok { "yes" } else { "no" },
            t.preview_jpeg_bytes,
            status
        );
    }
    if !r.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &r.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Pure-Rust fail-closed offline verifier for `link-health-gate.json`.
pub fn verify_mcu_link_health_gate_bytes(
    receipt_bytes: &[u8],
    expected_ceilings: McuLinkHealthCeilings,
) -> Result<McuLinkHealthGateVerifyReport, String> {
    expected_ceilings.validate()?;

    let val: Value =
        serde_json::from_slice(receipt_bytes).map_err(|e| format!("parsing {REPORT_FILE}: {e}"))?;
    reject_link_forbidden_min_keys(&val, "link-health-gate")?;

    let r: McuLinkHealthGateReport =
        serde_json::from_value(val).map_err(|e| format!("deserializing {REPORT_FILE}: {e}"))?;
    if r.format != MCU_LINK_HEALTH_GATE_FORMAT || r.version != MCU_LINK_HEALTH_GATE_VERSION {
        return Err(format!(
            "{REPORT_FILE} has format `{}` v{}, expected `{MCU_LINK_HEALTH_GATE_FORMAT}` v{MCU_LINK_HEALTH_GATE_VERSION}",
            r.format, r.version
        ));
    }
    if r.product.trim().is_empty() {
        return Err(format!("{REPORT_FILE} has empty `product`"));
    }
    if !r.pass || !r.passed || !r.verified {
        return Err(format!(
            "{REPORT_FILE} is not passing (pass={}, passed={}, verified={})",
            r.pass, r.passed, r.verified
        ));
    }
    if r.targets.is_empty() || r.target_count != r.targets.len() {
        return Err(format!(
            "{REPORT_FILE} target_count ({}) does not match targets len ({})",
            r.target_count,
            r.targets.len()
        ));
    }

    let mut seen = BTreeSet::new();
    let mut prev_label: Option<&str> = None;
    let mut transports_set = BTreeSet::new();
    let mut worst_avg = 0u64;
    let mut worst_p50 = 0u64;
    let mut worst_p90 = 0u64;
    let mut worst_p99 = 0u64;
    let mut worst_max = 0u64;
    let mut worst_hdr = 0u64;
    let mut worst_loss = 0u64;
    let mut total_crc = 0u64;
    let mut total_api_ok = 0u64;
    let mut total_api_total = 0u64;
    let mut all_burst = true;
    let mut total_preview = 0u64;

    for row in &r.targets {
        if row.label.trim().is_empty() || !seen.insert(row.label.as_str()) {
            return Err(format!(
                "{REPORT_FILE} has invalid or duplicate target label `{}`",
                row.label
            ));
        }
        if let Some(prev) = prev_label
            && prev > row.label.as_str()
        {
            return Err(format!("{REPORT_FILE} targets are not canonically sorted"));
        }
        prev_label = Some(row.label.as_str());

        validate_rtt_stats(&row.rtt_us, &row.label)?;
        if row.loss_permille > 1000 {
            return Err(format!(
                "{REPORT_FILE} target `{}` loss_permille {} > 1000",
                row.label, row.loss_permille
            ));
        }
        if row.api_ok_count > row.api_total {
            return Err(format!(
                "{REPORT_FILE} target `{}` api_ok_count > api_total",
                row.label
            ));
        }
        if !row.passed || !row.violations.is_empty() {
            return Err(format!("{REPORT_FILE} target `{}` did not pass", row.label));
        }

        let recheck = evaluate_row_violations(row, expected_ceilings);
        if !recheck.is_empty() {
            return Err(format!(
                "{REPORT_FILE} violates verifier ceilings: {}",
                recheck.join("; ")
            ));
        }

        transports_set.insert(row.transport);
        worst_avg = worst_avg.max(row.rtt_us.avg_us);
        worst_p50 = worst_p50.max(row.rtt_us.p50_us);
        worst_p90 = worst_p90.max(row.rtt_us.p90_us);
        worst_p99 = worst_p99.max(row.rtt_us.p99_us);
        worst_max = worst_max.max(row.rtt_us.max_us);
        worst_hdr = worst_hdr.max(row.browser_hdr_rtt_us);
        worst_loss = worst_loss.max(row.loss_permille);
        total_crc = total_crc.saturating_add(row.crc_errors);
        total_api_ok = total_api_ok.saturating_add(row.api_ok_count);
        total_api_total = total_api_total.saturating_add(row.api_total);
        all_burst &= row.concurrent_burst_ok;
        total_preview = total_preview.saturating_add(row.preview_jpeg_bytes);
    }

    let transports: Vec<LinkTransport> = transports_set.into_iter().collect();
    let primary_transport = transports[0];

    if r.passed_targets != r.targets.len()
        || r.failed_targets != 0
        || r.primary_transport != primary_transport
        || r.transports != transports
        || r.worst_rtt_avg_us != worst_avg
        || r.worst_rtt_p50_us != worst_p50
        || r.worst_rtt_p90_us != worst_p90
        || r.worst_rtt_p99_us != worst_p99
        || r.worst_rtt_max_us != worst_max
        || r.worst_browser_hdr_rtt_us != worst_hdr
        || r.worst_loss_permille != worst_loss
        || r.total_crc_errors != total_crc
        || r.total_api_ok != total_api_ok
        || r.total_api_total != total_api_total
        || r.all_burst_ok != all_burst
        || r.total_preview_jpeg_bytes != total_preview
        || !r.violations.is_empty()
    {
        return Err(format!(
            "{REPORT_FILE} aggregate metrics do not match target rows"
        ));
    }

    Ok(McuLinkHealthGateVerifyReport {
        format: MCU_LINK_HEALTH_GATE_VERIFY_FORMAT.into(),
        version: MCU_LINK_HEALTH_GATE_VERIFY_VERSION,
        pass: true,
        verified: true,
        product: r.product,
        target_count: r.target_count,
        primary_transport,
        transports,
        worst_rtt_max_us: worst_max,
        worst_browser_hdr_rtt_us: worst_hdr,
        worst_loss_permille: worst_loss,
        total_crc_errors: total_crc,
        total_api_ok,
        total_api_total,
        all_burst_ok: all_burst,
        total_preview_jpeg_bytes: total_preview,
        ceilings: expected_ceilings,
        receipt_sha256: Digest::of_bytes(receipt_bytes).hex(),
    })
}

/// Pure-Rust zero-external-tool multi-transport network & browser-smoke readiness gate.
#[node(
    id = "gaia.report.mcu-link-health-gate",
    inputs(
        store,
        link_health_json,
        product,
        max_rtt_us,
        max_loss_permille,
        require_zero_crc_errors,
        require_burst_ok,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_mcu_link_health_gate(
    store: &str,
    link_health_json: Artifact,
    product: &str,
    max_rtt_us: u64,
    max_loss_permille: u64,
    require_zero_crc_errors: bool,
    require_burst_ok: bool,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(REPORT_NAME))?;
    let fail = |msg: String| StepError::body(REPORT_NAME, msg);

    let ceilings = McuLinkHealthCeilings {
        max_rtt_us,
        max_loss_permille,
        require_zero_crc_errors,
        require_burst_ok,
    };
    ceilings.validate().map_err(fail)?;

    let in_obj = link_health_json
        .object
        .object_ref()
        .ok_or_else(|| fail("`link_health_json` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(REPORT_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("max_rtt_us", max_rtt_us.to_string())
        .config("max_loss_permille", max_loss_permille.to_string())
        .config(
            "require_zero_crc_errors",
            require_zero_crc_errors.to_string(),
        )
        .config("require_burst_ok", require_burst_ok.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("link_health_json", in_obj.digest)
        .finish();

    let made = Step::new(&store, cx, REPORT_NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&in_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading link_health_json: {e}")))?;
            let (report, md) =
                evaluate_mcu_link_health_gate(product, &raw, ceilings).map_err(fail)?;
            if fail_on_violation && !report.pass {
                return Err(fail(format!(
                    "multi-transport link health gate failed for `{}`: {}",
                    report.product,
                    report.violations.join("; ")
                )));
            }
            let mut json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push(b'\n');

            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed verifier independently validating `link-health-gate.json` against
/// ceilings, RTT monotonicity, zero `min` keys, and aggregate consistency.
#[node(
    id = "gaia.check.mcu-link-health-gate",
    inputs(
        store,
        receipt,
        max_rtt_us,
        max_loss_permille,
        require_zero_crc_errors,
        require_burst_ok
    ),
    outputs(report)
)]
pub fn check_mcu_link_health_gate(
    store: &str,
    receipt: Artifact,
    max_rtt_us: u64,
    max_loss_permille: u64,
    require_zero_crc_errors: bool,
    require_burst_ok: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let ceilings = McuLinkHealthCeilings {
        max_rtt_us,
        max_loss_permille,
        require_zero_crc_errors,
        require_burst_ok,
    };
    ceilings.validate().map_err(fail)?;

    let rec_obj = receipt
        .object
        .object_ref()
        .ok_or_else(|| fail("`receipt` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_rtt_us", max_rtt_us.to_string())
        .config("max_loss_permille", max_loss_permille.to_string())
        .config(
            "require_zero_crc_errors",
            require_zero_crc_errors.to_string(),
        )
        .config("require_burst_ok", require_burst_ok.to_string())
        .input("receipt", rec_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(resolve_artifact_file(&store.path(&rec_obj)).map_err(fail)?)
                .map_err(|e| fail(format!("reading receipt: {e}")))?;
            let verified = verify_mcu_link_health_gate_bytes(&raw, ceilings).map_err(fail)?;
            let mut json = serde_json::to_vec_pretty(&verified)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json.push(b'\n');
            write_file_0644(&work.dir().join(VERIFY_FILE), &json).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_ceilings() -> McuLinkHealthCeilings {
        McuLinkHealthCeilings {
            max_rtt_us: 50_000,
            max_loss_permille: 10,
            require_zero_crc_errors: true,
            require_burst_ok: true,
        }
    }

    fn sample_input() -> Value {
        json!({
            "targets": [
                {
                    "label": "node-uart",
                    "transport": "usb_uart",
                    "rtt_us": { "avg": 3200, "p50": 3000, "p90": 4200, "p99": 5100, "max": 6400 },
                    "crc_errors": 0,
                    "loss_permille": 0,
                    "browser_hdr_rtt_us": 0,
                    "api_ok_count": 6,
                    "api_total": 6,
                    "concurrent_burst_ok": true,
                    "preview_jpeg_bytes": 14336
                },
                {
                    "label": "node-ncm",
                    "transport": "usb_ncm",
                    "rtt_us": { "avg": 5400, "p50": 5100, "p90": 7200, "p99": 8900, "max": 9700 },
                    "crc_errors": 0,
                    "loss_permille": 0,
                    "browser_hdr_rtt_us": 9700,
                    "api_ok_count": 8,
                    "api_total": 8,
                    "concurrent_burst_ok": true,
                    "preview_jpeg_bytes": 18432
                }
            ]
        })
    }

    #[test]
    fn evaluates_and_verifies_multi_transport_link_health_reproducibly() {
        let bytes = serde_json::to_vec_pretty(&sample_input()).expect("json");
        let (rep, md) = evaluate_mcu_link_health_gate("demo-mcu", &bytes, sample_ceilings())
            .expect("clean link health");
        assert!(rep.pass && rep.passed && rep.verified);
        assert_eq!(rep.target_count, 2);
        assert_eq!(rep.passed_targets, 2);
        assert_eq!(rep.failed_targets, 0);
        assert_eq!(rep.primary_transport, LinkTransport::UsbNcm);
        assert_eq!(
            rep.transports,
            vec![LinkTransport::UsbNcm, LinkTransport::UsbUart]
        );
        // Canonically sorted by label (`node-ncm` before `node-uart`).
        assert_eq!(rep.targets[0].label, "node-ncm");
        assert_eq!(rep.targets[1].label, "node-uart");
        assert_eq!(rep.worst_rtt_max_us, 9700);
        assert_eq!(rep.worst_browser_hdr_rtt_us, 9700);
        assert_eq!(rep.total_crc_errors, 0);
        assert_eq!(rep.total_api_ok, 14);
        assert_eq!(rep.total_api_total, 14);
        assert!(rep.all_burst_ok);
        assert_eq!(rep.total_preview_jpeg_bytes, 32768);
        assert_eq!(fmt_rtt_compact(rep.worst_rtt_max_us), "9.7ms");
        assert!(md.contains("PASS"));
        assert!(!md.to_ascii_lowercase().contains("min_"));

        let rep_bytes = serde_json::to_vec_pretty(&rep).expect("serialize");
        let ver = verify_mcu_link_health_gate_bytes(&rep_bytes, sample_ceilings()).expect("verify");
        assert!(ver.pass && ver.verified);
        assert_eq!(ver.primary_transport, LinkTransport::UsbNcm);
        assert_eq!(ver.worst_rtt_max_us, 9700);
        assert_eq!(ver.total_crc_errors, 0);

        // Tightening verifier ceiling fails closed even on a previously passing receipt.
        let strict = McuLinkHealthCeilings {
            max_rtt_us: 5_000,
            ..sample_ceilings()
        };
        let err = verify_mcu_link_health_gate_bytes(&rep_bytes, strict)
            .expect_err("tighter ceiling must fail");
        assert!(err.contains("exceeds ceiling"), "{err}");
    }

    #[test]
    fn fails_closed_on_min_keys_crc_loss_burst_rtt_api_and_bad_transport() {
        // Forbidden min key
        let mut bad_min = sample_input();
        bad_min["targets"][0]["rtt_us"]["min"] = json!(1000);
        let err = evaluate_mcu_link_health_gate(
            "demo",
            &serde_json::to_vec(&bad_min).expect("s"),
            sample_ceilings(),
        )
        .expect_err("min key must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // Unknown transport
        let mut bad_tr = sample_input();
        bad_tr["targets"][0]["transport"] = json!("bluetooth");
        let err = evaluate_mcu_link_health_gate(
            "demo",
            &serde_json::to_vec(&bad_tr).expect("s"),
            sample_ceilings(),
        )
        .expect_err("unknown transport must fail");
        assert!(err.contains("unsupported link transport"), "{err}");

        // Non-zero CRC error + burst fail + loss + RTT exceed + API failure
        let mut bad = sample_input();
        bad["targets"][1]["crc_errors"] = json!(2);
        bad["targets"][1]["loss_permille"] = json!(25);
        bad["targets"][1]["concurrent_burst_ok"] = json!(false);
        bad["targets"][1]["rtt_us"]["max"] = json!(75_000);
        bad["targets"][1]["api_ok_count"] = json!(7);
        let (rep, _) = evaluate_mcu_link_health_gate(
            "demo",
            &serde_json::to_vec(&bad).expect("s"),
            sample_ceilings(),
        )
        .expect("evaluates violations");
        assert!(!rep.pass);
        assert_eq!(rep.failed_targets, 1);
        assert_eq!(rep.violations.len(), 5, "{:?}", rep.violations);
    }
}
