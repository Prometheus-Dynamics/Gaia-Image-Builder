//! `gaia.report.release-html`: pure-Rust, zero-unsafe, zero-external-dependency
//! self-contained dark-mode HTML report generator (`release-report.html`).
//!
//! Combines:
//! - a produced `gaia.report.firmware-release` tree (`fleet-manifest.json`,
//!   `SHA256SUMS`, optional `bundle-verify.json`, `flash-manifest.json`,
//!   `ota-manifest.json`, `section-map.json`, `sbom.json`),
//! - optional `gaia.fleet-policy` v1 scorecard (`policy_report`),
//! - optional `gaia.fleet-budget` v1 footprint & bloat attribution (`fleet_budget`),
//! - optional external `gaia.section-map` v1 per-crate `.text`/`.rodata`/`.data`/`.bss`
//!   attribution (`section_map`, used when not already inside `release/`),
//! - optional `gaia.bench-trend` v1 or `gaia.fleet-bench-gate` v1 multi-MCU
//!   performance metrics (`bench_trend`, rendering `AVG`/`P50`/`P90`/`P99`/`MAX`
//!   and `FPS` while strictly omitting `min`).
//!
//! Emits offline-ready, XSS-escaped, zero-host-path, zero-timestamp HTML that
//! reproduces byte-for-byte across fresh stores.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::clip_bundle::{CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION, ClipManifest};
use crate::firmware_sbom::{
    FIRMWARE_SBOM_RELEASE_FILE, FirmwareSbom, SbomVerifyPolicy, validate_firmware_sbom,
};
use crate::flash_manifest::{FLASH_MANIFEST_FILE, FlashManifest};
use crate::fleet_policy::FleetPolicyReport;
use crate::ota_manifest::{OTA_CATALOG_FILE, OtaCatalog};
use crate::release::{
    BLOAT_DIFF_RELEASE_FILE, BLOAT_DIFF_SVG_RELEASE_FILE, CLIP_MANIFEST_RELEASE_FILE,
    ELF_REPRO_RELEASE_FILE, ELF_STRINGS_AUDIT_RELEASE_FILE, IMAGE_INSPECT_RELEASE_FILE,
    IMAGE_INSPECT_SVG_RELEASE_FILE, MEMORY_BUDGET_RELEASE_FILE, MEMORY_BUDGET_SVG_RELEASE_FILE,
    STACK_BUDGET_RELEASE_FILE, STACK_BUDGET_SVG_RELEASE_FILE, SYMBOL_AUDIT_RELEASE_FILE,
    WEB_BUNDLE_MANIFEST_RELEASE_FILE,
};
use crate::release_verify::parse_sha256sums;
use crate::sbom::CargoSbom;
use crate::soak_summary::{SOAK_SUMMARY_FORMAT, SOAK_SUMMARY_VERSION, SoakSummaryReport};
use crate::web_bundle::{WebBundleManifest, validate_web_bundle_manifest};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.release-html";
const RECIPE_VERSION: u32 = 59;
const HTML_FILE: &str = "release-report.html";
const SECTION_MAP_FILE: &str = "section-map.json";

const DARK_CSS: &str = r#":root{--bg:#0d1117;--card:#161b22;--border:#30363d;--text:#e6edf3;--muted:#8b949e;--pass:#2ea043;--fail:#f85149;--warn:#d29922;--accent:#58a6ff;--text-seg:#58a6ff;--rodata-seg:#a371f7;--data-seg:#f0883e;--bss-seg:#3fb950}
*{box-sizing:border-box}
body{margin:0;padding:24px;background:var(--bg);color:var(--text);font-family:ui-sans-serif,-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;line-height:1.5}
.wrap{max-width:1180px;margin:0 auto}
header{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px;border-bottom:1px solid var(--border);padding-bottom:16px;margin-bottom:20px}
h1{margin:0;font-size:1.6rem}
h2{margin:0 0 12px 0;font-size:1.15rem;color:var(--accent)}
.kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(160px,1fr));gap:12px;margin-bottom:20px}
.kpi,.card{background:var(--card);border:1px solid var(--border);border-radius:8px;padding:14px 16px}
.card{margin-bottom:18px;overflow-x:auto}
.kpi .lbl{font-size:.78rem;color:var(--muted);text-transform:uppercase;letter-spacing:.04em}
.kpi .val{font-size:1.3rem;font-weight:700;margin-top:4px}
.pill{display:inline-block;padding:2px 9px;border-radius:999px;font-size:.76rem;font-weight:700;letter-spacing:.03em}
.pill.pass{background:rgba(46,160,67,.18);color:#56d364;border:1px solid var(--pass)}
.pill.fail{background:rgba(248,81,73,.18);color:#ff7b72;border:1px solid var(--fail)}
.pill.warn{background:rgba(210,153,34,.18);color:#e3b341;border:1px solid var(--warn)}
.pill.info{background:rgba(88,166,255,.15);color:#79c0ff;border:1px solid var(--accent)}
table{width:100%;border-collapse:collapse;font-size:.88rem}
th,td{padding:8px 10px;border-bottom:1px solid var(--border);text-align:left;vertical-align:middle}
th{color:var(--muted);font-weight:600;white-space:nowrap}
td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}
code{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.84em;background:#0b0f14;padding:1px 5px;border-radius:4px;border:1px solid #21262d}
.bar{display:flex;height:12px;min-width:120px;background:#0b0f14;border:1px solid var(--border);border-radius:4px;overflow:hidden}
.bar-lg{display:flex;height:22px;width:100%;background:#0b0f14;border:1px solid var(--border);border-radius:6px;overflow:hidden;margin:10px 0}
.bar .s-text,.bar-lg .s-text{background:var(--text-seg)}
.bar .s-rodata,.bar-lg .s-rodata{background:var(--rodata-seg)}
.bar .s-data,.bar-lg .s-data{background:var(--data-seg)}
.bar .s-bss,.bar-lg .s-bss{background:var(--bss-seg)}
.bar .s-pass,.bar-lg .s-pass{background:var(--pass)}
.bar .s-warn,.bar-lg .s-warn{background:var(--warn)}
.bar .s-fail,.bar-lg .s-fail{background:var(--fail)}
.bar .s-free,.bar-lg .s-free{background:#21262d}
.legend{display:flex;flex-wrap:wrap;gap:14px;font-size:.8rem;color:var(--muted);margin-bottom:10px}
.swatch{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:5px;vertical-align:middle}
.note{color:var(--muted);font-size:.84rem;margin:6px 0 0 0}
.svg-wrap{margin-top:8px;overflow-x:auto}
.svg-wrap svg{max-width:100%;height:auto;display:block;border-radius:8px}
footer{margin-top:24px;color:var(--muted);font-size:.78rem;border-top:1px solid var(--border);padding-top:12px}
"#;

/// Escapes HTML special characters (`&`, `<`, `>`, `"`, `'`) to prevent markup injection.
pub fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{b} ({:.2} MiB)", (b as f64) / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{b} ({:.1} KiB)", (b as f64) / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn fmt_signed_bytes(b: i64) -> String {
    if b > 0 {
        format!("+{}", fmt_bytes(b as u64))
    } else if b < 0 {
        format!("-{}", fmt_bytes(b.unsigned_abs()))
    } else {
        "0 B".into()
    }
}

fn fmt_fps_x10(x10: u64) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

fn fmt_ratio_x100(x100: u64) -> String {
    format!("{}.{:02}x", x100 / 100, x100 % 100)
}

fn pct_width(part: u64, max: u64) -> f64 {
    if max == 0 || part == 0 {
        0.0
    } else {
        ((part as f64) * 100.0 / (max as f64)).clamp(0.5, 100.0)
    }
}

/// Validates and prepares an inline SVG chart for embedding inside HTML5
/// (rejecting scripts/event handlers and stripping the XML namespace URL so
/// offline HTML stays free of `http://` strings).
pub fn sanitize_inline_svg(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if !trimmed.starts_with("<svg") || !trimmed.ends_with("</svg>") {
        return Err("bench_compare_svg must be a valid `<svg ...>...</svg>` document".into());
    }
    let lower = trimmed.to_ascii_lowercase();
    for forbidden in [
        "<script",
        "javascript:",
        "onload=",
        "onerror=",
        "onclick=",
        "<foreignobject",
        "<iframe",
    ] {
        if lower.contains(forbidden) {
            return Err(format!(
                "bench_compare_svg contains forbidden markup `{forbidden}`"
            ));
        }
    }
    Ok(trimmed
        .replace(" xmlns=\"http://www.w3.org/2000/svg\"", "")
        .replace(" xmlns='http://www.w3.org/2000/svg'", ""))
}

/// Optional parsed inputs for [`render_release_html`].
#[derive(Debug)]
pub struct ReleaseHtmlInputs<'a> {
    pub bundle: &'a FirmwareBundle,
    pub sha256sums: &'a BTreeMap<String, String>,
    pub flash_manifest: Option<&'a FlashManifest>,
    pub ota_catalog: Option<&'a OtaCatalog>,
    pub sbom: Option<&'a CargoSbom>,
    pub policy: Option<&'a FleetPolicyReport>,
    pub fleet_budget: Option<&'a Value>,
    pub section_map: Option<&'a Value>,
    pub bench: Option<&'a Value>,
    pub clip_manifest: Option<&'a ClipManifest>,
    pub elf_repro: Option<&'a Value>,
    pub bench_compare_svg: Option<&'a str>,
    pub hardware_proof: Option<&'a Value>,
    pub soak_summary: Option<&'a SoakSummaryReport>,
    pub web_bundle_manifest: Option<&'a WebBundleManifest>,
    pub image_inspect: Option<&'a Value>,
    pub image_inspect_svg: Option<&'a str>,
    pub bloat_diff: Option<&'a Value>,
    pub bloat_diff_svg: Option<&'a str>,
    pub symbol_audit: Option<&'a Value>,
    pub firmware_sbom: Option<&'a FirmwareSbom>,
    pub memory_budget: Option<&'a Value>,
    pub memory_budget_svg: Option<&'a str>,
    pub stack_budget: Option<&'a Value>,
    pub stack_budget_svg: Option<&'a str>,
    pub elf_strings_audit: Option<&'a Value>,
    pub partition_table: Option<&'a Value>,
    pub mcu_image_pack: Option<&'a Value>,
    pub flash_image_compose: Option<&'a Value>,
    pub ota_sector_diff: Option<&'a Value>,
    pub mcu_budget_diff: Option<&'a Value>,
    pub mcu_latency_gate: Option<&'a Value>,
    pub ota_apply_verify: Option<&'a Value>,
    pub mcu_calib_gate: Option<&'a Value>,
    pub nvs_pack: Option<&'a Value>,
    pub mcu_fleet_manifest: Option<&'a Value>,
    pub release_merkle_seal: Option<&'a Value>,
    pub mcu_quad_stability_gate: Option<&'a Value>,
    pub boot_health_pack: Option<&'a Value>,
    pub mcu_link_health_gate: Option<&'a Value>,
    pub mcu_optics_gate: Option<&'a Value>,
    pub mcu_clock_sync_gate: Option<&'a Value>,
    pub mcu_frame_budget_gate: Option<&'a Value>,
    pub mcu_ota_rollout_gate: Option<&'a Value>,
    pub mcu_watchdog_gate: Option<&'a Value>,
    pub mcu_thermal_power_gate: Option<&'a Value>,
    pub mcu_nvram_health_gate: Option<&'a Value>,
    pub mcu_alert_gate: Option<&'a Value>,
    pub mcu_calib_session_gate: Option<&'a Value>,
    pub mcu_power_rails_gate: Option<&'a Value>,
    pub mcu_fleet_peers_gate: Option<&'a Value>,
    pub mcu_stage_profiler_gate: Option<&'a Value>,
    pub mcu_frame_pacer_gate: Option<&'a Value>,
    pub mcu_memory_headroom_gate: Option<&'a Value>,
    pub mcu_exposure_gate: Option<&'a Value>,
    pub mcu_max_latency_sla_gate: Option<&'a Value>,
    pub mcu_core_balance_gate: Option<&'a Value>,
    pub mcu_dma_contention_gate: Option<&'a Value>,
    pub mcu_health_rollup_gate: Option<&'a Value>,
    pub mcu_work_scheduler_gate: Option<&'a Value>,
    pub mcu_fleet_beacons_gate: Option<&'a Value>,
    pub mcu_vision_compliance_gate: Option<&'a Value>,
    pub mcu_vision_budget_gate: Option<&'a Value>,
    pub mcu_camera_integrity_gate: Option<&'a Value>,
    pub mcu_relay_link_gate: Option<&'a Value>,
    pub mcu_display_health_gate: Option<&'a Value>,
    pub mcu_media_receipt_gate: Option<&'a Value>,
    pub mcu_node_executive_gate: Option<&'a Value>,
    pub mcu_fleet_executive_gate: Option<&'a Value>,
    pub mcu_ops_health_gate: Option<&'a Value>,
    pub mcu_reliability_gate: Option<&'a Value>,
    pub mcu_peripherals_health_gate: Option<&'a Value>,
    pub mcu_full_node_health_gate: Option<&'a Value>,
    pub mcu_full_fleet_health_gate: Option<&'a Value>,
    pub mcu_vision_pacing_gate: Option<&'a Value>,
    pub mcu_compute_efficiency_gate: Option<&'a Value>,
    pub mcu_display_subsystem_gate: Option<&'a Value>,
    pub mcu_arch_audit_gate: Option<&'a Value>,
}

/// Renders a zero-dependency, self-contained dark-mode HTML release report
/// (`release-report.html`).
pub fn render_release_html(inputs: &ReleaseHtmlInputs<'_>) -> String {
    let mut out = String::with_capacity(8192);
    let prod = escape_html(&inputs.bundle.product);

    let _ = writeln!(out, "<!DOCTYPE html>");
    let _ = writeln!(out, "<html lang=\"en\">");
    let _ = writeln!(out, "<head>");
    let _ = writeln!(out, "<meta charset=\"utf-8\">");
    let _ = writeln!(
        out,
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
    );
    let _ = writeln!(out, "<title>Gaia Release Report: {prod}</title>");
    let _ = writeln!(out, "<style>\n{DARK_CSS}</style>");
    let _ = writeln!(out, "</head>");
    let _ = writeln!(out, "<body>\n<div class=\"wrap\">");

    // Header
    let _ = write!(
        out,
        "<header><div><h1>Gaia Release Report: <code>{prod}</code></h1>"
    );
    let _ = write!(
        out,
        "<p class=\"note\">Self-contained offline firmware release report</p></div><div>"
    );
    if let Some(pol) = inputs.policy {
        if pol.passed {
            let _ = write!(
                out,
                "<span class=\"pill pass\">POLICY PASS ({}/{})</span> ",
                pol.passed_gates, pol.total_gates
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">POLICY FAIL ({}/{})</span> ",
                pol.passed_gates, pol.total_gates
            );
        }
    }
    if let Some(hw) = inputs.hardware_proof {
        let ok = hw
            .get("verified")
            .or_else(|| hw.get("passed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sha = hw
            .get("dossier_sha256")
            .and_then(Value::as_str)
            .map(short_sha)
            .unwrap_or("-");
        if ok {
            let _ = write!(
                out,
                "<span class=\"pill pass\">HW-PROOF: PASS ({})</span> ",
                escape_html(sha)
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">HW-PROOF: FAIL ({})</span> ",
                escape_html(sha)
            );
        }
        if hw
            .get("signature_verified")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            out.push_str("<span class=\"pill pass\">DOSSIER SIGNED</span> ");
        }
    }
    if let Some(soak) = inputs.soak_summary {
        if soak.passed {
            let _ = write!(
                out,
                "<span class=\"pill pass\">SOAK: PASS ({} ms, 0 faults)</span> ",
                soak.shortest_soak_duration_ms
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">SOAK: FAIL ({} faults)</span> ",
                soak.total_faults
            );
        }
    }
    if let Some(repro) = inputs.elf_repro {
        let ok = repro
            .get("reproducible")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if ok {
            out.push_str("<span class=\"pill pass\">REPRO: PASS</span> ");
        } else {
            out.push_str("<span class=\"pill fail\">REPRO: FAIL</span> ");
        }
    }
    if inputs.flash_manifest.is_some() {
        out.push_str("<span class=\"pill info\">FLASH-MANIFEST</span> ");
    }
    if inputs.ota_catalog.is_some() {
        out.push_str("<span class=\"pill info\">OTA-MANIFEST</span> ");
    }
    if let Some(clip) = inputs.clip_manifest {
        let _ = write!(
            out,
            "<span class=\"pill info\">CLIP: {} ({}x{} {}, {}f)</span> ",
            escape_html(&clip.name),
            clip.width,
            clip.height,
            escape_html(&clip.fourcc),
            clip.frame_count
        );
    }
    if let Some(web) = inputs.web_bundle_manifest {
        if let Some(budget) = web.max_total_bytes.filter(|&b| b > 0) {
            let _ = write!(
                out,
                "<span class=\"pill info\">WEB-UI: {} assets ({} / {} B)</span> ",
                web.asset_count, web.total_bytes, budget
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill info\">WEB-UI: {} assets ({} B)</span> ",
                web.asset_count, web.total_bytes
            );
        }
    }
    if let Some(insp) = inputs.image_inspect {
        let pop = insp
            .get("populated_partition_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total = insp
            .get("partition_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let used = insp
            .get("total_used_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flash = insp
            .get("flash_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = write!(
            out,
            "<span class=\"pill info\">FLASH-MAP: {pop}/{total} parts ({} / {})</span> ",
            escape_html(&fmt_bytes(used)),
            escape_html(&fmt_bytes(flash))
        );
    }
    if let Some(bd) = inputs.bloat_diff {
        let ok = bd.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let fd = bd.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
        let rd = bd.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BLOAT: {txt} (flash {fd:+} B, RAM {rd:+} B)</span> "
        );
    }
    if let Some(sa) = inputs.symbol_audit {
        let ok = sa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let off = sa
            .get("offending_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let off_b = sa
            .get("offending_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if ok {
            let _ = write!(
                out,
                "<span class=\"pill pass\">SYM-AUDIT: PASS ({off} offending)</span> "
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">SYM-AUDIT: FAIL ({off} offending, {off_b} B)</span> "
            );
        }
    }
    if let Some(sbom) = inputs.sbom {
        let _ = write!(
            out,
            "<span class=\"pill info\">SBOM: {} crates</span> ",
            sbom.counts.total
        );
    }
    if let Some(cdx) = inputs.firmware_sbom {
        let _ = write!(
            out,
            "<span class=\"pill info\">CDX-SBOM: {} components</span> ",
            cdx.components.len()
        );
    }
    if let Some(mb) = inputs.memory_budget {
        let ok = mb.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let regs = mb.get("region_count").and_then(Value::as_u64).unwrap_or(0);
        let warns = mb.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
        let fails = mb.get("fail_count").and_then(Value::as_u64).unwrap_or(0);
        if ok {
            let _ = write!(
                out,
                "<span class=\"pill pass\">MEM-BUDGET: PASS ({regs} regions, {warns} warn)</span> "
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">MEM-BUDGET: FAIL ({fails}/{regs} overrun)</span> "
            );
        }
    }
    if let Some(sb) = inputs.stack_budget {
        let ok = sb.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let present = sb
            .get("section_present")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let max_b = sb
            .get("max_stack_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let exc = sb
            .get("exceeded_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if !present {
            let cls = if ok { "warn" } else { "fail" };
            let _ = write!(
                out,
                "<span class=\"pill {cls}\">STACK: MISSING .stack_sizes</span>"
            );
        } else if ok {
            let _ = write!(
                out,
                "<span class=\"pill pass\">STACK: PASS (max {max_b} B)</span>"
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">STACK: FAIL ({exc} exceeded, max {max_b} B)</span>"
            );
        }
        out.push(' ');
    }
    if let Some(esa) = inputs.elf_strings_audit {
        let ok = esa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let leaks = esa
            .get("host_path_leak_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let off = esa
            .get("offending_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if ok {
            let _ = write!(
                out,
                "<span class=\"pill pass\">STRINGS: PASS (0 leaks)</span>"
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">STRINGS: FAIL ({leaks} path leaks, {off} offending)</span>"
            );
        }
        out.push(' ');
    }
    if let Some(bd) = inputs.mcu_budget_diff {
        let cand_ok = bd
            .get("candidate_passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let fd = bd
            .get("flash_total")
            .and_then(|v| v.get("delta_bytes"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let sd = bd
            .get("sram")
            .and_then(|v| v.get("delta_bytes"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let added = bd
            .get("added_forbidden_symbols")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        let ok = cand_ok && added == 0;
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">MCU-DIFF: {txt} (flash {fd:+} B, SRAM {sd:+} B, +{added} bad sym)</span> "
        );
    }
    if let Some(lat) = inputs.mcu_latency_gate {
        let ok = lat.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let max_us = lat.get("worst_max_us").and_then(Value::as_u64).unwrap_or(0);
        let fps = lat
            .get("worst_guaranteed_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">LATENCY: {txt} (MAX {max_us} us, FLOOR {} FPS)</span> ",
            fmt_fps_x10(fps)
        );
    }
    if let Some(oav) = inputs.ota_apply_verify {
        let pass = oav.get("pass").and_then(Value::as_bool).unwrap_or(false);
        let exact = oav
            .get("byte_exact")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let copied = oav
            .get("copied_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let erased = oav
            .get("erased_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let written = oav
            .get("written_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ok = pass && exact;
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS (BYTE-EXACT" } else { "FAIL (" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">OTA-APPLY: {txt}, {copied}C/{erased}E/{written}W)</span> "
        );
    }
    if let Some(cal) = inputs.mcu_calib_gate {
        let ok = cal.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && cal
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cam = cal.get("camera_id").and_then(Value::as_u64).unwrap_or(0);
        let w = cal.get("width").and_then(Value::as_u64).unwrap_or(0);
        let h = cal.get("height").and_then(Value::as_u64).unwrap_or(0);
        let err = cal
            .get("reproj_err_milli_px")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">CALIB: {txt} (cam#{cam} {w}x{h}, {err} mpx, 128 B DMCA)</span> "
        );
    }
    if let Some(nvs) = inputs.nvs_pack {
        let ok = nvs.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && nvs
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let pages = nvs.get("page_count").and_then(Value::as_u64).unwrap_or(0);
        let entries = nvs.get("entry_count").and_then(Value::as_u64).unwrap_or(0);
        let sz = nvs
            .get("partition_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">NVS: {txt} ({pages} pages, {entries} entries, {})</span> ",
            escape_html(&fmt_bytes(sz))
        );
    }
    if let Some(mfm) = inputs.mcu_fleet_manifest {
        let ok = mfm
            .get("all_pass")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && mfm
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let tcnt = mfm.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let acnt = mfm
            .get("architecture_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wmax = mfm
            .get("fleet_worst_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fps = mfm
            .get("fleet_floor_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">FLEET: {txt} ({tcnt} targets, {acnt} arch, MAX {wmax} us, FLOOR {} FPS)</span> ",
            escape_html(&fmt_fps_x10(fps))
        );
    }
    if let Some(seal) = inputs.release_merkle_seal {
        let ok = seal.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && seal
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let root = seal
            .get("merkle_root_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let leaves = seal.get("leaf_count").and_then(Value::as_u64).unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">SEAL: {txt} (root {}, {leaves} leaves)</span> ",
            escape_html(short_sha(root))
        );
    }
    if let Some(quad) = inputs.mcu_quad_stability_gate {
        let ok = quad.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && quad
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let jitter = quad
            .get("worst_jitter_max_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skew = quad
            .get("worst_skew_max_pct_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flips = quad
            .get("total_pose_flips")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">QUAD: {txt} (jitter {}px, skew {}%, {flips} flips)</span> ",
            escape_html(&crate::mcu_quad_stability_gate::fmt_mpx_2dp(jitter)),
            escape_html(&crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(skew))
        );
    }
    if let Some(boot) = inputs.boot_health_pack {
        let ok = boot.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && boot
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let slot = boot
            .get("active_slot")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let sz = boot
            .get("blob_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BOOT: {txt} (slot {}, {sz} B DMBH)</span> ",
            escape_html(slot)
        );
    }
    if let Some(link) = inputs.mcu_link_health_gate {
        let ok = link.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && link
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let tr = link
            .get("primary_transport")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let rtt = link
            .get("worst_rtt_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc = link
            .get("total_crc_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">LINK: {txt} ({}, RTT {}, {crc} CRC)</span> ",
            escape_html(tr),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(rtt))
        );
    }
    if let Some(opt) = inputs.mcu_optics_gate {
        let ok = opt.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && opt
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let sharp = opt
            .get("floor_sharpness_p50_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let clip = opt
            .get("worst_highlight_clip_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cct = opt
            .get("representative_cct_kelvin")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">OPTICS: {txt} (sharp {}, clip {}, AWB {cct}K)</span> ",
            escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(sharp)),
            escape_html(&crate::mcu_optics_gate::fmt_permille_1dp(clip))
        );
    }
    if let Some(clk) = inputs.mcu_clock_sync_gate {
        let ok = clk.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && clk
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let locked = clk
            .get("all_locked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let p99 = clk
            .get("worst_residual_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skew = clk
            .get("worst_trigger_skew_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let missed = clk
            .get("total_triggers_missed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let lock_str = if locked { "locked" } else { "unlocked" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">CLOCK: {txt} ({lock_str}, p99 {p99}us, skew {skew}us, {missed} miss)</span> ",
        );
    }
    if let Some(fb) = inputs.mcu_frame_budget_gate {
        let ok = fb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let total_us = fb
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let det_us = fb
            .get("worst_detect_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr = fb
            .get("total_deadline_overruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let healthy = fb
            .get("all_camera_healthy")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mask = fb
            .get("union_active_fault_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let cam = if healthy && mask == 0 {
            "cam healthy"
        } else {
            "cam fault"
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BUDGET: {txt} (total {total_us}us, det {det_us}us, {ovr} ovr, {cam})</span> ",
        );
    }
    if let Some(ota) = inputs.mcu_ota_rollout_gate {
        let ok = ota.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ota
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let conf = ota
            .get("confirmed_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tot = ota.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let rb = ota
            .get("rollback_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let boot = ota
            .get("worst_boot_attempt")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let up = ota
            .get("floor_uptime_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">ROLLOUT: {txt} ({conf}/{tot} confirmed, {rb} rb, boot #{boot}, {up}ms)</span> ",
        );
    }
    if let Some(wdt) = inputs.mcu_watchdog_gate {
        let ok = wdt.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && wdt
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let tasks = wdt.get("total_tasks").and_then(Value::as_u64).unwrap_or(0);
        let util = wdt
            .get("worst_critical_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let starve = wdt
            .get("total_starvation_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let soak = wdt
            .get("floor_soak_duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">WATCHDOG: {txt} ({tasks} tasks, util {}, {starve} starve, soak {soak}ms)</span> ",
            escape_html(&crate::mcu_watchdog_gate::fmt_watchdog_utilization_1dp(
                util
            ))
        );
    }
    if let Some(thm) = inputs.mcu_thermal_power_gate {
        let ok = thm.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && thm
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let zone = thm.get("worst_zone").and_then(Value::as_str).unwrap_or("-");
        let tmax = thm
            .get("worst_temp_max_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let pmax = thm
            .get("worst_power_max_mw")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thr = thm
            .get("worst_throttle_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = thm
            .get("total_critical_entries")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">THERMAL: {txt} ({}, {}, {pmax}mW, thr {}, {crit} crit)</span> ",
            escape_html(zone),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_throttle_permille_1dp(
                thr
            ))
        );
    }
    if let Some(nv) = inputs.mcu_nvram_health_gate {
        let ok = nv.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && nv.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let valid = nv
            .get("total_valid_records")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cap = nv
            .get("total_slot_capacity")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let corrupt = nv
            .get("total_corrupt_discarded")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wdt = nv
            .get("total_wdt_starve_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = nv
            .get("total_thermal_critical_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = nv
            .get("total_ota_rollback_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">NVRAM: {txt} ({valid}/{cap} valid, {corrupt} corrupt, {wdt} wdt, {crit} therm, {rb} rb)</span> "
        );
    }
    if let Some(al) = inputs.mcu_alert_gate {
        let ok = al.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && al.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let sev = al
            .get("worst_severity")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let mask = al
            .get("combined_alert_bitmask")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let fatal = al
            .get("total_fatal_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = al
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn = al
            .get("total_warning_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">ALERTS: {txt} ({}, {}, {fatal}F/{crit}C/{warn}W)</span> ",
            escape_html(sev),
            escape_html(&crate::mcu_alert_gate::fmt_alert_mask_hex(mask))
        );
    }
    if let Some(cs) = inputs.mcu_calib_session_gate {
        let ok = cs.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && cs.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cells = cs
            .get("floor_cells_covered")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let shots = cs
            .get("floor_shots_accepted")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rms = cs
            .get("worst_reprojection_rms_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = cs
            .get("worst_reprojection_max_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">CALIB-SES: {txt} ({cells}/48 cells, {shots} shots, RMS {}, MAX {})</span> ",
            escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rms)),
            escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(max))
        );
    }
    if let Some(pr) = inputs.mcu_power_rails_gate {
        let ok = pr.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && pr.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let pwr = pr
            .get("worst_total_power_mw")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let util = pr
            .get("worst_poe_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faulted = pr
            .get("total_faulted_rails")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bo = pr
            .get("total_brownout_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">RAILS: {txt} ({pwr}mW, PoE {}, {faulted} faulted, {bo} bo)</span> ",
            escape_html(&crate::mcu_power_rails_gate::fmt_poe_permille_1dp(util))
        );
    }
    if let Some(fp) = inputs.mcu_fleet_peers_gate {
        let ok = fp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let online = fp
            .get("floor_online_peers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fp
            .get("total_degraded_peers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let coords = fp
            .get("coordinators_present")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let targets = fp.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let rtt_p99 = fp
            .get("worst_rtt_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tmax = fp
            .get("worst_temp_max_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">PEERS: {txt} ({online} online, {deg} deg, coord {coords}/{targets}, RTT p99 {}, {})</span> ",
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(rtt_p99)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax))
        );
    }
    if let Some(sp) = inputs.mcu_stage_profiler_gate {
        let ok = sp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && sp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let p99 = sp
            .get("worst_total_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = sp
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spikes = sp
            .get("total_spike_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dom = sp
            .get("worst_dominant_stage")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let share = sp
            .get("worst_dominant_share_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">STAGES: {txt} (p99 {}, max {}, dom {} {}, {spikes} spikes)</span> ",
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(p99)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(max)),
            escape_html(dom),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                share
            ))
        );
    }
    if let Some(fp) = inputs.mcu_frame_pacer_gate {
        let ok = fp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let verdict = fp
            .get("worst_pacing_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let pm = fp
            .get("floor_on_time_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = fp
            .get("worst_frame_period_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sev = fp
            .get("total_severe_slip_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = fp
            .get("total_vsync_timeout_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = fp
            .get("total_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">PACER: {txt} ({}, {} on-time, max {}, {sev} sev, {to} to, {ur} ur)</span> ",
            escape_html(verdict),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(pm)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(max))
        );
    }
    if let Some(mh) = inputs.mcu_memory_headroom_gate {
        let ok = mh.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && mh.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let health = mh
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let sram = mh
            .get("worst_sram_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let psram_targets = mh
            .get("psram_present_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let psram = mh
            .get("worst_psram_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stack = mh
            .get("worst_stack_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let frag = mh
            .get("worst_heap_frag_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let oom = mh
            .get("total_oom_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let psram_txt = if psram_targets > 0 {
            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(psram)
        } else {
            "none".to_string()
        };
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">MEM: {txt} ({}, SRAM {}, PSRAM {}, stack {}, frag {}, {oom} OOM)</span> ",
            escape_html(health),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                sram
            )),
            escape_html(&psram_txt),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                stack
            )),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                frag
            )),
        );
    }
    if let Some(ae) = inputs.mcu_exposure_gate {
        let ok = ae.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ae.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let health = ae
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let p99 = ae
            .get("worst_exposure_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_us = ae
            .get("worst_exposure_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let budget = ae
            .get("total_budget_exceeded_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let clipped = ae
            .get("total_clipped_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = ae
            .get("total_fault_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">AE: {txt} ({}, p99 {}, max {}, {budget} budget, {clipped} clip, {faults} faults)</span> ",
            escape_html(health),
            escape_html(&crate::mcu_exposure_gate::fmt_us_compact(p99)),
            escape_html(&crate::mcu_exposure_gate::fmt_us_compact(max_us)),
        );
    }
    if let Some(sla) = inputs.mcu_max_latency_sla_gate {
        let ok = sla.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && sla
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let verdict = sla
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let comp = sla
            .get("floor_compliance_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let breaches = sla
            .get("total_breach_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let streak = sla
            .get("worst_consecutive_breach_streak")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let action = sla
            .get("worst_recommended_action")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">SLA: {txt} ({}, {} comp, {breaches} breach, streak {streak}, action {})</span> ",
            escape_html(verdict),
            escape_html(&crate::mcu_max_latency_sla_gate::fmt_permille_pct(comp)),
            escape_html(action),
        );
    }
    if let Some(smp) = inputs.mcu_core_balance_gate {
        let ok = smp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && smp
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let health = smp
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let eff = smp
            .get("floor_parallel_efficiency_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb_p99 = smp
            .get("worst_imbalance_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let starved = smp
            .get("total_starved_peer_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sat = smp
            .get("total_saturated_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">SMP: {txt} ({}, eff {}, imb p99 {}, {starved} starve, {sat} sat)</span> ",
            escape_html(health),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(eff)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(imb_p99)),
        );
    }
    if let Some(dma) = inputs.mcu_dma_contention_gate {
        let ok = dma.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && dma
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let health = dma
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let util_p99 = dma
            .get("worst_bus_util_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let st_p99 = dma
            .get("worst_stall_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let st_max = dma
            .get("worst_stall_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = dma
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = dma
            .get("total_timeouts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">DMA: {txt} ({}, util p99 {}, stall p99 {st_p99} us, max {st_max} us, {ur} ur, {to} to)</span> ",
            escape_html(health),
            escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(
                util_p99
            )),
        );
    }
    if let Some(rol) = inputs.mcu_health_rollup_gate {
        let ok = rol.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && rol
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let overall = rol
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = rol
            .get("floor_health_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = rol
            .get("floor_active_subsystems")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask_hex = rol
            .get("common_active_subsystem_mask_hex")
            .and_then(Value::as_str)
            .unwrap_or("0x0000");
        let warn = rol
            .get("total_warn_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = rol
            .get("total_degraded_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = rol
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">ROLLUP: {txt} ({}, score {}, {active}/16 {}, {warn}W/{deg}D/{crit}C)</span> ",
            escape_html(overall),
            escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(
                score
            )),
            escape_html(mask_hex),
        );
    }
    if let Some(ws) = inputs.mcu_work_scheduler_gate {
        let ok = ws.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ws.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let health = ws
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let ovr = ws
            .get("worst_deadline_overrides")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = ws
            .get("worst_deferral_p99_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_d = ws
            .get("worst_deferral_max_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ewma = ws
            .get("worst_job_ewma_cost_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let col = ws
            .get("total_heavy_collisions_avoided")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">SCHED: {txt} ({}, {ovr} ovr, def p99 {p99}f/max {max_d}f, ewma {ewma} us, {col} col)</span> ",
            escape_html(health),
        );
    }
    if let Some(fb) = inputs.mcu_fleet_beacons_gate {
        let ok = fb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let overall = fb
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let online = fb
            .get("floor_online_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fb
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let score = fb
            .get("floor_fleet_health_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lp = fb
            .get("worst_loop_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dt = fb
            .get("worst_det_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = fb
            .get("total_critical_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BEACONS: {txt} ({}, {online} online/{stale} stale, score {}, loop {lp} us, det {dt} us, {crit} crit)</span> ",
            escape_html(overall),
            escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(
                score
            )),
        );
    }
    if let Some(vc) = inputs.mcu_vision_compliance_gate {
        let ok = vc.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && vc.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let overall = vc
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = vc
            .get("floor_vision_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = vc
            .get("floor_active_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = vc
            .get("common_active_mask_hex")
            .and_then(Value::as_str)
            .unwrap_or("0x00");
        let pass_c = vc
            .get("total_pass_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn_c = vc
            .get("total_warn_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fail_c = vc
            .get("total_fail_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">VISION: {txt} ({}, score {}, {active}/6 {}, {pass_c}P/{warn_c}W/{fail_c}F)</span> ",
            escape_html(overall),
            escape_html(&crate::mcu_vision_compliance_gate::fmt_vision_permille_pct(
                score
            )),
            escape_html(mask),
        );
    }
    if let Some(vb) = inputs.mcu_vision_budget_gate {
        let ok = vb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && vb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let verdict = vb
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let dom = vb
            .get("dominant_stage")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let util = vb
            .get("worst_loop_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = vb
            .get("worst_total_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = vb
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr = vb
            .get("worst_overrun_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BUDGET: {txt} ({}, util {}, p99 {p99} us, max {max} us, dom {}, ovr {})</span> ",
            escape_html(verdict),
            escape_html(&crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(util)),
            escape_html(dom),
            escape_html(&crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(ovr)),
        );
    }
    if let Some(ci) = inputs.mcu_camera_integrity_gate {
        let ok = ci.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = ci
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let drop_pm = ci
            .get("worst_drop_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc_pm = ci
            .get("worst_crc_err_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sof = ci
            .get("worst_sof_skip_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dma = ci
            .get("worst_dma_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = ci
            .get("worst_jitter_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">CAM-INT: {txt} ({}, drop {}.{}%, crc {}.{}%, sof {sof}, dma {dma}, jP99 {p99} us)</span> ",
            escape_html(verdict),
            drop_pm / 10,
            drop_pm % 10,
            crc_pm / 10,
            crc_pm % 10,
        );
    }
    if let Some(rl) = inputs.mcu_relay_link_gate {
        let ok = rl.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = rl
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let enabled = rl
            .get("total_enabled_sinks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = rl
            .get("total_stale_sinks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc_pm = rl
            .get("worst_crc_err_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let drop_pm = rl
            .get("worst_drop_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = rl
            .get("worst_tx_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let kbps = rl
            .get("total_tx_throughput_kbps")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">RELAY: {txt} ({}, {enabled}s/{stale} stale, crc {}.{}%, drop {}.{}%, txP99 {p99} us, {kbps} kbps)</span> ",
            escape_html(verdict),
            crc_pm / 10,
            crc_pm % 10,
            drop_pm / 10,
            drop_pm % 10,
        );
    }
    if let Some(dh) = inputs.mcu_display_health_gate {
        let ok = dh.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = dh
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let fps = dh
            .get("floor_refresh_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = dh
            .get("total_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = dh
            .get("total_vsync_timeout_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let vs_p99 = dh
            .get("worst_vsync_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rd_p99 = dh
            .get("worst_redraw_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">DISP: {txt} ({}, {}.{} FPS, {ur} ur, {to} to, vsP99 {vs_p99} us, rdP99 {rd_p99} us)</span> ",
            escape_html(verdict),
            fps / 10,
            fps % 10,
        );
    }
    if let Some(mr) = inputs.mcu_media_receipt_gate {
        let ok = mr.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = mr
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = mr
            .get("floor_media_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = mr
            .get("floor_active_stages")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = mr
            .get("common_active_stage_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = mr
            .get("total_nominal_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = mr
            .get("total_degraded_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = mr
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_us = mr
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc = mr
            .get("total_crc_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = mr
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">MEDIA: {txt} ({}, score {}.{}%, {active}/4 0x{mask:02x}, {nom}N/{deg}D/{crit}C, max {max_us} us, {crc} crc, {ur} ur)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
        );
    }
    if let Some(ne) = inputs.mcu_node_executive_gate {
        let ok = ne.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ne
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ne
            .get("floor_executive_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = ne
            .get("floor_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = ne
            .get("common_active_domain_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = ne
            .get("total_ready_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = ne
            .get("total_degraded_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blk = ne
            .get("total_blocked_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lat_us = ne
            .get("worst_latency_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = ne
            .get("total_fault_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">EXEC: {txt} ({}, score {}.{}%, {active}/4 0x{mask:02x}, {ready}R/{deg}D/{blk}B, lat {lat_us} us, {faults} faults)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
        );
    }
    if let Some(fe) = inputs.mcu_fleet_executive_gate {
        let ok = fe.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = fe
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = fe
            .get("floor_fleet_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = fe
            .get("total_ready_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = fe
            .get("total_active_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fe
            .get("total_degraded_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blk = fe
            .get("total_blocked_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fe
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lat_us = fe
            .get("worst_latency_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_us = fe
            .get("worst_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">FLEET-EX: {txt} ({}, score {}.{}%, {ready}/{active}R {deg}D/{blk}B/{stale}S, lat {lat_us} us, life {life_us} us)</span> ",
            escape_html(verdict),
            score / 10,
            score % 10,
        );
    }
    if let Some(ops) = inputs.mcu_ops_health_gate {
        let ok = ops.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ops
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ops
            .get("floor_ops_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = ops
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = ops
            .get("total_ready_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = ops
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = ops
            .get("total_critical_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thr = ops
            .get("worst_throttle_level")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let brn = ops
            .get("total_brownouts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let conf = ops
            .get("total_net_conflicts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">OPS: {txt} ({}, score {}.{}%, {active}/4, {ready}R/{deg}D/{crit}C, thr {thr}, brn {brn}, conf {conf})</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
        );
    }
    if let Some(rel) = inputs.mcu_reliability_gate {
        let ok = rel.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = rel
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = rel
            .get("floor_reliability_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = rel
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let healthy = rel
            .get("total_healthy_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = rel
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = rel
            .get("total_faulted_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wear = rel
            .get("worst_wear_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = rel
            .get("total_rollbacks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rst = rel
            .get("total_unexpected_resets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">REL: {txt} ({}, score {}.{}%, {active}/3, {healthy}H/{deg}D/{flt}F, wear {}.{}%, rb {rb}, rst {rst})</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            wear / 10,
            wear % 10,
        );
    }
    if let Some(periph) = inputs.mcu_peripherals_health_gate {
        let ok = periph
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let overall = periph
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = periph
            .get("floor_peripherals_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = periph
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = periph
            .get("total_nominal_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = periph
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = periph
            .get("total_faulted_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blur = periph
            .get("worst_motion_blur_risk_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let i2c = periph
            .get("total_i2c_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let touch = periph
            .get("worst_touch_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">PERIPH: {txt} ({}, score {}.{}%, {active}/3, {nom}N/{deg}D/{flt}F, blur {}.{}%, i2c {i2c}, touch {touch} us)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            blur / 10,
            blur % 10,
        );
    }
    if let Some(full) = inputs.mcu_full_node_health_gate {
        let ok = full.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = full
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = full
            .get("floor_full_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dom_score = full
            .get("floor_domain_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = full
            .get("floor_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = full
            .get("total_nominal_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = full
            .get("total_degraded_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = full
            .get("total_faulted_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = full
            .get("total_faults")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">FULL-NODE: {txt} ({}, score {}.{}%, dom {}.{}%, {active}/7, {nom}N/{deg}D/{flt}F, {faults} faults)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            dom_score / 10,
            dom_score % 10,
        );
    }
    if let Some(fleet) = inputs.mcu_full_fleet_health_gate {
        let ok = fleet
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let overall = fleet
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = fleet
            .get("floor_fleet_full_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = fleet
            .get("total_nominal_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fleet
            .get("total_degraded_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = fleet
            .get("total_faulted_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fleet
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let doms = fleet
            .get("floor_union_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = fleet
            .get("total_fleet_faults")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">FULL-FLEET: {txt} ({}, score {}.{}%, {nom}N/{deg}D/{flt}F/{stale}S, {doms}/7 dom, {faults} faults)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
        );
    }
    if let Some(vp) = inputs.mcu_vision_pacing_gate {
        let ok = vp.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = vp
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let action = vp
            .get("worst_action")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let hdrm = vp
            .get("floor_headroom_us")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let loop_max = vp
            .get("worst_loop_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let det_max = vp
            .get("worst_det_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spikes = vp
            .get("total_spike_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">V-PACE: {txt} ({}, hdrm {hdrm} us, loop {loop_max} us, det {det_max} us, {spikes} spk, {})</span> ",
            escape_html(overall),
            escape_html(action),
        );
    }
    if let Some(ce) = inputs.mcu_compute_efficiency_gate {
        let ok = ce.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ce
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ce
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bus = ce
            .get("floor_bus_mode")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let mhz = ce
            .get("floor_flash_mhz")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stall = ce
            .get("worst_xip_stall_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let core_p99 = ce
            .get("worst_core_util_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb = ce
            .get("worst_imbalance_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bar = ce
            .get("worst_barrier_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bn = ce
            .get("primary_bottleneck_tag")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">COMPUTE-EFF: {txt} ({}, score {}.{}%, {}@{mhz}MHz, stall {stall} us, core {}.{}%, imb {}.{}%, bar {bar} us, {})</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            escape_html(bus),
            core_p99 / 10,
            core_p99 % 10,
            imb / 10,
            imb % 10,
            escape_html(bn),
        );
    }
    if let Some(ds) = inputs.mcu_display_subsystem_gate {
        let ok = ds.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ds
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ds
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = ds
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = ds
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tear = ds
            .get("total_tear_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = ds
            .get("worst_commit_or_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spi = ds
            .get("floor_spi_overlap_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">DISP-SUB: {txt} ({}, score {}.{}%, {active}/3, {ur} ur, {tear} tear, p99 {p99} us, spi {}.{}%)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            spi / 10,
            spi % 10,
        );
    }
    if let Some(aa) = inputs.mcu_arch_audit_gate {
        let ok = aa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = aa
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = aa
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = aa
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bus = aa
            .get("floor_bus_mode")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let mhz = aa
            .get("floor_flash_mhz")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let iram = aa
            .get("floor_hot_iram_text_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spills = aa
            .get("total_ext_spills")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let hd = aa
            .get("worst_abs_heap_delta_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb = aa
            .get("worst_imbalance_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let xip = aa
            .get("worst_xip_stall_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">ARCH-AUDIT: {txt} ({}, score {}.{}%, {active}/3, {}@{mhz}MHz, iram {iram} B, {spills} sp, {hd} hd, imb {}.{}%, xip {xip} us)</span> ",
            escape_html(overall),
            score / 10,
            score % 10,
            escape_html(bus),
            imb / 10,
            imb % 10,
        );
    }
    out.push_str("</div></header>\n");

    // KPI Cards
    out.push_str("<section class=\"kpis\">\n");
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Images</div><div class=\"val\">{}</div></div>",
        inputs.bundle.totals.image_count
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Total Flash</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.bundle.totals.flash_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Total RAM</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.bundle.totals.ram_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Packed Images</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.bundle.totals.image_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Release Files</div><div class=\"val\">{}</div></div>",
        inputs.sha256sums.len()
    );
    out.push_str("</section>\n");

    // 1) Fleet Policy Scorecard
    if let Some(pol) = inputs.policy {
        out.push_str("<section class=\"card\">\n<h2>Fleet Policy Scorecard</h2>\n");
        out.push_str("<table><thead><tr><th>Gate Format</th><th>Status</th><th>Artifact SHA-256</th><th>Detail</th></tr></thead><tbody>\n");
        for g in &pol.gates {
            let (cls, txt) = match g.status {
                crate::fleet_policy::PolicyGateStatus::Pass => ("pass", "PASS"),
                crate::fleet_policy::PolicyGateStatus::Fail => ("fail", "FAIL"),
                crate::fleet_policy::PolicyGateStatus::Missing => ("warn", "MISSING"),
            };
            let sha = g.artifact_sha256.as_deref().map(short_sha).unwrap_or("-");
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><span class=\"pill {cls}\">{txt}</span></td><td><code>{}</code></td><td>{}</td></tr>",
                escape_html(&g.format),
                escape_html(sha),
                escape_html(&g.detail)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 2) Firmware Images & Fleet Budget
    out.push_str("<section class=\"card\">\n<h2>Firmware Images &amp; Footprint</h2>\n");
    let max_flash = inputs
        .bundle
        .images
        .iter()
        .map(|i| i.elf.flash_bytes)
        .max()
        .unwrap_or(1)
        .max(1);
    out.push_str("<table><thead><tr><th>Image</th><th>Chip</th><th>Target</th><th class=\"num\">Flash (B)</th><th>Flash Share</th><th class=\"num\">RAM (B)</th><th class=\"num\">Image (B)</th><th>Image SHA-256</th></tr></thead><tbody>\n");
    for img in &inputs.bundle.images {
        let w = pct_width(img.elf.flash_bytes, max_flash);
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td class=\"num\">{}</td><td><div class=\"bar\"><div class=\"s-text\" style=\"width:{w:.1}%\"></div></div></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><code>{}</code></td></tr>",
            escape_html(&img.name),
            escape_html(img.chip.as_deref().unwrap_or("-")),
            escape_html(img.target_triple.as_deref().unwrap_or("-")),
            img.elf.flash_bytes,
            img.elf.ram_bytes,
            img.image.size_bytes,
            escape_html(short_sha(&img.image.sha256))
        );
    }
    out.push_str("</tbody></table>\n");

    // Optional Fleet Budget & Bloat Attribution
    if let Some(budget) = inputs.fleet_budget
        && let Some(boards) = budget.get("boards").and_then(Value::as_array)
    {
        out.push_str("<h3 style=\"margin:16px 0 8px;font-size:.98rem\">Fleet Budget &amp; Attribution</h3>\n");
        out.push_str("<table><thead><tr><th>Board</th><th>Arch / ISA</th><th>Float ABI</th><th class=\"num\">Flash Delta</th><th class=\"num\">RAM Delta</th><th>Top Growing Crates</th></tr></thead><tbody>\n");
        for b in boards {
            let name = b.get("name").and_then(Value::as_str).unwrap_or("-");
            let arch = b.get("arch").and_then(Value::as_str).unwrap_or("-");
            let isa = b.get("isa").and_then(Value::as_str);
            let arch_col = match isa {
                Some(i) => format!("{arch} ({i})"),
                None => arch.to_string(),
            };
            let abi = b.get("float_abi").and_then(Value::as_str).unwrap_or("-");
            let fd = match (
                b.get("flash_delta").and_then(Value::as_i64),
                b.get("flash_pct_delta").and_then(Value::as_str),
            ) {
                (Some(d), Some(p)) => format!("{d:+} B ({p})"),
                (Some(d), None) => format!("{d:+} B"),
                _ => "-".into(),
            };
            let rd = match (
                b.get("ram_delta").and_then(Value::as_i64),
                b.get("ram_pct_delta").and_then(Value::as_str),
            ) {
                (Some(d), Some(p)) => format!("{d:+} B ({p})"),
                (Some(d), None) => format!("{d:+} B"),
                _ => "-".into(),
            };
            let growers = b
                .get("top_growing_crates")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .take(3)
                        .filter_map(|c| {
                            let cn = c.get("name").and_then(Value::as_str)?;
                            let df = c
                                .pointer("/flash/delta")
                                .and_then(Value::as_i64)
                                .unwrap_or(0);
                            Some(format!("{cn} ({df:+} B)"))
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "-".into());
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{}</td></tr>",
                escape_html(name),
                escape_html(&arch_col),
                escape_html(abi),
                escape_html(&fd),
                escape_html(&rd),
                escape_html(&growers)
            );
        }
        out.push_str("</tbody></table>\n");
    }
    out.push_str("</section>\n");

    // 3) ELF Section Map & Per-Crate Stacked Bars
    if let Some(smap) = inputs.section_map
        && let Some(crates) = smap.get("crates").and_then(Value::as_array)
    {
        let elf_name = smap
            .get("elf")
            .and_then(Value::as_str)
            .unwrap_or("firmware");
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Section Map: <code>{}</code></h2>",
            escape_html(elf_name)
        );
        out.push_str("<div class=\"legend\"><span><i class=\"swatch\" style=\"background:var(--text-seg)\"></i>.text</span><span><i class=\"swatch\" style=\"background:var(--rodata-seg)\"></i>.rodata</span><span><i class=\"swatch\" style=\"background:var(--data-seg)\"></i>.data</span><span><i class=\"swatch\" style=\"background:var(--bss-seg)\"></i>.bss</span></div>\n");
        let max_total = crates
            .iter()
            .map(|c| {
                c.get("text_bytes").and_then(Value::as_u64).unwrap_or(0)
                    + c.get("rodata_bytes").and_then(Value::as_u64).unwrap_or(0)
                    + c.get("data_bytes").and_then(Value::as_u64).unwrap_or(0)
                    + c.get("bss_bytes").and_then(Value::as_u64).unwrap_or(0)
            })
            .max()
            .unwrap_or(1)
            .max(1);
        out.push_str("<table><thead><tr><th>Crate</th><th>Distribution</th><th class=\"num\">.text</th><th class=\"num\">.rodata</th><th class=\"num\">.data</th><th class=\"num\">.bss</th><th class=\"num\">Flash (B)</th><th class=\"num\">RAM (B)</th></tr></thead><tbody>\n");
        for c in crates {
            let name = c.get("name").and_then(Value::as_str).unwrap_or("-");
            let t = c.get("text_bytes").and_then(Value::as_u64).unwrap_or(0);
            let ro = c.get("rodata_bytes").and_then(Value::as_u64).unwrap_or(0);
            let da = c.get("data_bytes").and_then(Value::as_u64).unwrap_or(0);
            let bs = c.get("bss_bytes").and_then(Value::as_u64).unwrap_or(0);
            let fl = c.get("flash_bytes").and_then(Value::as_u64).unwrap_or(0);
            let rm = c.get("ram_bytes").and_then(Value::as_u64).unwrap_or(0);
            let wt = pct_width(t, max_total);
            let wro = pct_width(ro, max_total);
            let wda = pct_width(da, max_total);
            let wbs = pct_width(bs, max_total);
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><div class=\"bar\"><div class=\"s-text\" style=\"width:{wt:.1}%\"></div><div class=\"s-rodata\" style=\"width:{wro:.1}%\"></div><div class=\"s-data\" style=\"width:{wda:.1}%\"></div><div class=\"s-bss\" style=\"width:{wbs:.1}%\"></div></div></td><td class=\"num\">{t}</td><td class=\"num\">{ro}</td><td class=\"num\">{da}</td><td class=\"num\">{bs}</td><td class=\"num\">{fl}</td><td class=\"num\">{rm}</td></tr>",
                escape_html(name)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 4) Hardware Flash Manifest
    if let Some(fm) = inputs.flash_manifest {
        out.push_str("<section class=\"card\">\n<h2>Flash Manifest (<code>gaia.flash-manifest</code> v1)</h2>\n");
        out.push_str("<table><thead><tr><th>Name</th><th>Chip</th><th>Format</th><th>Offset</th><th>Path</th><th class=\"num\">Size (B)</th><th>CRC-32C</th><th>SHA-256</th><th>USB VID:PID</th></tr></thead><tbody>\n");
        for e in &fm.images {
            let usb = if e.usb_match.is_empty() {
                "-".to_string()
            } else {
                e.usb_match
                    .iter()
                    .map(|u| format!("{}:{}", u.vid, u.pid))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                escape_html(&e.name),
                escape_html(e.chip.as_deref().unwrap_or("-")),
                escape_html(&e.image_format),
                escape_html(&e.flash_offset_hex),
                escape_html(&e.image_path),
                e.size_bytes,
                escape_html(&e.crc32c),
                escape_html(short_sha(&e.sha256)),
                escape_html(&usb)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 5) OTA Catalog Manifest
    if let Some(ota) = inputs.ota_catalog {
        out.push_str(
            "<section class=\"card\">\n<h2>OTA Manifest (<code>gaia.ota-manifest</code> v1)</h2>\n",
        );
        out.push_str("<table><thead><tr><th>Name</th><th>Version</th><th class=\"num\">Rollback Epoch</th><th class=\"num\">Min Boot Rev</th><th class=\"num\">Chunks</th><th>OFW1</th><th>CRC-32C</th><th>SHA-256</th></tr></thead><tbody>\n");
        for e in &ota.entries {
            let ofw = match &e.ofw1 {
                Some(o) => format!(
                    "{}@v{} (rev {}..={}, {})",
                    o.target_id, o.firmware_version, o.hw_rev_min, o.hw_rev_max, o.location
                ),
                None => "-".into(),
            };
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{} x {} B</td><td>{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                escape_html(&e.name),
                escape_html(&e.version),
                e.rollback_epoch,
                e.min_bootloader_rev,
                e.chunk_count,
                e.chunk_size,
                escape_html(&ofw),
                escape_html(&e.crc32c),
                escape_html(short_sha(&e.sha256))
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 5b) Deterministic ELF Reproducibility Report (`gaia.elf-repro` v1)
    if let Some(repro) = inputs.elf_repro {
        let ok = repro
            .get("reproducible")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (cls, badge) = if ok {
            ("pass", "REPRODUCIBLE")
        } else {
            ("fail", "DRIFT DETECTED")
        };
        let mode = repro.get("mode").and_then(Value::as_str).unwrap_or("elf");
        let whole = repro
            .get("whole_file_identical")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let load_ok = repro
            .get("load_segments_identical")
            .and_then(Value::as_bool);
        let first_sha = repro
            .get("first_sha256")
            .and_then(Value::as_str)
            .map(short_sha)
            .unwrap_or("-");
        let second_sha = repro
            .get("second_sha256")
            .and_then(Value::as_str)
            .map(short_sha)
            .unwrap_or("-");
        let total_sec = repro
            .get("total_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let id_sec = repro
            .get("identical_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let diff_sec = repro
            .get("diff_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ign_sec = repro
            .get("ignored_diff_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let load_txt = match load_ok {
            Some(true) => "identical",
            Some(false) => "DIFF",
            None => "-",
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Build Reproducibility (<code>gaia.elf-repro</code> v1) <span class=\"pill {cls}\">{badge}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Mode: <code>{}</code> | First: <code>{}</code> | Second: <code>{}</code> | Whole-file identical: <code>{}</code> | PT_LOAD: <code>{}</code> | Sections: {id_sec}/{total_sec} identical, {diff_sec} diff, {ign_sec} ignored</p>",
            escape_html(mode),
            escape_html(first_sha),
            escape_html(second_sha),
            if whole { "yes" } else { "no" },
            load_txt
        );
        if let Some(secs) = repro.get("sections").and_then(Value::as_array)
            && !secs.is_empty()
        {
            out.push_str("<table><thead><tr><th>Section</th><th>Status</th><th>Alloc</th><th>Kind</th><th class=\"num\">First (B)</th><th class=\"num\">Second (B)</th><th class=\"num\">First Diff Offset</th></tr></thead><tbody>\n");
            for s in secs {
                let sname = s.get("name").and_then(Value::as_str).unwrap_or("-");
                let status = s.get("status").and_then(Value::as_str).unwrap_or("-");
                let (scls, stxt) = match status {
                    "identical" => ("pass", "IDENTICAL"),
                    "ignored_diff" => ("warn", "IGNORED DIFF"),
                    "diff" => ("fail", "DIFF"),
                    "only_in_first" => ("fail", "ONLY IN 1ST"),
                    "only_in_second" => ("fail", "ONLY IN 2ND"),
                    other => ("info", other),
                };
                let alloc = s.get("alloc").and_then(Value::as_bool).unwrap_or(false);
                let kind = s.get("kind").and_then(Value::as_str).unwrap_or("-");
                let fs = s
                    .get("first_size")
                    .and_then(Value::as_u64)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".into());
                let ss = s
                    .get("second_size")
                    .and_then(Value::as_u64)
                    .map(|v| v.to_string())
                    .unwrap_or_else(|| "-".into());
                let off = s
                    .get("first_diff_offset")
                    .and_then(Value::as_u64)
                    .map(|v| format!("0x{v:x}"))
                    .unwrap_or_else(|| "-".into());
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><span class=\"pill {scls}\">{}</span></td><td>{}</td><td><code>{}</code></td><td class=\"num\">{fs}</td><td class=\"num\">{ss}</td><td class=\"num\"><code>{off}</code></td></tr>",
                    escape_html(sname),
                    escape_html(stxt),
                    if alloc { "yes" } else { "no" },
                    escape_html(kind)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 5c) Verified Vision Clip Fixture (`gaia.clip-bundle` v1)
    if let Some(clip) = inputs.clip_manifest {
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Verified Vision Clip Fixture (<code>gaia.clip-bundle</code> v1): <code>{}</code></h2>",
            escape_html(&clip.name)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Geometry: <code>{}x{}</code> <code>{}</code> | Frames: {} @ {} fps ({} B/frame, {} total) | Clip CRC-32C: <code>{}</code> | Clip SHA-256: <code>{}</code></p>",
            clip.width,
            clip.height,
            escape_html(&clip.fourcc),
            clip.frame_count,
            fmt_fps_x10(u64::from(clip.fps_x10)),
            clip.frame_bytes,
            escape_html(&fmt_bytes(clip.total_bytes)),
            escape_html(&clip.crc32c),
            escape_html(short_sha(&clip.sha256))
        );
        out.push_str("<table><thead><tr><th class=\"num\">Frame</th><th class=\"num\">Byte Offset</th><th class=\"num\">Size (B)</th><th>CRC-32C</th><th>SHA-256</th></tr></thead><tbody>\n");
        for f in &clip.frames {
            let _ = writeln!(
                out,
                "<tr><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                f.index,
                f.offset,
                f.size_bytes,
                escape_html(&f.crc32c),
                escape_html(short_sha(&f.sha256))
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6) Multi-MCU Performance Trend / Bench Gate (strictly omitting `min` latency!)
    if let Some(bench) = inputs.bench {
        let fmt = bench.get("format").and_then(Value::as_str).unwrap_or("");
        if fmt == "gaia.bench-trend"
            && let Some(series) = bench.get("series").and_then(Value::as_array)
        {
            out.push_str("<section class=\"card\">\n<h2>Multi-MCU Benchmark Trend (AVG / P50 / P90 / P99 / MAX)</h2>\n");
            out.push_str("<table><thead><tr><th>Board</th><th>Resolution</th><th>FPS (First -&gt; Latest)</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th>Status</th></tr></thead><tbody>\n");
            for s in series {
                let board = s.get("board").and_then(Value::as_str).unwrap_or("-");
                let w = s.get("width").and_then(Value::as_u64).unwrap_or(0);
                let h = s.get("height").and_then(Value::as_u64).unwrap_or(0);
                let f1 = s.get("first_fps_x10").and_then(Value::as_u64).unwrap_or(0);
                let f2 = s.get("latest_fps_x10").and_then(Value::as_u64).unwrap_or(0);
                let latest = s
                    .get("samples")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.last());
                let avg = latest
                    .and_then(|x| x.get("avg_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let p50 = latest
                    .and_then(|x| x.get("p50_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let p90 = latest
                    .and_then(|x| x.get("p90_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let p99 = latest
                    .and_then(|x| x.get("p99_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let max = latest
                    .and_then(|x| x.get("max_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let passed = s.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (cls, st) = if passed {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td>{w}x{h}</td><td>{} -&gt; {}</td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td><span class=\"pill {cls}\">{st}</span></td></tr>",
                    escape_html(board),
                    fmt_fps_x10(f1),
                    fmt_fps_x10(f2)
                );
            }
            out.push_str("</tbody></table>\n</section>\n");
        } else if let Some(rows) = bench.get("rows").and_then(Value::as_array) {
            out.push_str("<section class=\"card\">\n<h2>Multi-MCU Benchmark Gate (AVG / P50 / P90 / P99 / MAX)</h2>\n");
            out.push_str("<table><thead><tr><th>Board</th><th>Resolution</th><th class=\"num\">FPS</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th>Status</th></tr></thead><tbody>\n");
            for r in rows {
                let board = r
                    .get("board")
                    .or_else(|| r.get("device_id"))
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let w = r.get("width").and_then(Value::as_u64).unwrap_or(0);
                let h = r.get("height").and_then(Value::as_u64).unwrap_or(0);
                let fps = r.get("fps_x10").and_then(Value::as_u64).unwrap_or(0);
                let avg = r.get("avg_us").and_then(Value::as_u64).unwrap_or(0);
                let p50 = r.get("p50_us").and_then(Value::as_u64).unwrap_or(0);
                let p90 = r.get("p90_us").and_then(Value::as_u64).unwrap_or(0);
                let p99 = r.get("p99_us").and_then(Value::as_u64).unwrap_or(0);
                let max = r.get("max_us").and_then(Value::as_u64).unwrap_or(0);
                let passed = r.get("passed").and_then(Value::as_bool).unwrap_or(true);
                let (cls, st) = if passed {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td>{w}x{h}</td><td class=\"num\">{}</td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td><span class=\"pill {cls}\">{st}</span></td></tr>",
                    escape_html(board),
                    fmt_fps_x10(fps)
                );
            }
            out.push_str("</tbody></table>\n</section>\n");
        }
    }

    // 6b) Hardware Verification Proof (`gaia.hardware-proof` or `gaia.hardware-proof-verify` v1)
    if let Some(hw) = inputs.hardware_proof {
        let fmt = hw
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("gaia.hardware-proof");
        let ok = hw
            .get("verified")
            .or_else(|| hw.get("passed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let dossier_sha = hw
            .get("dossier_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let zero_anom = hw
            .get("zero_anomalies")
            .or_else(|| hw.pointer("/anomalies/zero_anomalies"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let imgs = hw
            .get("flashed_image_count")
            .and_then(Value::as_u64)
            .or_else(|| {
                hw.get("flashed_images")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            })
            .unwrap_or(0);
        let rows = hw
            .get("bench_row_count")
            .and_then(Value::as_u64)
            .or_else(|| {
                hw.get("bench_rows")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            })
            .unwrap_or(0);
        let sig_ok = hw
            .get("signature_verified")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let key_id = hw.get("signing_key_id").and_then(Value::as_str);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Hardware Verification Proof (<code>{}</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>",
            escape_html(fmt)
        );
        let sig_note = match (sig_ok, key_id) {
            (true, Some(k)) => format!("verified (key <code>{}</code>)", escape_html(k)),
            (true, None) => "verified".into(),
            (false, _) => "unsigned".into(),
        };
        let _ = writeln!(
            out,
            "<p class=\"note\">Dossier SHA-256: <code>{}</code> | Flashed Images: {imgs} | Bench Observations: {rows} | Zero Drops/Underruns/Anomalies: <code>{}</code> | Signature: {sig_note}</p>\n</section>",
            escape_html(dossier_sha),
            if zero_anom { "yes" } else { "no" }
        );
    }

    // 6c) Embedded Dark-Mode Multi-MCU Benchmark Comparison Chart (`bench-compare.svg`)
    if let Some(svg_raw) = inputs.bench_compare_svg
        && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
    {
        out.push_str("<section class=\"card\">\n<h2>Multi-MCU Benchmark Comparison Chart</h2>\n<div class=\"svg-wrap\">\n");
        out.push_str(&clean_svg);
        out.push_str("\n</div>\n</section>\n");
    }

    // 6d) Continuous Soak Verification (`gaia.soak-summary` v1, omitting `min`)
    if let Some(soak) = inputs.soak_summary {
        let (scls, stxt) = if soak.passed {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Continuous Soak Verification (<code>gaia.soak-summary</code> v1) <span class=\"pill {scls}\">{stxt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Boards: {} | Lines: {} | Frames: {} | Shortest Soak: {} ms | Max Heartbeat Gap: {} ms | Panics: {} | Backtraces: {} | Underruns: {} | Drops: {} | CSI Errors: {} | Seq Gaps: {}</p>",
            soak.board_count,
            soak.total_lines,
            soak.total_frames,
            soak.shortest_soak_duration_ms,
            soak.max_heartbeat_gap_ms,
            soak.faults.panics,
            soak.faults.backtraces,
            soak.faults.underruns,
            soak.faults.drops,
            soak.faults.csi_errors,
            soak.faults.seq_gaps
        );
        out.push_str("<table><thead><tr><th>Board</th><th>Port</th><th>Serial</th><th class=\"num\">Lines</th><th class=\"num\">Soak (ms)</th><th class=\"num\">Max Gap (ms)</th><th class=\"num\">Frames</th><th class=\"num\">FPS</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">Faults</th><th>Status</th></tr></thead><tbody>\n");
        let opt_u64 = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
        for b in &soak.boards {
            let (bcls, bst) = if b.passed {
                ("pass", "PASS")
            } else {
                ("fail", "FAIL")
            };
            let fps = b
                .fps_x10
                .map(|x| fmt_fps_x10(u64::from(x)))
                .unwrap_or_else(|| "-".into());
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{fps}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><span class=\"pill {bcls}\">{bst}</span></td></tr>",
                escape_html(&b.board),
                escape_html(b.port.as_deref().unwrap_or("-")),
                escape_html(b.serial.as_deref().unwrap_or("-")),
                b.line_count,
                b.soak_duration_ms,
                b.max_heartbeat_gap_ms,
                b.frame_count,
                opt_u64(b.avg_us),
                opt_u64(b.p50_us),
                opt_u64(b.p90_us),
                opt_u64(b.p99_us),
                opt_u64(b.max_us),
                b.faults.total()
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6e) Embedded Web UI Bundle (`gaia.web-bundle` v1)
    if let Some(web) = inputs.web_bundle_manifest {
        out.push_str("<section class=\"card\">\n<h2>Embedded Web UI Bundle (<code>gaia.web-bundle</code> v1)</h2>\n");
        let budget_note = if let Some(budget) = web.max_total_bytes.filter(|&b| b > 0) {
            let headroom = budget.saturating_sub(web.total_bytes);
            let headroom_pct_x10 =
                (u128::from(headroom) * 1000 + u128::from(budget) / 2) / u128::from(budget);
            format!(
                " | Budget: {} | Headroom: {} ({}.{}% free)",
                escape_html(&fmt_bytes(budget)),
                escape_html(&fmt_bytes(headroom)),
                headroom_pct_x10 / 10,
                headroom_pct_x10 % 10
            )
        } else {
            String::new()
        };
        let extra_note = {
            let mut parts = Vec::new();
            if web.gzip_asset_count > 0 {
                parts.push(format!("Gzip: {}", web.gzip_asset_count));
            }
            if web.immutable_asset_count > 0 {
                parts.push(format!("Immutable: {}", web.immutable_asset_count));
            }
            if let Some(fb) = &web.spa_fallback {
                parts.push(format!("SPA Fallback: <code>{}</code>", escape_html(fb)));
            }
            if parts.is_empty() {
                String::new()
            } else {
                format!(" | {}", parts.join(" | "))
            }
        };
        let _ = writeln!(
            out,
            "<p class=\"note\">Assets: {} | Total Flash: {}{}{} | <code>{}</code> SHA-256: <code>{}</code> | CRC-32C: <code>{}</code></p>",
            web.asset_count,
            escape_html(&fmt_bytes(web.total_bytes)),
            budget_note,
            extra_note,
            escape_html(&web.assets_file),
            escape_html(&web.assets_sha256),
            escape_html(&web.assets_crc32c)
        );
        out.push_str("<table><thead><tr><th>Route</th><th>MIME Type</th><th>Encoding</th><th>Cache</th><th class=\"num\">Offset</th><th class=\"num\">Size (B)</th><th>ETag</th><th>SHA-256</th></tr></thead><tbody>\n");
        for a in &web.assets {
            let enc = a.content_encoding.as_deref().unwrap_or("-");
            let cache = if a.immutable {
                "immutable"
            } else {
                "revalidate"
            };
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{cache}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                escape_html(&a.route),
                escape_html(&a.mime_type),
                escape_html(enc),
                a.offset,
                a.size_bytes,
                escape_html(&a.etag),
                escape_html(short_sha(&a.sha256))
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6f) Flash Partition Utilization & Visual Map (`gaia.image-inspect` v1 + `image-inspect.svg`)
    if inputs.image_inspect.is_some() || inputs.image_inspect_svg.is_some() {
        out.push_str("<section class=\"card\">\n<h2>Flash Partition Utilization &amp; Visual Map (<code>gaia.image-inspect</code> v1)</h2>\n");
        if let Some(insp) = inputs.image_inspect {
            let chip = insp
                .get("bootloader_chip_id")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let boot_off = insp
                .get("bootloader_offset_hex")
                .and_then(Value::as_str)
                .unwrap_or("0x0");
            let boot_sz = insp
                .get("bootloader_size_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let md5_ok = insp
                .get("partition_table_md5_verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let pop = insp
                .get("populated_partition_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let total = insp
                .get("partition_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let used = insp
                .get("total_used_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let alloc = insp
                .get("total_partition_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let free = insp
                .get("total_free_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let _ = writeln!(
                out,
                "<p class=\"note\">Chip ID: {chip} | Bootloader: <code>{}</code> ({boot_sz} B) | Partition Table MD5: <code>{}</code> | Populated: {pop}/{total} | Used: {} / {} ({} free)</p>",
                escape_html(boot_off),
                if md5_ok { "verified" } else { "absent" },
                escape_html(&fmt_bytes(used)),
                escape_html(&fmt_bytes(alloc)),
                escape_html(&fmt_bytes(free))
            );
            if let Some(parts) = insp.get("partitions").and_then(Value::as_array) {
                out.push_str("<table><thead><tr><th>Partition</th><th>Type/SubType</th><th>Offset</th><th class=\"num\">Size (B)</th><th class=\"num\">Used (B)</th><th class=\"num\">Free (B)</th><th class=\"num\">Util %</th><th>Detected Payload</th></tr></thead><tbody>\n");
                for p in parts {
                    let lbl = p.get("label").and_then(Value::as_str).unwrap_or("-");
                    let kind = p.get("kind").and_then(Value::as_str).unwrap_or("-");
                    let sub = p.get("subtype").and_then(Value::as_str).unwrap_or("-");
                    let off = p.get("offset_hex").and_then(Value::as_str).unwrap_or("-");
                    let sz = p.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let pu = p.get("used_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let pf = p.get("free_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let ux10 = p
                        .get("utilization_pct_x10")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let det = p
                        .get("detected_payload")
                        .and_then(|d| {
                            let dk = d.get("kind").and_then(Value::as_str)?;
                            let dd = d.get("detail").and_then(Value::as_str).unwrap_or("");
                            Some(format!("{dk}: {dd}"))
                        })
                        .unwrap_or_else(|| "-".into());
                    let _ = writeln!(
                        out,
                        "<tr><td><code>{}</code></td><td><code>{}/{}</code></td><td><code>{}</code></td><td class=\"num\">{sz}</td><td class=\"num\">{pu}</td><td class=\"num\">{pf}</td><td class=\"num\">{}.{}%</td><td>{}</td></tr>",
                        escape_html(lbl),
                        escape_html(kind),
                        escape_html(sub),
                        escape_html(off),
                        ux10 / 10,
                        ux10 % 10,
                        escape_html(&det)
                    );
                }
                out.push_str("</tbody></table>\n");
            }
        }
        if let Some(svg_raw) = inputs.image_inspect_svg
            && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
        {
            out.push_str("<div class=\"svg-wrap\">\n");
            out.push_str(&clean_svg);
            out.push_str("\n</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 6g) ELF Symbol Bloat Diff & Waterfall (`gaia.bloat-diff` v1 + `bloat-diff.svg`)
    if inputs.bloat_diff.is_some() || inputs.bloat_diff_svg.is_some() {
        let badge = inputs.bloat_diff.map(|bd| {
            if bd.get("passed").and_then(Value::as_bool).unwrap_or(false) {
                " <span class=\"pill pass\">PASS</span>"
            } else {
                " <span class=\"pill fail\">FAIL</span>"
            }
        });
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Symbol Bloat Diff &amp; Waterfall (<code>gaia.bloat-diff</code> v1){}</h2>",
            badge.unwrap_or("")
        );
        if let Some(bd) = inputs.bloat_diff {
            let arch = bd.get("arch").and_then(Value::as_str).unwrap_or("-");
            let fd = bd.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
            let rd = bd.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
            let td = bd.get("text_delta").and_then(Value::as_i64).unwrap_or(0);
            let rod = bd.get("rodata_delta").and_then(Value::as_i64).unwrap_or(0);
            let dad = bd.get("data_delta").and_then(Value::as_i64).unwrap_or(0);
            let bsd = bd.get("bss_delta").and_then(Value::as_i64).unwrap_or(0);
            let added = bd.get("added_count").and_then(Value::as_u64).unwrap_or(0);
            let grown = bd.get("grown_count").and_then(Value::as_u64).unwrap_or(0);
            let shrunk = bd.get("shrunk_count").and_then(Value::as_u64).unwrap_or(0);
            let removed = bd.get("removed_count").and_then(Value::as_u64).unwrap_or(0);
            let _ = writeln!(
                out,
                "<p class=\"note\">Arch: <code>{}</code> | Flash: <code>{fd:+} B</code> | RAM: <code>{rd:+} B</code> | .text: <code>{td:+} B</code> | .rodata: <code>{rod:+} B</code> | .data: <code>{dad:+} B</code> | .bss: <code>{bsd:+} B</code> | Symbols: +{added} added, {grown} grown, {shrunk} shrunk, -{removed} removed</p>",
                escape_html(arch)
            );
            if let Some(crates) = bd.get("crates").and_then(Value::as_array)
                && !crates.is_empty()
            {
                out.push_str("<table><thead><tr><th>Crate</th><th class=\"num\">.text</th><th class=\"num\">.rodata</th><th class=\"num\">.data</th><th class=\"num\">.bss</th><th class=\"num\">Flash Delta (B)</th><th class=\"num\">RAM Delta (B)</th></tr></thead><tbody>\n");
                for c in crates {
                    let cname = c.get("name").and_then(Value::as_str).unwrap_or("-");
                    let ct = c.get("text_delta").and_then(Value::as_i64).unwrap_or(0);
                    let cro = c.get("rodata_delta").and_then(Value::as_i64).unwrap_or(0);
                    let cda = c.get("data_delta").and_then(Value::as_i64).unwrap_or(0);
                    let cbs = c.get("bss_delta").and_then(Value::as_i64).unwrap_or(0);
                    let cfl = c.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
                    let crm = c.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
                    let _ = writeln!(
                        out,
                        "<tr><td><code>{}</code></td><td class=\"num\">{ct:+}</td><td class=\"num\">{cro:+}</td><td class=\"num\">{cda:+}</td><td class=\"num\">{cbs:+}</td><td class=\"num\">{cfl:+}</td><td class=\"num\">{crm:+}</td></tr>",
                        escape_html(cname)
                    );
                }
                out.push_str("</tbody></table>\n");
            }
            if let Some(top) = bd.get("top_changes").and_then(Value::as_array)
                && !top.is_empty()
            {
                out.push_str(
                    "<h3 style=\"margin:14px 0 8px;font-size:.96rem\">Top Changed Symbols</h3>\n",
                );
                out.push_str("<table><thead><tr><th>Status</th><th>Symbol</th><th>Crate</th><th>Section</th><th class=\"num\">Base (B)</th><th class=\"num\">Cand (B)</th><th class=\"num\">Delta (B)</th></tr></thead><tbody>\n");
                for s in top {
                    let st = s.get("status").and_then(Value::as_str).unwrap_or("-");
                    let (scls, stxt) = match st {
                        "added" => ("fail", "ADDED"),
                        "grown" => ("warn", "GROWN"),
                        "shrunk" => ("pass", "SHRUNK"),
                        "removed" => ("pass", "REMOVED"),
                        other => ("info", other),
                    };
                    let sname = s.get("name").and_then(Value::as_str).unwrap_or("-");
                    let scrate = s.get("crate_name").and_then(Value::as_str).unwrap_or("-");
                    let ssec = s.get("section").and_then(Value::as_str).unwrap_or("-");
                    let sb = s.get("baseline_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let sc = s
                        .get("candidate_bytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let sd = s.get("delta_bytes").and_then(Value::as_i64).unwrap_or(0);
                    let _ = writeln!(
                        out,
                        "<tr><td><span class=\"pill {scls}\">{}</span></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{sb}</td><td class=\"num\">{sc}</td><td class=\"num\">{sd:+}</td></tr>",
                        escape_html(stxt),
                        escape_html(sname),
                        escape_html(scrate),
                        escape_html(ssec)
                    );
                }
                out.push_str("</tbody></table>\n");
            }
        }
        if let Some(svg_raw) = inputs.bloat_diff_svg
            && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
        {
            out.push_str("<div class=\"svg-wrap\">\n");
            out.push_str(&clean_svg);
            out.push_str("\n</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 6h) ELF Hot-Path Symbol Audit (`gaia.symbol-audit` v1)
    if let Some(sa) = inputs.symbol_audit {
        let ok = sa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let arch = sa.get("arch").and_then(Value::as_str).unwrap_or("-");
        let scanned = sa
            .get("total_symbols_scanned")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let symtab = sa
            .get("symtab_symbols")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dynsym = sa
            .get("dynsym_symbols")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let off = sa
            .get("offending_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let off_b = sa
            .get("offending_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let allow = sa
            .get("allowlisted_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let profiles = sa
            .get("profiles")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "custom".into());
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Hot-Path Symbol Audit (<code>gaia.symbol-audit</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Arch: <code>{}</code> | Profiles: <code>{}</code> | Scanned: {scanned} ({symtab} .symtab, {dynsym} .dynsym) | Offending: {off} ({off_b} B) | Allowlisted: {allow}</p>",
            escape_html(arch),
            escape_html(&profiles)
        );
        if let Some(findings) = sa.get("offending").and_then(Value::as_array)
            && !findings.is_empty()
        {
            out.push_str("<table><thead><tr><th>Rule</th><th>Symbol</th><th>Crate</th><th>Table</th><th>Section</th><th class=\"num\">Size (B)</th></tr></thead><tbody>\n");
            for f in findings {
                let rule = f.get("rule").and_then(Value::as_str).unwrap_or("-");
                let name = f.get("name").and_then(Value::as_str).unwrap_or("-");
                let cname = f.get("crate_name").and_then(Value::as_str).unwrap_or("-");
                let tbl = f.get("table").and_then(Value::as_str).unwrap_or("-");
                let sec = f.get("section").and_then(Value::as_str).unwrap_or("-");
                let sz = f.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                let _ = writeln!(
                    out,
                    "<tr><td><span class=\"pill fail\">{}</span></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{sz}</td></tr>",
                    escape_html(rule),
                    escape_html(name),
                    escape_html(cname),
                    escape_html(tbl),
                    escape_html(sec)
                );
            }
            out.push_str("</tbody></table>\n");
        } else {
            out.push_str("<p class=\"note\">Zero forbidden symbols detected.</p>\n");
        }
        out.push_str("</section>\n");
    }

    // 6i) CycloneDX Firmware SBOM (`gaia.sbom` v1 / `CycloneDX 1.5`)
    if let Some(cdx) = inputs.firmware_sbom {
        let root_c = &cdx.metadata.component;
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Firmware SBOM (<code>{} {}</code> / <code>gaia.sbom</code> v{}): <code>{}</code> v{}</h2>",
            escape_html(&cdx.bom_format),
            escape_html(&cdx.spec_version),
            cdx.version,
            escape_html(&root_c.name),
            escape_html(&root_c.version)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Serial: <code>{}</code> | ELF SHA-256: <code>{}</code> ({} B) | Lockfile: <code>{}</code> (v{}, <code>{}</code>) | Components: {} ({} registry, {} git, {} workspace) | Dependencies: {}</p>",
            escape_html(&cdx.serial_number),
            escape_html(short_sha(&cdx.gaia.elf_sha256)),
            cdx.gaia.elf_size_bytes,
            escape_html(&cdx.gaia.lockfile),
            cdx.gaia.lockfile_version,
            escape_html(short_sha(&cdx.gaia.lockfile_sha256)),
            cdx.gaia.counts.total,
            cdx.gaia.counts.registry,
            cdx.gaia.counts.git,
            cdx.gaia.counts.workspace_path,
            cdx.dependencies.len()
        );
        out.push_str("<table><thead><tr><th>Component</th><th>Version</th><th>Origin</th><th>SHA-256</th></tr></thead><tbody>\n");
        for c in &cdx.components {
            let origin = c
                .properties
                .iter()
                .find(|p| p.name == "gaia:source-kind")
                .map(|p| p.value.as_str())
                .unwrap_or("-");
            let sha = c
                .hashes
                .iter()
                .find(|h| h.alg == "SHA-256")
                .map(|h| short_sha(&h.content))
                .unwrap_or("-");
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                escape_html(&c.name),
                escape_html(&c.version),
                escape_html(origin),
                escape_html(sha)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6j) ELF Memory Region Headroom Budget (`gaia.memory-budget` v1 + `memory-budget.svg`)
    if inputs.memory_budget.is_some() || inputs.memory_budget_svg.is_some() {
        let badge = inputs.memory_budget.map(|mb| {
            if mb.get("passed").and_then(Value::as_bool).unwrap_or(false) {
                " <span class=\"pill pass\">PASS</span>"
            } else {
                " <span class=\"pill fail\">FAIL</span>"
            }
        });
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Memory Region Headroom (<code>gaia.memory-budget</code> v1){}</h2>",
            badge.unwrap_or("")
        );
        if let Some(mb) = inputs.memory_budget {
            let arch = mb.get("arch").and_then(Value::as_str).unwrap_or("-");
            let regs = mb.get("region_count").and_then(Value::as_u64).unwrap_or(0);
            let pass_c = mb.get("pass_count").and_then(Value::as_u64).unwrap_or(0);
            let warn_c = mb.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
            let fail_c = mb.get("fail_count").and_then(Value::as_u64).unwrap_or(0);
            let _ = writeln!(
                out,
                "<p class=\"note\">Arch: <code>{}</code> | Regions: {regs} ({pass_c} pass, {warn_c} warn, {fail_c} fail)</p>",
                escape_html(arch)
            );
            if let Some(rows) = mb.get("regions").and_then(Value::as_array) {
                out.push_str("<table><thead><tr><th>Region</th><th>Status</th><th class=\"num\">Used (B)</th><th class=\"num\">Limit (B)</th><th class=\"num\">Headroom (B)</th><th class=\"num\">Util %</th><th class=\"num\">Warn / Fail %</th></tr></thead><tbody>\n");
                for r in rows {
                    let name = r.get("name").and_then(Value::as_str).unwrap_or("-");
                    let st = r.get("status").and_then(Value::as_str).unwrap_or("pass");
                    let (cls, txt) = match st {
                        "pass" => ("pass", "PASS"),
                        "warn" => ("warn", "WARN"),
                        "fail" => ("fail", "FAIL"),
                        other => ("info", other),
                    };
                    let used = r.get("used_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let lim = r.get("limit_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let head = r.get("headroom_bytes").and_then(Value::as_i64).unwrap_or(0);
                    let ux10 = r.get("used_pct_x10").and_then(Value::as_u64).unwrap_or(0);
                    let wx10 = r.get("warn_pct_x10").and_then(Value::as_u64).unwrap_or(800);
                    let fx10 = r
                        .get("fail_pct_x10")
                        .and_then(Value::as_u64)
                        .unwrap_or(1000);
                    let _ = writeln!(
                        out,
                        "<tr><td><code>{}</code></td><td><span class=\"pill {cls}\">{txt}</span></td><td class=\"num\">{used}</td><td class=\"num\">{lim}</td><td class=\"num\">{head:+}</td><td class=\"num\">{}.{}%</td><td class=\"num\">{}.{}% / {}.{}%</td></tr>",
                        escape_html(name),
                        ux10 / 10,
                        ux10 % 10,
                        wx10 / 10,
                        wx10 % 10,
                        fx10 / 10,
                        fx10 % 10
                    );
                }
                out.push_str("</tbody></table>\n");
            }
        }
        if let Some(svg_raw) = inputs.memory_budget_svg
            && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
        {
            out.push_str("<div class=\"svg-wrap\">\n");
            out.push_str(&clean_svg);
            out.push_str("\n</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 6k) ELF Stack Frame Budget (`gaia.stack-budget` v1 + `stack-budget.svg`)
    if inputs.stack_budget.is_some() || inputs.stack_budget_svg.is_some() {
        let badge = inputs.stack_budget.map(|sb| {
            let ok = sb.get("passed").and_then(Value::as_bool).unwrap_or(false);
            let present = sb
                .get("section_present")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !present {
                if ok {
                    " <span class=\"pill warn\">MISSING .stack_sizes</span>"
                } else {
                    " <span class=\"pill fail\">MISSING .stack_sizes</span>"
                }
            } else if ok {
                " <span class=\"pill pass\">PASS</span>"
            } else {
                " <span class=\"pill fail\">FAIL</span>"
            }
        });
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Stack Frame Budget (<code>gaia.stack-budget</code> v1){}</h2>",
            badge.unwrap_or("")
        );
        if let Some(sb) = inputs.stack_budget {
            let arch = sb.get("arch").and_then(Value::as_str).unwrap_or("-");
            let funcs = sb
                .get("total_functions")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let max_b = sb
                .get("max_stack_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cap_b = sb
                .get("max_function_stack_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let exc = sb
                .get("exceeded_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let cap_txt = if cap_b > 0 {
                format!("{cap_b} B")
            } else {
                "unlimited".into()
            };
            let _ = writeln!(
                out,
                "<p class=\"note\">Arch: <code>{}</code> | Functions: {funcs} | Heaviest Frame: <code>{max_b} B</code> | Cap: <code>{cap_txt}</code> | Exceeded: {exc}</p>",
                escape_html(arch)
            );
            if let Some(rows) = sb.get("top_functions").and_then(Value::as_array)
                && !rows.is_empty()
            {
                out.push_str("<table><thead><tr><th class=\"num\">#</th><th>Function</th><th>Crate</th><th>Address</th><th class=\"num\">Stack Frame (B)</th><th>Status</th></tr></thead><tbody>\n");
                for (idx, f) in rows.iter().enumerate() {
                    let sym = f.get("symbol").and_then(Value::as_str).unwrap_or("-");
                    let cr = f.get("crate_name").and_then(Value::as_str).unwrap_or("-");
                    let addr = f.get("addr_hex").and_then(Value::as_str).unwrap_or("-");
                    let bytes = f.get("stack_bytes").and_then(Value::as_u64).unwrap_or(0);
                    let exceeded = f.get("exceeded").and_then(Value::as_bool).unwrap_or(false);
                    let (cls, txt) = if exceeded {
                        ("fail", "FAIL")
                    } else {
                        ("pass", "PASS")
                    };
                    let _ = writeln!(
                        out,
                        "<tr><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{bytes}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                        idx + 1,
                        escape_html(sym),
                        escape_html(cr),
                        escape_html(addr)
                    );
                }
                out.push_str("</tbody></table>\n");
            }
        }
        if let Some(svg_raw) = inputs.stack_budget_svg
            && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
        {
            out.push_str("<div class=\"svg-wrap\">\n");
            out.push_str(&clean_svg);
            out.push_str("\n</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 6l) ELF Strings & Host-Path Leak Audit (`gaia.elf-strings-audit` v1)
    if let Some(esa) = inputs.elf_strings_audit {
        let ok = esa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let arch = esa.get("arch").and_then(Value::as_str).unwrap_or("-");
        let scanned = esa
            .get("total_strings_scanned")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let leaks = esa
            .get("host_path_leak_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let forb = esa
            .get("forbidden_match_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let panics = esa
            .get("panic_string_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let panic_b = esa
            .get("panic_string_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let allow = esa
            .get("allowlisted_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ELF Strings &amp; Leak Audit (<code>gaia.elf-strings-audit</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Arch: <code>{}</code> | Scanned: {scanned} strings | Host-Path Leaks: {leaks} | Forbidden Literals: {forb} | Panic/Debug Bloat: {panics} ({panic_b} B) | Allowlisted: {allow}</p>",
            escape_html(arch)
        );
        if let Some(rows) = esa.get("offending").and_then(Value::as_array)
            && !rows.is_empty()
        {
            out.push_str("<table><thead><tr><th>Kind</th><th>Section</th><th>Offset</th><th class=\"num\">Bytes</th><th>Rule</th><th>Excerpt</th></tr></thead><tbody>\n");
            for f in rows {
                let kind = f.get("kind").and_then(Value::as_str).unwrap_or("-");
                let sec = f.get("section").and_then(Value::as_str).unwrap_or("-");
                let off = f.get("offset_hex").and_then(Value::as_str).unwrap_or("-");
                let blen = f.get("byte_len").and_then(Value::as_u64).unwrap_or(0);
                let rule = f.get("matched_rule").and_then(Value::as_str).unwrap_or("-");
                let exc = f.get("excerpt").and_then(Value::as_str).unwrap_or("-");
                let _ = writeln!(
                    out,
                    "<tr><td><span class=\"pill fail\">{}</span></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{blen}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                    escape_html(kind),
                    escape_html(sec),
                    escape_html(off),
                    escape_html(rule),
                    escape_html(exc)
                );
            }
            out.push_str("</tbody></table>\n");
        } else {
            out.push_str(
                "<p class=\"note\">Zero host-path leaks or forbidden literals detected.</p>\n",
            );
        }
        out.push_str("</section>\n");
    }

    // 6j) Flash Partition Layout Bar (`gaia.partition-table` v1)
    if let Some(pt) = inputs.partition_table {
        let profile = pt.get("profile").and_then(Value::as_str).unwrap_or("mcu");
        let flash_sz = pt
            .get("flash_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let used = pt.get("used_bytes").and_then(Value::as_u64).unwrap_or(0);
        let tail_free = pt
            .get("tail_free_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ab_ota = pt
            .get("ab_ota_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let ota_cnt = pt
            .get("ota_slot_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let md5 = pt.get("table_md5").and_then(Value::as_str).unwrap_or("-");
        let sha = pt.get("bin_sha256").and_then(Value::as_str).unwrap_or("-");
        let crc = pt.get("bin_crc32c").and_then(Value::as_str).unwrap_or("-");
        let ab_cls = if ab_ota { "pass" } else { "info" };
        let ab_txt = if ab_ota {
            format!("A/B OTA ({ota_cnt} slots)")
        } else {
            format!("OTA slots: {ota_cnt}")
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Flash Partition Layout (<code>gaia.partition-table</code> v1: <code>{}</code>) <span class=\"pill {ab_cls}\">{ab_txt}</span></h2>",
            escape_html(profile)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Flash: {} | Allocated: {} | Tail Free: {} | MD5: <code>{}</code> | SHA-256: <code>{}</code> | CRC-32C: <code>{}</code></p>",
            escape_html(&fmt_bytes(flash_sz)),
            escape_html(&fmt_bytes(used)),
            escape_html(&fmt_bytes(tail_free)),
            escape_html(md5),
            escape_html(short_sha(sha)),
            escape_html(crc)
        );
        out.push_str("<div class=\"legend\"><span><i class=\"swatch\" style=\"background:var(--text-seg)\"></i>app/OTA</span><span><i class=\"swatch\" style=\"background:var(--data-seg)\"></i>otadata</span><span><i class=\"swatch\" style=\"background:var(--bss-seg)\"></i>readonly/web</span><span><i class=\"swatch\" style=\"background:var(--rodata-seg)\"></i>data/nvs</span><span><i class=\"swatch\" style=\"background:#21262d\"></i>unallocated</span></div>\n");
        if let Some(parts) = pt.get("partitions").and_then(Value::as_array)
            && flash_sz > 0
        {
            out.push_str("<div class=\"bar-lg\">");
            for p in parts {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("?");
                let kind = p.get("kind").and_then(Value::as_str).unwrap_or("");
                let sub = p.get("subtype").and_then(Value::as_str).unwrap_or("");
                let sz = p.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                let flags = p
                    .get("flag_names")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let cls = if kind == "app" {
                    "s-text"
                } else if sub == "ota" {
                    "s-data"
                } else if flags.contains("readonly") {
                    "s-bss"
                } else {
                    "s-rodata"
                };
                let w = pct_width(sz, flash_sz);
                let _ = write!(
                    out,
                    "<span class=\"{cls}\" style=\"width:{w:.2}%\" title=\"{}: {}\"></span>",
                    escape_html(name),
                    escape_html(&fmt_bytes(sz))
                );
            }
            if tail_free > 0 {
                let w = pct_width(tail_free, flash_sz);
                let _ = write!(
                    out,
                    "<span class=\"s-free\" style=\"width:{w:.2}%\" title=\"unallocated: {}\"></span>",
                    escape_html(&fmt_bytes(tail_free))
                );
            }
            out.push_str("</div>\n");
            out.push_str("<table><thead><tr><th>Name</th><th>Type/SubType</th><th>Offset</th><th class=\"num\">Size</th><th>Flags</th></tr></thead><tbody>\n");
            for p in parts {
                let name = p.get("name").and_then(Value::as_str).unwrap_or("-");
                let kind = p.get("kind").and_then(Value::as_str).unwrap_or("-");
                let sub = p.get("subtype").and_then(Value::as_str).unwrap_or("-");
                let off = p.get("offset_hex").and_then(Value::as_str).unwrap_or("-");
                let sz = p.get("size_bytes").and_then(Value::as_u64).unwrap_or(0);
                let flags = p
                    .get("flag_names")
                    .and_then(Value::as_array)
                    .map(|a| {
                        let v: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
                        if v.is_empty() {
                            "-".to_string()
                        } else {
                            v.join(",")
                        }
                    })
                    .unwrap_or_else(|| "-".into());
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}/{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td><code>{}</code></td></tr>",
                    escape_html(name),
                    escape_html(kind),
                    escape_html(sub),
                    escape_html(off),
                    escape_html(&fmt_bytes(sz)),
                    escape_html(&flags)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6k) MCU Flash / SRAM / PSRAM Budget Headroom Bars (`gaia.mcu-ota-bundle` v1)
    if let Some(pack) = inputs.mcu_image_pack {
        let profile = pack.get("profile").and_then(Value::as_str).unwrap_or("mcu");
        let mode = pack
            .get("web_mode")
            .and_then(Value::as_str)
            .unwrap_or("paired");
        let passed = pack.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let bsha = pack
            .get("bundle_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let bcrc = pack
            .get("bundle_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let sym_ok = pack
            .get("symbol_hygiene")
            .and_then(|s| s.get("passed"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sym_off = pack
            .get("symbol_hygiene")
            .and_then(|s| s.get("offending_count"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if passed { "pass" } else { "fail" };
        let txt = if passed { "PASS" } else { "FAIL" };
        let scls = if sym_ok { "pass" } else { "fail" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>MCU Flash / SRAM / PSRAM Budget Headroom (<code>gaia.mcu-ota-bundle</code> v1: <code>{}</code>) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill {scls}\">SYMBOLS: {sym_off} offending</span></h2>",
            escape_html(profile)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Web Mode: <code>{}</code> | Bundle SHA-256: <code>{}</code> | CRC-32C: <code>{}</code></p>",
            escape_html(mode),
            escape_html(short_sha(bsha)),
            escape_html(bcrc)
        );
        out.push_str("<table><thead><tr><th>Region</th><th>Utilization</th><th class=\"num\">Used</th><th class=\"num\">Budget</th><th class=\"num\">Headroom</th><th class=\"num\">Free %</th><th>Status</th></tr></thead><tbody>\n");
        for (label, key) in [
            ("Flash (Total)", "flash_total"),
            ("Flash (App)", "flash_app"),
            ("Flash (Web)", "flash_web"),
            ("SRAM (Static)", "sram"),
            ("PSRAM (Static)", "psram"),
        ] {
            if let Some(m) = pack.get(key) {
                let used = m.get("used_bytes").and_then(Value::as_u64).unwrap_or(0);
                let budget = m.get("budget_bytes").and_then(Value::as_u64);
                let headroom = m.get("headroom_bytes").and_then(Value::as_i64);
                let used_pct = m.get("used_pct_x10").and_then(Value::as_u64).unwrap_or(0);
                let free_pct = m.get("headroom_pct_x10").and_then(Value::as_u64);
                let ok = m.get("passed").and_then(Value::as_bool).unwrap_or(true);
                let b_cls = if !ok {
                    "s-fail"
                } else if used_pct >= 800 {
                    "s-warn"
                } else {
                    "s-pass"
                };
                let w = match budget {
                    Some(b) if b > 0 => pct_width(used.min(b), b),
                    _ => 0.0,
                };
                let bud_str = budget.map(fmt_bytes).unwrap_or_else(|| "-".into());
                let hr_str = headroom
                    .map(|h| {
                        if h >= 0 {
                            fmt_bytes(h as u64)
                        } else {
                            format!("-{}", fmt_bytes(h.unsigned_abs()))
                        }
                    })
                    .unwrap_or_else(|| "-".into());
                let fp_str = free_pct
                    .map(|p| format!("{}.{}%", p / 10, p % 10))
                    .unwrap_or_else(|| "-".into());
                let p_cls = if ok { "pass" } else { "fail" };
                let p_txt = if ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><strong>{label}</strong></td><td><div class=\"bar\"><span class=\"{b_cls}\" style=\"width:{w:.2}%\"></span></div></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{fp_str}</td><td><span class=\"pill {p_cls}\">{p_txt}</span></td></tr>",
                    escape_html(&fmt_bytes(used)),
                    escape_html(&bud_str),
                    escape_html(&hr_str)
                );
            }
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6l) Factory Flash Image Composition (`gaia.flash-image-compose` v1)
    if let Some(fic) = inputs.flash_image_compose {
        let profile = fic.get("profile").and_then(Value::as_str).unwrap_or("mcu");
        let img_sz = fic
            .get("image_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pay_sz = fic
            .get("payload_total_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let gap_sz = fic
            .get("erased_gap_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sha = fic
            .get("image_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let crc = fic
            .get("image_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let md5 = fic.get("table_md5").and_then(Value::as_str).unwrap_or("-");
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Factory Flash Image Composition (<code>gaia.flash-image-compose</code> v1: <code>{}</code>)</h2>",
            escape_html(profile)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Image: {} | Payload: {} | Erased <code>0xFF</code> Gaps: {} | Table MD5: <code>{}</code> | SHA-256: <code>{}</code> | CRC-32C: <code>{}</code></p>",
            escape_html(&fmt_bytes(img_sz)),
            escape_html(&fmt_bytes(pay_sz)),
            escape_html(&fmt_bytes(gap_sz)),
            escape_html(md5),
            escape_html(short_sha(sha)),
            escape_html(crc)
        );
        if let Some(segs) = fic.get("segments").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Role</th><th>Label</th><th>Offset</th><th class=\"num\">Payload</th><th class=\"num\">Slot</th><th class=\"num\">Headroom</th><th>CRC-32C</th><th>SHA-256</th></tr></thead><tbody>\n");
            for s in segs {
                let role = s.get("role").and_then(Value::as_str).unwrap_or("-");
                let lbl = s.get("label").and_then(Value::as_str).unwrap_or("-");
                let off = s.get("offset_hex").and_then(Value::as_str).unwrap_or("-");
                let pl = s
                    .get("payload_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sl = s
                    .get("partition_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let hr = s.get("headroom_bytes").and_then(Value::as_u64).unwrap_or(0);
                let scrc = s.get("crc32c").and_then(Value::as_str).unwrap_or("-");
                let ssha = s.get("sha256").and_then(Value::as_str).unwrap_or("-");
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                    escape_html(role),
                    escape_html(lbl),
                    escape_html(off),
                    escape_html(&fmt_bytes(pl)),
                    escape_html(&fmt_bytes(sl)),
                    escape_html(&fmt_bytes(hr)),
                    escape_html(scrc),
                    escape_html(short_sha(ssha))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6m) 4 KiB OTA Sector Delta Wire Savings (`gaia.ota-sector-diff` v1)
    if let Some(ota) = inputs.ota_sector_diff {
        let sec_sz = ota
            .get("sector_size")
            .and_then(Value::as_u64)
            .unwrap_or(4096);
        let total = ota
            .get("total_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let unch = ota
            .get("unchanged_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let modified = ota
            .get("modified_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let erased = ota
            .get("erased_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tgt_sz = ota
            .get("target_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pat_sz = ota
            .get("patch_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let saved = ota
            .get("wire_bytes_saved")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let pct = ota
            .get("wire_savings_pct_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let psha = ota
            .get("patch_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let pcrc = ota
            .get("patch_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let pct_str = if pct < 0 {
            format!("-{}.{}%", pct.unsigned_abs() / 10, pct.unsigned_abs() % 10)
        } else {
            format!("{}.{}%", pct / 10, pct % 10)
        };
        let pcls = if pct >= 500 { "pass" } else { "info" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>4 KiB OTA Sector Delta Wire Savings (<code>gaia.ota-sector-diff</code> v1) <span class=\"pill {pcls}\">{pct_str} SAVED</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Sector Size: {sec_sz} B | Sectors: {total} (unchanged: {unch}, modified: {modified}, erased <code>0xFF</code>: {erased}) | Patch: {} vs Target: {} (saved {saved} B) | SHA-256: <code>{}</code> | CRC-32C: <code>{}</code></p>",
            escape_html(&fmt_bytes(pat_sz)),
            escape_html(&fmt_bytes(tgt_sz)),
            escape_html(short_sha(psha)),
            escape_html(pcrc)
        );
        out.push_str("<div class=\"legend\"><span><i class=\"swatch\" style=\"background:var(--pass)\"></i>unchanged (0 B wire)</span><span><i class=\"swatch\" style=\"background:var(--warn)\"></i>erased 0xFF (0 B wire)</span><span><i class=\"swatch\" style=\"background:var(--text-seg)\"></i>modified (sent)</span></div>\n");
        if total > 0 {
            let wu = pct_width(unch, total);
            let we = pct_width(erased, total);
            let wm = pct_width(modified, total);
            out.push_str("<div class=\"bar-lg\">");
            if unch > 0 {
                let _ = write!(
                    out,
                    "<span class=\"s-pass\" style=\"width:{wu:.2}%\" title=\"unchanged: {unch} sectors\"></span>"
                );
            }
            if erased > 0 {
                let _ = write!(
                    out,
                    "<span class=\"s-warn\" style=\"width:{we:.2}%\" title=\"erased 0xFF: {erased} sectors\"></span>"
                );
            }
            if modified > 0 {
                let _ = write!(
                    out,
                    "<span class=\"s-text\" style=\"width:{wm:.2}%\" title=\"modified: {modified} sectors\"></span>"
                );
            }
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 6n) MCU Budget & Symbol-Hygiene Regression Diff (`gaia.mcu-budget-diff` v1)
    if let Some(bd) = inputs.mcu_budget_diff {
        let base_prof = bd
            .get("baseline_profile")
            .and_then(Value::as_str)
            .unwrap_or("baseline");
        let cand_prof = bd
            .get("candidate_profile")
            .and_then(Value::as_str)
            .unwrap_or("candidate");
        let cand_ok = bd
            .get("candidate_passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let base_sha = bd
            .get("baseline_bundle_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let cand_sha = bd
            .get("candidate_bundle_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let text_d = bd
            .get("elf_text_delta_bytes")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let ro_d = bd
            .get("elf_rodata_delta_bytes")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let data_d = bd
            .get("elf_data_delta_bytes")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let bss_d = bd
            .get("elf_bss_delta_bytes")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let web_d = bd
            .get("web_asset_count_delta")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let added_syms: Vec<&str> = bd
            .get("added_forbidden_symbols")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let removed_syms: Vec<&str> = bd
            .get("removed_forbidden_symbols")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let cand_off = bd
            .get("candidate_offending_symbol_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);

        let overall_ok = cand_ok && added_syms.is_empty();
        let cls = if overall_ok { "pass" } else { "fail" };
        let txt = if overall_ok { "PASS" } else { "FAIL" };
        let scls = if added_syms.is_empty() {
            "pass"
        } else {
            "fail"
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>MCU Budget &amp; Symbol-Hygiene Regression Diff (<code>gaia.mcu-budget-diff</code> v1: <code>{}</code> &rarr; <code>{}</code>) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill {scls}\">+{} / -{} forbidden</span></h2>",
            escape_html(base_prof),
            escape_html(cand_prof),
            added_syms.len(),
            removed_syms.len()
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Baseline: <code>{}</code> &rarr; Candidate: <code>{}</code> | ELF deltas: <code>.text</code> {text_d:+} B, <code>.rodata</code> {ro_d:+} B, <code>.data</code> {data_d:+} B, <code>.bss</code> {bss_d:+} B | Web routes: {web_d:+} | Candidate offending symbols: {cand_off}</p>",
            escape_html(short_sha(base_sha)),
            escape_html(short_sha(cand_sha))
        );
        out.push_str("<table><thead><tr><th>Metric</th><th class=\"num\">Baseline</th><th class=\"num\">Candidate</th><th class=\"num\">Signed Delta</th><th class=\"num\">Candidate Headroom</th><th>Status</th></tr></thead><tbody>\n");
        for (label, key) in [
            ("Flash (Total)", "flash_total"),
            ("Flash (App)", "flash_app"),
            ("Flash (Web)", "flash_web"),
            ("SRAM (Static)", "sram"),
            ("PSRAM (Static)", "psram"),
        ] {
            if let Some(m) = bd.get(key) {
                let base_b = m.get("baseline_bytes").and_then(Value::as_u64).unwrap_or(0);
                let cand_b = m
                    .get("candidate_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let delta_b = m.get("delta_bytes").and_then(Value::as_i64).unwrap_or(0);
                let hr = m.get("candidate_headroom_bytes").and_then(Value::as_i64);
                let ok = m
                    .get("candidate_passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let hr_str = hr
                    .map(|h| {
                        if h >= 0 {
                            fmt_bytes(h as u64)
                        } else {
                            format!("-{}", fmt_bytes(h.unsigned_abs()))
                        }
                    })
                    .unwrap_or_else(|| "-".into());
                let d_cls = if !ok {
                    "fail"
                } else if delta_b > 0 {
                    "warn"
                } else {
                    "pass"
                };
                let p_cls = if ok { "pass" } else { "fail" };
                let p_txt = if ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><strong>{label}</strong></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\"><span class=\"pill {d_cls}\">{}</span></td><td class=\"num\">{}</td><td><span class=\"pill {p_cls}\">{p_txt}</span></td></tr>",
                    escape_html(&fmt_bytes(base_b)),
                    escape_html(&fmt_bytes(cand_b)),
                    escape_html(&fmt_signed_bytes(delta_b)),
                    escape_html(&hr_str)
                );
            }
        }
        out.push_str("</tbody></table>\n");
        if !added_syms.is_empty() || !removed_syms.is_empty() {
            out.push_str("<p class=\"note\"><strong>Forbidden ELF Symbol Changes:</strong> ");
            for sym in &added_syms {
                let _ = write!(
                    out,
                    "<span class=\"pill fail\">+ {}</span> ",
                    escape_html(sym)
                );
            }
            for sym in &removed_syms {
                let _ = write!(
                    out,
                    "<span class=\"pill pass\">- {}</span> ",
                    escape_html(sym)
                );
            }
            out.push_str("</p>\n");
        } else {
            let _ = writeln!(
                out,
                "<p class=\"note\">Forbidden ELF symbol delta: 0 added, 0 removed (candidate total offending: {cand_off}).</p>"
            );
        }
        out.push_str("</section>\n");
    }

    // 6o) Hard Worst-Case MAX Frame-Time & Latency Gate (`gaia.mcu-latency-gate` v1)
    // Strictly renders AVG / P50 / P90 / P99 / MAX — never `min`.
    if let Some(lat) = inputs.mcu_latency_gate {
        let ok = lat.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let row_cnt = lat.get("row_count").and_then(Value::as_u64).unwrap_or(0);
        let pass_cnt = lat.get("passed_rows").and_then(Value::as_u64).unwrap_or(0);
        let w_avg = lat.get("worst_avg_us").and_then(Value::as_u64).unwrap_or(0);
        let w_p50 = lat.get("worst_p50_us").and_then(Value::as_u64).unwrap_or(0);
        let w_p90 = lat.get("worst_p90_us").and_then(Value::as_u64).unwrap_or(0);
        let w_p99 = lat.get("worst_p99_us").and_then(Value::as_u64).unwrap_or(0);
        let w_max = lat.get("worst_max_us").and_then(Value::as_u64).unwrap_or(0);
        let w_spike = lat
            .get("worst_spike_ratio_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let w_fps = lat
            .get("worst_guaranteed_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ceilings = lat.get("ceilings");
        let c_max = ceilings
            .and_then(|c| c.get("max_frame_us"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c_p99 = ceilings
            .and_then(|c| c.get("p99_frame_us"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c_det = ceilings
            .and_then(|c| c.get("max_det_us"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c_spike = ceilings
            .and_then(|c| c.get("max_spike_ratio_x100"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Hard Worst-Case MAX Frame-Time &amp; Latency Gate (<code>gaia.mcu-latency-gate</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">MAX {w_max} us</span> <span class=\"pill info\">FLOOR {} FPS</span> <span class=\"pill info\">SPIKE {}</span></h2>",
            fmt_fps_x10(w_fps),
            fmt_ratio_x100(w_spike)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Rows: {pass_cnt}/{row_cnt} passed | Worst AVG/P50/P90/P99/MAX: {w_avg}/{w_p50}/{w_p90}/{w_p99}/{w_max} us | Ceilings: MAX &le; {c_max} us, P99 &le; {c_p99} us, MAX Det &le; {c_det} us, Spike &le; {}</p>",
            fmt_ratio_x100(c_spike)
        );
        if let Some(rows) = lat.get("rows").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">MAX Det (us)</th><th class=\"num\">Spike (MAX/P50)</th><th class=\"num\">Floor FPS</th><th>Status</th></tr></thead><tbody>\n");
            for r in rows {
                let lbl = r.get("label").and_then(Value::as_str).unwrap_or("-");
                let avg = r.get("avg_us").and_then(Value::as_u64).unwrap_or(0);
                let p50 = r.get("p50_us").and_then(Value::as_u64).unwrap_or(0);
                let p90 = r.get("p90_us").and_then(Value::as_u64).unwrap_or(0);
                let p99 = r.get("p99_us").and_then(Value::as_u64).unwrap_or(0);
                let max_u = r.get("max_us").and_then(Value::as_u64).unwrap_or(0);
                let det_str = r
                    .get("max_det_us")
                    .and_then(Value::as_u64)
                    .map(|d| d.to_string())
                    .unwrap_or_else(|| "-".into());
                let spike = r
                    .get("spike_ratio_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let fps = r
                    .get("guaranteed_fps_x10")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_ok = r.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let p_cls = if r_ok { "pass" } else { "fail" };
                let p_txt = if r_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\"><strong>{max_u}</strong></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><span class=\"pill {p_cls}\">{p_txt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(&det_str),
                    fmt_ratio_x100(spike),
                    fmt_fps_x10(fps)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if let Some(viols) = lat.get("violations").and_then(Value::as_array)
            && !viols.is_empty()
        {
            out.push_str("<p class=\"note\"><strong>Violations:</strong> ");
            for v in viols.iter().filter_map(Value::as_str) {
                let _ = write!(out, "<span class=\"pill fail\">{}</span> ", escape_html(v));
            }
            out.push_str("</p>\n");
        }
        out.push_str("</section>\n");
    }

    // 6p) GSPD v1 Offline OTA Round-Trip Apply Verification (`gaia.ota-apply-verify` v1)
    if let Some(oav) = inputs.ota_apply_verify {
        let pass = oav.get("pass").and_then(Value::as_bool).unwrap_or(false);
        let exact = oav
            .get("byte_exact")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let man_chk = oav
            .get("manifest_cross_checked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sec_sz = oav
            .get("sector_size")
            .and_then(Value::as_u64)
            .unwrap_or(4096);
        let total = oav
            .get("total_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let copied = oav
            .get("copied_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let erased = oav
            .get("erased_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let written = oav
            .get("written_sectors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rec_sz = oav
            .get("reconstructed_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rec_sha = oav
            .get("reconstructed_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let exp_sha = oav
            .get("expected_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let psha = oav
            .get("patch_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let ok = pass && exact;
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let mcls = if man_chk { "pass" } else { "info" };
        let mtxt = if man_chk {
            "MANIFEST CROSS-CHECKED"
        } else {
            "STANDALONE PATCH"
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>GSPD v1 Offline OTA Round-Trip Apply Verification (<code>gaia.ota-apply-verify</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill {cls}\">BYTE-EXACT: {exact}</span> <span class=\"pill {mcls}\">{mtxt}</span></h2>"
        );
        out.push_str("<table><thead><tr><th>Sector Size</th><th class=\"num\">Total</th><th class=\"num\">CopyBase</th><th class=\"num\">EraseFF</th><th class=\"num\">WriteData</th><th class=\"num\">Reconstructed</th><th>Patch SHA-256</th><th>Reconstructed == Expected SHA-256</th></tr></thead><tbody>\n");
        let _ = writeln!(
            out,
            "<tr><td>{sec_sz} B</td><td class=\"num\">{total}</td><td class=\"num\">{copied}</td><td class=\"num\">{erased}</td><td class=\"num\">{written}</td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code> == <code>{}</code></td></tr>",
            escape_html(&fmt_bytes(rec_sz)),
            escape_html(short_sha(psha)),
            escape_html(short_sha(rec_sha)),
            escape_html(short_sha(exp_sha))
        );
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6q) Factory Camera Calibration Gate & 128 B DMCA v1 Blob (`gaia.mcu-calib-gate` v1)
    if let Some(cal) = inputs.mcu_calib_gate {
        let ok = cal.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && cal
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cam = cal.get("camera_id").and_then(Value::as_u64).unwrap_or(0);
        let seq = cal.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let src = cal
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("factory");
        let w = cal.get("width").and_then(Value::as_u64).unwrap_or(0);
        let h = cal.get("height").and_then(Value::as_u64).unwrap_or(0);
        let hfov_x100 = cal
            .get("hfov_deg_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let vfov_x100 = cal
            .get("vfov_deg_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ratio_x1000 = cal
            .get("focal_ratio_x1000")
            .and_then(Value::as_u64)
            .unwrap_or(1000);
        let reproj = cal
            .get("reproj_err_milli_px")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bcrc = cal
            .get("blob_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let bsha = cal
            .get("blob_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let bsz = cal
            .get("blob_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(128);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Factory Camera Calibration &amp; 128 B DMCA v1 Blob (<code>gaia.mcu-calib-gate</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">cam#{cam} ({w}x{h})</span> <span class=\"pill info\">{bsz} B DMCA</span></h2>"
        );
        out.push_str("<table><thead><tr><th>Camera / Seq</th><th>Source</th><th>Resolution</th><th class=\"num\">FoV (H x V deg)</th><th class=\"num\">fx/fy</th><th class=\"num\">Reproj Err</th><th>DMCA CRC-32C</th><th>DMCA SHA-256</th></tr></thead><tbody>\n");
        let _ = writeln!(
            out,
            "<tr><td><code>cam#{cam}</code> / <code>#{seq}</code></td><td><code>{}</code></td><td>{w}x{h}</td><td class=\"num\">{}.{:02} x {}.{:02}</td><td class=\"num\">{}.{:03}</td><td class=\"num\">{reproj} mpx</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(src),
            hfov_x100 / 100,
            hfov_x100 % 100,
            vfov_x100 / 100,
            vfov_x100 % 100,
            ratio_x1000 / 1000,
            ratio_x1000 % 1000,
            escape_html(bcrc),
            escape_html(short_sha(bsha))
        );
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6r) ESP-IDF NVS v2 Factory Provisioning Partition (`gaia.nvs-pack` v1)
    if let Some(nvs) = inputs.nvs_pack {
        let ok = nvs.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && nvs
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let ns = nvs
            .get("namespace")
            .and_then(Value::as_str)
            .unwrap_or("factory");
        let ckey = nvs
            .get("calib_key")
            .and_then(Value::as_str)
            .unwrap_or("calib_dmca");
        let sz = nvs
            .get("partition_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pages = nvs.get("page_count").and_then(Value::as_u64).unwrap_or(0);
        let active = nvs.get("active_pages").and_then(Value::as_u64).unwrap_or(0);
        let spare = nvs
            .get("empty_spare_pages")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let entries = nvs.get("entry_count").and_then(Value::as_u64).unwrap_or(0);
        let ccrc = nvs
            .get("calib_dmca_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let ncrc = nvs.get("nvs_crc32c").and_then(Value::as_str).unwrap_or("-");
        let nsha = nvs.get("nvs_sha256").and_then(Value::as_str).unwrap_or("-");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>ESP-IDF NVS v2 Factory Provisioning Partition (<code>gaia.nvs-pack</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">{pages} pages ({active} active / {spare} spare)</span> <span class=\"pill info\">{entries} entries</span></h2>"
        );
        out.push_str("<table><thead><tr><th>Namespace</th><th>Calib Key</th><th class=\"num\">Partition Size</th><th>DMCA CRC-32C</th><th>NVS CRC-32C</th><th>NVS SHA-256</th></tr></thead><tbody>\n");
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(ns),
            escape_html(ckey),
            escape_html(&fmt_bytes(sz)),
            escape_html(ccrc),
            escape_html(ncrc),
            escape_html(short_sha(nsha))
        );
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6s) Multi-Architecture MCU Fleet Release Matrix (`gaia.mcu-fleet-manifest` v1)
    if let Some(mfm) = inputs.mcu_fleet_manifest {
        let ok = mfm
            .get("all_pass")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && mfm
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let rel_ver = mfm
            .get("release_version")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let git_rev = mfm.get("git_rev").and_then(Value::as_str).unwrap_or("-");
        let tcnt = mfm.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let acnt = mfm
            .get("architecture_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wmax = mfm
            .get("fleet_worst_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fps = mfm
            .get("fleet_floor_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Multi-Architecture MCU Fleet Release Matrix (<code>gaia.mcu-fleet-manifest</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">v{} ({})</span> <span class=\"pill info\">{tcnt} targets / {acnt} arch</span> <span class=\"pill info\">MAX {wmax} us / FLOOR {} FPS</span></h2>",
            escape_html(rel_ver),
            escape_html(git_rev),
            escape_html(&fmt_fps_x10(fps))
        );
        out.push_str("<table><thead><tr><th>Target Triple</th><th>Role</th><th>Flash / SRAM / PSRAM</th><th>App / Factory / NVS / OTA SHA-256</th><th class=\"num\">MAX us</th><th class=\"num\">Floor FPS</th><th>DMCA CRC-32C</th><th>Status</th></tr></thead><tbody>\n");
        if let Some(rows) = mfm.get("targets").and_then(Value::as_array) {
            for t in rows {
                let triple = t
                    .get("target_triple")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let role = t.get("role").and_then(Value::as_str).unwrap_or("-");
                let fl_h = t
                    .pointer("/memory/flash_headroom_bytes")
                    .and_then(Value::as_i64)
                    .map(fmt_signed_bytes)
                    .unwrap_or_else(|| "-".into());
                let sr_h = t
                    .pointer("/memory/sram_headroom_bytes")
                    .and_then(Value::as_i64)
                    .map(fmt_signed_bytes)
                    .unwrap_or_else(|| "-".into());
                let ps_u = t
                    .pointer("/memory/psram_used_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let app_sha = t
                    .pointer("/digests/app_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let fac_sha = t
                    .pointer("/digests/factory_image_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let nvs_sha = t
                    .pointer("/digests/nvs_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let ota_sha = t
                    .pointer("/digests/ota_delta_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let dmca = t
                    .pointer("/digests/dmca_crc32c")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let tmax = t.get("worst_max_us").and_then(Value::as_u64).unwrap_or(0);
                let tfps = t.get("floor_fps_x10").and_then(Value::as_u64).unwrap_or(0);
                let tpass = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tpass {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{} / {} / {} B</td><td><code>{}</code> / <code>{}</code> / <code>{}</code> / <code>{}</code></td><td class=\"num\">{tmax}</td><td class=\"num\">{}</td><td><code>{}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(triple),
                    escape_html(role),
                    escape_html(&fl_h),
                    escape_html(&sr_h),
                    ps_u,
                    escape_html(short_sha(app_sha)),
                    escape_html(short_sha(fac_sha)),
                    escape_html(short_sha(nvs_sha)),
                    escape_html(short_sha(ota_sha)),
                    escape_html(&fmt_fps_x10(tfps)),
                    escape_html(dmca),
                );
            }
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6t) SHA-256 Merkle Release Bundle Seal (`gaia.release-merkle-seal` v1)
    if let Some(seal) = inputs.release_merkle_seal {
        let ok = seal.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && seal
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let root = seal
            .get("merkle_root_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let leaves = seal.get("leaf_count").and_then(Value::as_u64).unwrap_or(0);
        let depth = seal.get("tree_depth").and_then(Value::as_u64).unwrap_or(0);
        let total_b = seal.get("total_bytes").and_then(Value::as_u64).unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>SHA-256 Merkle Release Bundle Seal (<code>gaia.release-merkle-seal</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">{leaves} leaves (depth {depth})</span> <span class=\"pill info\">{}</span></h2>",
            escape_html(&fmt_bytes(total_b))
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Merkle Root (SHA-256): <code>{}</code></p>",
            escape_html(root)
        );
        if let Some(rows) = seal.get("leaves").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th class=\"num\">#</th><th>Logical Artifact</th><th class=\"num\">Bytes</th><th>Content SHA-256</th><th>Leaf Hash SHA-256</th><th class=\"num\">Proof Siblings</th></tr></thead><tbody>\n");
            for l in rows {
                let idx = l.get("leaf_index").and_then(Value::as_u64).unwrap_or(0);
                let lname = l.get("logical_name").and_then(Value::as_str).unwrap_or("-");
                let blen = l.get("byte_len").and_then(Value::as_u64).unwrap_or(0);
                let sha = l.get("sha256").and_then(Value::as_str).unwrap_or("-");
                let lhash = l
                    .get("leaf_hash_sha256")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let plen = l
                    .get("merkle_proof")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let _ = writeln!(
                    out,
                    "<tr><td class=\"num\">{idx}</td><td><code>{}</code></td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{plen}</td></tr>",
                    escape_html(lname),
                    escape_html(&fmt_bytes(blen)),
                    escape_html(short_sha(sha)),
                    escape_html(short_sha(lhash))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6u) Quad Corner-Stability & 3D Pose-Flip Quality Gate (`gaia.mcu-quad-stability-gate` v1)
    if let Some(quad) = inputs.mcu_quad_stability_gate {
        let ok = quad.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && quad
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let jitter = quad
            .get("worst_jitter_max_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skew = quad
            .get("worst_skew_max_pct_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flips = quad
            .get("total_pose_flips")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let drift = quad
            .get("total_drift_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let frames = quad
            .get("total_frames_ok")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tags = quad
            .get("total_tags_observed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Quad Corner-Stability &amp; 3D Pose-Flip Quality Gate (<code>gaia.mcu-quad-stability-gate</code> v1) <span class=\"pill {cls}\">{txt}</span> <span class=\"pill info\">JITTER MAX {}px</span> <span class=\"pill info\">SKEW MAX {}%</span> <span class=\"pill {cls}\">{flips} FLIPS / {drift} DRIFT</span></h2>",
            escape_html(&crate::mcu_quad_stability_gate::fmt_mpx_2dp(jitter)),
            escape_html(&crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(skew))
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Verified frames: {frames} | Tags observed: {tags}</p>"
        );
        if let Some(rows) = quad.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">Frames OK</th><th class=\"num\">Tags</th><th>Jitter AVG / P50 / P90 / P99 / MAX (px)</th><th>Skew AVG / P90 / MAX (%)</th><th class=\"num\">Flips</th><th class=\"num\">Drift</th><th class=\"num\">Skew Rej</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let fok = t.get("frames_ok").and_then(Value::as_u64).unwrap_or(0);
                let tob = t.get("tags_observed").and_then(Value::as_u64).unwrap_or(0);
                let j_avg = t
                    .pointer("/corner_jitter_mpx/avg_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_p50 = t
                    .pointer("/corner_jitter_mpx/p50_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_p90 = t
                    .pointer("/corner_jitter_mpx/p90_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_p99 = t
                    .pointer("/corner_jitter_mpx/p99_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_max = t
                    .pointer("/corner_jitter_mpx/max_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s_avg = t
                    .pointer("/opp_side_skew_pct_x100/avg_pct_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s_p90 = t
                    .pointer("/opp_side_skew_pct_x100/p90_pct_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s_max = t
                    .pointer("/opp_side_skew_pct_x100/max_pct_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let fl = t
                    .get("pose_flip_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dr = t.get("drift_events").and_then(Value::as_u64).unwrap_or(0);
                let sr = t.get("skew_rejects").and_then(Value::as_u64).unwrap_or(0);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td class=\"num\">{fok}</td><td class=\"num\">{tob}</td><td>{} / {} / {} / {} / {}</td><td>{} / {} / {}</td><td class=\"num\">{fl}</td><td class=\"num\">{dr}</td><td class=\"num\">{sr}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    crate::mcu_quad_stability_gate::fmt_mpx_2dp(j_avg),
                    crate::mcu_quad_stability_gate::fmt_mpx_2dp(j_p50),
                    crate::mcu_quad_stability_gate::fmt_mpx_2dp(j_p90),
                    crate::mcu_quad_stability_gate::fmt_mpx_2dp(j_p99),
                    crate::mcu_quad_stability_gate::fmt_mpx_2dp(j_max),
                    crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(s_avg),
                    crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(s_p90),
                    crate::mcu_quad_stability_gate::fmt_pct_x100_2dp(s_max),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6v) Factory A/B OTA Boot-Health Blob (`gaia.boot-health-pack` v1)
    if let Some(boot) = inputs.boot_health_pack {
        let ok = boot.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && boot
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let magic = boot.get("magic").and_then(Value::as_str).unwrap_or("DMBH");
        let wver = boot
            .get("wire_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let bsz = boot
            .get("blob_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let slot = boot
            .get("active_slot")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let state = boot.get("state").and_then(Value::as_str).unwrap_or("-");
        let seq = boot.get("seq").and_then(Value::as_u64).unwrap_or(0);
        let att = boot
            .get("boot_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_att = boot
            .get("max_boot_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sframes = boot
            .get("stable_frames_required")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let reset = boot
            .get("last_reset_reason")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let rb = boot
            .get("rollback_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let app_sz = boot
            .get("app_size_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let app_crc = boot
            .get("confirmed_image_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let app_sha = boot
            .get("app_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let blob_crc = boot
            .get("blob_crc32c")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let blob_sha = boot
            .get("blob_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Factory A/B OTA Boot-Health Blob (<code>gaia.boot-health-pack</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Wire: <code>{}</code> v{wver} ({bsz} B LE) | Slot: <code>{}</code> (<code>{}</code>) | Seq: {seq} | Attempts: {att}/{max_att} | Stable frames required: {sframes} | Reset: <code>{}</code> | Rollbacks: {rb}</p>",
            escape_html(magic),
            escape_html(slot),
            escape_html(state),
            escape_html(reset)
        );
        out.push_str("<table><thead><tr><th>Field</th><th>Value</th></tr></thead><tbody>\n");
        let _ = writeln!(
            out,
            "<tr><td>Confirmed App Image</td><td>{} &middot; CRC-32C <code>{}</code> &middot; SHA-256 <code>{}</code></td></tr>",
            escape_html(&fmt_bytes(app_sz)),
            escape_html(app_crc),
            escape_html(short_sha(app_sha))
        );
        let _ = writeln!(
            out,
            "<tr><td>DMBH v1 Blob (<code>boot.dmbh.bin</code>)</td><td>{bsz} B &middot; CRC-32C <code>{}</code> &middot; SHA-256 <code>{}</code></td></tr>",
            escape_html(blob_crc),
            escape_html(short_sha(blob_sha))
        );
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6w) Multi-Transport Link & Browser-Smoke Readiness Gate (`gaia.mcu-link-health-gate` v1)
    if let Some(link) = inputs.mcu_link_health_gate {
        let ok = link.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && link
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let tr = link
            .get("primary_transport")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let rtt_max = link
            .get("worst_rtt_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let hdr_rtt = link
            .get("worst_browser_hdr_rtt_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let loss = link
            .get("worst_loss_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc = link
            .get("total_crc_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let api_ok = link
            .get("total_api_ok")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let api_tot = link
            .get("total_api_total")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let burst = link
            .get("all_burst_ok")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let preview = link
            .get("total_preview_jpeg_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Multi-Transport Link &amp; Browser-Smoke Readiness Gate (<code>gaia.mcu-link-health-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Primary: <code>{}</code> | Worst RTT MAX: {} ({rtt_max} us) | Browser Header RTT: {} ({hdr_rtt} us) | Loss: {loss}&#8240; | CRC Errors: {crc} | API: {api_ok}/{api_tot} | Burst: {} | Preview JPEG: {}</p>",
            escape_html(tr),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(rtt_max)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(hdr_rtt)),
            if burst { "OK" } else { "FAIL" },
            escape_html(&fmt_bytes(preview))
        );
        if let Some(rows) = link.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Transport</th><th>RTT AVG / P50 / P90 / P99 / MAX (us)</th><th class=\"num\">Header RTT (us)</th><th class=\"num\">Loss (&#8240;)</th><th class=\"num\">CRC Err</th><th class=\"num\">API</th><th>Burst</th><th class=\"num\">Preview (B)</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let ttr = t.get("transport").and_then(Value::as_str).unwrap_or("-");
                let r_avg = t
                    .pointer("/rtt_us/avg_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_p50 = t
                    .pointer("/rtt_us/p50_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_p90 = t
                    .pointer("/rtt_us/p90_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_p99 = t
                    .pointer("/rtt_us/p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_max = t
                    .pointer("/rtt_us/max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let thdr = t
                    .get("browser_hdr_rtt_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tloss = t.get("loss_permille").and_then(Value::as_u64).unwrap_or(0);
                let tcrc = t.get("crc_errors").and_then(Value::as_u64).unwrap_or(0);
                let ta_ok = t.get("api_ok_count").and_then(Value::as_u64).unwrap_or(0);
                let ta_tot = t.get("api_total").and_then(Value::as_u64).unwrap_or(0);
                let tburst = t
                    .get("concurrent_burst_ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tprev = t
                    .get("preview_jpeg_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{r_avg} / {r_p50} / {r_p90} / {r_p99} / {r_max}</td><td class=\"num\">{thdr}</td><td class=\"num\">{tloss}</td><td class=\"num\">{tcrc}</td><td class=\"num\">{ta_ok}/{ta_tot}</td><td>{}</td><td class=\"num\">{tprev}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(ttr),
                    if tburst { "OK" } else { "FAIL" }
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6x) Factory Optics & AE/AWB Readiness Gate (`gaia.mcu-optics-gate` v1)
    if let Some(opt) = inputs.mcu_optics_gate {
        let ok = opt.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && opt
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let sharp = opt
            .get("floor_sharpness_p50_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let peak = opt
            .get("peak_sharpness_max_x100")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let peaked = opt
            .get("all_focus_peaked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let exp = opt
            .get("worst_exposure_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let gain = opt
            .get("worst_ae_gain_q8")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        let clip = opt
            .get("worst_highlight_clip_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let settled = opt
            .get("all_awb_settled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cct = opt
            .get("representative_cct_kelvin")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Factory Optics &amp; AE/AWB Readiness Gate (<code>gaia.mcu-optics-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Focus P50 Floor: {} (Peak MAX {}, peaked={}) | AE Worst Exposure: {exp} us, Gain: {}, Highlight Clip: {} | AWB Settled: {}, CCT: {cct} K</p>",
            escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(sharp)),
            escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(peak)),
            if peaked { "yes" } else { "no" },
            escape_html(&crate::mcu_optics_gate::fmt_gain_q8_2dp(gain)),
            escape_html(&crate::mcu_optics_gate::fmt_permille_1dp(clip)),
            if settled { "yes" } else { "no" }
        );
        if let Some(rows) = opt.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Sharpness P50 / P90 / MAX</th><th>Peaked</th><th class=\"num\">Exposure (us)</th><th>AE Gain</th><th class=\"num\">Flicker</th><th>Blur Cap</th><th class=\"num\">Clip</th><th>AWB Gains (Q8)</th><th class=\"num\">CCT (K)</th><th>Settled</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let sp50 = t
                    .pointer("/focus/sharpness/p50_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sp90 = t
                    .pointer("/focus/sharpness/p90_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let smax = t
                    .pointer("/focus/sharpness/max_x100")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tpeak = t
                    .pointer("/focus/peaked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let texp = t
                    .pointer("/ae/exposure_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tgain = t
                    .pointer("/ae/gain_q8")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u16;
                let thz = t
                    .pointer("/ae/anti_flicker_hz")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tblur = t
                    .pointer("/ae/motion_blur_capped")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tclip = t
                    .pointer("/ae/clipped_highlight_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let gr = t
                    .pointer("/awb/gains_q8/0")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let gg = t
                    .pointer("/awb/gains_q8/1")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let gb = t
                    .pointer("/awb/gains_q8/2")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tcct = t
                    .pointer("/awb/cct_kelvin_est")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tset = t
                    .pointer("/awb/settled")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td>{} / {} / {}</td><td>{}</td><td class=\"num\">{texp}</td><td>{}</td><td class=\"num\">{thz} Hz</td><td>{}</td><td class=\"num\">{}</td><td><code>[{gr},{gg},{gb}]</code></td><td class=\"num\">{tcct}</td><td>{}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(sp50)),
                    escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(sp90)),
                    escape_html(&crate::mcu_optics_gate::fmt_x100_2dp(smax)),
                    if tpeak { "yes" } else { "no" },
                    escape_html(&crate::mcu_optics_gate::fmt_gain_q8_2dp(tgain)),
                    if tblur { "yes" } else { "no" },
                    escape_html(&crate::mcu_optics_gate::fmt_permille_1dp(tclip)),
                    if tset { "yes" } else { "no" }
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6y) Multi-MCU Fleet Clock-Discipline & Synchronized Trigger Gate (gaia.mcu-clock-sync-gate v1)
    if let Some(clk) = inputs.mcu_clock_sync_gate {
        let ok = clk.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && clk
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let locked = clk
            .get("all_locked")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let res_p99 = clk
            .get("worst_residual_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let res_max = clk
            .get("worst_residual_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rtt_p99 = clk
            .get("worst_rtt_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rtt_max = clk
            .get("worst_rtt_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let drift_q8 = clk
            .get("worst_abs_drift_ppm_q8")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skew_max = clk
            .get("worst_trigger_skew_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let armed = clk
            .get("total_triggers_armed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let missed = clk
            .get("total_triggers_missed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Multi-MCU Fleet Clock-Discipline &amp; Synchronized Trigger Gate (<code>gaia.mcu-clock-sync-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">All Locked: {} | Residual P99/MAX: {res_p99} / {res_max} us | RTT P99/MAX: {rtt_p99} / {rtt_max} us | Worst |Drift|: {} | Trigger Skew MAX: {skew_max} us | Triggers Missed/Armed: {missed}/{armed}</p>",
            if locked { "yes" } else { "no" },
            escape_html(&crate::mcu_clock_sync_gate::fmt_abs_ppm_q8_1dp(drift_q8))
        );
        if let Some(rows) = clk.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Lock State</th><th>Residual P50 / P99 / MAX (us)</th><th>RTT P99 / MAX (us)</th><th>Drift</th><th class=\"num\">Trigger Skew (us)</th><th class=\"num\">Missed / Armed</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let state = t.get("lock_state").and_then(Value::as_str).unwrap_or("-");
                let rp50 = t
                    .pointer("/residual_us/p50_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rp99 = t
                    .pointer("/residual_us/p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rmax = t
                    .pointer("/residual_us/max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp99 = t
                    .pointer("/rtt_us/p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmax = t
                    .pointer("/rtt_us/max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let drift = t.get("drift_ppm_q8").and_then(Value::as_i64).unwrap_or(0);
                let tskew = t
                    .get("trigger_skew_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tarmed = t.get("triggers_armed").and_then(Value::as_u64).unwrap_or(0);
                let tmissed = t
                    .get("triggers_missed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{rp50} / {rp99} / {rmax}</td><td>{tp99} / {tmax}</td><td>{}</td><td class=\"num\">{tskew}</td><td class=\"num\">{tmissed} / {tarmed}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(state),
                    escape_html(&crate::mcu_clock_sync_gate::fmt_drift_ppm_q8_1dp(drift))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6z) VSYNC Frame-Budget & Fault-Free Camera Readiness Gate (gaia.mcu-frame-budget-gate v1)
    if let Some(fb) = inputs.mcu_frame_budget_gate {
        let ok = fb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let healthy = fb
            .get("all_camera_healthy")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let tot_p99 = fb
            .get("worst_total_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tot_max = fb
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let det_max = fb
            .get("worst_detect_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr_pm = fb
            .get("worst_overrun_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let frames = fb.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
        let ovr = fb
            .get("total_deadline_overruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let shed_d = fb
            .get("total_shed_discovery")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let shed_e = fb
            .get("total_shed_encode")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let amask = fb
            .get("union_active_fault_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        let smask = fb
            .get("union_sticky_fault_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u16;
        let recov = fb
            .get("total_recovery_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>VSYNC Frame-Budget &amp; Fault-Free Camera Readiness Gate (<code>gaia.mcu-frame-budget-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">All Camera Healthy: {} | Total P99/MAX: {tot_p99} / {tot_max} us | Detect MAX: {det_max} us | Overruns: {ovr}/{frames} ({}) | Shed (Disc/Enc): {shed_d}/{shed_e} | Fault Masks (Active/Sticky): <code>{}</code> / <code>{}</code> | Recoveries: {recov}</p>",
            if healthy { "yes" } else { "no" },
            escape_html(&crate::mcu_frame_budget_gate::fmt_overrun_permille_1dp(
                ovr_pm
            )),
            escape_html(&crate::mcu_frame_budget_gate::fmt_fault_mask_hex(amask)),
            escape_html(&crate::mcu_frame_budget_gate::fmt_fault_mask_hex(smask))
        );
        if let Some(rows) = fb.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">Period (us)</th><th>Total P50 / P99 / MAX (us)</th><th>Detect P99 / MAX (us)</th><th class=\"num\">Overruns</th><th class=\"num\">Shed (D/E)</th><th>Camera State</th><th>Active / Sticky</th><th class=\"num\">Recov</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let per = t
                    .get("target_period_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp50 = t
                    .pointer("/total_us/p50_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp99 = t
                    .pointer("/total_us/p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmax = t
                    .pointer("/total_us/max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dp99 = t
                    .pointer("/detect_us/p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dmax = t
                    .pointer("/detect_us/max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tovr = t
                    .get("deadline_overruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tfrm = t.get("frames_total").and_then(Value::as_u64).unwrap_or(0);
                let tpm = t
                    .get("overrun_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsd = t
                    .get("shed_discovery_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tse = t
                    .get("shed_encode_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cstate = t
                    .get("camera_fault_state")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let tam = t
                    .get("active_fault_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u16;
                let tsm = t
                    .get("sticky_fault_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u16;
                let trec = t
                    .get("recovery_attempts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td class=\"num\">{per}</td><td>{tp50} / {tp99} / {tmax}</td><td>{dp99} / {dmax}</td><td class=\"num\">{tovr}/{tfrm} ({})</td><td class=\"num\">{tsd}/{tse}</td><td><code>{}</code></td><td><code>{}</code> / <code>{}</code></td><td class=\"num\">{trec}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(&crate::mcu_frame_budget_gate::fmt_overrun_permille_1dp(tpm)),
                    escape_html(cstate),
                    escape_html(&crate::mcu_frame_budget_gate::fmt_fault_mask_hex(tam)),
                    escape_html(&crate::mcu_frame_budget_gate::fmt_fault_mask_hex(tsm))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6aa) Canary-to-Fleet A/B OTA Rollout Readiness Gate (gaia.mcu-ota-rollout-gate v1)
    if let Some(ota) = inputs.mcu_ota_rollout_gate {
        let ok = ota.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ota
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let phase = ota
            .get("primary_phase")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let conf = ota
            .get("confirmed_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tot = ota.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let rb = ota
            .get("rollback_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let boot = ota
            .get("worst_boot_attempt")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let up = ota
            .get("floor_uptime_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ticks = ota
            .get("floor_healthy_ticks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Canary-to-Fleet A/B OTA Rollout Readiness Gate (<code>gaia.mcu-ota-rollout-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Phase: <code>{}</code> | Confirmed: {conf}/{tot} | Rollbacks: {rb} | Worst Boot Attempt: #{boot} | Floor Uptime: {up} ms | Floor Healthy Ticks: {ticks}</p>",
            escape_html(phase)
        );
        if let Some(rows) = ota.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Phase</th><th>Slot State</th><th class=\"num\">Boot</th><th class=\"num\">Uptime (ms)</th><th class=\"num\">Healthy Ticks</th><th>Rollback Reason</th><th>Staged CRC-32C</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let tphase = t.get("phase").and_then(Value::as_str).unwrap_or("-");
                let sstate = t.get("slot_state").and_then(Value::as_str).unwrap_or("-");
                let tboot = t.get("boot_attempt").and_then(Value::as_u64).unwrap_or(0);
                let tmaxb = t
                    .get("max_trial_boots")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tup = t.get("uptime_ms").and_then(Value::as_u64).unwrap_or(0);
                let trequp = t
                    .get("required_uptime_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tticks = t.get("healthy_ticks").and_then(Value::as_u64).unwrap_or(0);
                let treqt = t
                    .get("required_healthy_ticks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rreason = t
                    .get("rollback_reason")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let crc = t
                    .get("staged_image_crc32c")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{tboot}/{tmaxb}</td><td class=\"num\">{tup}/{trequp}</td><td class=\"num\">{tticks}/{treqt}</td><td><code>{}</code></td><td><code>{}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tphase),
                    escape_html(sstate),
                    escape_html(rreason),
                    escape_html(crc)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ab) Multi-Task Cooperative Watchdog & Soak Readiness Gate (gaia.mcu-watchdog-gate v1)
    if let Some(wdt) = inputs.mcu_watchdog_gate {
        let ok = wdt.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && wdt
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tasks = wdt.get("total_tasks").and_then(Value::as_u64).unwrap_or(0);
        let crit = wdt
            .get("total_critical_tasks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let starve = wdt
            .get("total_starvation_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let hung = wdt
            .get("union_hung_critical_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32;
        let util = wdt
            .get("worst_critical_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = wdt
            .get("worst_critical_gap_p99_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let gmax = wdt
            .get("worst_critical_gap_max_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let soak = wdt
            .get("floor_soak_duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let overdue = wdt
            .get("total_overdue_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Multi-Task Cooperative Watchdog &amp; Soak Readiness Gate (<code>gaia.mcu-watchdog-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Tasks: {tasks} ({crit} critical) | Worst Critical Util: {} | Gap P99/MAX: {p99}/{gmax} ms | Starvations: {starve} | Hung Mask: <code>{}</code> | Floor Soak: {soak} ms | Overdue: {overdue}</p>",
            escape_html(&crate::mcu_watchdog_gate::fmt_watchdog_utilization_1dp(
                util
            )),
            escape_html(&crate::mcu_watchdog_gate::fmt_hung_mask_hex(hung))
        );
        if let Some(rows) = wdt.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Task</th><th>Critical</th><th class=\"num\">Timeout (ms)</th><th class=\"num\">Gap AVG/P50/P90/P99/MAX (ms)</th><th class=\"num\">Util</th><th class=\"num\">Overdue</th><th class=\"num\">Soak (ms)</th><th class=\"num\">Starve</th><th>Hung Mask</th><th>Status</th></tr></thead><tbody>\n");
            for tgt in rows {
                let lbl = tgt.get("label").and_then(Value::as_str).unwrap_or("-");
                let tsoak = tgt
                    .get("soak_duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tstarve = tgt
                    .get("wdt_starvation_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let thung = tgt
                    .get("hung_critical_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let tpass = tgt.get("passed").and_then(Value::as_bool).unwrap_or(false);
                if let Some(trows) = tgt.get("tasks").and_then(Value::as_array) {
                    for t in trows {
                        let tname = t.get("name").and_then(Value::as_str).unwrap_or("-");
                        let is_crit = t.get("critical").and_then(Value::as_bool).unwrap_or(false);
                        let tout = t.get("timeout_ms").and_then(Value::as_u64).unwrap_or(0);
                        let gap = t.get("heartbeat_gap_ms");
                        let gavg = gap
                            .and_then(|g| g.get("avg_ms"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let gp50 = gap
                            .and_then(|g| g.get("p50_ms"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let gp90 = gap
                            .and_then(|g| g.get("p90_ms"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let gp99 = gap
                            .and_then(|g| g.get("p99_ms"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let gmx = gap
                            .and_then(|g| g.get("max_ms"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let tutil = t
                            .get("utilization_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let tovr = t.get("overdue_count").and_then(Value::as_u64).unwrap_or(0);
                        let task_ok =
                            tpass && t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                        let (rcls, rtxt) = if task_ok {
                            ("pass", "PASS")
                        } else {
                            ("fail", "FAIL")
                        };
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td class=\"num\">{tout}</td><td class=\"num\">{gavg}/{gp50}/{gp90}/{gp99}/{gmx}</td><td class=\"num\">{}</td><td class=\"num\">{tovr}</td><td class=\"num\">{tsoak}</td><td class=\"num\">{tstarve}</td><td><code>{}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                            escape_html(lbl),
                            escape_html(tname),
                            if is_crit { "yes" } else { "no" },
                            escape_html(&crate::mcu_watchdog_gate::fmt_watchdog_utilization_1dp(
                                tutil
                            )),
                            escape_html(&crate::mcu_watchdog_gate::fmt_hung_mask_hex(thung))
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ac) SoC Thermal & Power-Envelope Readiness Gate (gaia.mcu-thermal-power-gate v1)
    if let Some(thm) = inputs.mcu_thermal_power_gate {
        let ok = thm.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && thm
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let zone = thm.get("worst_zone").and_then(Value::as_str).unwrap_or("-");
        let tp99 = thm
            .get("worst_temp_p99_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let tmax = thm
            .get("worst_temp_max_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let rise = thm
            .get("worst_thermal_rise_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let pp99 = thm
            .get("worst_power_p99_mw")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pmax = thm
            .get("worst_power_max_mw")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thr = thm
            .get("worst_throttle_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = thm
            .get("total_critical_entries")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let soak = thm
            .get("floor_soak_duration_ms")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>SoC Thermal &amp; Power-Envelope Readiness Gate (<code>gaia.mcu-thermal-power-gate</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Worst Zone: <code>{}</code> | Temp P99/MAX: {}/{} (Rise {}) | Power P99/MAX: {pp99}/{pmax} mW | Throttle: {} | Critical Entries: {crit} | Floor Soak: {soak} ms</p>",
            escape_html(zone),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tp99)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(rise)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_throttle_permille_1dp(
                thr
            ))
        );
        if let Some(rows) = thm.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Zone</th><th class=\"num\">Temp AVG/P50/P90/P99/MAX</th><th class=\"num\">Ambient</th><th class=\"num\">Rise</th><th class=\"num\">Power AVG/P50/P90/P99/MAX (mW)</th><th class=\"num\">Throttle</th><th class=\"num\">Critical</th><th class=\"num\">Soak (ms)</th><th>Status</th></tr></thead><tbody>\n");
            for t in rows {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let tzone = t.get("zone").and_then(Value::as_str).unwrap_or("-");
                let tc = t.get("temp_c_x10");
                let tavg = tc
                    .and_then(|v| v.get("avg"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let tp50 = tc
                    .and_then(|v| v.get("p50"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let tp90 = tc
                    .and_then(|v| v.get("p90"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let tp99r = tc
                    .and_then(|v| v.get("p99"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let tmaxr = tc
                    .and_then(|v| v.get("max"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let amb = t.get("ambient_c_x10").and_then(Value::as_i64).unwrap_or(0);
                let trise = t
                    .get("thermal_rise_c_x10")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let pw = t.get("power_mw");
                let pavg = pw
                    .and_then(|v| v.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pp50 = pw
                    .and_then(|v| v.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pp90 = pw
                    .and_then(|v| v.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pp99r = pw
                    .and_then(|v| v.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let pmaxr = pw
                    .and_then(|v| v.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tthr = t
                    .get("throttle_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tms = t
                    .get("time_in_throttle_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tcrit = t
                    .get("critical_entries")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsoak = t
                    .get("soak_duration_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (rcls, rtxt) = if tp {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}/{}/{}/{}/{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{pavg}/{pp50}/{pp90}/{pp99r}/{pmaxr}</td><td class=\"num\">{} ({tms}ms)</td><td class=\"num\">{tcrit}</td><td class=\"num\">{tsoak}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tzone),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tavg)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tp50)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tp90)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tp99r)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmaxr)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(amb)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(trise)),
                    escape_html(&crate::mcu_thermal_power_gate::fmt_throttle_permille_1dp(
                        tthr
                    ))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ad) Retention-RAM / NVRAM Crash & Event Ring Readiness Gate (gaia.mcu-nvram-health-gate v1)
    if let Some(nv) = inputs.mcu_nvram_health_gate {
        let ok = nv.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && nv.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let passed_t = nv
            .get("passed_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_t = nv.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let valid = nv
            .get("total_valid_records")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cap = nv
            .get("total_slot_capacity")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let occ = nv
            .get("worst_occupancy_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let corrupt = nv
            .get("total_corrupt_discarded")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wraps = nv.get("total_wraps").and_then(Value::as_u64).unwrap_or(0);
        let wdt = nv
            .get("total_wdt_starve_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cam = nv
            .get("total_camera_fault_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = nv
            .get("total_thermal_critical_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = nv
            .get("total_ota_rollback_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fo = nv
            .get("total_link_failover_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Retention-RAM / NVRAM Crash &amp; Event Ring Readiness Gate (<code>gaia.mcu-nvram-health-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Targets: <code>{passed_t}/{total_t}</code> &middot; Slots: <code>{valid}/{cap}</code> (worst occ <code>{}</code>) &middot; Corrupt: <code>{corrupt}</code> &middot; Wraps: <code>{wraps}</code> &middot; WDT: <code>{wdt}</code> &middot; CamFault: <code>{cam}</code> &middot; ThermCrit: <code>{crit}</code> &middot; OtaRb: <code>{rb}</code> &middot; Failover: <code>{fo}</code></p>",
            escape_html(&crate::mcu_nvram_health_gate::fmt_occupancy_permille_1dp(
                occ
            ))
        );
        if let Some(targets) = nv.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Valid / Cap</th><th>Occ</th><th>Corrupt</th><th>Wraps</th><th>Boot</th><th>WDT</th><th>CamFault</th><th>ThermCrit</th><th>OtaRb</th><th>Failover</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("-");
                let rcap = row
                    .get("slot_capacity")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rval = row
                    .get("valid_records")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rocc = row
                    .get("occupancy_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rcor = row
                    .get("corrupt_discarded")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rwr = row.get("wraps").and_then(Value::as_u64).unwrap_or(0);
                let rbt = row.get("boot_events").and_then(Value::as_u64).unwrap_or(0);
                let rwdt = row
                    .get("wdt_starve_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rcam = row
                    .get("camera_fault_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rth = row
                    .get("thermal_critical_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rrb = row
                    .get("ota_rollback_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rfo = row
                    .get("link_failover_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{rval}/{rcap}</code></td><td><code>{}</code></td><td><code>{rcor}</code></td><td><code>{rwr}</code></td><td><code>{rbt}</code></td><td><code>{rwdt}</code></td><td><code>{rcam}</code></td><td><code>{rth}</code></td><td><code>{rrb}</code></td><td><code>{rfo}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(&crate::mcu_nvram_health_gate::fmt_occupancy_permille_1dp(
                        rocc
                    ))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ae) Active Diagnostic Alert Readiness Gate (gaia.mcu-alert-gate v1)
    if let Some(al) = inputs.mcu_alert_gate {
        let ok = al.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && al.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let passed_t = al
            .get("passed_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_t = al.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let healthy_t = al
            .get("healthy_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sev = al
            .get("worst_severity")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let mask = al
            .get("combined_alert_bitmask")
            .and_then(Value::as_u64)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0);
        let fatal = al
            .get("total_fatal_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = al
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn = al
            .get("total_warning_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active_n = al
            .get("total_active_alerts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Active Diagnostic Alert Readiness Gate (<code>gaia.mcu-alert-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Targets: <code>{passed_t}/{total_t}</code> (healthy <code>{healthy_t}/{total_t}</code>) &middot; Severity: <code>{}</code> &middot; Mask: <code>{}</code> &middot; Fatal: <code>{fatal}</code> &middot; Critical: <code>{crit}</code> &middot; Warning: <code>{warn}</code> &middot; Active: <code>{active_n}</code></p>",
            escape_html(sev),
            escape_html(&crate::mcu_alert_gate::fmt_alert_mask_hex(mask))
        );
        if let Some(targets) = al.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Severity</th><th>Mask</th><th>Fatal</th><th>Critical</th><th>Warning</th><th>Healthy</th><th>Active</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("-");
                let rsev = row
                    .get("highest_severity")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let rmask = row
                    .get("alert_bitmask")
                    .and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
                let rf = row.get("fatal_count").and_then(Value::as_u64).unwrap_or(0);
                let rc = row
                    .get("critical_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rw = row
                    .get("warning_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rhlth = row
                    .get("healthy_for_production")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let ract = row
                    .get("alerts")
                    .and_then(Value::as_array)
                    .map_or(0, Vec::len);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{rf}</code></td><td><code>{rc}</code></td><td><code>{rw}</code></td><td><code>{rhlth}</code></td><td><code>{ract}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rsev),
                    escape_html(&crate::mcu_alert_gate::fmt_alert_mask_hex(rmask))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6af) Factory Camera Calibration Coverage & Reprojection Readiness Gate (gaia.mcu-calib-session-gate v1)
    if let Some(cs) = inputs.mcu_calib_session_gate {
        let ok = cs.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && cs.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let passed_t = cs
            .get("passed_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let total_t = cs.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let conv_t = cs
            .get("converged_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cells = cs
            .get("floor_cells_covered")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let shots = cs
            .get("floor_shots_accepted")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rms = cs
            .get("worst_reprojection_rms_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = cs
            .get("worst_reprojection_max_mpx")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sm = cs
            .get("common_scale_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tm = cs
            .get("common_tilt_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Factory Camera Calibration Coverage &amp; Reprojection Readiness Gate (<code>gaia.mcu-calib-session-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Targets: <code>{passed_t}/{total_t}</code> (converged <code>{conv_t}/{total_t}</code>) &middot; Cells: <code>{cells}/48</code> &middot; Shots: <code>{shots}</code> &middot; Scale: <code>0x{sm:x}</code> &middot; Tilt: <code>0x{tm:x}</code> &middot; RMS: <code>{}</code> &middot; MAX: <code>{}</code></p>",
            escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rms)),
            escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(max))
        );
        if let Some(targets) = cs.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Cells</th><th>Shots</th><th>Scale</th><th>Tilt</th><th>RMS</th><th>MAX</th><th>fx / fy</th><th>k1 / k2</th><th>Conv</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("-");
                let rcells = row
                    .get("cells_covered")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rshots = row
                    .get("shots_accepted")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rsm = row.get("scale_mask").and_then(Value::as_u64).unwrap_or(0);
                let rtm = row.get("tilt_mask").and_then(Value::as_u64).unwrap_or(0);
                let rrms = row
                    .get("reprojection_rms_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rmax = row
                    .get("reprojection_max_mpx")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rfx = row.get("fx_x10").and_then(Value::as_u64).unwrap_or(0);
                let rfy = row.get("fy_x10").and_then(Value::as_u64).unwrap_or(0);
                let rk1 = row.get("k1_x10000").and_then(Value::as_i64).unwrap_or(0);
                let rk2 = row.get("k2_x10000").and_then(Value::as_i64).unwrap_or(0);
                let rconv = row
                    .get("converged")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{rcells}/48</code></td><td><code>{rshots}</code></td><td><code>0x{rsm:x}</code></td><td><code>0x{rtm:x}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{} / {}</code></td><td><code>{} / {}</code></td><td><code>{rconv}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rrms)),
                    escape_html(&crate::mcu_calib_session_gate::fmt_reproj_mpx_3dp(rmax)),
                    escape_html(&crate::mcu_calib_session_gate::fmt_focal_x10_1dp(rfx)),
                    escape_html(&crate::mcu_calib_session_gate::fmt_focal_x10_1dp(rfy)),
                    escape_html(&crate::mcu_calib_session_gate::fmt_dist_x10000_4dp(rk1)),
                    escape_html(&crate::mcu_calib_session_gate::fmt_dist_x10000_4dp(rk2))
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ag) Multi-Rail Power, Brownout & PoE Budget Readiness Gate
    if let Some(pr) = inputs.mcu_power_rails_gate {
        let ok = pr.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && pr.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tcount = pr.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let rcount = pr.get("total_rails").and_then(Value::as_u64).unwrap_or(0);
        let faulted = pr
            .get("total_faulted_rails")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let pwr = pr
            .get("worst_total_power_mw")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let util = pr
            .get("worst_poe_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = pr
            .get("combined_faulted_rail_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bo = pr
            .get("total_brownout_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let health = pr
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("nominal");
        out.push_str("<section class=\"card\">\n<h2>Multi-Rail Power, Brownout &amp; PoE Budget Readiness Gate (<code>gaia.mcu-power-rails-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> &nbsp; Targets: <code>{tcount}</code> &nbsp; Rails: <code>{rcount}</code> &nbsp; Faulted: <code>{faulted}</code> &nbsp; Worst Power: <code>{pwr} mW</code> &nbsp; PoE Util: <code>{}</code> &nbsp; Fault Mask: <code>{}</code> &nbsp; Brownouts: <code>{bo}</code> &nbsp; Health: <code>{}</code></p>",
            escape_html(&crate::mcu_power_rails_gate::fmt_poe_permille_1dp(util)),
            escape_html(&crate::mcu_power_rails_gate::fmt_rail_mask_hex(mask)),
            escape_html(health)
        );
        if let Some(targets) = pr.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Rail</th><th class=\"num\">Nom (mV)</th><th class=\"num\">Lowest / Peak (mV)</th><th class=\"num\">Floor / Ceil (mV)</th><th class=\"num\">Power P50 / P99 / MAX (mW)</th><th class=\"num\">PoE Util</th><th>Health</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let rutil = row
                    .get("poe_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let util_s = crate::mcu_power_rails_gate::fmt_poe_permille_1dp(rutil);
                if let Some(rails) = row.get("rails").and_then(Value::as_array) {
                    for rail in rails {
                        let rname = rail.get("name").and_then(Value::as_str).unwrap_or("?");
                        let nom = rail.get("nominal_mv").and_then(Value::as_u64).unwrap_or(0);
                        let low = rail.get("lowest_mv").and_then(Value::as_u64).unwrap_or(0);
                        let peak = rail.get("peak_mv").and_then(Value::as_u64).unwrap_or(0);
                        let floor = rail
                            .get("undervolt_floor_mv")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let ceil = rail
                            .get("overvolt_ceiling_mv")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let pw = rail.get("power_mw");
                        let p50 = pw
                            .and_then(|w| w.get("p50"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let p99 = pw
                            .and_then(|w| w.get("p99"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let pmax = pw
                            .and_then(|w| w.get("max"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let rhealth = rail
                            .get("health")
                            .and_then(Value::as_str)
                            .unwrap_or("nominal");
                        let rok = rail.get("passed").and_then(Value::as_bool).unwrap_or(false)
                            && row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                        let rcls = if rok { "pass" } else { "fail" };
                        let rtxt = if rok { "PASS" } else { "FAIL" };
                        let bounds = match (floor, ceil) {
                            (0, 0) => "- / -".to_string(),
                            (f, 0) => format!("{f} / -"),
                            (0, c) => format!("- / {c}"),
                            (f, c) => format!("{f} / {c}"),
                        };
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{nom}</td><td class=\"num\">{low} / {peak}</td><td class=\"num\">{}</td><td class=\"num\">{p50} / {p99} / {pmax}</td><td class=\"num\"><code>{}</code></td><td><code>{}</code></td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                            escape_html(label),
                            escape_html(rname),
                            escape_html(&bounds),
                            escape_html(&util_s),
                            escape_html(rhealth)
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ah) Multi-MCU Fleet Peer Health, Coordinator & RTT Gate
    if let Some(fp) = inputs.mcu_fleet_peers_gate {
        let ok = fp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tcount = fp.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let online = fp
            .get("floor_online_peers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fp
            .get("total_degraded_peers")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let evict = fp
            .get("total_stale_evicted")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let coords = fp
            .get("coordinators_present")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rtt_p99 = fp
            .get("worst_rtt_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rtt_max = fp
            .get("worst_rtt_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tmax = fp
            .get("worst_temp_max_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Multi-MCU Fleet Peer Health, Coordinator &amp; RTT Gate (<code>gaia.mcu-fleet-peers-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> &nbsp; Fleets: <code>{tcount}</code> &nbsp; Floor Online: <code>{online}</code> &nbsp; Degraded: <code>{deg}</code> &nbsp; Evicted: <code>{evict}</code> &nbsp; Coordinators: <code>{coords}/{tcount}</code> &nbsp; Worst RTT P99 / MAX: <code>{} / {}</code> &nbsp; Max Temp: <code>{}</code></p>",
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(rtt_p99)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(rtt_max)),
            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(tmax))
        );
        if let Some(targets) = fp.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Fleet</th><th class=\"num\">Peer ID</th><th>Tag</th><th>IPv4</th><th>Transport</th><th>Role</th><th>Alerts</th><th class=\"num\">Temp</th><th class=\"num\">FPS</th><th class=\"num\">RTT (us)</th><th>Stale</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                if let Some(peers) = row.get("peers").and_then(Value::as_array) {
                    for peer in peers {
                        let pid = peer.get("peer_id").and_then(Value::as_u64).unwrap_or(0);
                        let tag = peer.get("name_tag").and_then(Value::as_str).unwrap_or("?");
                        let ipv4 = peer.get("ipv4").and_then(Value::as_str).unwrap_or("?");
                        let tr = peer.get("transport").and_then(Value::as_str).unwrap_or("?");
                        let role = peer.get("role").and_then(Value::as_str).unwrap_or("?");
                        let mask = peer
                            .get("alert_bitmask")
                            .and_then(Value::as_u64)
                            .and_then(|n| u32::try_from(n).ok())
                            .unwrap_or(0);
                        let sev = peer
                            .get("highest_severity")
                            .and_then(Value::as_str)
                            .unwrap_or("none");
                        let temp = peer.get("temp_c_x10").and_then(Value::as_i64).unwrap_or(0);
                        let fps = peer.get("fps_x10").and_then(Value::as_u64).unwrap_or(0);
                        let rtt = peer.get("rtt_us").and_then(Value::as_u64).unwrap_or(0);
                        let stale = peer.get("stale").and_then(Value::as_bool).unwrap_or(false);
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td class=\"num\">{pid}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code> ({})</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{rtt}</td><td><code>{stale}</code></td></tr>",
                            escape_html(label),
                            escape_html(tag),
                            escape_html(ipv4),
                            escape_html(tr),
                            escape_html(role),
                            escape_html(&crate::mcu_alert_gate::fmt_alert_mask_hex(mask)),
                            escape_html(sev),
                            escape_html(&crate::mcu_thermal_power_gate::fmt_temp_c_x10_1dp(temp)),
                            escape_html(&crate::mcu_fleet_peers_gate::fmt_fps_x10_1dp(fps))
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ai) Multi-Stage Pipeline Latency Profiler & Spike Attribution Gate
    if let Some(sp) = inputs.mcu_stage_profiler_gate {
        let ok = sp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && sp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tcount = sp.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let p99 = sp
            .get("worst_total_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = sp
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lt_max = sp
            .get("worst_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spikes = sp
            .get("total_spike_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let unacc = sp
            .get("worst_unaccounted_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dom = sp
            .get("worst_dominant_stage")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let dom_us = sp
            .get("worst_dominant_stage_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dom_share = sp
            .get("worst_dominant_share_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Multi-Stage Pipeline Latency Profiler &amp; Spike Attribution Gate (<code>gaia.mcu-stage-profiler-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> &nbsp; Targets: <code>{tcount}</code> &nbsp; Worst P99 / MAX / Lifetime MAX: <code>{} / {} / {}</code> &nbsp; Worst-Frame Dominant Stage: <code>{}</code> (<code>{}</code>, {}) &nbsp; Spikes: <code>{spikes}</code> &nbsp; Unaccounted: <code>{}</code></p>",
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(p99)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(max)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(lt_max)),
            escape_html(dom),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(dom_us)),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                dom_share
            )),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(unacc))
        );
        if let Some(targets) = sp.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">Total AVG / P50 / P90 / P99 / MAX (us)</th><th class=\"num\">Lifetime MAX</th><th class=\"num\">Spikes (Thresh)</th><th>Worst Frame</th><th>Dominant Stage</th><th class=\"num\">Unaccounted (us)</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let tot = row.get("total");
                let avg = tot
                    .and_then(|t| t.get("avg_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rp50 = tot
                    .and_then(|t| t.get("p50_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rp90 = tot
                    .and_then(|t| t.get("p90_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rp99 = tot
                    .and_then(|t| t.get("p99_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rmax = tot
                    .and_then(|t| t.get("max_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rlt = tot
                    .and_then(|t| t.get("lifetime_max_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(rmax);
                let rspikes = row.get("spike_count").and_then(Value::as_u64).unwrap_or(0);
                let rthresh = row
                    .get("spike_threshold_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let wf = row.get("worst_frame");
                let wf_idx = wf
                    .and_then(|w| w.get("frame_idx"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let wf_tot = wf
                    .and_then(|w| w.get("total_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rdom = wf
                    .and_then(|w| w.get("dominant_stage"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("none");
                let rdom_us = wf
                    .and_then(|w| w.get("dominant_stage_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rdom_share = wf
                    .and_then(|w| w.get("dominant_share_permille"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let runacc = wf
                    .and_then(|w| w.get("unaccounted_us"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td class=\"num\">{avg} / {rp50} / {rp90} / {rp99} / {rmax}</td><td class=\"num\">{rlt}</td><td class=\"num\">{rspikes} ({rthresh} us)</td><td>#{wf_idx} ({wf_tot} us)</td><td><code>{}</code> ({rdom_us} us, {})</td><td class=\"num\">{runacc}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rdom),
                    escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                        rdom_share
                    ))
                );
            }
            out.push_str("</tbody></table>\n");

            out.push_str("<table><thead><tr><th>Target</th><th>Stage</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">Lifetime MAX (us)</th><th class=\"num\">Worst Frame (us)</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let mut wf_by_tag: BTreeMap<&str, u64> = BTreeMap::new();
                if let Some(wf_stages) = row
                    .get("worst_frame")
                    .and_then(|w| w.get("stage_us"))
                    .and_then(Value::as_array)
                {
                    for s in wf_stages {
                        if let Some(tag) = s.get("tag").and_then(Value::as_str) {
                            wf_by_tag.insert(tag, s.get("us").and_then(Value::as_u64).unwrap_or(0));
                        }
                    }
                }
                if let Some(stages) = row.get("stages").and_then(Value::as_array) {
                    for st in stages {
                        let tag = st.get("tag").and_then(Value::as_str).unwrap_or("?");
                        let savg = st.get("avg_us").and_then(Value::as_u64).unwrap_or(0);
                        let sp50 = st.get("p50_us").and_then(Value::as_u64).unwrap_or(0);
                        let sp90 = st.get("p90_us").and_then(Value::as_u64).unwrap_or(0);
                        let sp99 = st.get("p99_us").and_then(Value::as_u64).unwrap_or(0);
                        let smax = st.get("max_us").and_then(Value::as_u64).unwrap_or(0);
                        let slt = st
                            .get("lifetime_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(smax);
                        let swf = wf_by_tag.get(tag).copied().unwrap_or(0);
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{savg}</td><td class=\"num\">{sp50}</td><td class=\"num\">{sp90}</td><td class=\"num\">{sp99}</td><td class=\"num\">{smax}</td><td class=\"num\">{slt}</td><td class=\"num\">{swf}</td></tr>",
                            escape_html(label),
                            escape_html(tag)
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6aj) Camera/Display Frame Pacer Discipline & VSYNC Slip Gate
    if let Some(fp) = inputs.mcu_frame_pacer_gate {
        let ok = fp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fp.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tcount = fp.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let verdict = fp
            .get("worst_pacing_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let pm = fp
            .get("floor_on_time_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sev = fp
            .get("total_severe_slip_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = fp
            .get("total_vsync_timeout_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = fp
            .get("total_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fp_p99 = fp
            .get("worst_frame_period_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fp_max = fp
            .get("worst_frame_period_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cw_max = fp
            .get("worst_capture_wait_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dv_max = fp
            .get("worst_display_vsync_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>Camera/Display Frame Pacer Discipline &amp; VSYNC Slip Gate (<code>gaia.mcu-frame-pacer-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> &nbsp; Targets: <code>{tcount}</code> &nbsp; Verdict: <code>{}</code> &nbsp; On-Time Floor: <code>{}</code> &nbsp; Frame Period P99 / MAX: <code>{} / {}</code> &nbsp; Capture Wait MAX: <code>{}</code> &nbsp; Display VSYNC MAX: <code>{}</code> &nbsp; Severe Slips: <code>{sev}</code> &nbsp; Timeouts: <code>{to}</code> &nbsp; Underruns: <code>{ur}</code></p>",
            escape_html(verdict),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(pm)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(fp_p99)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(fp_max)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(cw_max)),
            escape_html(&crate::mcu_link_health_gate::fmt_rtt_compact(dv_max))
        );
        if let Some(targets) = fp.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Verdict</th><th class=\"num\">Nominal (us)</th><th class=\"num\">On-Time</th><th>Buckets (OT / Jit / 1x / 2x / Sev)</th><th class=\"num\">Timeouts / Underruns</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let rv = row
                    .get("pacing_verdict")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let nom = row
                    .get("nominal_period_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rpm = row
                    .get("on_time_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ot = row
                    .get("on_time_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let jit = row
                    .get("jitter_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s1 = row
                    .get("single_slip_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s2 = row
                    .get("double_slip_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s3 = row
                    .get("severe_slip_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rto = row
                    .get("vsync_timeout_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rur = row
                    .get("underrun_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{nom}</td><td class=\"num\">{}</td><td>{ot} / {jit} / {s1} / {s2} / {s3}</td><td class=\"num\">{rto} / {rur}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rv),
                    escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(rpm))
                );
            }
            out.push_str("</tbody></table>\n");

            out.push_str("<table><thead><tr><th>Target</th><th>Metric</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">Lifetime MAX (us)</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                for metric in ["frame_period_us", "capture_wait_us", "display_vsync_us"] {
                    if let Some(w) = row.get(metric) {
                        let avg = w.get("avg_us").and_then(Value::as_u64).unwrap_or(0);
                        let p50 = w.get("p50_us").and_then(Value::as_u64).unwrap_or(0);
                        let p90 = w.get("p90_us").and_then(Value::as_u64).unwrap_or(0);
                        let p99 = w.get("p99_us").and_then(Value::as_u64).unwrap_or(0);
                        let max = w.get("max_us").and_then(Value::as_u64).unwrap_or(0);
                        let lt = w
                            .get("lifetime_max_us")
                            .and_then(Value::as_u64)
                            .unwrap_or(max);
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>{metric}</code></td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td class=\"num\">{lt}</td></tr>",
                            escape_html(label)
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ak) MCU SRAM/PSRAM & Stack Memory Headroom Gate
    if let Some(mh) = inputs.mcu_memory_headroom_gate {
        let ok = mh.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && mh.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let tcount = mh.get("target_count").and_then(Value::as_u64).unwrap_or(0);
        let psram_targets = mh
            .get("psram_present_targets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let health = mh
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let sram = mh
            .get("worst_sram_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let psram = mh
            .get("worst_psram_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stack = mh
            .get("worst_stack_util_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let frag = mh
            .get("worst_heap_frag_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let oom = mh
            .get("total_oom_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_oom = mh
            .get("total_lifetime_oom_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let psram_txt = if psram_targets > 0 {
            crate::mcu_stage_profiler_gate::fmt_share_permille_pct(psram)
        } else {
            "none (0-PSRAM)".to_string()
        };
        out.push_str("<section class=\"card\">\n<h2>MCU SRAM/PSRAM &amp; Stack Memory Headroom Gate (<code>gaia.mcu-memory-headroom-gate</code> v1)</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> &nbsp; Targets: <code>{tcount}</code> ({psram_targets} PSRAM) &nbsp; Health: <code>{}</code> &nbsp; SRAM Max Util: <code>{}</code> &nbsp; PSRAM Max Util: <code>{}</code> &nbsp; Stack Max Util: <code>{}</code> &nbsp; Heap Frag Max: <code>{}</code> &nbsp; OOM (win / life): <code>{oom} / {life_oom}</code></p>",
            escape_html(health),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                sram
            )),
            escape_html(&psram_txt),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                stack
            )),
            escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                frag
            )),
        );
        if let Some(targets) = mh.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Health</th><th>SRAM Util / Frag (Max)</th><th>PSRAM Util / Frag (Max)</th><th class=\"num\">Stack Util (Max)</th><th class=\"num\">OOM (win / life)</th><th>Status</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let rh = row.get("health").and_then(Value::as_str).unwrap_or("?");
                let s_u = row
                    .get("sram")
                    .and_then(|s| s.get("window_max_util_permille"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let s_f = row
                    .get("sram")
                    .and_then(|s| s.get("window_max_frag_permille"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let p_present = row
                    .get("psram")
                    .and_then(|p| p.get("present"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let psram_cell = if p_present {
                    let p_u = row
                        .get("psram")
                        .and_then(|p| p.get("window_max_util_permille"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let p_f = row
                        .get("psram")
                        .and_then(|p| p.get("window_max_frag_permille"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    format!(
                        "{} / {}",
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(p_u),
                        crate::mcu_stage_profiler_gate::fmt_share_permille_pct(p_f)
                    )
                } else {
                    "none (0-PSRAM)".to_string()
                };
                let st_u = row
                    .get("stack")
                    .and_then(|s| s.get("window_max_util_permille"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let room = row.get("oom_events").and_then(Value::as_u64).unwrap_or(0);
                let rloom = row
                    .get("lifetime_oom_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let rcls = if rok { "pass" } else { "fail" };
                let rtxt = if rok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{} / {}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{room} / {rloom}</td><td><span class=\"pill {rcls}\">{rtxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rh),
                    escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(s_u)),
                    escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(s_f)),
                    escape_html(&psram_cell),
                    escape_html(&crate::mcu_stage_profiler_gate::fmt_share_permille_pct(
                        st_u
                    )),
                );
            }
            out.push_str("</tbody></table>\n");

            out.push_str("<table><thead><tr><th>Target</th><th>Metric</th><th class=\"num\">AVG</th><th class=\"num\">P50</th><th class=\"num\">P90</th><th class=\"num\">P99</th><th class=\"num\">MAX</th><th class=\"num\">Lifetime MAX</th></tr></thead><tbody>\n");
            for row in targets {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let mut windows: Vec<(&str, &Value)> = Vec::new();
                if let Some(w) = row.get("sram").and_then(|s| s.get("used_kb")) {
                    windows.push(("sram.used_kb", w));
                }
                if row
                    .get("psram")
                    .and_then(|p| p.get("present"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                    && let Some(w) = row.get("psram").and_then(|p| p.get("used_kb"))
                {
                    windows.push(("psram.used_kb", w));
                }
                if let Some(w) = row.get("stack").and_then(|s| s.get("peak_bytes")) {
                    windows.push(("stack.peak_bytes", w));
                }
                for (metric, w) in windows {
                    let avg = w.get("avg").and_then(Value::as_u64).unwrap_or(0);
                    let p50 = w.get("p50").and_then(Value::as_u64).unwrap_or(0);
                    let p90 = w.get("p90").and_then(Value::as_u64).unwrap_or(0);
                    let p99 = w.get("p99").and_then(Value::as_u64).unwrap_or(0);
                    let max = w.get("max").and_then(Value::as_u64).unwrap_or(0);
                    let lt = w.get("lifetime_max").and_then(Value::as_u64).unwrap_or(max);
                    let _ = writeln!(
                        out,
                        "<tr><td><code>{}</code></td><td><code>{metric}</code></td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td class=\"num\">{lt}</td></tr>",
                        escape_html(label)
                    );
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6al) MCU AE/AWB Exposure Telemetry Gate
    if let Some(ae) = inputs.mcu_exposure_gate {
        let ok = ae.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ae.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let health = ae
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let total_frames = ae.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
        let p99 = ae
            .get("worst_exposure_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_us = ae
            .get("worst_exposure_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let gain_max = ae
            .get("worst_gain_q8_max")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let luma_max = ae
            .get("worst_mean_luma_max")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let budget = ae
            .get("total_budget_exceeded_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let clipped = ae
            .get("total_clipped_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = ae
            .get("total_fault_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_faults = ae
            .get("total_lifetime_fault_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU AE/AWB Exposure Telemetry Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> \
             <span class=\"pill neutral\">health {}</span> \
             <span class=\"pill neutral\">{total_frames} frames</span> \
             <span class=\"pill neutral\">exp P99 {} / MAX {}</span> \
             <span class=\"pill neutral\">gain MAX {}</span> \
             <span class=\"pill neutral\">luma MAX {luma_max}</span> \
             <span class=\"pill neutral\">budget {budget} / clipped {clipped} / faults {faults} (life {life_faults})</span></p>",
            escape_html(health),
            escape_html(&crate::mcu_exposure_gate::fmt_us_compact(p99)),
            escape_html(&crate::mcu_exposure_gate::fmt_us_compact(max_us)),
            escape_html(&crate::mcu_exposure_gate::fmt_gain_q8(gain_max)),
        );
        if let Some(rows) = ae.get("targets").and_then(Value::as_array)
            && !rows.is_empty()
        {
            out.push_str("<table><thead><tr><th>Target</th><th>Health</th><th class=\"num\">Frames</th><th class=\"num\">Budget Ovr</th><th class=\"num\">Clipped</th><th class=\"num\">Sat Gain</th><th class=\"num\">Underexp</th><th class=\"num\">Faults (Life)</th><th>Status</th></tr></thead><tbody>\n");
            for row in rows {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let rh = row.get("health").and_then(Value::as_str).unwrap_or("?");
                let win = row.get("window");
                let frames = win
                    .and_then(|w| w.get("frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let bo = win
                    .and_then(|w| w.get("budget_exceeded_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cl = win
                    .and_then(|w| w.get("clipped_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sg = win
                    .and_then(|w| w.get("saturated_gain_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ue = win
                    .and_then(|w| w.get("underexposed_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let fl = win
                    .and_then(|w| w.get("fault_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lfl = row
                    .get("lifetime")
                    .and_then(|w| w.get("fault_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let r_ok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let r_cls = if r_ok { "pass" } else { "fail" };
                let r_txt = if r_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{frames}</td><td class=\"num\">{bo}</td><td class=\"num\">{cl}</td><td class=\"num\">{sg}</td><td class=\"num\">{ue}</td><td class=\"num\">{fl} ({lfl})</td><td><span class=\"pill {r_cls}\">{r_txt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rh),
                );
            }
            out.push_str("</tbody></table>\n");
            out.push_str("<table><thead><tr><th>Target</th><th>Metric</th><th class=\"num\">AVG</th><th class=\"num\">P50</th><th class=\"num\">P90</th><th class=\"num\">P99</th><th class=\"num\">MAX</th><th class=\"num\">Lifetime MAX</th></tr></thead><tbody>\n");
            for row in rows {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                for (metric, key) in [
                    ("exposure_us", "exposure_us"),
                    ("gain_q8", "gain_q8"),
                    ("mean_luma", "mean_luma"),
                ] {
                    if let Some(w) = row.get(key) {
                        let avg = w.get("avg").and_then(Value::as_u64).unwrap_or(0);
                        let p50 = w.get("p50").and_then(Value::as_u64).unwrap_or(0);
                        let p90 = w.get("p90").and_then(Value::as_u64).unwrap_or(0);
                        let p99 = w.get("p99").and_then(Value::as_u64).unwrap_or(0);
                        let max = w.get("max").and_then(Value::as_u64).unwrap_or(0);
                        let lt = w.get("lifetime_max").and_then(Value::as_u64).unwrap_or(max);
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>{metric}</code></td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td class=\"num\">{lt}</td></tr>",
                            escape_html(label)
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6am) MCU Hard Worst-Case MAX Latency SLA Guard Gate
    if let Some(sla) = inputs.mcu_max_latency_sla_gate {
        let ok = sla.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && sla
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let verdict = sla
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let action = sla
            .get("worst_recommended_action")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let comp = sla
            .get("floor_compliance_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_comp = sla
            .get("floor_lifetime_compliance_permille")
            .and_then(Value::as_u64)
            .unwrap_or(comp);
        let total_frames = sla.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
        let breaches = sla
            .get("total_breach_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let streak = sla
            .get("worst_consecutive_breach_streak")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let loop_max = sla
            .get("worst_loop_window_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str(
            "<section class=\"card\">\n<h2>MCU Hard Worst-Case MAX Latency SLA Guard Gate</h2>\n",
        );
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> \
             <span class=\"pill neutral\">verdict {}</span> \
             <span class=\"pill neutral\">action {}</span> \
             <span class=\"pill neutral\">compliance {} (life {})</span> \
             <span class=\"pill neutral\">{total_frames} frames</span> \
             <span class=\"pill neutral\">breaches {breaches} / streak {streak}</span> \
             <span class=\"pill neutral\">loop MAX {}</span></p>",
            escape_html(verdict),
            escape_html(action),
            escape_html(&crate::mcu_max_latency_sla_gate::fmt_permille_pct(comp)),
            escape_html(&crate::mcu_max_latency_sla_gate::fmt_permille_pct(
                life_comp
            )),
            escape_html(&crate::mcu_max_latency_sla_gate::fmt_us_compact(loop_max)),
        );
        if let Some(rows) = sla.get("targets").and_then(Value::as_array)
            && !rows.is_empty()
        {
            out.push_str("<table><thead><tr><th>Target</th><th>Verdict</th><th>Action</th><th class=\"num\">Budget (us)</th><th class=\"num\">Loop MAX (us)</th><th class=\"num\">Compliance</th><th class=\"num\">Breaches</th><th class=\"num\">Streak</th><th>Offender</th><th>Status</th></tr></thead><tbody>\n");
            for row in rows {
                let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                let rv = row.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let ra = row
                    .get("recommended_action")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let bud = row
                    .get("loop_max_budget_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lmax = row
                    .get("loop_window_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rcomp = row
                    .get("compliance_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rb = row
                    .get("breach_frames")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rs = row
                    .get("max_breach_streak")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let off = row
                    .get("worst_offender_stage")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let r_ok = row.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let r_cls = if r_ok { "pass" } else { "fail" };
                let r_txt = if r_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{bud}</td><td class=\"num\">{lmax}</td><td class=\"num\">{}</td><td class=\"num\">{rb}</td><td class=\"num\">{rs}</td><td><code>{}</code></td><td><span class=\"pill {r_cls}\">{r_txt}</span></td></tr>",
                    escape_html(label),
                    escape_html(rv),
                    escape_html(ra),
                    escape_html(&crate::mcu_max_latency_sla_gate::fmt_permille_pct(rcomp)),
                    escape_html(off),
                );
            }
            out.push_str("</tbody></table>\n");
            let has_stages = rows.iter().any(|row| {
                row.get("stages")
                    .and_then(Value::as_array)
                    .is_some_and(|s| !s.is_empty())
            });
            if has_stages {
                out.push_str("<table><thead><tr><th>Target</th><th>Stage</th><th class=\"num\">Budget (us)</th><th class=\"num\">Window MAX (us)</th><th class=\"num\">Lifetime MAX (us)</th><th class=\"num\">Breaches</th><th class=\"num\">Streak</th><th class=\"num\">Worst Excess (us)</th></tr></thead><tbody>\n");
                for row in rows {
                    let label = row.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(stages) = row.get("stages").and_then(Value::as_array) {
                        for st in stages {
                            let tag = st.get("tag").and_then(Value::as_str).unwrap_or("?");
                            let mb = st.get("max_budget_us").and_then(Value::as_u64).unwrap_or(0);
                            let wm = st.get("window_max_us").and_then(Value::as_u64).unwrap_or(0);
                            let lm = st
                                .get("lifetime_max_us")
                                .and_then(Value::as_u64)
                                .unwrap_or(wm);
                            let bc = st.get("breach_count").and_then(Value::as_u64).unwrap_or(0);
                            let cs = st
                                .get("consecutive_breach_streak")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let ex = st
                                .get("worst_breach_excess_us")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{mb}</td><td class=\"num\">{wm}</td><td class=\"num\">{lm}</td><td class=\"num\">{bc}</td><td class=\"num\">{cs}</td><td class=\"num\">{ex}</td></tr>",
                                escape_html(label),
                                escape_html(tag),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6an) MCU Dual-Core Load Balance & Parallel Efficiency Gate
    if let Some(smp) = inputs.mcu_core_balance_gate {
        let ok = smp.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && smp
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let health = smp
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let eff = smp
            .get("floor_parallel_efficiency_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_eff = smp
            .get("floor_lifetime_parallel_efficiency_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c0_p99 = smp
            .get("worst_core0_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c0_max = smp
            .get("worst_core0_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c1_p99 = smp
            .get("worst_core1_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let c1_max = smp
            .get("worst_core1_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb_p99 = smp
            .get("worst_imbalance_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb_max = smp
            .get("worst_imbalance_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let starved = smp
            .get("total_starved_peer_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sat0 = smp
            .get("total_saturated_core0_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sat1 = smp
            .get("total_saturated_core1_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skewed = smp
            .get("total_skewed_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str(
            "<section class=\"card\">\n<h2>MCU Dual-Core Load Balance &amp; Parallel Efficiency Gate</h2>\n",
        );
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Health <code>{}</code> &middot; Parallel Eff Floor <strong>{}</strong> (life {}) &middot; Core0 P99/MAX <strong>{}/{}</strong> &middot; Core1 P99/MAX <strong>{}/{}</strong> &middot; Imbalance P99/MAX <strong>{}/{}</strong> &middot; Starved <strong>{starved}</strong> &middot; Saturated C0/C1 <strong>{sat0}/{sat1}</strong> &middot; Skewed <strong>{skewed}</strong></p>",
            escape_html(health),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(eff)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(life_eff)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(c0_p99)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(c0_max)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(c1_p99)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(c1_max)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(imb_p99)),
            escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(imb_max)),
        );
        if let Some(targets) = smp.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Health</th><th class=\"num\">Eff (Win/Life)</th><th class=\"num\">Core0 (P50/P99/MAX)</th><th class=\"num\">Core1 (P50/P99/MAX)</th><th class=\"num\">Imb (P50/P99/MAX)</th><th class=\"num\">Sat (C0/C1)</th><th class=\"num\">Starved</th><th class=\"num\">Skewed</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let th = t.get("health").and_then(Value::as_str).unwrap_or("?");
                let teff = t
                    .get("parallel_efficiency_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tleff = t
                    .get("lifetime_parallel_efficiency_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let c0 = t.get("core0_permille");
                let c1 = t.get("core1_permille");
                let imb = t.get("imbalance_permille");
                let win = t.get("window");
                let fmt_dist = |d: Option<&Value>| {
                    let p50 = d
                        .and_then(|v| v.get("p50"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let p99 = d
                        .and_then(|v| v.get("p99"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let mx = d
                        .and_then(|v| v.get("max"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    format!(
                        "{}/{}/{}",
                        crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(p50),
                        crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(p99),
                        crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(mx)
                    )
                };
                let ts0 = win
                    .and_then(|v| v.get("saturated_core0_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ts1 = win
                    .and_then(|v| v.get("saturated_core1_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tst = win
                    .and_then(|v| v.get("starved_peer_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsk = win
                    .and_then(|v| v.get("skewed_frames"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{} / {}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{ts0}/{ts1}</td><td class=\"num\">{tst}</td><td class=\"num\">{tsk}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(th),
                    escape_html(&crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(teff)),
                    escape_html(
                        &crate::mcu_core_balance_gate::fmt_core_balance_permille_pct(tleff)
                    ),
                    escape_html(&fmt_dist(c0)),
                    escape_html(&fmt_dist(c1)),
                    escape_html(&fmt_dist(imb)),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ao) MCU DMA Bus Contention & Underrun Gate
    if let Some(dma) = inputs.mcu_dma_contention_gate {
        let ok = dma.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && dma
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let health = dma
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let util_p99 = dma
            .get("worst_bus_util_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let util_max = dma
            .get("worst_bus_util_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let st_p99 = dma
            .get("worst_stall_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let st_max = dma
            .get("worst_stall_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let peak_kib = dma
            .get("worst_peak_kib_per_s")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = dma
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = dma
            .get("total_timeouts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_ur = dma
            .get("total_lifetime_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_to = dma
            .get("total_lifetime_timeouts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str(
            "<section class=\"card\">\n<h2>MCU DMA Bus Contention &amp; Underrun Gate</h2>\n",
        );
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Health <code>{}</code> &middot; Bus Util P99/MAX <strong>{}/{}</strong> &middot; Stall P99/MAX <strong>{st_p99}/{st_max} us</strong> &middot; Peak BW <strong>{peak_kib} KiB/s</strong> &middot; Underruns <strong>{ur}</strong> (life {life_ur}) &middot; Timeouts <strong>{to}</strong> (life {life_to})</p>",
            escape_html(health),
            escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(
                util_p99
            )),
            escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(
                util_max
            )),
        );
        if let Some(targets) = dma.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Health</th><th class=\"num\">Budget (KiB/s)</th><th class=\"num\">Peak (KiB/s)</th><th class=\"num\">Util (P50/P99/MAX)</th><th class=\"num\">Stall us (P50/P99/MAX)</th><th>Dominant</th><th class=\"num\">UR (Win/Life)</th><th class=\"num\">TO (Win/Life)</th><th>Status</th></tr></thead><tbody>\n");
            let mut has_channels = false;
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let th = t.get("health").and_then(Value::as_str).unwrap_or("?");
                let budget = t
                    .get("bus_budget_kib_per_s")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let peak = t.get("peak_kib_per_s").and_then(Value::as_u64).unwrap_or(0);
                let util = t.get("bus_util_permille");
                let stall = t.get("stall_us");
                let up50 = util
                    .and_then(|v| v.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let up99 = util
                    .and_then(|v| v.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let umax = util
                    .and_then(|v| v.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sp50 = stall
                    .and_then(|v| v.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let sp99 = stall
                    .and_then(|v| v.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let smax = stall
                    .and_then(|v| v.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dom = t
                    .get("dominant_channel")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let tur = t.get("underruns").and_then(Value::as_u64).unwrap_or(0);
                let tlur = t
                    .get("lifetime_underruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tto = t.get("timeouts").and_then(Value::as_u64).unwrap_or(0);
                let tlto = t
                    .get("lifetime_timeouts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                if t.get("channels")
                    .and_then(Value::as_array)
                    .is_some_and(|c| !c.is_empty())
                {
                    has_channels = true;
                }
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{budget}</td><td class=\"num\">{peak}</td><td class=\"num\">{}/{}/{}</td><td class=\"num\">{sp50}/{sp99}/{smax}</td><td><code>{}</code></td><td class=\"num\">{tur}/{tlur}</td><td class=\"num\">{tto}/{tlto}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(th),
                    escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(up50)),
                    escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(up99)),
                    escape_html(&crate::mcu_dma_contention_gate::fmt_dma_permille_pct(umax)),
                    escape_html(dom),
                );
            }
            out.push_str("</tbody></table>\n");
            if has_channels {
                out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">Ch</th><th>Name</th><th class=\"num\">Window KiB</th><th class=\"num\">Peak Stall (us)</th><th class=\"num\">Life Peak (us)</th><th class=\"num\">UR (Win/Life)</th><th class=\"num\">TO (Win/Life)</th></tr></thead><tbody>\n");
                for t in targets {
                    let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(chs) = t.get("channels").and_then(Value::as_array) {
                        for ch in chs {
                            let idx = ch.get("idx").and_then(Value::as_u64).unwrap_or(0);
                            let name = ch.get("name").and_then(Value::as_str).unwrap_or("?");
                            let kib = ch.get("window_kib").and_then(Value::as_u64).unwrap_or(0);
                            let pst = ch
                                .get("window_peak_stall_us")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let lpst = ch
                                .get("lifetime_peak_stall_us")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let cur = ch.get("underruns").and_then(Value::as_u64).unwrap_or(0);
                            let clur = ch
                                .get("lifetime_underruns")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let cto = ch.get("timeouts").and_then(Value::as_u64).unwrap_or(0);
                            let clto = ch
                                .get("lifetime_timeouts")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td class=\"num\">{idx}</td><td><code>{}</code></td><td class=\"num\">{kib}</td><td class=\"num\">{pst}</td><td class=\"num\">{lpst}</td><td class=\"num\">{cur}/{clur}</td><td class=\"num\">{cto}/{clto}</td></tr>",
                                escape_html(label),
                                escape_html(name),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6ap) MCU 16-Subsystem Health Rollup Gate
    if let Some(rol) = inputs.mcu_health_rollup_gate {
        let ok = rol.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && rol
                .get("verified")
                .and_then(Value::as_bool)
                .unwrap_or(false);
        let overall = rol
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = rol
            .get("floor_health_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = rol
            .get("floor_active_subsystems")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask_hex = rol
            .get("common_active_subsystem_mask_hex")
            .and_then(Value::as_str)
            .unwrap_or("0x0000");
        let ok_cnt = rol
            .get("total_ok_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn = rol
            .get("total_warn_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = rol
            .get("total_degraded_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = rol
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let worst_sub = rol
            .get("worst_subsystem")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("-");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU 16-Subsystem Health Rollup Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Overall <code>{}</code> &middot; Score Floor <strong>{}</strong> &middot; Active <strong>{active}/16</strong> (<code>{}</code>) &middot; OK/Warn/Deg/Crit <strong>{ok_cnt}/{warn}/{deg}/{crit}</strong> &middot; Worst Subsystem <code>{}</code></p>",
            escape_html(overall),
            escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(
                score
            )),
            escape_html(mask_hex),
            escape_html(worst_sub),
        );
        if let Some(targets) = rol.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th class=\"num\">Score</th><th class=\"num\">Active</th><th>Mask</th><th class=\"num\">OK/W/D/C</th><th>Worst</th><th>Status</th></tr></thead><tbody>\n");
            let mut has_subs = false;
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tsc = t
                    .get("health_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t.get("active_count").and_then(Value::as_u64).unwrap_or(0);
                let tmask = t
                    .get("active_subsystem_mask_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("0x0000");
                let tok_c = t.get("ok_count").and_then(Value::as_u64).unwrap_or(0);
                let twarn = t.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
                let tdeg = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tcrit = t.get("critical_count").and_then(Value::as_u64).unwrap_or(0);
                let tws = t
                    .get("worst_subsystem")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                if t.get("subsystems")
                    .and_then(Value::as_array)
                    .is_some_and(|s| !s.is_empty())
                {
                    has_subs = true;
                }
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{tact}/16</td><td><code>{}</code></td><td class=\"num\">{tok_c}/{twarn}/{tdeg}/{tcrit}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(tov),
                    escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(tsc)),
                    escape_html(tmask),
                    escape_html(tws),
                );
            }
            out.push_str("</tbody></table>\n");
            if has_subs {
                out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">ID</th><th>Subsystem</th><th>Bit</th><th>Verdict</th><th class=\"num\">Detail</th></tr></thead><tbody>\n");
                for t in targets {
                    let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(subs) = t.get("subsystems").and_then(Value::as_array) {
                        for sub in subs {
                            let id = sub.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let name = sub.get("name").and_then(Value::as_str).unwrap_or("?");
                            let verd = sub.get("verdict").and_then(Value::as_str).unwrap_or("?");
                            let detail = sub.get("detail").and_then(Value::as_u64).unwrap_or(0);
                            let bit = if id < 16 { 1u16 << id } else { 0 };
                            let vcls = match verd {
                                "ok" => "pass",
                                "warn" => "warn",
                                _ => "fail",
                            };
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td class=\"num\">{id}</td><td><code>{}</code></td><td><code>0x{bit:04x}</code></td><td><span class=\"pill {vcls}\">{}</span></td><td class=\"num\">{detail}</td></tr>",
                                escape_html(label),
                                escape_html(name),
                                escape_html(verd),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6aq) MCU Anti-Collision Work Scheduler Gate
    if let Some(ws) = inputs.mcu_work_scheduler_gate {
        let ok = ws.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && ws.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let health = ws
            .get("worst_health")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let frames = ws
            .get("total_frames_planned")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let grants = ws.get("total_grants").and_then(Value::as_u64).unwrap_or(0);
        let deferrals = ws
            .get("total_deferrals")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr = ws
            .get("worst_deadline_overrides")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let col = ws
            .get("total_heavy_collisions_avoided")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let def_p99 = ws
            .get("worst_deferral_p99_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let def_max = ws
            .get("worst_deferral_max_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ewma = ws
            .get("worst_job_ewma_cost_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_hr = ws
            .get("floor_headroom_p50_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU Anti-Collision Work Scheduler Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Health <code>{}</code> &middot; Frames <strong>{frames}</strong> &middot; Grants/Deferrals <strong>{grants}/{deferrals}</strong> &middot; Overrides <strong>{ovr}</strong> &middot; Heavy Collisions Avoided <strong>{col}</strong> &middot; Defer Age p99/max <strong>{def_p99}f/{def_max}f</strong> &middot; Worst EWMA <strong>{ewma} us</strong> &middot; Floor Headroom p50 <strong>{floor_hr} us</strong></p>",
            escape_html(health),
        );
        if let Some(targets) = ws.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Health</th><th class=\"num\">Jobs</th><th class=\"num\">Frames</th><th class=\"num\">Grants</th><th class=\"num\">Deferrals</th><th class=\"num\">Overrides</th><th class=\"num\">Col Avoided</th><th class=\"num\">Headroom p50/p99/max (us)</th><th class=\"num\">Defer p99/max (f)</th><th class=\"num\">Worst EWMA (us)</th><th>Status</th></tr></thead><tbody>\n");
            let mut has_jobs = false;
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let th = t.get("health").and_then(Value::as_str).unwrap_or("?");
                let tjc = t.get("job_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("frames_planned").and_then(Value::as_u64).unwrap_or(0);
                let tg = t.get("total_grants").and_then(Value::as_u64).unwrap_or(0);
                let td = t
                    .get("total_deferrals")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tovr = t
                    .get("total_deadline_overrides")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tcol = t
                    .get("heavy_collisions_avoided")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let hr_p50 = t
                    .pointer("/headroom_us/p50")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let hr_p99 = t
                    .pointer("/headroom_us/p99")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let hr_max = t
                    .pointer("/headroom_us/max")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dp99 = t
                    .pointer("/defer_age_frames/p99")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dmax = t
                    .pointer("/defer_age_frames/max")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tewma = t
                    .get("worst_job_ewma_cost_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                if t.get("jobs")
                    .and_then(Value::as_array)
                    .is_some_and(|j| !j.is_empty())
                {
                    has_jobs = true;
                }
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{tjc}</td><td class=\"num\">{tf}</td><td class=\"num\">{tg}</td><td class=\"num\">{td}</td><td class=\"num\">{tovr}</td><td class=\"num\">{tcol}</td><td class=\"num\">{hr_p50}/{hr_p99}/{hr_max}</td><td class=\"num\">{dp99}/{dmax}</td><td class=\"num\">{tewma}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(th),
                );
            }
            out.push_str("</tbody></table>\n");
            if has_jobs {
                out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">ID</th><th>Job</th><th class=\"num\">Cadence (f)</th><th class=\"num\">Max Defer (f)</th><th class=\"num\">Prio</th><th class=\"num\">EWMA (us)</th><th class=\"num\">Last/Max (us)</th><th class=\"num\">Grants</th><th class=\"num\">Deferrals</th><th class=\"num\">Overrides</th><th class=\"num\">Max Age (f)</th></tr></thead><tbody>\n");
                for t in targets {
                    let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(jobs) = t.get("jobs").and_then(Value::as_array) {
                        for j in jobs {
                            let id = j.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let tag = j.get("tag").and_then(Value::as_str).unwrap_or("?");
                            let cad = j.get("cadence_frames").and_then(Value::as_u64).unwrap_or(0);
                            let md = j
                                .get("max_defer_frames")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let prio = j.get("priority").and_then(Value::as_u64).unwrap_or(0);
                            let jewma = j.get("ewma_cost_us").and_then(Value::as_u64).unwrap_or(0);
                            let last_u =
                                j.get("last_actual_us").and_then(Value::as_u64).unwrap_or(0);
                            let max_u = j.get("max_actual_us").and_then(Value::as_u64).unwrap_or(0);
                            let jg = j.get("grants").and_then(Value::as_u64).unwrap_or(0);
                            let jd = j.get("deferrals").and_then(Value::as_u64).unwrap_or(0);
                            let jovr = j
                                .get("deadline_overrides")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let jage = j.get("max_defer_age").and_then(Value::as_u64).unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td class=\"num\">{id}</td><td><code>{}</code></td><td class=\"num\">{cad}</td><td class=\"num\">{md}</td><td class=\"num\">{prio}</td><td class=\"num\">{jewma}</td><td class=\"num\">{last_u}/{max_u}</td><td class=\"num\">{jg}</td><td class=\"num\">{jd}</td><td class=\"num\">{jovr}</td><td class=\"num\">{jage}</td></tr>",
                                escape_html(label),
                                escape_html(tag),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6ar) MCU Fleet Health Beacons Gate
    if let Some(fb) = inputs.mcu_fleet_beacons_gate {
        let ok = fb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && fb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let overall = fb
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let online = fb
            .get("total_online_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fb
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ok_n = fb
            .get("total_ok_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn_n = fb
            .get("total_warn_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg_n = fb
            .get("total_degraded_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit_n = fb
            .get("total_critical_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let score = fb
            .get("floor_fleet_health_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lp = fb
            .get("worst_loop_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dt = fb
            .get("worst_det_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let temp_max = fb
            .get("worst_temp_max_c_x10")
            .and_then(Value::as_i64)
            .unwrap_or(crate::mcu_fleet_beacons_gate::BEACON_TEMP_NA_X10);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU Fleet Health Beacons Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Overall <code>{}</code> &middot; Nodes <strong>{online} online / {stale} stale</strong> (OK/W/D/C <strong>{ok_n}/{warn_n}/{deg_n}/{crit_n}</strong>) &middot; Score Floor <strong>{}</strong> &middot; Loop MAX <strong>{lp} us</strong> &middot; Det MAX <strong>{dt} us</strong> &middot; Temp MAX <strong>{}</strong></p>",
            escape_html(overall),
            escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(
                score
            )),
            escape_html(&crate::mcu_fleet_beacons_gate::fmt_beacon_temp_c_x10(
                temp_max
            )),
        );
        if let Some(targets) = fb.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th class=\"num\">Online/Stale</th><th class=\"num\">OK/W/D/C</th><th class=\"num\">Score</th><th>Worst Node</th><th class=\"num\">Loop p50/p99/max (us)</th><th class=\"num\">Det max (us)</th><th class=\"num\">Temp p50/max</th><th class=\"num\">Gaps/OOO/Err</th><th>Status</th></tr></thead><tbody>\n");
            let mut has_nodes = false;
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tov = t
                    .get("worst_overall")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let ton = t.get("online_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tst = t.get("stale_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tok_n = t.get("ok_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tw_n = t.get("warn_nodes").and_then(Value::as_u64).unwrap_or(0);
                let td_n = t.get("degraded_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tc_n = t.get("critical_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tsc = t
                    .get("fleet_health_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let whash = t
                    .get("worst_node_hash_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("0x00000000");
                let lp50 = t
                    .pointer("/loop_max_us/p50")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lp99 = t
                    .pointer("/loop_max_us/p99")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lpmax = t
                    .pointer("/loop_max_us/max")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dmax = t
                    .get("worst_det_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp50 = t
                    .pointer("/temp_c_x10/p50")
                    .and_then(Value::as_i64)
                    .unwrap_or(crate::mcu_fleet_beacons_gate::BEACON_TEMP_NA_X10);
                let tpmax = t
                    .pointer("/temp_c_x10/max")
                    .and_then(Value::as_i64)
                    .unwrap_or(crate::mcu_fleet_beacons_gate::BEACON_TEMP_NA_X10);
                let gaps = t.get("total_seq_gaps").and_then(Value::as_u64).unwrap_or(0);
                let ooo = t
                    .get("total_out_of_order")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let derr = t.get("decode_errors").and_then(Value::as_u64).unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                if t.get("nodes")
                    .and_then(Value::as_array)
                    .is_some_and(|n| !n.is_empty())
                {
                    has_nodes = true;
                }
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{ton}/{tst}</td><td class=\"num\">{tok_n}/{tw_n}/{td_n}/{tc_n}</td><td class=\"num\">{}</td><td><code>{}</code></td><td class=\"num\">{lp50}/{lp99}/{lpmax}</td><td class=\"num\">{dmax}</td><td class=\"num\">{} / {}</td><td class=\"num\">{gaps}/{ooo}/{derr}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(tov),
                    escape_html(&crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(tsc)),
                    escape_html(whash),
                    escape_html(&crate::mcu_fleet_beacons_gate::fmt_beacon_temp_c_x10(tp50)),
                    escape_html(&crate::mcu_fleet_beacons_gate::fmt_beacon_temp_c_x10(tpmax)),
                );
            }
            out.push_str("</tbody></table>\n");
            if has_nodes {
                out.push_str("<table><thead><tr><th>Target</th><th>Node Hash</th><th>State</th><th class=\"num\">Age (ms)</th><th>Verdict</th><th class=\"num\">Score</th><th>Mask</th><th class=\"num\">FPS</th><th class=\"num\">Loop p50/p99/max (us)</th><th class=\"num\">Det p50/max (us)</th><th class=\"num\">Temp</th><th class=\"num\">SRAM</th><th class=\"num\">Seq/Rx/Gaps</th></tr></thead><tbody>\n");
                for t in targets {
                    let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(nodes) = t.get("nodes").and_then(Value::as_array) {
                        for n in nodes {
                            let nhash = n
                                .get("node_id_hash_hex")
                                .and_then(Value::as_str)
                                .unwrap_or("0x00000000");
                            let stale = n.get("stale").and_then(Value::as_bool).unwrap_or(false);
                            let age = n.get("age_ms").and_then(Value::as_u64).unwrap_or(0);
                            let verd = n
                                .get("overall_verdict")
                                .and_then(Value::as_str)
                                .unwrap_or("?");
                            let sc = n
                                .get("health_score_permille")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let mask = n
                                .get("active_subsystem_mask_hex")
                                .and_then(Value::as_str)
                                .unwrap_or("0xffff");
                            let fps = n.get("fps_x10").and_then(Value::as_u64).unwrap_or(0);
                            let lp50 = n.get("loop_p50_us").and_then(Value::as_u64).unwrap_or(0);
                            let lp99 = n.get("loop_p99_us").and_then(Value::as_u64).unwrap_or(0);
                            let lpmax = n.get("loop_max_us").and_then(Value::as_u64).unwrap_or(0);
                            let dp50 = n.get("det_p50_us").and_then(Value::as_u64).unwrap_or(0);
                            let dmax = n.get("det_max_us").and_then(Value::as_u64).unwrap_or(0);
                            let tc = n
                                .get("temp_c_x10")
                                .and_then(Value::as_i64)
                                .unwrap_or(crate::mcu_fleet_beacons_gate::BEACON_TEMP_NA_X10);
                            let sram = n
                                .get("sram_util_permille")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let seq = n.get("seq").and_then(Value::as_u64).unwrap_or(0);
                            let rx = n
                                .get("beacons_received")
                                .and_then(Value::as_u64)
                                .unwrap_or(0);
                            let gaps = n.get("seq_gaps").and_then(Value::as_u64).unwrap_or(0);
                            let vcls = match verd {
                                "ok" => "pass",
                                "warn" => "warn",
                                _ => "fail",
                            };
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}</td><td class=\"num\">{age}</td><td><span class=\"pill {vcls}\">{}</span></td><td class=\"num\">{}</td><td><code>{}</code></td><td class=\"num\">{}.{}</td><td class=\"num\">{lp50}/{lp99}/{lpmax}</td><td class=\"num\">{dp50}/{dmax}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{seq}/{rx}/{gaps}</td></tr>",
                                escape_html(label),
                                escape_html(nhash),
                                if stale { "stale" } else { "online" },
                                escape_html(verd),
                                escape_html(
                                    &crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(sc)
                                ),
                                escape_html(mask),
                                fps / 10,
                                fps % 10,
                                escape_html(&crate::mcu_fleet_beacons_gate::fmt_beacon_temp_c_x10(
                                    tc
                                )),
                                escape_html(
                                    &crate::mcu_health_rollup_gate::fmt_rollup_permille_pct(sram)
                                ),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6as) MCU Vision Compliance Gate
    if let Some(vc) = inputs.mcu_vision_compliance_gate {
        let ok = vc.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && vc.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let overall = vc
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = vc
            .get("floor_vision_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = vc
            .get("floor_active_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = vc
            .get("common_active_mask_hex")
            .and_then(Value::as_str)
            .unwrap_or("0x00");
        let pass_c = vc
            .get("total_pass_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let warn_c = vc
            .get("total_warn_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let fail_c = vc
            .get("total_fail_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let worst_chk = vc
            .get("worst_check")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("none");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU Vision Compliance Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Overall <code>{}</code> &middot; Score Floor <strong>{}</strong> &middot; Active <strong>{active}/6</strong> (<code>{}</code>) &middot; Checks <strong>{pass_c}P / {warn_c}W / {fail_c}F</strong> &middot; Worst Check <code>{}</code></p>",
            escape_html(overall),
            escape_html(&crate::mcu_vision_compliance_gate::fmt_vision_permille_pct(
                score
            )),
            escape_html(mask),
            escape_html(worst_chk),
        );
        if let Some(targets) = vc.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th class=\"num\">Score</th><th class=\"num\">Active</th><th>Mask</th><th class=\"num\">Pass</th><th class=\"num\">Warn</th><th class=\"num\">Fail</th><th>Worst Check</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tsc = t
                    .get("vision_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t.get("active_count").and_then(Value::as_u64).unwrap_or(0);
                let tmask = t
                    .get("active_check_mask_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("0x00");
                let tp = t.get("pass_count").and_then(Value::as_u64).unwrap_or(0);
                let tw = t.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("fail_count").and_then(Value::as_u64).unwrap_or(0);
                let twc = t
                    .get("worst_check")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{tact}/6</td><td><code>{}</code></td><td class=\"num\">{tp}</td><td class=\"num\">{tw}</td><td class=\"num\">{tf}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(label),
                    escape_html(tov),
                    escape_html(&crate::mcu_vision_compliance_gate::fmt_vision_permille_pct(
                        tsc
                    )),
                    escape_html(tmask),
                    escape_html(twc),
                );
            }
            out.push_str("</tbody></table>\n");
            let has_checks = targets.iter().any(|t| {
                t.get("checks")
                    .and_then(Value::as_array)
                    .is_some_and(|c| !c.is_empty())
            });
            if has_checks {
                out.push_str("<table><thead><tr><th>Target</th><th class=\"num\">ID</th><th>Check</th><th>Verdict</th><th class=\"num\">Detail</th></tr></thead><tbody>\n");
                for t in targets {
                    let label = t.get("label").and_then(Value::as_str).unwrap_or("?");
                    if let Some(checks) = t.get("checks").and_then(Value::as_array) {
                        for c in checks {
                            let id = c.get("id").and_then(Value::as_u64).unwrap_or(0);
                            let name = c.get("name").and_then(Value::as_str).unwrap_or("?");
                            let vd = c.get("verdict").and_then(Value::as_str).unwrap_or("?");
                            let det = c.get("detail").and_then(Value::as_u64).unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td class=\"num\">{id}</td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{det}</td></tr>",
                                escape_html(label),
                                escape_html(name),
                                escape_html(vd),
                            );
                        }
                    }
                }
                out.push_str("</tbody></table>\n");
            }
        }
        out.push_str("</section>\n");
    }

    // 6at) MCU Vision Pipeline Budget Gate
    if let Some(vb) = inputs.mcu_vision_budget_gate {
        let ok = vb.get("pass").and_then(Value::as_bool).unwrap_or(false)
            && vb.get("verified").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let verdict = vb
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let dom = vb
            .get("dominant_stage")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let util = vb
            .get("worst_loop_utilization_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = vb
            .get("worst_total_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = vb
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lmax = vb
            .get("worst_total_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr_rate = vb
            .get("worst_overrun_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ovr_frames = vb
            .get("total_overrun_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let win_frames = vb
            .get("total_window_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n<h2>MCU Vision Pipeline Budget Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Verdict: <code>{}</code> &middot; Dominant Stage: <code>{}</code> &middot; P99 Util: <strong>{}</strong> &middot; Total P99 / MAX / Lifetime MAX: <strong>{p99} / {max} / {lmax} us</strong> &middot; Overruns: <strong>{} ({ovr_frames}/{win_frames})</strong></p>",
            escape_html(verdict),
            escape_html(dom),
            escape_html(&crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(util)),
            escape_html(&crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(ovr_rate)),
        );
        if let Some(targets) = vb.get("targets").and_then(Value::as_array)
            && !targets.is_empty()
        {
            out.push_str(
                "<table><thead><tr><th>Target</th><th>Verdict</th><th>Dominant</th><th>Period (us)</th><th>P99 Util</th><th>Overrun Rate</th><th>Total AVG/P50/P90/P99/MAX/LMax (us)</th><th>Headroom AVG/P50/P90/P99/MAX (us)</th><th>Gate</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                let t_verd = t.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let t_dom = t
                    .get("dominant_stage")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let t_per = t
                    .get("target_period_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_util = t
                    .get("loop_utilization_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_ovr = t
                    .get("overrun_rate_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tot = t.get("total_us");
                let t_avg = tot
                    .and_then(|d| d.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_p50 = tot
                    .and_then(|d| d.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_p90 = tot
                    .and_then(|d| d.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_p99 = tot
                    .and_then(|d| d.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_max = tot
                    .and_then(|d| d.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_lmax = tot
                    .and_then(|d| d.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let hr = t.get("headroom_us");
                let h_avg = hr
                    .and_then(|d| d.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let h_p50 = hr
                    .and_then(|d| d.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let h_p90 = hr
                    .and_then(|d| d.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let h_p99 = hr
                    .and_then(|d| d.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let h_max = hr
                    .and_then(|d| d.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_ok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let t_cls = if t_ok { "pass" } else { "fail" };
                let t_txt = if t_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td>{t_per}</td><td>{}</td><td>{}</td><td>{t_avg}/{t_p50}/{t_p90}/{t_p99}/{t_max}/{t_lmax}</td><td>{h_avg}/{h_p50}/{h_p90}/{h_p99}/{h_max}</td><td><span class=\"pill {t_cls}\">{t_txt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(t_verd),
                    escape_html(t_dom),
                    escape_html(
                        &crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(t_util)
                    ),
                    escape_html(
                        &crate::mcu_vision_budget_gate::fmt_vision_budget_permille_pct(t_ovr)
                    ),
                );
            }
            out.push_str("</tbody></table>\n");
            out.push_str(
                    "<h3>Five-Stage Pipeline Breakdown</h3>\n<table><thead><tr><th>Target</th><th>Stage</th><th>Samples</th><th>AVG (us)</th><th>P50 (us)</th><th>P90 (us)</th><th>P99 (us)</th><th>MAX (us)</th><th>Lifetime MAX (us)</th></tr></thead><tbody>\n",
                );
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("-");
                if let Some(stages) = t.get("stages").and_then(Value::as_object) {
                    for stage_name in crate::mcu_vision_budget_gate::CANONICAL_VISION_BUDGET_STAGES
                    {
                        if let Some(d) = stages.get(stage_name) {
                            let smp = d.get("samples").and_then(Value::as_u64).unwrap_or(0);
                            let avg = d.get("avg").and_then(Value::as_u64).unwrap_or(0);
                            let p50 = d.get("p50").and_then(Value::as_u64).unwrap_or(0);
                            let p90 = d.get("p90").and_then(Value::as_u64).unwrap_or(0);
                            let p99 = d.get("p99").and_then(Value::as_u64).unwrap_or(0);
                            let max = d.get("max").and_then(Value::as_u64).unwrap_or(0);
                            let lmax = d.get("lifetime_max").and_then(Value::as_u64).unwrap_or(0);
                            let _ = writeln!(
                                out,
                                "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{smp}</td><td>{avg}</td><td>{p50}</td><td>{p90}</td><td>{p99}</td><td>{max}</td><td>{lmax}</td></tr>",
                                escape_html(lbl),
                                escape_html(stage_name),
                            );
                        }
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6au) MCU Camera Frame Integrity Gate
    if let Some(ci) = inputs.mcu_camera_integrity_gate {
        let ok = ci.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = ci
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let drop_pm = ci
            .get("worst_drop_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc_pm = ci
            .get("worst_crc_err_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let sof = ci
            .get("worst_sof_skip_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dma = ci
            .get("worst_dma_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = ci
            .get("worst_stale_frame_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let j_p99 = ci
            .get("worst_jitter_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let j_max = ci
            .get("worst_jitter_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let j_lmax = ci
            .get("worst_jitter_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let status_cls = if ok { "pass" } else { "fail" };
        let status_txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU Camera Frame Integrity Gate <span class=\"pill {status_cls}\">{status_txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Worst verdict: <code>{}</code> &middot; Drop rate: <code>{}.{}%</code> &middot; CRC error rate: <code>{}.{}%</code> &middot; SOF skips: <code>{sof}</code> &middot; DMA underruns: <code>{dma}</code> &middot; Stale frames: <code>{stale}</code> &middot; Jitter P99/MAX/LifeMAX: <code>{j_p99}/{j_max}/{j_lmax} us</code></p>",
            escape_html(verdict),
            drop_pm / 10,
            drop_pm % 10,
            crc_pm / 10,
            crc_pm % 10,
        );
        if let Some(targets) = ci.get("targets").and_then(Value::as_array)
            && !targets.is_empty()
        {
            out.push_str(
                "<table><thead><tr><th>Target</th><th>Verdict</th><th>Frames</th><th>Drop</th><th>CRC</th><th>SOF Skip</th><th>DMA Underrun</th><th>Stale</th><th>Streak (Max)</th><th>Jitter AVG/P50/P90/P99/MAX/LifeMAX (us)</th><th>Status</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("-");
                let tv = t.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let frames = t.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
                let td_pm = t
                    .get("drop_rate_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let td_cnt = t
                    .get("frame_drop_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc_pm = t
                    .get("crc_err_rate_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc_cnt = t.get("crc_err_count").and_then(Value::as_u64).unwrap_or(0);
                let t_sof = t.get("sof_skip_count").and_then(Value::as_u64).unwrap_or(0);
                let t_dma = t
                    .get("dma_underrun_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_stale = t
                    .get("stale_frame_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let t_streak = t.get("clean_streak").and_then(Value::as_u64).unwrap_or(0);
                let t_mstreak = t
                    .get("max_clean_streak")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let jit = t.get("jitter_us");
                let j_avg = jit
                    .and_then(|j| j.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_p50 = jit
                    .and_then(|j| j.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let j_p90 = jit
                    .and_then(|j| j.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tj_p99 = jit
                    .and_then(|j| j.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tj_max = jit
                    .and_then(|j| j.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tj_lmax = jit
                    .and_then(|j| j.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let row_ok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let r_cls = if row_ok { "pass" } else { "fail" };
                let r_txt = if row_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{frames}</td><td>{}.{}% ({td_cnt})</td><td>{}.{}% ({tc_cnt})</td><td>{t_sof}</td><td>{t_dma}</td><td>{t_stale}</td><td>{t_streak} ({t_mstreak})</td><td>{j_avg}/{j_p50}/{j_p90}/{tj_p99}/{tj_max}/{tj_lmax}</td><td><span class=\"pill {r_cls}\">{r_txt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tv),
                    td_pm / 10,
                    td_pm % 10,
                    tc_pm / 10,
                    tc_pm % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6av) MCU Multi-Sink Relay Link Health Gate
    if let Some(rl) = inputs.mcu_relay_link_gate {
        let ok = rl.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let verdict = rl
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let enabled = rl
            .get("total_enabled_sinks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = rl
            .get("total_stale_sinks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc_pm = rl
            .get("worst_crc_err_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let drop_pm = rl
            .get("worst_drop_rate_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = rl
            .get("worst_tx_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max = rl
            .get("worst_tx_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lmax = rl
            .get("worst_tx_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let kbps = rl
            .get("total_tx_throughput_kbps")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let status_cls = if ok { "pass" } else { "fail" };
        let status_txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU Multi-Sink Relay Link Health Gate <span class=\"pill {status_cls}\">{status_txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Worst verdict: <code>{}</code> &middot; Sinks: <code>{enabled} enabled / {stale} stale</code> &middot; CRC rate: <code>{}.{}%</code> &middot; Drop rate: <code>{}.{}%</code> &middot; TX P99/MAX/LifeMAX: <code>{p99}/{max}/{lmax} us</code> &middot; Throughput: <code>{kbps} kbps</code></p>",
            escape_html(verdict),
            crc_pm / 10,
            crc_pm % 10,
            drop_pm / 10,
            drop_pm % 10,
        );
        if let Some(targets) = rl.get("targets").and_then(Value::as_array)
            && !targets.is_empty()
        {
            out.push_str(
                "<table><thead><tr><th>Target</th><th>Verdict</th><th>Sinks (Stale)</th><th>Frames (Acked)</th><th>CRC</th><th>Drop</th><th>Throughput</th><th>TX AVG/P50/P90/P99/MAX/LifeMAX (us)</th><th>Status</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("-");
                let tv = t.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let t_en = t.get("enabled_sinks").and_then(Value::as_u64).unwrap_or(0);
                let t_st = t.get("stale_sinks").and_then(Value::as_u64).unwrap_or(0);
                let frames = t.get("total_frames").and_then(Value::as_u64).unwrap_or(0);
                let acked = t.get("total_acked").and_then(Value::as_u64).unwrap_or(0);
                let tc_pm = t
                    .get("crc_err_rate_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc_cnt = t
                    .get("total_crc_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let td_pm = t
                    .get("drop_rate_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let td_cnt = t.get("total_drops").and_then(Value::as_u64).unwrap_or(0);
                let t_kbps = t
                    .get("tx_throughput_kbps")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lat = t.get("latency_us");
                let l_avg = lat
                    .and_then(|l| l.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let l_p50 = lat
                    .and_then(|l| l.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let l_p90 = lat
                    .and_then(|l| l.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let l_p99 = lat
                    .and_then(|l| l.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let l_max = lat
                    .and_then(|l| l.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let l_lmax = lat
                    .and_then(|l| l.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let row_ok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let r_cls = if row_ok { "pass" } else { "fail" };
                let r_txt = if row_ok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{t_en} ({t_st})</td><td>{frames} ({acked})</td><td>{}.{}% ({tc_cnt})</td><td>{}.{}% ({td_cnt})</td><td>{t_kbps} kbps</td><td>{l_avg}/{l_p50}/{l_p90}/{l_p99}/{l_max}/{l_lmax}</td><td><span class=\"pill {r_cls}\">{r_txt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tv),
                    tc_pm / 10,
                    tc_pm % 10,
                    td_pm / 10,
                    td_pm % 10,
                );
            }
            out.push_str("</tbody></table>\n");
            out.push_str(
                "<h3>Per-Sink Relay Breakdown</h3>\n<table><thead><tr><th>Target</th><th>Sink</th><th>Frames (Acked)</th><th>Bytes</th><th>CRC</th><th>Drop</th><th>Last Seen (ms)</th><th>Stale</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("-");
                if let Some(sinks) = t.get("sinks").and_then(Value::as_array) {
                    for s in sinks {
                        let s_idx = s.get("index").and_then(Value::as_u64).unwrap_or(0);
                        let s_tag = s.get("tag").and_then(Value::as_str).unwrap_or("-");
                        let s_sent = s.get("frames_sent").and_then(Value::as_u64).unwrap_or(0);
                        let s_ack = s.get("frames_acked").and_then(Value::as_u64).unwrap_or(0);
                        let s_bytes = s.get("bytes_sent").and_then(Value::as_u64).unwrap_or(0);
                        let s_crc = s.get("crc_err_count").and_then(Value::as_u64).unwrap_or(0);
                        let s_crc_pm = s
                            .get("crc_err_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let s_drp = s.get("drop_count").and_then(Value::as_u64).unwrap_or(0);
                        let s_drp_pm = s
                            .get("drop_rate_permille")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let s_seen = s.get("last_seen_ms").and_then(Value::as_u64).unwrap_or(0);
                        let s_stale = s.get("stale").and_then(Value::as_bool).unwrap_or(false);
                        let s_cls = if s_stale { "fail" } else { "pass" };
                        let s_txt = if s_stale { "STALE" } else { "LIVE" };
                        let _ = writeln!(
                            out,
                            "<tr><td><code>{}</code></td><td><code>#{s_idx} {}</code></td><td>{s_sent} ({s_ack})</td><td>{s_bytes}</td><td>{}.{}% ({s_crc})</td><td>{}.{}% ({s_drp})</td><td>{s_seen}</td><td><span class=\"pill {s_cls}\">{s_txt}</span></td></tr>",
                            escape_html(lbl),
                            escape_html(s_tag),
                            s_crc_pm / 10,
                            s_crc_pm % 10,
                            s_drp_pm / 10,
                            s_drp_pm % 10,
                        );
                    }
                }
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6aw) MCU Display Pipeline Commit & VSYNC Health Gate (gaia.mcu-display-health-gate)
    if let Some(dh) = inputs.mcu_display_health_gate {
        let ok = dh.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let verdict = dh
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let fps = dh
            .get("floor_refresh_fps_x10")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let committed = dh
            .get("total_frames_committed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = dh
            .get("total_underrun_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let to = dh
            .get("total_vsync_timeout_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let skip = dh
            .get("total_skipped_commits")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dirty_pm = dh
            .get("worst_dirty_area_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let vs_p99 = dh
            .get("worst_vsync_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let vs_max = dh
            .get("worst_vsync_wait_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let vs_life = dh
            .get("worst_vsync_wait_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rd_p99 = dh
            .get("worst_redraw_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rd_max = dh
            .get("worst_redraw_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rd_life = dh
            .get("worst_redraw_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU Display Pipeline Commit &amp; VSYNC Health Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Worst verdict: <code>{}</code> &middot; Floor refresh: <code>{}.{} FPS</code> &middot; Committed: <code>{committed}</code> &middot; Underruns: <code>{ur}</code> &middot; VSYNC timeouts: <code>{to}</code> &middot; Skipped: <code>{skip}</code> &middot; Worst dirty: <code>{}.{}%</code> &middot; VSYNC P99/MAX/Life: <code>{vs_p99}/{vs_max}/{vs_life} us</code> &middot; Redraw P99/MAX/Life: <code>{rd_p99}/{rd_max}/{rd_life} us</code></p>",
            escape_html(verdict),
            fps / 10,
            fps % 10,
            dirty_pm / 10,
            dirty_pm % 10,
        );
        if let Some(targets) = dh.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Verdict</th><th>Period (us)</th><th>FPS</th><th>Committed/Events</th><th>Underruns</th><th>VSYNC TO</th><th>Skipped</th><th>Dirty %</th><th>VSYNC AVG/P50/P90/P99/MAX (Life) us</th><th>Redraw AVG/P50/P90/P99/MAX (Life) us</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tv = t.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let per = t
                    .get("target_period_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tfps = t
                    .get("refresh_fps_x10")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tcom = t
                    .get("frames_committed")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tevt = t
                    .get("window")
                    .and_then(|w| w.get("events"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tur = t.get("underrun_count").and_then(Value::as_u64).unwrap_or(0);
                let tto = t
                    .get("vsync_timeout_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsk = t
                    .get("skipped_commits")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tdpm = t
                    .get("dirty_area_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs = t.get("vsync_wait_us");
                let vs_avg = vs
                    .and_then(|d| d.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs_p50 = vs
                    .and_then(|d| d.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs_p90 = vs
                    .and_then(|d| d.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs_p99 = vs
                    .and_then(|d| d.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs_max = vs
                    .and_then(|d| d.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let vs_lm = vs
                    .and_then(|d| d.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd = t.get("redraw_us");
                let rd_avg = rd
                    .and_then(|d| d.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd_p50 = rd
                    .and_then(|d| d.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd_p90 = rd
                    .and_then(|d| d.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd_p99 = rd
                    .and_then(|d| d.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd_max = rd
                    .and_then(|d| d.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let rd_lm = rd
                    .and_then(|d| d.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{per}</td><td>{}.{}</td><td>{tcom}/{tevt}</td><td>{tur}</td><td>{tto}</td><td>{tsk}</td><td>{}.{}%</td><td>{vs_avg}/{vs_p50}/{vs_p90}/{vs_p99}/{vs_max} ({vs_lm})</td><td>{rd_avg}/{rd_p50}/{rd_p90}/{rd_p99}/{rd_max} ({rd_lm})</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tv),
                    tfps / 10,
                    tfps % 10,
                    tdpm / 10,
                    tdpm % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ax) MCU 4-Stage Media Pipeline Receipt Gate (gaia.mcu-media-receipt-gate)
    if let Some(mr) = inputs.mcu_media_receipt_gate {
        let ok = mr.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = mr
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_stage = mr
            .get("worst_stage")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = mr
            .get("floor_media_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = mr
            .get("floor_active_stages")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = mr
            .get("common_active_stage_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = mr
            .get("total_nominal_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = mr
            .get("total_degraded_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = mr
            .get("total_critical_count")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let max_us = mr
            .get("worst_total_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crc = mr
            .get("total_crc_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = mr
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 4-Stage Media Pipeline Receipt Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Worst overall: <code>{}</code> &middot; Worst stage: <code>{}</code> &middot; Floor score: <code>{}.{}%</code> &middot; Active: <code>{active}/4 (0x{mask:02x})</code> &middot; Tallies: <code>{nom}N/{deg}D/{crit}C</code> &middot; Worst MAX: <code>{max_us} us</code> &middot; CRC errs: <code>{crc}</code> &middot; Underruns: <code>{ur}</code></p>",
            escape_html(overall),
            escape_html(worst_stage),
            score / 10,
            score % 10,
        );
        if let Some(targets) = mr.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Worst Stage</th><th>Mask (Active)</th><th>Score</th><th>N/D/C</th><th>Worst MAX (us)</th><th>CRC</th><th>Underruns</th><th>Stages (V/C/R/D)</th><th>Status</th></tr></thead><tbody>\n");
            let code = |st: Option<&Value>| -> &'static str {
                let Some(s) = st else { return "?" };
                if !s.get("present").and_then(Value::as_bool).unwrap_or(false) {
                    return "-";
                }
                match s.get("verdict").and_then(Value::as_str).unwrap_or("?") {
                    "nominal" => "N",
                    "degraded" => "D",
                    "critical" => "C",
                    _ => "?",
                }
            };
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tws = t
                    .get("worst_stage")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tmask = t
                    .get("active_stage_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t.get("active_stages").and_then(Value::as_u64).unwrap_or(0);
                let tsc = t
                    .get("media_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tn = t.get("nominal_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tc = t.get("critical_count").and_then(Value::as_u64).unwrap_or(0);
                let tmax = t
                    .get("worst_total_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tcrc = t
                    .get("total_crc_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tur = t
                    .get("total_underruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let stages = t.get("stages");
                let sv = code(stages.and_then(|s| s.get("vision")));
                let sc = code(stages.and_then(|s| s.get("camera")));
                let sr = code(stages.and_then(|s| s.get("relay")));
                let sd = code(stages.and_then(|s| s.get("display")));
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>0x{tmask:02x}</code> ({tact}/4)</td><td>{}.{}%</td><td>{tn}/{td}/{tc}</td><td>{tmax}</td><td>{tcrc}</td><td>{tur}</td><td><code>{sv}/{sc}/{sr}/{sd}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    escape_html(tws),
                    tsc / 10,
                    tsc % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ay) MCU 4-Domain Node Executive Receipt Gate (gaia.mcu-node-executive-gate)
    if let Some(ne) = inputs.mcu_node_executive_gate {
        let ok = ne.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = ne
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ne
            .get("floor_executive_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = ne
            .get("floor_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mask = ne
            .get("common_active_domain_mask")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = ne
            .get("total_ready_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = ne
            .get("total_degraded_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blk = ne
            .get("total_blocked_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lat_us = ne
            .get("worst_latency_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = ne
            .get("total_fault_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>MCU 4-Domain Node Executive Receipt Gate (<code>gaia.mcu-node-executive-gate</code>) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Overall: <code>{}</code> &middot; Floor Score: <strong>{}.{}%</strong> &middot; Active Domains: <strong>{active}/4</strong> (<code>0x{mask:02x}</code>) &middot; Ready/Degraded/Blocked: <strong>{ready}R / {deg}D / {blk}B</strong> &middot; Worst Latency: <strong>{lat_us} us</strong> &middot; Fault Events: <strong>{faults}</strong></p>",
            escape_html(overall),
            score / 10,
            score % 10,
        );
        if let Some(targets) = ne.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Worst Domain</th><th>Worst Sub</th><th>Active Mask</th><th>Score</th><th>R/D/B</th><th>Worst Lat (us)</th><th>Faults</th><th>Domains (V/M/R/P)</th><th>Status</th></tr></thead><tbody>\n");
            let code = |d: Option<&Value>| -> &'static str {
                let present = d
                    .and_then(|v| v.get("present"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !present {
                    return "-";
                }
                match d.and_then(|v| v.get("verdict")).and_then(Value::as_str) {
                    Some("ready") => "R",
                    Some("degraded") => "D",
                    Some("blocked") => "B",
                    _ => "?",
                }
            };
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let twd = t
                    .get("worst_domain")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tws = t.get("worst_sub").and_then(Value::as_str).unwrap_or("none");
                let tmask = t
                    .get("active_domain_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t.get("active_domains").and_then(Value::as_u64).unwrap_or(0);
                let tsc = t
                    .get("executive_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tr = t.get("ready_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tb = t.get("blocked_count").and_then(Value::as_u64).unwrap_or(0);
                let tlat = t
                    .get("worst_latency_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tf = t
                    .get("total_fault_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let doms = t.get("domains");
                let dv = code(doms.and_then(|s| s.get("vision")));
                let dm = code(doms.and_then(|s| s.get("media")));
                let dr = code(doms.and_then(|s| s.get("runtime")));
                let dp = code(doms.and_then(|s| s.get("platform")));
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>0x{tmask:02x}</code> ({tact}/4)</td><td>{}.{}%</td><td>{tr}/{td}/{tb}</td><td>{tlat}</td><td>{tf}</td><td><code>{dv}/{dm}/{dr}/{dp}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    escape_html(twd),
                    escape_html(tws),
                    tsc / 10,
                    tsc % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6az) MCU Multi-Node Fleet Executive Rollup Gate (gaia.mcu-fleet-executive-gate)
    if let Some(fe) = inputs.mcu_fleet_executive_gate {
        let ok = fe.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let verdict = fe
            .get("worst_verdict")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_node = fe
            .get("worst_node_id")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = fe
            .get("floor_fleet_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = fe
            .get("total_active_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = fe
            .get("total_ready_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fe
            .get("total_degraded_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blk = fe
            .get("total_blocked_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fe
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let lat_us = fe
            .get("worst_latency_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let life_us = fe
            .get("worst_lifetime_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = fe
            .get("total_fault_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>MCU Multi-Node Fleet Executive Rollup Gate (<code>gaia.mcu-fleet-executive-gate</code>) <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"muted\">Verdict: <code>{}</code> &middot; Worst Node: <code>{}</code> &middot; Floor Score: <strong>{}.{}%</strong> &middot; Nodes: <strong>{ready}/{active}R</strong> ({deg}D / {blk}B / {stale}S) &middot; Worst Latency: <strong>{lat_us} us</strong> (lifetime max <strong>{life_us} us</strong>) &middot; Faults: <strong>{faults}</strong></p>",
            escape_html(verdict),
            escape_html(worst_node),
            score / 10,
            score % 10,
        );
        if let Some(targets) = fe.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Verdict</th><th>Score</th><th>R/D/B/S (Active)</th><th>Worst Node</th><th>Worst Lat (us)</th><th>Rolling AVG/P50/P90/P99/MAX/Life (us)</th><th>Faults</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("?");
                let tv = t.get("verdict").and_then(Value::as_str).unwrap_or("?");
                let tsc = t
                    .get("fleet_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ta = t.get("active_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tr = t.get("ready_nodes").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tb = t.get("blocked_nodes").and_then(Value::as_u64).unwrap_or(0);
                let ts = t.get("stale_nodes").and_then(Value::as_u64).unwrap_or(0);
                let twn = t
                    .get("worst_node_id")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tlat = t
                    .get("worst_latency_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let dist = t.get("latency_us");
                let d_avg = dist
                    .and_then(|d| d.get("avg"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let d_p50 = dist
                    .and_then(|d| d.get("p50"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let d_p90 = dist
                    .and_then(|d| d.get("p90"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let d_p99 = dist
                    .and_then(|d| d.get("p99"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let d_max = dist
                    .and_then(|d| d.get("max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let d_life = dist
                    .and_then(|d| d.get("lifetime_max"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tf = t
                    .get("total_fault_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td>{tr}/{td}/{tb}/{ts} ({ta})</td><td><code>{}</code></td><td>{tlat}</td><td>{d_avg}/{d_p50}/{d_p90}/{d_p99}/{d_max}/{d_life}</td><td>{tf}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tv),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twn),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6ba) MCU 4-Monitor Operations Health Gate (gaia.mcu-ops-health-gate)
    if let Some(ops) = inputs.mcu_ops_health_gate {
        let ok = ops.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = ops
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_mon = ops
            .get("worst_monitor")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = ops
            .get("floor_ops_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_active = ops
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ready = ops
            .get("total_ready_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = ops
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let crit = ops
            .get("total_critical_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let thr = ops
            .get("worst_throttle_level")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let brn = ops
            .get("total_brownouts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let conf = ops
            .get("total_net_conflicts")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 4-Monitor Operations Health Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"meta\">Overall <code>{}</code> (worst monitor <code>{}</code>) &middot; Ops score floor <strong>{}.{}%</strong> ({score} permille) &middot; Active monitors floor <strong>{floor_active}/4</strong> ({ready}R / {deg}D / {crit}C) &middot; Max throttle <strong>{thr}</strong> &middot; Brownouts <strong>{brn}</strong> &middot; Net conflicts <strong>{conf}</strong></p>",
            escape_html(overall),
            escape_html(worst_mon),
            score / 10,
            score % 10,
        );
        if let Some(targets) = ops.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Score</th><th>Mask</th><th>R/D/C</th><th>Worst Monitor</th><th>Throttle</th><th>Brownouts</th><th>Net Conflicts</th><th>Monitors</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let twm = t
                    .get("worst_monitor")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tsc = t
                    .get("ops_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmask = t
                    .get("active_monitor_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_monitor_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tr = t.get("ready_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tc = t.get("critical_count").and_then(Value::as_u64).unwrap_or(0);
                let tthr = t
                    .get("max_throttle_level")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tbrn = t
                    .get("total_brownouts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tconf = t
                    .get("total_net_conflicts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mon_summary = t
                    .get("monitors")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|m| {
                                let mn = m.get("name").and_then(Value::as_str).unwrap_or("?");
                                let mp = m.get("present").and_then(Value::as_bool).unwrap_or(false);
                                if mp {
                                    let mv =
                                        m.get("verdict").and_then(Value::as_str).unwrap_or("?");
                                    let md = m.get("detail").and_then(Value::as_u64).unwrap_or(0);
                                    format!("{mn}:{mv}({md})")
                                } else {
                                    format!("{mn}:absent")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td><code>0x{tmask:02x}</code> ({tact}/4)</td><td>{tr}/{td}/{tc}</td><td><code>{}</code></td><td>{tthr}</td><td>{tbrn}</td><td>{tconf}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twm),
                    escape_html(&mon_summary),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bb) MCU 3-Monitor Persistence & Reliability Gate (gaia.mcu-reliability-gate)
    if let Some(rel) = inputs.mcu_reliability_gate {
        let ok = rel.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = rel
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_mon = rel
            .get("worst_monitor")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = rel
            .get("floor_reliability_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_active = rel
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let healthy = rel
            .get("total_healthy_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = rel
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = rel
            .get("total_faulted_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wear = rel
            .get("worst_wear_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rb = rel
            .get("total_rollbacks")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let rst = rel
            .get("total_unexpected_resets")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 3-Monitor Persistence &amp; Reliability Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"meta\">Overall <code>{}</code> (worst monitor <code>{}</code>) &middot; Reliability score floor <strong>{}.{}%</strong> ({score} permille) &middot; Active monitors floor <strong>{floor_active}/3</strong> ({healthy}H / {deg}D / {flt}F) &middot; Worst wear <strong>{}.{}%</strong> ({wear} permille) &middot; Rollbacks <strong>{rb}</strong> &middot; Unexpected resets <strong>{rst}</strong></p>",
            escape_html(overall),
            escape_html(worst_mon),
            score / 10,
            score % 10,
            wear / 10,
            wear % 10,
        );
        if let Some(targets) = rel.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Score</th><th>Mask</th><th>H/D/F</th><th>Worst Monitor</th><th>Wear</th><th>Rollbacks</th><th>Resets</th><th>Monitors</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let twm = t
                    .get("worst_monitor")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tsc = t
                    .get("reliability_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmask = t
                    .get("active_monitor_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_monitor_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let th = t.get("healthy_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("faulted_count").and_then(Value::as_u64).unwrap_or(0);
                let twear = t
                    .get("max_wear_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let trb = t
                    .get("total_rollbacks")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let trst = t
                    .get("total_unexpected_resets")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mon_summary = t
                    .get("monitors")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|m| {
                                let mn = m.get("name").and_then(Value::as_str).unwrap_or("?");
                                let mp = m.get("present").and_then(Value::as_bool).unwrap_or(false);
                                if mp {
                                    let mv =
                                        m.get("verdict").and_then(Value::as_str).unwrap_or("?");
                                    let md = m.get("detail").and_then(Value::as_u64).unwrap_or(0);
                                    format!("{mn}:{mv}({md})")
                                } else {
                                    format!("{mn}:absent")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td><code>0x{tmask:02x}</code> ({tact}/3)</td><td>{th}/{td}/{tf}</td><td><code>{}</code></td><td>{}.{}%</td><td>{trb}</td><td>{trst}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twm),
                    twear / 10,
                    twear % 10,
                    escape_html(&mon_summary),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bc) MCU 3-Monitor Peripherals Health Gate (gaia.mcu-peripherals-health-gate)
    if let Some(periph) = inputs.mcu_peripherals_health_gate {
        let ok = periph
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = periph
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_mon = periph
            .get("worst_monitor")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = periph
            .get("floor_peripherals_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_active = periph
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = periph
            .get("total_nominal_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = periph
            .get("total_degraded_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = periph
            .get("total_faulted_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let blur = periph
            .get("worst_motion_blur_risk_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let i2c = periph
            .get("total_i2c_errors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let touch = periph
            .get("worst_touch_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 3-Monitor Peripherals Health Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"meta\">Overall <code>{}</code> (worst monitor <code>{}</code>) &middot; Peripherals score floor <strong>{}.{}%</strong> ({score} permille) &middot; Active monitors floor <strong>{floor_active}/3</strong> ({nom}N / {deg}D / {flt}F) &middot; Worst motion-blur risk <strong>{}.{}%</strong> ({blur} permille) &middot; I2C errors <strong>{i2c}</strong> &middot; Worst touch p99 <strong>{touch} us</strong></p>",
            escape_html(overall),
            escape_html(worst_mon),
            score / 10,
            score % 10,
            blur / 10,
            blur % 10,
        );
        if let Some(targets) = periph.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Score</th><th>Mask</th><th>N/D/F</th><th>Worst Monitor</th><th>Blur Risk</th><th>I2C Errors</th><th>Touch p99</th><th>Monitors</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let twm = t
                    .get("worst_monitor")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tsc = t
                    .get("peripherals_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmask = t
                    .get("active_monitor_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_monitor_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tn = t.get("nominal_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("faulted_count").and_then(Value::as_u64).unwrap_or(0);
                let tblur = t
                    .get("motion_blur_risk_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ti2c = t
                    .get("total_i2c_errors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ttouch = t
                    .get("worst_touch_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let mon_summary = t
                    .get("monitors")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|m| {
                                let mn = m.get("name").and_then(Value::as_str).unwrap_or("?");
                                let mp = m.get("present").and_then(Value::as_bool).unwrap_or(false);
                                if mp {
                                    let mv =
                                        m.get("verdict").and_then(Value::as_str).unwrap_or("?");
                                    let md = m.get("detail").and_then(Value::as_u64).unwrap_or(0);
                                    format!("{mn}:{mv}({md})")
                                } else {
                                    format!("{mn}:absent")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td><code>0x{tmask:02x}</code> ({tact}/3)</td><td>{tn}/{td}/{tf}</td><td><code>{}</code></td><td>{}.{}%</td><td>{ti2c}</td><td>{ttouch} us</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twm),
                    tblur / 10,
                    tblur % 10,
                    escape_html(&mon_summary),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bd) MCU 7-Domain Full-Node Health Gate (gaia.mcu-full-node-health-gate)
    if let Some(full) = inputs.mcu_full_node_health_gate {
        let ok = full.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = full
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_dom = full
            .get("worst_domain")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = full
            .get("floor_full_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let dom_score = full
            .get("floor_domain_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_active = full
            .get("floor_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = full
            .get("total_nominal_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = full
            .get("total_degraded_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = full
            .get("total_faulted_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = full
            .get("total_faults")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 7-Domain Full-Node Health Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"meta\">Overall <code>{}</code> (worst domain <code>{}</code>) &middot; Full score floor <strong>{}.{}%</strong> ({score} permille) &middot; Domain score floor <strong>{}.{}%</strong> ({dom_score} permille) &middot; Active domains floor <strong>{floor_active}/7</strong> ({nom}N / {deg}D / {flt}F) &middot; Total faults <strong>{faults}</strong></p>",
            escape_html(overall),
            escape_html(worst_dom),
            score / 10,
            score % 10,
            dom_score / 10,
            dom_score % 10,
        );
        if let Some(targets) = full.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Full Score</th><th>Mask</th><th>N/D/F</th><th>Worst Domain</th><th>Domain Floor</th><th>Faults</th><th>Domains</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("label").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let twd = t
                    .get("worst_domain")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tsc = t
                    .get("full_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tdsc = t
                    .get("floor_domain_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tmask = t
                    .get("active_domain_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_domain_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tn = t.get("nominal_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("faulted_count").and_then(Value::as_u64).unwrap_or(0);
                let tflt = t.get("total_faults").and_then(Value::as_u64).unwrap_or(0);
                let dom_summary = t
                    .get("domains")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|d| {
                                let dn = d.get("name").and_then(Value::as_str).unwrap_or("?");
                                let dp = d.get("present").and_then(Value::as_bool).unwrap_or(false);
                                if dp {
                                    let dv =
                                        d.get("verdict").and_then(Value::as_str).unwrap_or("?");
                                    let ds = d
                                        .get("score_permille")
                                        .and_then(Value::as_u64)
                                        .unwrap_or(0);
                                    format!("{dn}:{dv}({}.{}%)", ds / 10, ds % 10)
                                } else {
                                    format!("{dn}:absent")
                                }
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td><code>0x{tmask:02x}</code> ({tact}/7)</td><td>{tn}/{td}/{tf}</td><td><code>{}</code></td><td>{}.{}%</td><td>{tflt}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twd),
                    tdsc / 10,
                    tdsc % 10,
                    escape_html(&dom_summary),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6be) MCU 7-Domain Full-Fleet Health Gate (gaia.mcu-full-fleet-health-gate)
    if let Some(fleet) = inputs.mcu_full_fleet_health_gate {
        let ok = fleet
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = fleet
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let worst_node = fleet
            .get("worst_node_id")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let worst_dom = fleet
            .get("worst_domain")
            .and_then(Value::as_str)
            .unwrap_or("none");
        let score = fleet
            .get("floor_fleet_full_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_nodes = fleet
            .get("floor_total_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let floor_doms = fleet
            .get("floor_union_active_domains")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let nom = fleet
            .get("total_nominal_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let deg = fleet
            .get("total_degraded_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let flt = fleet
            .get("total_faulted_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stale = fleet
            .get("total_stale_nodes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let faults = fleet
            .get("total_fleet_faults")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU 7-Domain Full-Fleet Health Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<div class=\"meta\">Overall: <code>{}</code> &bull; Worst node: <code>{}</code> &bull; Worst domain: <code>{}</code> &bull; Floor score: <strong>{}.{}%</strong> &bull; Floor nodes: <strong>{floor_nodes}</strong> &bull; Union domains: <strong>{floor_doms}/7</strong> &bull; Nodes: <strong>{nom}N / {deg}D / {flt}F / {stale}S</strong> &bull; Fleet faults: <strong>{faults}</strong></div>",
            escape_html(overall),
            escape_html(worst_node),
            escape_html(worst_dom),
            score / 10,
            score % 10,
        );
        if let Some(targets) = fleet.get("targets").and_then(Value::as_array) {
            out.push_str(
                "<table><thead><tr><th>Target</th><th>Overall</th><th>Score</th><th>Nodes (N/D/F/S)</th><th>Union Dom</th><th>Worst Node</th><th>Worst Domain</th><th>Faults</th><th>Now (ms)</th><th>Status</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tsc = t
                    .get("fleet_full_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ttot = t.get("total_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tn = t.get("nominal_nodes").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("faulted_nodes").and_then(Value::as_u64).unwrap_or(0);
                let ts = t.get("stale_nodes").and_then(Value::as_u64).unwrap_or(0);
                let tmask = t
                    .get("union_active_domain_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tdoms = t
                    .get("union_active_domains")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let twn = t
                    .get("worst_node_id")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let twd = t
                    .get("worst_domain")
                    .and_then(Value::as_str)
                    .unwrap_or("none");
                let tflt = t
                    .get("total_fleet_faults")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tnow = t.get("now_ms").and_then(Value::as_u64).unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td>{ttot} ({tn}N/{td}D/{tf}F/{ts}S)</td><td><code>0x{tmask:02x}</code> ({tdoms}/7)</td><td><code>{}</code></td><td><code>{}</code></td><td>{tflt}</td><td>{tnow}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twn),
                    escape_html(twd),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bf) MCU Vision Pacing Receipt Gate (gaia.mcu-vision-pacing-gate)
    if let Some(vp) = inputs.mcu_vision_pacing_gate {
        let ok = vp.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        let overall = vp
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let action = vp
            .get("worst_action")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let hdrm = vp
            .get("floor_headroom_us")
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let loop_p99 = vp
            .get("worst_loop_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let loop_max = vp
            .get("worst_loop_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let det_p99 = vp
            .get("worst_det_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let det_max = vp
            .get("worst_det_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spikes = vp
            .get("total_spike_frames")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = vp
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        out.push_str("<section class=\"card\">\n");
        let _ = writeln!(
            out,
            "<h2>MCU Vision Pacing Receipt Gate <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<div class=\"meta\">Overall: <code>{}</code> &bull; Action: <code>{}</code> &bull; Floor headroom: <strong>{hdrm} us</strong> &bull; Loop P99/MAX: <strong>{loop_p99}/{loop_max} us</strong> &bull; Det P99/MAX: <strong>{det_p99}/{det_max} us</strong> &bull; Spikes: <strong>{spikes}</strong> &bull; Active monitors: <strong>{active}/2</strong></div>",
            escape_html(overall),
            escape_html(action),
        );
        if let Some(targets) = vp.get("targets").and_then(Value::as_array) {
            out.push_str(
                "<table><thead><tr><th>Target</th><th>Overall</th><th>Action (VTS)</th><th>Period (us)</th><th>Headroom (us)</th><th>Loop P99/MAX (us)</th><th>Det P99/MAX (us)</th><th>Dominant</th><th>Spike Stage</th><th>Spikes</th><th>Status</th></tr></thead><tbody>\n",
            );
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("default");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tact = t
                    .get("recommended_action")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tcvts = t.get("current_vts").and_then(Value::as_u64).unwrap_or(0);
                let trvts = t
                    .get("recommended_vts")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tper = t
                    .get("current_period_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let thdrm = t.get("headroom_us").and_then(Value::as_i64).unwrap_or(0);
                let tlp99 = t.get("loop_p99_us").and_then(Value::as_u64).unwrap_or(0);
                let tlmax = t.get("loop_max_us").and_then(Value::as_u64).unwrap_or(0);
                let tdp99 = t.get("det_p99_us").and_then(Value::as_u64).unwrap_or(0);
                let tdmax = t.get("det_max_us").and_then(Value::as_u64).unwrap_or(0);
                let tdom = t
                    .get("dominant_stage_tag")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let tspk_st = t
                    .get("worst_spike_stage_tag")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let tspk = t
                    .get("spike_frame_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code> ({tcvts}&rarr;{trvts})</td><td>{tper}</td><td>{thdrm}</td><td>{tlp99}/{tlmax}</td><td>{tdp99}/{tdmax}</td><td><code>{}</code></td><td><code>{}</code></td><td>{tspk}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    escape_html(tact),
                    escape_html(tdom),
                    escape_html(tspk_st),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bg) MCU Compute Efficiency Receipt Gate (/v1/runtime/compute-efficiency)
    if let Some(ce) = inputs.mcu_compute_efficiency_gate {
        let ok = ce.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ce
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ce
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bus = ce
            .get("floor_bus_mode")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let mhz = ce
            .get("floor_flash_mhz")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stall_p99 = ce
            .get("worst_xip_stall_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let stall_max = ce
            .get("worst_xip_stall_max_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let core_p99 = ce
            .get("worst_core_util_p99_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb = ce
            .get("worst_imbalance_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bar = ce
            .get("worst_barrier_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bn = ce
            .get("primary_bottleneck_tag")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let active = ce
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU Compute Efficiency Receipt Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Verdict: <code>{}</code> &middot; Score floor: <strong>{}.{}%</strong> &middot; Flash XIP bus floor: <code>{} @ {mhz} MHz</code> &middot; XIP stall P99/MAX: <strong>{stall_p99}/{stall_max} us</strong> &middot; Peak core P99: <strong>{}.{}%</strong> &middot; Imbalance MAX: <strong>{}.{}%</strong> &middot; Barrier P99: <strong>{bar} us</strong> &middot; Bottleneck: <code>{}</code> &middot; Active: <strong>{active}/2</strong></p>",
            escape_html(overall),
            score / 10,
            score % 10,
            escape_html(bus),
            core_p99 / 10,
            core_p99 % 10,
            imb / 10,
            imb % 10,
            escape_html(bn),
        );
        if let Some(targets) = ce.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Score</th><th>Bus @ MHz</th><th>Peak (kB/s)</th><th>XIP Stall P99/MAX (us)</th><th>Core0/Core1 P99</th><th>Imbalance MAX</th><th>Barrier P99 (us)</th><th>Bottleneck</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tsc = t
                    .get("compute_efficiency_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tbus = t
                    .get("actual_bus_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tmhz = t
                    .get("actual_flash_mhz")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tpeak = t
                    .get("theoretical_xip_peak_kb_s")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsp99 = t
                    .get("xip_stall_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsmax = t
                    .get("xip_stall_max_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc0 = t
                    .get("core0_util_p99_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc1 = t
                    .get("core1_util_p99_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let timb = t
                    .get("imbalance_max_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tbar = t
                    .get("barrier_wait_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tbn = t
                    .get("primary_bottleneck_tag")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{}.{}%</td><td><code>{} @ {tmhz} MHz</code></td><td>{tpeak}</td><td>{tsp99}/{tsmax}</td><td>{}.{}%/{}.{}%</td><td>{}.{}%</td><td>{tbar}</td><td><code>{}</code></td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(tbus),
                    tc0 / 10,
                    tc0 % 10,
                    tc1 / 10,
                    tc1 % 10,
                    timb / 10,
                    timb % 10,
                    escape_html(tbn),
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bh) MCU 3-Monitor Display Subsystem Health Gate (/v1/display/health-receipt)
    if let Some(ds) = inputs.mcu_display_subsystem_gate {
        let ok = ds.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = ds
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = ds
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = ds
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let ur = ds
            .get("total_underruns")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let tear = ds
            .get("total_tear_events")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let p99 = ds
            .get("worst_commit_or_wait_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spi = ds
            .get("floor_spi_overlap_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wmon = ds
            .get("worst_monitor_tag")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str(
            "<section class=\"card\">\n<h2>MCU 3-Monitor Display Subsystem Health Gate</h2>\n",
        );
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Verdict: <code>{}</code> &middot; Score floor: <strong>{}.{}%</strong> &middot; Active monitors: <strong>{active}/3</strong> &middot; Underruns: <strong>{ur}</strong> &middot; Tear events: <strong>{tear}</strong> &middot; Worst commit/wait P99: <strong>{p99} us</strong> &middot; SPI overlap floor: <strong>{}.{}%</strong> &middot; Worst monitor: <code>{}</code></p>",
            escape_html(overall),
            score / 10,
            score % 10,
            spi / 10,
            spi % 10,
            escape_html(wmon),
        );
        if let Some(targets) = ds.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Mask</th><th>C/D/F</th><th>Score</th><th>Worst Monitor</th><th>Underruns</th><th>Tears</th><th>Commit/Wait P99 (us)</th><th>SPI Overlap</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tmask = t
                    .get("active_monitor_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_monitors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tc = t.get("clean_count").and_then(Value::as_u64).unwrap_or(0);
                let td = t.get("degraded_count").and_then(Value::as_u64).unwrap_or(0);
                let tf = t.get("faulted_count").and_then(Value::as_u64).unwrap_or(0);
                let tsc = t
                    .get("display_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let twm = t
                    .get("worst_monitor_tag")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tur = t
                    .get("total_underruns")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let ttr = t
                    .get("total_tear_events")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tp99 = t
                    .get("worst_commit_or_wait_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tspi = t
                    .get("spi_overlap_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>0x{tmask:02x}</code> ({tact}/3)</td><td>{tc}/{td}/{tf}</td><td>{}.{}%</td><td><code>{}</code></td><td>{tur}</td><td>{ttr}</td><td>{tp99}</td><td>{}.{}%</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twm),
                    tspi / 10,
                    tspi % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 6bi) MCU 3-Monitor Architectural Audit Gate (/v1/platform/arch-audit)
    if let Some(aa) = inputs.mcu_arch_audit_gate {
        let ok = aa.get("passed").and_then(Value::as_bool).unwrap_or(false);
        let overall = aa
            .get("worst_overall")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let score = aa
            .get("floor_score_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let active = aa
            .get("floor_active_monitors")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let bus = aa
            .get("floor_bus_mode")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let mhz = aa
            .get("floor_flash_mhz")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let iram = aa
            .get("floor_hot_iram_text_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let spills = aa
            .get("total_ext_spills")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let hd = aa
            .get("worst_abs_heap_delta_bytes")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let imb = aa
            .get("worst_imbalance_max_permille")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let xip = aa
            .get("worst_xip_stall_p99_us")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let wmon = aa
            .get("worst_monitor_tag")
            .and_then(Value::as_str)
            .unwrap_or("?");
        let cls = if ok { "pass" } else { "fail" };
        let txt = if ok { "PASS" } else { "FAIL" };
        out.push_str("<section class=\"card\">\n<h2>MCU 3-Monitor Architectural Audit Gate</h2>\n");
        let _ = writeln!(
            out,
            "<p><span class=\"pill {cls}\">{txt}</span> Verdict: <code>{}</code> &middot; Score floor: <strong>{}.{}%</strong> &middot; Active monitors: <strong>{active}/3</strong> &middot; Bus/Flash floor: <code>{}@{mhz} MHz</code> &middot; Hot IRAM floor: <strong>{iram} B</strong> &middot; Ext spills: <strong>{spills}</strong> &middot; Heap delta MAX: <strong>{hd} B</strong> &middot; Imbalance MAX: <strong>{}.{}%</strong> &middot; XIP P99: <strong>{xip} us</strong> &middot; Worst monitor: <code>{}</code></p>",
            escape_html(overall),
            score / 10,
            score % 10,
            escape_html(bus),
            imb / 10,
            imb % 10,
            escape_html(wmon),
        );
        if let Some(targets) = aa.get("targets").and_then(Value::as_array) {
            out.push_str("<table><thead><tr><th>Target</th><th>Overall</th><th>Mask</th><th>O/B/F</th><th>Score</th><th>Worst Monitor</th><th>Bus@MHz</th><th>Hot IRAM (B)</th><th>Spills</th><th>Heap Delta (B)</th><th>Imb (%)</th><th>XIP P99 (us)</th><th>Status</th></tr></thead><tbody>\n");
            for t in targets {
                let lbl = t.get("target").and_then(Value::as_str).unwrap_or("?");
                let tov = t.get("overall").and_then(Value::as_str).unwrap_or("?");
                let tmask = t
                    .get("active_monitor_mask")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tact = t
                    .get("active_monitors")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let to = t.get("optimal_count").and_then(Value::as_u64).unwrap_or(0);
                let tb = t
                    .get("bottlenecked_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tf = t.get("faulted_count").and_then(Value::as_u64).unwrap_or(0);
                let tsc = t
                    .get("arch_score_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let twm = t
                    .get("worst_monitor_tag")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tbus = t
                    .get("actual_bus_mode")
                    .and_then(Value::as_str)
                    .unwrap_or("?");
                let tmhz = t
                    .get("actual_flash_mhz")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tiram = t
                    .get("hot_iram_text_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tsp = t
                    .get("total_ext_spills")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let thd = t
                    .get("max_abs_heap_delta_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let timb = t
                    .get("imbalance_max_permille")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let txip = t
                    .get("xip_stall_p99_us")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let tok = t.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let tcls = if tok { "pass" } else { "fail" };
                let ttxt = if tok { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>0x{tmask:02x}</code> ({tact}/3)</td><td>{to}/{tb}/{tf}</td><td>{}.{}%</td><td><code>{}</code></td><td><code>{}@{tmhz}</code></td><td>{tiram}</td><td>{tsp}</td><td>{thd}</td><td>{}.{}%</td><td>{txip}</td><td><span class=\"pill {tcls}\">{ttxt}</span></td></tr>",
                    escape_html(lbl),
                    escape_html(tov),
                    tsc / 10,
                    tsc % 10,
                    escape_html(twm),
                    escape_html(tbus),
                    timb / 10,
                    timb % 10,
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 7) Canonical Release SHA256SUMS
    out.push_str(
        "<section class=\"card\">\n<h2>Release Checksums (<code>SHA256SUMS</code>)</h2>\n",
    );
    out.push_str("<table><thead><tr><th>File</th><th>SHA-256</th></tr></thead><tbody>\n");
    for (rel, sha) in inputs.sha256sums {
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(rel),
            escape_html(sha)
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    out.push_str("<footer>Generated deterministically by <code>gaia.report.release-html</code> — zero external assets, zero timestamps, zero host paths.</footer>\n");
    out.push_str("</div>\n</body>\n</html>\n");
    out
}

/// Generates a zero-dependency, self-contained dark-mode `release-report.html`
/// combining a firmware release tree with optional policy scorecard, fleet
/// budget, section map, benchmark trend/gate, clip bundle manifest, ELF
/// reproducibility, dark-mode bench-compare SVG chart, and hardware proof
/// dossier reports.
#[node(
    id = "gaia.report.release-html",
    inputs(
        store,
        release,
        policy_report,
        fleet_budget,
        section_map,
        bench_trend,
        clip_bundle_manifest,
        elf_repro,
        bench_compare_svg,
        hardware_proof,
        soak_summary,
        web_bundle_manifest,
        image_inspect,
        image_inspect_svg,
        bloat_diff,
        bloat_diff_svg,
        symbol_audit,
        partition_table,
        mcu_image_pack,
        flash_image_compose,
        ota_sector_diff,
        mcu_budget_diff,
        mcu_latency_gate,
        ota_apply_verify,
        mcu_calib_gate,
        nvs_pack,
        mcu_fleet_manifest,
        release_merkle_seal,
        mcu_quad_stability_gate,
        boot_health_pack,
        mcu_link_health_gate,
        mcu_optics_gate,
        mcu_clock_sync_gate,
        mcu_frame_budget_gate,
        mcu_ota_rollout_gate,
        mcu_watchdog_gate,
        mcu_thermal_power_gate,
        mcu_nvram_health_gate,
        mcu_alert_gate,
        mcu_calib_session_gate,
        mcu_power_rails_gate,
        mcu_fleet_peers_gate,
        mcu_stage_profiler_gate,
        mcu_frame_pacer_gate,
        mcu_memory_headroom_gate,
        mcu_exposure_gate,
        mcu_max_latency_sla_gate,
        mcu_core_balance_gate,
        mcu_dma_contention_gate,
        mcu_health_rollup_gate,
        mcu_work_scheduler_gate,
        mcu_fleet_beacons_gate,
        mcu_vision_compliance_gate,
        mcu_vision_budget_gate,
        mcu_camera_integrity_gate,
        mcu_relay_link_gate,
        mcu_display_health_gate,
        mcu_media_receipt_gate,
        mcu_node_executive_gate,
        mcu_fleet_executive_gate,
        mcu_ops_health_gate,
        mcu_reliability_gate,
        mcu_peripherals_health_gate,
        mcu_full_node_health_gate,
        mcu_full_fleet_health_gate,
        mcu_vision_pacing_gate,
        mcu_compute_efficiency_gate,
        mcu_display_subsystem_gate,
        mcu_arch_audit_gate
    ),
    outputs(html)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_release_html(
    store: &str,
    release: Tree,
    policy_report: Option<&Artifact>,
    fleet_budget: Option<&Artifact>,
    section_map: Option<&Artifact>,
    bench_trend: Option<&Artifact>,
    clip_bundle_manifest: Option<&Artifact>,
    elf_repro: Option<&Artifact>,
    bench_compare_svg: Option<&Artifact>,
    hardware_proof: Option<&Artifact>,
    soak_summary: Option<&Artifact>,
    web_bundle_manifest: Option<&Artifact>,
    image_inspect: Option<&Artifact>,
    image_inspect_svg: Option<&Artifact>,
    bloat_diff: Option<&Artifact>,
    bloat_diff_svg: Option<&Artifact>,
    symbol_audit: Option<&Artifact>,
    partition_table: Option<&Artifact>,
    mcu_image_pack: Option<&Artifact>,
    flash_image_compose: Option<&Artifact>,
    ota_sector_diff: Option<&Artifact>,
    mcu_budget_diff: Option<&Artifact>,
    mcu_latency_gate: Option<&Artifact>,
    ota_apply_verify: Option<&Artifact>,
    mcu_calib_gate: Option<&Artifact>,
    nvs_pack: Option<&Artifact>,
    mcu_fleet_manifest: Option<&Artifact>,
    release_merkle_seal: Option<&Artifact>,
    mcu_quad_stability_gate: Option<&Artifact>,
    boot_health_pack: Option<&Artifact>,
    mcu_link_health_gate: Option<&Artifact>,
    mcu_optics_gate: Option<&Artifact>,
    mcu_clock_sync_gate: Option<&Artifact>,
    mcu_frame_budget_gate: Option<&Artifact>,
    mcu_ota_rollout_gate: Option<&Artifact>,
    mcu_watchdog_gate: Option<&Artifact>,
    mcu_thermal_power_gate: Option<&Artifact>,
    mcu_nvram_health_gate: Option<&Artifact>,
    mcu_alert_gate: Option<&Artifact>,
    mcu_calib_session_gate: Option<&Artifact>,
    mcu_power_rails_gate: Option<&Artifact>,
    mcu_fleet_peers_gate: Option<&Artifact>,
    mcu_stage_profiler_gate: Option<&Artifact>,
    mcu_frame_pacer_gate: Option<&Artifact>,
    mcu_memory_headroom_gate: Option<&Artifact>,
    mcu_exposure_gate: Option<&Artifact>,
    mcu_max_latency_sla_gate: Option<&Artifact>,
    mcu_core_balance_gate: Option<&Artifact>,
    mcu_dma_contention_gate: Option<&Artifact>,
    mcu_health_rollup_gate: Option<&Artifact>,
    mcu_work_scheduler_gate: Option<&Artifact>,
    mcu_fleet_beacons_gate: Option<&Artifact>,
    mcu_vision_compliance_gate: Option<&Artifact>,
    mcu_vision_budget_gate: Option<&Artifact>,
    mcu_camera_integrity_gate: Option<&Artifact>,
    mcu_relay_link_gate: Option<&Artifact>,
    mcu_display_health_gate: Option<&Artifact>,
    mcu_media_receipt_gate: Option<&Artifact>,
    mcu_node_executive_gate: Option<&Artifact>,
    mcu_fleet_executive_gate: Option<&Artifact>,
    mcu_ops_health_gate: Option<&Artifact>,
    mcu_reliability_gate: Option<&Artifact>,
    mcu_peripherals_health_gate: Option<&Artifact>,
    mcu_full_node_health_gate: Option<&Artifact>,
    mcu_full_fleet_health_gate: Option<&Artifact>,
    mcu_vision_pacing_gate: Option<&Artifact>,
    mcu_compute_efficiency_gate: Option<&Artifact>,
    mcu_display_subsystem_gate: Option<&Artifact>,
    mcu_arch_audit_gate: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let rel_obj = release
        .object
        .object_ref()
        .ok_or_else(|| fail("`release` tree is not in the store".into()))?;
    let opt_obj =
        |label: &str, art: Option<&Artifact>| -> Result<Option<gaia_store::ObjectRef>, StepError> {
            match art {
                Some(a) => Ok(Some(a.object.object_ref().ok_or_else(|| {
                    fail(format!("`{label}` artifact is not in the store"))
                })?)),
                None => Ok(None),
            }
        };
    let pol_obj = opt_obj("policy_report", policy_report)?;
    let bud_obj = opt_obj("fleet_budget", fleet_budget)?;
    let map_obj = opt_obj("section_map", section_map)?;
    let ben_obj = opt_obj("bench_trend", bench_trend)?;
    let clip_obj = opt_obj("clip_bundle_manifest", clip_bundle_manifest)?;
    let repro_obj = opt_obj("elf_repro", elf_repro)?;
    let svg_obj = opt_obj("bench_compare_svg", bench_compare_svg)?;
    let hw_obj = opt_obj("hardware_proof", hardware_proof)?;
    let soak_obj = opt_obj("soak_summary", soak_summary)?;
    let web_obj = opt_obj("web_bundle_manifest", web_bundle_manifest)?;
    let insp_obj = opt_obj("image_inspect", image_inspect)?;
    let insp_svg_obj = opt_obj("image_inspect_svg", image_inspect_svg)?;
    let bloat_obj = opt_obj("bloat_diff", bloat_diff)?;
    let bloat_svg_obj = opt_obj("bloat_diff_svg", bloat_diff_svg)?;
    let audit_obj = opt_obj("symbol_audit", symbol_audit)?;
    let pt_obj = opt_obj("partition_table", partition_table)?;
    let mcu_pack_obj = opt_obj("mcu_image_pack", mcu_image_pack)?;
    let fic_obj = opt_obj("flash_image_compose", flash_image_compose)?;
    let ota_diff_obj = opt_obj("ota_sector_diff", ota_sector_diff)?;
    let mcu_bdiff_obj = opt_obj("mcu_budget_diff", mcu_budget_diff)?;
    let mcu_lat_obj = opt_obj("mcu_latency_gate", mcu_latency_gate)?;
    let ota_apply_obj = opt_obj("ota_apply_verify", ota_apply_verify)?;
    let mcu_calib_obj = opt_obj("mcu_calib_gate", mcu_calib_gate)?;
    let nvs_pack_obj = opt_obj("nvs_pack", nvs_pack)?;
    let mcu_fleet_obj = opt_obj("mcu_fleet_manifest", mcu_fleet_manifest)?;
    let merkle_seal_obj = opt_obj("release_merkle_seal", release_merkle_seal)?;
    let quad_stab_obj = opt_obj("mcu_quad_stability_gate", mcu_quad_stability_gate)?;
    let boot_health_obj = opt_obj("boot_health_pack", boot_health_pack)?;
    let link_health_obj = opt_obj("mcu_link_health_gate", mcu_link_health_gate)?;
    let optics_obj = opt_obj("mcu_optics_gate", mcu_optics_gate)?;
    let clock_sync_obj = opt_obj("mcu_clock_sync_gate", mcu_clock_sync_gate)?;
    let frame_budget_obj = opt_obj("mcu_frame_budget_gate", mcu_frame_budget_gate)?;
    let ota_rollout_obj = opt_obj("mcu_ota_rollout_gate", mcu_ota_rollout_gate)?;
    let watchdog_obj = opt_obj("mcu_watchdog_gate", mcu_watchdog_gate)?;
    let thermal_power_obj = opt_obj("mcu_thermal_power_gate", mcu_thermal_power_gate)?;
    let nvram_health_obj = opt_obj("mcu_nvram_health_gate", mcu_nvram_health_gate)?;
    let alert_obj = opt_obj("mcu_alert_gate", mcu_alert_gate)?;
    let calib_session_obj = opt_obj("mcu_calib_session_gate", mcu_calib_session_gate)?;
    let power_rails_obj = opt_obj("mcu_power_rails_gate", mcu_power_rails_gate)?;
    let fleet_peers_obj = opt_obj("mcu_fleet_peers_gate", mcu_fleet_peers_gate)?;
    let stage_prof_obj = opt_obj("mcu_stage_profiler_gate", mcu_stage_profiler_gate)?;
    let frame_pacer_obj = opt_obj("mcu_frame_pacer_gate", mcu_frame_pacer_gate)?;
    let mem_headroom_obj = opt_obj("mcu_memory_headroom_gate", mcu_memory_headroom_gate)?;
    let exposure_obj = opt_obj("mcu_exposure_gate", mcu_exposure_gate)?;
    let sla_obj = opt_obj("mcu_max_latency_sla_gate", mcu_max_latency_sla_gate)?;
    let smp_obj = opt_obj("mcu_core_balance_gate", mcu_core_balance_gate)?;
    let dma_obj = opt_obj("mcu_dma_contention_gate", mcu_dma_contention_gate)?;
    let rol_obj = opt_obj("mcu_health_rollup_gate", mcu_health_rollup_gate)?;
    let ws_obj = opt_obj("mcu_work_scheduler_gate", mcu_work_scheduler_gate)?;
    let fb_obj = opt_obj("mcu_fleet_beacons_gate", mcu_fleet_beacons_gate)?;
    let vc_obj = opt_obj("mcu_vision_compliance_gate", mcu_vision_compliance_gate)?;
    let vb_obj = opt_obj("mcu_vision_budget_gate", mcu_vision_budget_gate)?;
    let ci_obj = opt_obj("mcu_camera_integrity_gate", mcu_camera_integrity_gate)?;
    let rl_obj = opt_obj("mcu_relay_link_gate", mcu_relay_link_gate)?;
    let dh_obj = opt_obj("mcu_display_health_gate", mcu_display_health_gate)?;
    let mr_obj = opt_obj("mcu_media_receipt_gate", mcu_media_receipt_gate)?;
    let ne_obj = opt_obj("mcu_node_executive_gate", mcu_node_executive_gate)?;
    let fe_obj = opt_obj("mcu_fleet_executive_gate", mcu_fleet_executive_gate)?;
    let ops_obj = opt_obj("mcu_ops_health_gate", mcu_ops_health_gate)?;
    let rel_gate_obj = opt_obj("mcu_reliability_gate", mcu_reliability_gate)?;
    let periph_obj = opt_obj("mcu_peripherals_health_gate", mcu_peripherals_health_gate)?;
    let full_node_obj = opt_obj("mcu_full_node_health_gate", mcu_full_node_health_gate)?;
    let full_fleet_obj = opt_obj("mcu_full_fleet_health_gate", mcu_full_fleet_health_gate)?;
    let vision_pacing_obj = opt_obj("mcu_vision_pacing_gate", mcu_vision_pacing_gate)?;
    let compute_eff_obj = opt_obj("mcu_compute_efficiency_gate", mcu_compute_efficiency_gate)?;
    let display_sub_obj = opt_obj("mcu_display_subsystem_gate", mcu_display_subsystem_gate)?;
    let arch_audit_obj = opt_obj("mcu_arch_audit_gate", mcu_arch_audit_gate)?;

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION).input("release", rel_obj.digest);
    if let Some(o) = pol_obj {
        key = key.input("policy_report", o.digest);
    }
    if let Some(o) = bud_obj {
        key = key.input("fleet_budget", o.digest);
    }
    if let Some(o) = map_obj {
        key = key.input("section_map", o.digest);
    }
    if let Some(o) = ben_obj {
        key = key.input("bench_trend", o.digest);
    }
    if let Some(o) = clip_obj {
        key = key.input("clip_bundle_manifest", o.digest);
    }
    if let Some(o) = repro_obj {
        key = key.input("elf_repro", o.digest);
    }
    if let Some(o) = svg_obj {
        key = key.input("bench_compare_svg", o.digest);
    }
    if let Some(o) = hw_obj {
        key = key.input("hardware_proof", o.digest);
    }
    if let Some(o) = soak_obj {
        key = key.input("soak_summary", o.digest);
    }
    if let Some(o) = web_obj {
        key = key.input("web_bundle_manifest", o.digest);
    }
    if let Some(o) = insp_obj {
        key = key.input("image_inspect", o.digest);
    }
    if let Some(o) = insp_svg_obj {
        key = key.input("image_inspect_svg", o.digest);
    }
    if let Some(o) = bloat_obj {
        key = key.input("bloat_diff", o.digest);
    }
    if let Some(o) = bloat_svg_obj {
        key = key.input("bloat_diff_svg", o.digest);
    }
    if let Some(o) = audit_obj {
        key = key.input("symbol_audit", o.digest);
    }
    if let Some(o) = pt_obj {
        key = key.input("partition_table", o.digest);
    }
    if let Some(o) = mcu_pack_obj {
        key = key.input("mcu_image_pack", o.digest);
    }
    if let Some(o) = fic_obj {
        key = key.input("flash_image_compose", o.digest);
    }
    if let Some(o) = ota_diff_obj {
        key = key.input("ota_sector_diff", o.digest);
    }
    if let Some(o) = mcu_bdiff_obj {
        key = key.input("mcu_budget_diff", o.digest);
    }
    if let Some(o) = mcu_lat_obj {
        key = key.input("mcu_latency_gate", o.digest);
    }
    if let Some(o) = ota_apply_obj {
        key = key.input("ota_apply_verify", o.digest);
    }
    if let Some(o) = mcu_calib_obj {
        key = key.input("mcu_calib_gate", o.digest);
    }
    if let Some(o) = nvs_pack_obj {
        key = key.input("nvs_pack", o.digest);
    }
    if let Some(o) = mcu_fleet_obj {
        key = key.input("mcu_fleet_manifest", o.digest);
    }
    if let Some(o) = merkle_seal_obj {
        key = key.input("release_merkle_seal", o.digest);
    }
    if let Some(o) = quad_stab_obj {
        key = key.input("mcu_quad_stability_gate", o.digest);
    }
    if let Some(o) = boot_health_obj {
        key = key.input("boot_health_pack", o.digest);
    }
    if let Some(o) = link_health_obj {
        key = key.input("mcu_link_health_gate", o.digest);
    }
    if let Some(o) = optics_obj {
        key = key.input("mcu_optics_gate", o.digest);
    }
    if let Some(o) = clock_sync_obj {
        key = key.input("mcu_clock_sync_gate", o.digest);
    }
    if let Some(o) = frame_budget_obj {
        key = key.input("mcu_frame_budget_gate", o.digest);
    }
    if let Some(o) = ota_rollout_obj {
        key = key.input("mcu_ota_rollout_gate", o.digest);
    }
    if let Some(o) = watchdog_obj {
        key = key.input("mcu_watchdog_gate", o.digest);
    }
    if let Some(o) = thermal_power_obj {
        key = key.input("mcu_thermal_power_gate", o.digest);
    }
    if let Some(o) = nvram_health_obj {
        key = key.input("mcu_nvram_health_gate", o.digest);
    }
    if let Some(o) = alert_obj {
        key = key.input("mcu_alert_gate", o.digest);
    }
    if let Some(o) = calib_session_obj {
        key = key.input("mcu_calib_session_gate", o.digest);
    }
    if let Some(o) = power_rails_obj {
        key = key.input("mcu_power_rails_gate", o.digest);
    }
    if let Some(o) = fleet_peers_obj {
        key = key.input("mcu_fleet_peers_gate", o.digest);
    }
    if let Some(o) = stage_prof_obj {
        key = key.input("mcu_stage_profiler_gate", o.digest);
    }
    if let Some(o) = frame_pacer_obj {
        key = key.input("mcu_frame_pacer_gate", o.digest);
    }
    if let Some(o) = mem_headroom_obj {
        key = key.input("mcu_memory_headroom_gate", o.digest);
    }
    if let Some(o) = exposure_obj {
        key = key.input("mcu_exposure_gate", o.digest);
    }
    if let Some(o) = sla_obj {
        key = key.input("mcu_max_latency_sla_gate", o.digest);
    }
    if let Some(o) = smp_obj {
        key = key.input("mcu_core_balance_gate", o.digest);
    }
    if let Some(o) = dma_obj {
        key = key.input("mcu_dma_contention_gate", o.digest);
    }
    if let Some(o) = rol_obj {
        key = key.input("mcu_health_rollup_gate", o.digest);
    }
    if let Some(o) = ws_obj {
        key = key.input("mcu_work_scheduler_gate", o.digest);
    }
    if let Some(o) = fb_obj {
        key = key.input("mcu_fleet_beacons_gate", o.digest);
    }
    if let Some(o) = vc_obj {
        key = key.input("mcu_vision_compliance_gate", o.digest);
    }
    if let Some(o) = vb_obj {
        key = key.input("mcu_vision_budget_gate", o.digest);
    }
    if let Some(o) = ci_obj {
        key = key.input("mcu_camera_integrity_gate", o.digest);
    }
    if let Some(o) = rl_obj {
        key = key.input("mcu_relay_link_gate", o.digest);
    }
    if let Some(o) = dh_obj {
        key = key.input("mcu_display_health_gate", o.digest);
    }
    if let Some(o) = mr_obj {
        key = key.input("mcu_media_receipt_gate", o.digest);
    }
    if let Some(o) = ne_obj {
        key = key.input("mcu_node_executive_gate", o.digest);
    }
    if let Some(o) = fe_obj {
        key = key.input("mcu_fleet_executive_gate", o.digest);
    }
    if let Some(o) = ops_obj {
        key = key.input("mcu_ops_health_gate", o.digest);
    }
    if let Some(o) = rel_gate_obj {
        key = key.input("mcu_reliability_gate", o.digest);
    }
    if let Some(o) = periph_obj {
        key = key.input("mcu_peripherals_health_gate", o.digest);
    }
    if let Some(o) = full_node_obj {
        key = key.input("mcu_full_node_health_gate", o.digest);
    }
    if let Some(o) = full_fleet_obj {
        key = key.input("mcu_full_fleet_health_gate", o.digest);
    }
    if let Some(o) = vision_pacing_obj {
        key = key.input("mcu_vision_pacing_gate", o.digest);
    }
    if let Some(o) = compute_eff_obj {
        key = key.input("mcu_compute_efficiency_gate", o.digest);
    }
    if let Some(o) = display_sub_obj {
        key = key.input("mcu_display_subsystem_gate", o.digest);
    }
    if let Some(o) = arch_audit_obj {
        key = key.input("mcu_arch_audit_gate", o.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("html", Path::new(HTML_FILE))],
        |work| {
            let root = store.path(&rel_obj);
            let bundle_raw = std::fs::read(root.join("fleet-manifest.json"))
                .map_err(|e| fail(format!("reading fleet-manifest.json: {e}")))?;
            let bundle: FirmwareBundle = serde_json::from_slice(&bundle_raw)
                .map_err(|e| fail(format!("parsing fleet-manifest.json: {e}")))?;
            if bundle.format != BUNDLE_FORMAT || bundle.version != BUNDLE_VERSION {
                return Err(fail(format!(
                    "fleet-manifest.json has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
                    bundle.format, bundle.version
                )));
            }

            let sums_text = std::fs::read_to_string(root.join("SHA256SUMS"))
                .map_err(|e| fail(format!("reading SHA256SUMS: {e}")))?;
            let sha256sums = parse_sha256sums(&sums_text).map_err(fail)?;

            let flash_manifest: Option<FlashManifest> = if root.join(FLASH_MANIFEST_FILE).is_file()
            {
                let raw = std::fs::read(root.join(FLASH_MANIFEST_FILE))
                    .map_err(|e| fail(format!("reading {FLASH_MANIFEST_FILE}: {e}")))?;
                Some(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing {FLASH_MANIFEST_FILE}: {e}")))?,
                )
            } else {
                None
            };

            let ota_catalog: Option<OtaCatalog> = if root.join(OTA_CATALOG_FILE).is_file() {
                let raw = std::fs::read(root.join(OTA_CATALOG_FILE))
                    .map_err(|e| fail(format!("reading {OTA_CATALOG_FILE}: {e}")))?;
                Some(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing {OTA_CATALOG_FILE}: {e}")))?,
                )
            } else {
                None
            };

            let sbom: Option<CargoSbom> = if root.join("sbom.json").is_file() {
                let raw = std::fs::read(root.join("sbom.json"))
                    .map_err(|e| fail(format!("reading sbom.json: {e}")))?;
                Some(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing sbom.json: {e}")))?,
                )
            } else {
                None
            };

            let policy: Option<FleetPolicyReport> = match pol_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading policy_report: {e}")))?;
                    Some(
                        serde_json::from_slice(&raw)
                            .map_err(|e| fail(format!("parsing policy_report: {e}")))?,
                    )
                }
                None => None,
            };

            let budget_val: Option<Value> = match bud_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading fleet_budget: {e}")))?;
                    Some(
                        serde_json::from_slice(&raw)
                            .map_err(|e| fail(format!("parsing fleet_budget: {e}")))?,
                    )
                }
                None => None,
            };

            let smap_val: Option<Value> = if let Some(o) = map_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading section_map: {e}")))?;
                Some(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing section_map: {e}")))?,
                )
            } else if root.join(SECTION_MAP_FILE).is_file() {
                let raw = std::fs::read(root.join(SECTION_MAP_FILE))
                    .map_err(|e| fail(format!("reading {SECTION_MAP_FILE}: {e}")))?;
                Some(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing {SECTION_MAP_FILE}: {e}")))?,
                )
            } else {
                None
            };

            let bench_val: Option<Value> = match ben_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading bench_trend: {e}")))?;
                    Some(
                        serde_json::from_slice(&raw)
                            .map_err(|e| fail(format!("parsing bench_trend: {e}")))?,
                    )
                }
                None => None,
            };

            let clip_manifest: Option<ClipManifest> = if let Some(o) = clip_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading clip_bundle_manifest: {e}")))?;
                let parsed: ClipManifest = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing clip_bundle_manifest: {e}")))?;
                if parsed.format != CLIP_BUNDLE_FORMAT || parsed.version != CLIP_BUNDLE_VERSION {
                    return Err(fail(format!(
                        "clip_bundle_manifest has format `{}` version {}, expected `{CLIP_BUNDLE_FORMAT}` version {CLIP_BUNDLE_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                Some(parsed)
            } else if root.join(CLIP_MANIFEST_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(CLIP_MANIFEST_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {CLIP_MANIFEST_RELEASE_FILE}: {e}")))?;
                let parsed: ClipManifest = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {CLIP_MANIFEST_RELEASE_FILE}: {e}")))?;
                if parsed.format != CLIP_BUNDLE_FORMAT || parsed.version != CLIP_BUNDLE_VERSION {
                    return Err(fail(format!(
                        "{CLIP_MANIFEST_RELEASE_FILE} has format `{}` version {}, expected `{CLIP_BUNDLE_FORMAT}` version {CLIP_BUNDLE_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let repro_val: Option<Value> = if let Some(o) = repro_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading elf_repro: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing elf_repro: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.elf-repro")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(
                        "elf_repro has invalid format/version (expected `gaia.elf-repro` v1)"
                            .into(),
                    ));
                }
                Some(parsed)
            } else if root.join(ELF_REPRO_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(ELF_REPRO_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {ELF_REPRO_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {ELF_REPRO_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.elf-repro")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{ELF_REPRO_RELEASE_FILE} has invalid format/version (expected `gaia.elf-repro` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let svg_text: Option<String> = match svg_obj {
                Some(o) => {
                    let raw = std::fs::read_to_string(store.path(&o))
                        .map_err(|e| fail(format!("reading bench_compare_svg: {e}")))?;
                    Some(sanitize_inline_svg(&raw).map_err(fail)?)
                }
                None => None,
            };

            let hw_val: Option<Value> = match hw_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading hardware_proof: {e}")))?;
                    let parsed: Value = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing hardware_proof: {e}")))?;
                    let fmt = parsed.get("format").and_then(Value::as_str);
                    if !matches!(
                        fmt,
                        Some("gaia.hardware-proof" | "gaia.hardware-proof-verify")
                    ) || parsed.get("version").and_then(Value::as_u64) != Some(1)
                    {
                        return Err(fail(
                            "hardware_proof must be `gaia.hardware-proof` or `gaia.hardware-proof-verify` v1"
                                .into(),
                        ));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let soak_val: Option<SoakSummaryReport> = match soak_obj {
                Some(o) => {
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading soak_summary: {e}")))?;
                    let parsed: SoakSummaryReport = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing soak_summary: {e}")))?;
                    if parsed.format != SOAK_SUMMARY_FORMAT
                        || parsed.version != SOAK_SUMMARY_VERSION
                    {
                        return Err(fail(format!(
                            "soak_summary has format `{}` version {}, expected `{SOAK_SUMMARY_FORMAT}` version {SOAK_SUMMARY_VERSION}",
                            parsed.format, parsed.version
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let web_manifest: Option<WebBundleManifest> = if let Some(o) = web_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading web_bundle_manifest: {e}")))?;
                let parsed: WebBundleManifest = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing web_bundle_manifest: {e}")))?;
                validate_web_bundle_manifest(&parsed)
                    .map_err(|e| fail(format!("web_bundle_manifest invalid: {e}")))?;
                Some(parsed)
            } else if root.join(WEB_BUNDLE_MANIFEST_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(WEB_BUNDLE_MANIFEST_RELEASE_FILE)).map_err(
                    |e| fail(format!("reading {WEB_BUNDLE_MANIFEST_RELEASE_FILE}: {e}")),
                )?;
                let parsed: WebBundleManifest = serde_json::from_slice(&raw).map_err(|e| {
                    fail(format!("parsing {WEB_BUNDLE_MANIFEST_RELEASE_FILE}: {e}"))
                })?;
                validate_web_bundle_manifest(&parsed).map_err(|e| {
                    fail(format!("{WEB_BUNDLE_MANIFEST_RELEASE_FILE} invalid: {e}"))
                })?;
                Some(parsed)
            } else {
                None
            };

            let insp_val: Option<Value> = if let Some(o) = insp_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading image_inspect: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing image_inspect: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.image-inspect")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(
                        "image_inspect has invalid format/version (expected `gaia.image-inspect` v1)"
                            .into(),
                    ));
                }
                Some(parsed)
            } else if root.join(IMAGE_INSPECT_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(IMAGE_INSPECT_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {IMAGE_INSPECT_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {IMAGE_INSPECT_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.image-inspect")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{IMAGE_INSPECT_RELEASE_FILE} has invalid format/version (expected `gaia.image-inspect` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let insp_svg_text: Option<String> = if let Some(o) = insp_svg_obj {
                let raw = std::fs::read_to_string(store.path(&o))
                    .map_err(|e| fail(format!("reading image_inspect_svg: {e}")))?;
                Some(sanitize_inline_svg(&raw).map_err(fail)?)
            } else if root.join(IMAGE_INSPECT_SVG_RELEASE_FILE).is_file() {
                let raw = std::fs::read_to_string(root.join(IMAGE_INSPECT_SVG_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {IMAGE_INSPECT_SVG_RELEASE_FILE}: {e}")))?;
                Some(sanitize_inline_svg(&raw).map_err(fail)?)
            } else {
                None
            };

            let bloat_val: Option<Value> = if let Some(o) = bloat_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading bloat_diff: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing bloat_diff: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.bloat-diff")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(
                        "bloat_diff has invalid format/version (expected `gaia.bloat-diff` v1)"
                            .into(),
                    ));
                }
                Some(parsed)
            } else if root.join(BLOAT_DIFF_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(BLOAT_DIFF_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {BLOAT_DIFF_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {BLOAT_DIFF_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.bloat-diff")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{BLOAT_DIFF_RELEASE_FILE} has invalid format/version (expected `gaia.bloat-diff` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let bloat_svg_text: Option<String> = if let Some(o) = bloat_svg_obj {
                let raw = std::fs::read_to_string(store.path(&o))
                    .map_err(|e| fail(format!("reading bloat_diff_svg: {e}")))?;
                Some(sanitize_inline_svg(&raw).map_err(fail)?)
            } else if root.join(BLOAT_DIFF_SVG_RELEASE_FILE).is_file() {
                let raw = std::fs::read_to_string(root.join(BLOAT_DIFF_SVG_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {BLOAT_DIFF_SVG_RELEASE_FILE}: {e}")))?;
                Some(sanitize_inline_svg(&raw).map_err(fail)?)
            } else {
                None
            };

            let audit_val: Option<Value> = if let Some(o) = audit_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading symbol_audit: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing symbol_audit: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.symbol-audit")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(
                        "symbol_audit has invalid format/version (expected `gaia.symbol-audit` v1)"
                            .into(),
                    ));
                }
                Some(parsed)
            } else if root.join(SYMBOL_AUDIT_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(SYMBOL_AUDIT_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {SYMBOL_AUDIT_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {SYMBOL_AUDIT_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.symbol-audit")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{SYMBOL_AUDIT_RELEASE_FILE} has invalid format/version (expected `gaia.symbol-audit` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let fw_sbom: Option<FirmwareSbom> = if root.join(FIRMWARE_SBOM_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(FIRMWARE_SBOM_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {FIRMWARE_SBOM_RELEASE_FILE}: {e}")))?;
                let parsed: FirmwareSbom = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {FIRMWARE_SBOM_RELEASE_FILE}: {e}")))?;
                validate_firmware_sbom(&parsed, None, None, &SbomVerifyPolicy::default())
                    .map_err(|e| fail(format!("{FIRMWARE_SBOM_RELEASE_FILE} invalid: {e}")))?;
                Some(parsed)
            } else {
                None
            };

            let mem_budget_val: Option<Value> = if root.join(MEMORY_BUDGET_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(MEMORY_BUDGET_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {MEMORY_BUDGET_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {MEMORY_BUDGET_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.memory-budget")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{MEMORY_BUDGET_RELEASE_FILE} has invalid format/version (expected `gaia.memory-budget` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let mem_budget_svg_text: Option<String> =
                if root.join(MEMORY_BUDGET_SVG_RELEASE_FILE).is_file() {
                    let raw = std::fs::read_to_string(root.join(MEMORY_BUDGET_SVG_RELEASE_FILE))
                        .map_err(|e| {
                            fail(format!("reading {MEMORY_BUDGET_SVG_RELEASE_FILE}: {e}"))
                        })?;
                    Some(sanitize_inline_svg(&raw).map_err(fail)?)
                } else {
                    None
                };

            let stack_budget_val: Option<Value> = if root.join(STACK_BUDGET_RELEASE_FILE).is_file()
            {
                let raw = std::fs::read(root.join(STACK_BUDGET_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {STACK_BUDGET_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {STACK_BUDGET_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.stack-budget")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{STACK_BUDGET_RELEASE_FILE} has invalid format/version (expected `gaia.stack-budget` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let stack_budget_svg_text: Option<String> =
                if root.join(STACK_BUDGET_SVG_RELEASE_FILE).is_file() {
                    let raw = std::fs::read_to_string(root.join(STACK_BUDGET_SVG_RELEASE_FILE))
                        .map_err(|e| {
                            fail(format!("reading {STACK_BUDGET_SVG_RELEASE_FILE}: {e}"))
                        })?;
                    Some(sanitize_inline_svg(&raw).map_err(fail)?)
                } else {
                    None
                };

            let elf_strings_val: Option<Value> = if root
                .join(ELF_STRINGS_AUDIT_RELEASE_FILE)
                .is_file()
            {
                let raw = std::fs::read(root.join(ELF_STRINGS_AUDIT_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {ELF_STRINGS_AUDIT_RELEASE_FILE}: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {ELF_STRINGS_AUDIT_RELEASE_FILE}: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.elf-strings-audit")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(format!(
                        "{ELF_STRINGS_AUDIT_RELEASE_FILE} has invalid format/version (expected `gaia.elf-strings-audit` v1)"
                    )));
                }
                Some(parsed)
            } else {
                None
            };

            let load_checked_json =
                |label: &str,
                 obj: Option<gaia_store::ObjectRef>,
                 expected_fmt: &str|
                 -> Result<Option<Value>, StepError> {
                    match obj {
                        Some(o) => {
                            let raw = std::fs::read(store.path(&o))
                                .map_err(|e| fail(format!("reading {label}: {e}")))?;
                            let parsed: Value = serde_json::from_slice(&raw)
                                .map_err(|e| fail(format!("parsing {label}: {e}")))?;
                            if parsed.get("format").and_then(Value::as_str) != Some(expected_fmt)
                                || parsed.get("version").and_then(Value::as_u64) != Some(1)
                            {
                                return Err(fail(format!(
                                    "{label} has invalid format/version (expected `{expected_fmt}` v1)"
                                )));
                            }
                            Ok(Some(parsed))
                        }
                        None => Ok(None),
                    }
                };

            let pt_val = load_checked_json("partition_table", pt_obj, "gaia.partition-table")?;
            let mcu_pack_val =
                load_checked_json("mcu_image_pack", mcu_pack_obj, "gaia.mcu-ota-bundle")?;
            let fic_val = load_checked_json(
                "flash_image_compose",
                fic_obj,
                "gaia.flash-image-compose",
            )?;
            let ota_diff_val =
                load_checked_json("ota_sector_diff", ota_diff_obj, "gaia.ota-sector-diff")?;
            let mcu_bdiff_val =
                load_checked_json("mcu_budget_diff", mcu_bdiff_obj, "gaia.mcu-budget-diff")?;
            let mcu_lat_val =
                load_checked_json("mcu_latency_gate", mcu_lat_obj, "gaia.mcu-latency-gate")?;
            if let Some(ref lat) = mcu_lat_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(lat, "").map_err(fail)?;
            }
            let ota_apply_val =
                load_checked_json("ota_apply_verify", ota_apply_obj, "gaia.ota-apply-verify")?;
            let mcu_calib_val =
                load_checked_json("mcu_calib_gate", mcu_calib_obj, "gaia.mcu-calib-gate")?;
            if let Some(ref cal) = mcu_calib_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(cal, "").map_err(fail)?;
            }
            let nvs_pack_val = load_checked_json("nvs_pack", nvs_pack_obj, "gaia.nvs-pack")?;
            if let Some(ref nvs) = nvs_pack_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(nvs, "").map_err(fail)?;
            }
            let mcu_fleet_val = load_checked_json(
                "mcu_fleet_manifest",
                mcu_fleet_obj,
                "gaia.mcu-fleet-manifest",
            )?;
            if let Some(ref mfm) = mcu_fleet_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(mfm, "").map_err(fail)?;
            }
            let merkle_seal_val = load_checked_json(
                "release_merkle_seal",
                merkle_seal_obj,
                "gaia.release-merkle-seal",
            )?;
            if let Some(ref seal) = merkle_seal_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(seal, "").map_err(fail)?;
            }
            let quad_stab_val = load_checked_json(
                "mcu_quad_stability_gate",
                quad_stab_obj,
                "gaia.mcu-quad-stability-gate",
            )?;
            if let Some(ref quad) = quad_stab_val {
                crate::mcu_quad_stability_gate::reject_quad_forbidden_min_keys(quad, "")
                    .map_err(fail)?;
            }
            let boot_health_val =
                load_checked_json("boot_health_pack", boot_health_obj, "gaia.boot-health-pack")?;
            if let Some(ref bh) = boot_health_val {
                crate::mcu_latency_gate::reject_forbidden_min_keys(bh, "").map_err(fail)?;
            }
            let link_health_val = load_checked_json(
                "mcu_link_health_gate",
                link_health_obj,
                "gaia.mcu-link-health-gate",
            )?;
            if let Some(ref lh) = link_health_val {
                crate::mcu_link_health_gate::reject_link_forbidden_min_keys(lh, "")
                    .map_err(fail)?;
            }
            let optics_val =
                load_checked_json("mcu_optics_gate", optics_obj, "gaia.mcu-optics-gate")?;
            if let Some(ref opt) = optics_val {
                crate::mcu_optics_gate::reject_optics_forbidden_min_keys(opt, "").map_err(fail)?;
            }
            let clock_sync_val = load_checked_json(
                "mcu_clock_sync_gate",
                clock_sync_obj,
                "gaia.mcu-clock-sync-gate",
            )?;
            if let Some(ref clk) = clock_sync_val {
                crate::mcu_clock_sync_gate::reject_clock_forbidden_min_keys(clk, "")
                    .map_err(fail)?;
            }
            let frame_budget_val = load_checked_json(
                "mcu_frame_budget_gate",
                frame_budget_obj,
                "gaia.mcu-frame-budget-gate",
            )?;
            if let Some(ref fb) = frame_budget_val {
                crate::mcu_frame_budget_gate::reject_frame_budget_forbidden_min_keys(fb, "")
                    .map_err(fail)?;
            }
            let ota_rollout_val = load_checked_json(
                "mcu_ota_rollout_gate",
                ota_rollout_obj,
                "gaia.mcu-ota-rollout-gate",
            )?;
            if let Some(ref ota) = ota_rollout_val {
                crate::mcu_ota_rollout_gate::reject_ota_rollout_forbidden_min_keys(ota, "")
                    .map_err(fail)?;
            }
            let watchdog_val = load_checked_json(
                "mcu_watchdog_gate",
                watchdog_obj,
                "gaia.mcu-watchdog-gate",
            )?;
            if let Some(ref wdt) = watchdog_val {
                crate::mcu_watchdog_gate::reject_watchdog_forbidden_min_keys(wdt, "")
                    .map_err(fail)?;
            }
            let thermal_power_val = load_checked_json(
                "mcu_thermal_power_gate",
                thermal_power_obj,
                "gaia.mcu-thermal-power-gate",
            )?;
            if let Some(ref thm) = thermal_power_val {
                crate::mcu_thermal_power_gate::reject_thermal_power_forbidden_min_keys(thm, "")
                    .map_err(fail)?;
            }
            let nvram_health_val = load_checked_json(
                "mcu_nvram_health_gate",
                nvram_health_obj,
                "gaia.mcu-nvram-health-gate",
            )?;
            if let Some(ref nv) = nvram_health_val {
                crate::mcu_nvram_health_gate::reject_nvram_health_forbidden_min_keys(nv, "")
                    .map_err(fail)?;
            }
            let alert_val = load_checked_json("mcu_alert_gate", alert_obj, "gaia.mcu-alert-gate")?;
            if let Some(ref al) = alert_val {
                crate::mcu_alert_gate::reject_alert_forbidden_min_keys(al, "").map_err(fail)?;
            }
            let calib_session_val = load_checked_json(
                "mcu_calib_session_gate",
                calib_session_obj,
                "gaia.mcu-calib-session-gate",
            )?;
            if let Some(ref cs) = calib_session_val {
                crate::mcu_calib_session_gate::reject_calib_session_forbidden_min_keys(cs, "")
                    .map_err(fail)?;
            }
            let power_rails_val = load_checked_json(
                "mcu_power_rails_gate",
                power_rails_obj,
                "gaia.mcu-power-rails-gate",
            )?;
            if let Some(ref pr) = power_rails_val {
                crate::mcu_power_rails_gate::reject_power_rails_forbidden_min_keys(pr, "")
                    .map_err(fail)?;
            }
            let fleet_peers_val = load_checked_json(
                "mcu_fleet_peers_gate",
                fleet_peers_obj,
                "gaia.mcu-fleet-peers-gate",
            )?;
            if let Some(ref fp) = fleet_peers_val {
                crate::mcu_fleet_peers_gate::reject_fleet_peers_forbidden_min_keys(fp, "")
                    .map_err(fail)?;
            }
            let stage_prof_val = load_checked_json(
                "mcu_stage_profiler_gate",
                stage_prof_obj,
                "gaia.mcu-stage-profiler-gate",
            )?;
            if let Some(ref sp) = stage_prof_val {
                crate::mcu_stage_profiler_gate::reject_stage_profiler_forbidden_min_keys(sp, "")
                    .map_err(fail)?;
            }
            let frame_pacer_val = load_checked_json(
                "mcu_frame_pacer_gate",
                frame_pacer_obj,
                "gaia.mcu-frame-pacer-gate",
            )?;
            if let Some(ref fp) = frame_pacer_val {
                crate::mcu_frame_pacer_gate::reject_frame_pacer_forbidden_min_keys(fp, "")
                    .map_err(fail)?;
            }
            let mem_headroom_val = load_checked_json(
                "mcu_memory_headroom_gate",
                mem_headroom_obj,
                "gaia.mcu-memory-headroom-gate",
            )?;
            if let Some(ref mh) = mem_headroom_val {
                crate::mcu_memory_headroom_gate::reject_memory_headroom_forbidden_min_keys(mh, "")
                    .map_err(fail)?;
            }
            let exposure_val = load_checked_json(
                "mcu_exposure_gate",
                exposure_obj,
                "gaia.mcu-exposure-gate",
            )?;
            if let Some(ref ae) = exposure_val {
                crate::mcu_exposure_gate::reject_exposure_forbidden_min_keys(ae, "")
                    .map_err(fail)?;
            }
            let sla_val = load_checked_json(
                "mcu_max_latency_sla_gate",
                sla_obj,
                "gaia.mcu-max-latency-sla-gate",
            )?;
            if let Some(ref sla) = sla_val {
                crate::mcu_max_latency_sla_gate::reject_sla_forbidden_min_keys(sla, "")
                    .map_err(fail)?;
            }
            let smp_val = load_checked_json(
                "mcu_core_balance_gate",
                smp_obj,
                "gaia.mcu-core-balance-gate",
            )?;
            if let Some(ref smp) = smp_val {
                crate::mcu_core_balance_gate::reject_core_balance_forbidden_min_keys(smp, "")
                    .map_err(fail)?;
            }
            let dma_val = load_checked_json(
                "mcu_dma_contention_gate",
                dma_obj,
                "gaia.mcu-dma-contention-gate",
            )?;
            if let Some(ref dma) = dma_val {
                crate::mcu_dma_contention_gate::reject_dma_forbidden_min_keys(dma, "")
                    .map_err(fail)?;
            }
            let rol_val = load_checked_json(
                "mcu_health_rollup_gate",
                rol_obj,
                "gaia.mcu-health-rollup-gate",
            )?;
            if let Some(ref rol) = rol_val {
                crate::mcu_health_rollup_gate::reject_health_rollup_forbidden_min_keys(rol, "")
                    .map_err(fail)?;
            }
            let ws_val = load_checked_json(
                "mcu_work_scheduler_gate",
                ws_obj,
                "gaia.mcu-work-scheduler-gate",
            )?;
            if let Some(ref ws) = ws_val {
                crate::mcu_work_scheduler_gate::reject_work_scheduler_forbidden_min_keys(ws, "")
                    .map_err(fail)?;
            }
            let fb_val = load_checked_json(
                "mcu_fleet_beacons_gate",
                fb_obj,
                "gaia.mcu-fleet-beacons-gate",
            )?;
            if let Some(ref fb) = fb_val {
                crate::mcu_fleet_beacons_gate::reject_fleet_beacons_forbidden_min_keys(fb, "")
                    .map_err(fail)?;
            }
            let vc_val = load_checked_json(
                "mcu_vision_compliance_gate",
                vc_obj,
                "gaia.mcu-vision-compliance-gate",
            )?;
            if let Some(ref vc) = vc_val {
                crate::mcu_vision_compliance_gate::reject_vision_compliance_forbidden_min_keys(
                    vc, "",
                )
                .map_err(fail)?;
            }
            let vb_val = load_checked_json(
                "mcu_vision_budget_gate",
                vb_obj,
                "gaia.mcu-vision-budget-gate",
            )?;
            if let Some(ref vb) = vb_val {
                crate::mcu_vision_budget_gate::reject_vision_budget_forbidden_min_keys(vb, "")
                    .map_err(fail)?;
            }
            let ci_val = load_checked_json(
                "mcu_camera_integrity_gate",
                ci_obj,
                "gaia.mcu-camera-integrity-gate",
            )?;
            if let Some(ref ci) = ci_val {
                crate::mcu_camera_integrity_gate::reject_camera_integrity_forbidden_min_keys(
                    ci, "",
                )
                .map_err(fail)?;
            }
            let rl_val = load_checked_json(
                "mcu_relay_link_gate",
                rl_obj,
                "gaia.mcu-relay-link-gate",
            )?;
            if let Some(ref rl) = rl_val {
                crate::mcu_relay_link_gate::reject_relay_link_forbidden_min_keys(rl, "")
                    .map_err(fail)?;
            }
            let dh_val = load_checked_json(
                "mcu_display_health_gate",
                dh_obj,
                "gaia.mcu-display-health-gate",
            )?;
            if let Some(ref dh) = dh_val {
                crate::mcu_display_health_gate::reject_display_health_forbidden_min_keys(dh, "")
                    .map_err(fail)?;
            }
            let mr_val = load_checked_json(
                "mcu_media_receipt_gate",
                mr_obj,
                "gaia.mcu-media-receipt-gate",
            )?;
            if let Some(ref mr) = mr_val {
                crate::mcu_media_receipt_gate::reject_media_receipt_forbidden_min_keys(mr, "")
                    .map_err(fail)?;
            }
            let ne_val = load_checked_json(
                "mcu_node_executive_gate",
                ne_obj,
                "gaia.mcu-node-executive-gate",
            )?;
            if let Some(ref ne) = ne_val {
                crate::mcu_node_executive_gate::reject_node_executive_forbidden_min_keys(ne, "")
                    .map_err(fail)?;
            }
            let fe_val = load_checked_json(
                "mcu_fleet_executive_gate",
                fe_obj,
                "gaia.mcu-fleet-executive-gate",
            )?;
            if let Some(ref fe) = fe_val {
                crate::mcu_fleet_executive_gate::reject_fleet_executive_forbidden_min_keys(fe, "")
                    .map_err(fail)?;
            }
            let ops_val =
                load_checked_json("mcu_ops_health_gate", ops_obj, "gaia.mcu-ops-health-gate")?;
            if let Some(ref ops) = ops_val {
                crate::mcu_ops_health_gate::reject_ops_health_forbidden_min_keys(ops, "")
                    .map_err(fail)?;
            }
            let rel_gate_val = load_checked_json(
                "mcu_reliability_gate",
                rel_gate_obj,
                "gaia.mcu-reliability-gate",
            )?;
            if let Some(ref rel) = rel_gate_val {
                crate::mcu_reliability_gate::reject_reliability_forbidden_min_keys(rel, "")
                    .map_err(fail)?;
            }
            let periph_val = load_checked_json(
                "mcu_peripherals_health_gate",
                periph_obj,
                "gaia.mcu-peripherals-health-gate",
            )?;
            if let Some(ref periph) = periph_val {
                crate::mcu_peripherals_health_gate::reject_peripherals_health_forbidden_min_keys(
                    periph, "",
                )
                .map_err(fail)?;
            }
            let full_node_val = load_checked_json(
                "mcu_full_node_health_gate",
                full_node_obj,
                "gaia.mcu-full-node-health-gate",
            )?;
            if let Some(ref full) = full_node_val {
                crate::mcu_full_node_health_gate::reject_full_node_health_forbidden_min_keys(
                    full, "",
                )
                .map_err(fail)?;
            }
            let full_fleet_val = load_checked_json(
                "mcu_full_fleet_health_gate",
                full_fleet_obj,
                "gaia.mcu-full-fleet-health-gate",
            )?;
            if let Some(ref fleet) = full_fleet_val {
                crate::mcu_full_fleet_health_gate::reject_full_fleet_health_forbidden_min_keys(
                    fleet, "",
                )
                .map_err(fail)?;
            }
            let vision_pacing_val = load_checked_json(
                "mcu_vision_pacing_gate",
                vision_pacing_obj,
                "gaia.mcu-vision-pacing-gate",
            )?;
            if let Some(ref vp) = vision_pacing_val {
                crate::mcu_vision_pacing_gate::reject_vision_pacing_forbidden_min_keys(vp, "")
                    .map_err(fail)?;
            }
            let compute_eff_val = load_checked_json(
                "mcu_compute_efficiency_gate",
                compute_eff_obj,
                "gaia.mcu-compute-efficiency-gate",
            )?;
            if let Some(ref ce) = compute_eff_val {
                crate::mcu_compute_efficiency_gate::reject_compute_efficiency_forbidden_min_keys(
                    ce, "",
                )
                .map_err(fail)?;
            }
            let display_sub_val = load_checked_json(
                "mcu_display_subsystem_gate",
                display_sub_obj,
                "gaia.mcu-display-subsystem-gate",
            )?;
            if let Some(ref ds) = display_sub_val {
                crate::mcu_display_subsystem_gate::reject_display_subsystem_forbidden_min_keys(
                    ds, "",
                )
                .map_err(fail)?;
            }
            let arch_audit_val = load_checked_json(
                "mcu_arch_audit_gate",
                arch_audit_obj,
                "gaia.mcu-arch-audit-gate",
            )?;
            if let Some(ref aa) = arch_audit_val {
                crate::mcu_arch_audit_gate::reject_arch_audit_forbidden_min_keys(aa, "")
                    .map_err(fail)?;
            }

            let html = render_release_html(&ReleaseHtmlInputs {
                bundle: &bundle,
                sha256sums: &sha256sums,
                flash_manifest: flash_manifest.as_ref(),
                ota_catalog: ota_catalog.as_ref(),
                sbom: sbom.as_ref(),
                policy: policy.as_ref(),
                fleet_budget: budget_val.as_ref(),
                section_map: smap_val.as_ref(),
                bench: bench_val.as_ref(),
                clip_manifest: clip_manifest.as_ref(),
                elf_repro: repro_val.as_ref(),
                bench_compare_svg: svg_text.as_deref(),
                hardware_proof: hw_val.as_ref(),
                soak_summary: soak_val.as_ref(),
                web_bundle_manifest: web_manifest.as_ref(),
                image_inspect: insp_val.as_ref(),
                image_inspect_svg: insp_svg_text.as_deref(),
                bloat_diff: bloat_val.as_ref(),
                bloat_diff_svg: bloat_svg_text.as_deref(),
                symbol_audit: audit_val.as_ref(),
                firmware_sbom: fw_sbom.as_ref(),
                memory_budget: mem_budget_val.as_ref(),
                memory_budget_svg: mem_budget_svg_text.as_deref(),
                stack_budget: stack_budget_val.as_ref(),
                stack_budget_svg: stack_budget_svg_text.as_deref(),
                elf_strings_audit: elf_strings_val.as_ref(),
                partition_table: pt_val.as_ref(),
                mcu_image_pack: mcu_pack_val.as_ref(),
                flash_image_compose: fic_val.as_ref(),
                ota_sector_diff: ota_diff_val.as_ref(),
                mcu_budget_diff: mcu_bdiff_val.as_ref(),
                mcu_latency_gate: mcu_lat_val.as_ref(),
                ota_apply_verify: ota_apply_val.as_ref(),
                mcu_calib_gate: mcu_calib_val.as_ref(),
                nvs_pack: nvs_pack_val.as_ref(),
                mcu_fleet_manifest: mcu_fleet_val.as_ref(),
                release_merkle_seal: merkle_seal_val.as_ref(),
                mcu_quad_stability_gate: quad_stab_val.as_ref(),
                boot_health_pack: boot_health_val.as_ref(),
                mcu_link_health_gate: link_health_val.as_ref(),
                mcu_optics_gate: optics_val.as_ref(),
                mcu_clock_sync_gate: clock_sync_val.as_ref(),
                mcu_frame_budget_gate: frame_budget_val.as_ref(),
                mcu_ota_rollout_gate: ota_rollout_val.as_ref(),
                mcu_watchdog_gate: watchdog_val.as_ref(),
                mcu_thermal_power_gate: thermal_power_val.as_ref(),
                mcu_nvram_health_gate: nvram_health_val.as_ref(),
                mcu_alert_gate: alert_val.as_ref(),
                mcu_calib_session_gate: calib_session_val.as_ref(),
                mcu_power_rails_gate: power_rails_val.as_ref(),
                mcu_fleet_peers_gate: fleet_peers_val.as_ref(),
                mcu_stage_profiler_gate: stage_prof_val.as_ref(),
                mcu_frame_pacer_gate: frame_pacer_val.as_ref(),
                mcu_memory_headroom_gate: mem_headroom_val.as_ref(),
                mcu_exposure_gate: exposure_val.as_ref(),
                mcu_max_latency_sla_gate: sla_val.as_ref(),
                mcu_core_balance_gate: smp_val.as_ref(),
                mcu_dma_contention_gate: dma_val.as_ref(),
                mcu_health_rollup_gate: rol_val.as_ref(),
                mcu_work_scheduler_gate: ws_val.as_ref(),
                mcu_fleet_beacons_gate: fb_val.as_ref(),
                mcu_vision_compliance_gate: vc_val.as_ref(),
                mcu_vision_budget_gate: vb_val.as_ref(),
                mcu_camera_integrity_gate: ci_val.as_ref(),
                mcu_relay_link_gate: rl_val.as_ref(),
                mcu_display_health_gate: dh_val.as_ref(),
                mcu_media_receipt_gate: mr_val.as_ref(),
                mcu_node_executive_gate: ne_val.as_ref(),
                mcu_fleet_executive_gate: fe_val.as_ref(),
                mcu_ops_health_gate: ops_val.as_ref(),
                mcu_reliability_gate: rel_gate_val.as_ref(),
                mcu_peripherals_health_gate: periph_val.as_ref(),
                mcu_full_node_health_gate: full_node_val.as_ref(),
                mcu_full_fleet_health_gate: full_fleet_val.as_ref(),
                mcu_vision_pacing_gate: vision_pacing_val.as_ref(),
                mcu_compute_efficiency_gate: compute_eff_val.as_ref(),
                mcu_display_subsystem_gate: display_sub_val.as_ref(),
                mcu_arch_audit_gate: arch_audit_val.as_ref(),
            });
            std::fs::write(work.dir().join(HTML_FILE), html)
                .map_err(|e| fail(format!("writing {HTML_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("html"),
        object: made.outputs["html"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{FleetImageEntry, FleetTotals};
    use crate::firmware::{ElfManifestEntry, ImageManifestEntry};
    use crate::fleet_policy::{
        FLEET_POLICY_FORMAT, FLEET_POLICY_VERSION, PolicyGateResult, PolicyGateStatus,
    };
    use serde_json::json;

    #[test]
    fn renders_dark_mode_self_contained_html_escapes_xss_and_omits_min() {
        let bundle = FirmwareBundle {
            format: BUNDLE_FORMAT.into(),
            version: BUNDLE_VERSION,
            product: "demo-<script>alert(1)</script>".into(),
            images: vec![FleetImageEntry {
                name: "node_a".into(),
                target_triple: Some("riscv32imac-unknown-none-elf".into()),
                chip: Some("rv32-soc".into()),
                flash: None,
                elf: ElfManifestEntry {
                    path: "bin/app".into(),
                    sha256: "aa".repeat(32),
                    size_bytes: 2048,
                    text_bytes: 800,
                    rodata_bytes: 200,
                    data_bytes: 64,
                    bss_bytes: 128,
                    flash_bytes: 1064,
                    ram_bytes: 192,
                },
                image: ImageManifestEntry {
                    kind: "bin".into(),
                    sha256: "bb".repeat(32),
                    size_bytes: 1200,
                },
            }],
            totals: FleetTotals {
                image_count: 1,
                elf_bytes: 2048,
                text_bytes: 800,
                rodata_bytes: 200,
                data_bytes: 64,
                bss_bytes: 128,
                flash_bytes: 1064,
                ram_bytes: 192,
                image_bytes: 1200,
            },
        };
        let mut sums = BTreeMap::new();
        sums.insert("fleet-manifest.json".into(), "cc".repeat(32));
        sums.insert("images/node_a.bin".into(), "bb".repeat(32));

        let pol = FleetPolicyReport {
            format: FLEET_POLICY_FORMAT.into(),
            version: FLEET_POLICY_VERSION,
            product: bundle.product.clone(),
            passed: true,
            total_gates: 1,
            passed_gates: 1,
            failed_gates: 0,
            missing_formats: Vec::new(),
            gates: vec![PolicyGateResult {
                format: "gaia.release-verify".into(),
                version: Some(1),
                artifact_sha256: Some("dd".repeat(32)),
                status: PolicyGateStatus::Pass,
                detail: "2 files, sig=yes".into(),
            }],
        };

        let smap = json!({
            "format": "gaia.section-map",
            "version": 1,
            "elf": "bin/app",
            "crates": [
                {"name": "dsp", "text_bytes": 500, "rodata_bytes": 200, "data_bytes": 0, "bss_bytes": 0, "flash_bytes": 700, "ram_bytes": 0}
            ]
        });
        let bench = json!({
            "format": "gaia.bench-trend",
            "version": 1,
            "series": [{
                "board": "node_a",
                "width": 160,
                "height": 120,
                "first_fps_x10": 200,
                "latest_fps_x10": 280,
                "passed": true,
                "samples": [{"avg_us": 34000, "p50_us": 33000, "p90_us": 36000, "p99_us": 38000, "max_us": 41000}]
            }]
        });

        let clip = ClipManifest {
            format: CLIP_BUNDLE_FORMAT.into(),
            version: CLIP_BUNDLE_VERSION,
            name: "tags-r8".into(),
            width: 160,
            height: 120,
            fourcc: "R8".into(),
            frame_count: 1,
            fps_x10: 300,
            frame_bytes: 19_200,
            data_file: "frames.bin".into(),
            total_bytes: 19_200,
            sha256: "ee".repeat(32),
            crc32c: "12345678".into(),
            frames: vec![crate::clip_bundle::ClipFrameEntry {
                index: 0,
                offset: 0,
                size_bytes: 19_200,
                sha256: "ee".repeat(32),
                crc32c: "0x12345678".into(),
            }],
        };
        let repro = json!({
            "format": "gaia.elf-repro",
            "version": 1,
            "mode": "elf32-le",
            "reproducible": true,
            "whole_file_identical": false,
            "load_segments_identical": true,
            "first_sha256": "11".repeat(32),
            "second_sha256": "22".repeat(32),
            "total_sections": 2,
            "identical_sections": 1,
            "diff_sections": 0,
            "ignored_diff_sections": 1,
            "sections": [
                {"name": ".text", "status": "identical", "alloc": true, "kind": "PROGBITS", "first_size": 512, "second_size": 512},
                {"name": ".comment", "status": "ignored_diff", "alloc": false, "kind": "PROGBITS", "first_size": 10, "second_size": 10, "first_diff_offset": 4}
            ]
        });

        let hw_ver = json!({
            "format": "gaia.hardware-proof-verify",
            "version": 1,
            "verified": true,
            "dossier_sha256": "ab".repeat(32),
            "flashed_image_count": 2,
            "bench_row_count": 2,
            "zero_anomalies": true,
            "signature_verified": true,
            "signing_key_id": "0102030405060708"
        });
        let svg_chart = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"200\" height=\"40\"><rect width=\"200\" height=\"40\" fill=\"#0d1117\"/></svg>";

        let web_man = WebBundleManifest {
            format: crate::web_bundle::WEB_BUNDLE_FORMAT.into(),
            version: crate::web_bundle::WEB_BUNDLE_VERSION,
            assets_file: "assets.bin".into(),
            index_rs_file: "web_bundle_index.rs".into(),
            asset_count: 1,
            total_bytes: 512,
            max_total_bytes: Some(4096),
            prefer_gzip: false,
            gzip_asset_count: 0,
            immutable_asset_count: 0,
            skipped_duplicate_count: 0,
            spa_fallback: Some("/index.html".into()),
            assets_sha256: "ef".repeat(32),
            assets_crc32c: "87654321".into(),
            assets: vec![crate::web_bundle::WebAssetRecord {
                route: "/index.html".into(),
                path: "index.html".into(),
                mime_type: "text/html; charset=utf-8".into(),
                content_encoding: None,
                immutable: false,
                etag: "\"efefefefefefefef\"".into(),
                offset: 0,
                size_bytes: 512,
                sha256: "ef".repeat(32),
                crc32c: "87654321".into(),
            }],
        };

        let bloat = json!({
            "format": "gaia.bloat-diff",
            "version": 1,
            "passed": true,
            "arch": "RISC-V",
            "flash_delta": 128,
            "ram_delta": -32,
            "text_delta": 128,
            "rodata_delta": 0,
            "data_delta": 0,
            "bss_delta": -32,
            "added_count": 1,
            "grown_count": 0,
            "shrunk_count": 1,
            "removed_count": 0,
            "crates": [
                {"name": "dsp", "text_delta": 128, "rodata_delta": 0, "data_delta": 0, "bss_delta": -32, "flash_delta": 128, "ram_delta": -32}
            ],
            "top_changes": [
                {"status": "added", "name": "dsp::filter_step", "crate_name": "dsp", "section": ".text", "baseline_bytes": 0, "candidate_bytes": 128, "delta_bytes": 128}
            ]
        });
        let bloat_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"240\" height=\"60\"><text>Gaia ELF Flash Bloat Waterfall</text></svg>";
        let audit = json!({
            "format": "gaia.symbol-audit",
            "version": 1,
            "passed": true,
            "arch": "RISC-V",
            "profiles": ["no-soft-f64", "no-core-fmt"],
            "total_symbols_scanned": 42,
            "symtab_symbols": 42,
            "dynsym_symbols": 0,
            "offending_count": 0,
            "offending_bytes": 0,
            "allowlisted_count": 0,
            "offending": []
        });

        let mcu_bdiff = json!({
            "format": "gaia.mcu-budget-diff",
            "version": 1,
            "baseline_profile": "flash-4m-core",
            "candidate_profile": "flash-4m-core",
            "baseline_bundle_sha256": "11".repeat(32),
            "candidate_bundle_sha256": "22".repeat(32),
            "baseline_passed": true,
            "candidate_passed": true,
            "flash_total": {"baseline_bytes": 60000, "candidate_bytes": 62048, "delta_bytes": 2048, "candidate_headroom_bytes": 2297248, "candidate_passed": true},
            "flash_app": {"baseline_bytes": 52000, "candidate_bytes": 54048, "delta_bytes": 2048, "candidate_headroom_bytes": 1518816, "candidate_passed": true},
            "flash_web": {"baseline_bytes": 8000, "candidate_bytes": 8000, "delta_bytes": 0, "candidate_headroom_bytes": 778432, "candidate_passed": true},
            "sram": {"baseline_bytes": 8192, "candidate_bytes": 8704, "delta_bytes": 512, "candidate_headroom_bytes": 318976, "candidate_passed": true},
            "psram": {"baseline_bytes": 0, "candidate_bytes": 0, "delta_bytes": 0, "candidate_headroom_bytes": 0, "candidate_passed": true},
            "elf_text_delta_bytes": 2048,
            "elf_rodata_delta_bytes": 0,
            "elf_data_delta_bytes": 0,
            "elf_bss_delta_bytes": 512,
            "web_asset_count_delta": 0,
            "added_forbidden_symbols": [],
            "removed_forbidden_symbols": ["__aeabi_dadd"],
            "candidate_offending_symbol_count": 0
        });
        let mcu_lat = json!({
            "format": "gaia.mcu-latency-gate",
            "version": 1,
            "product": "demo",
            "passed": true,
            "row_count": 1,
            "passed_rows": 1,
            "failed_rows": 0,
            "ceilings": {"max_frame_us": 33333, "p99_frame_us": 30000, "max_det_us": 10000, "max_spike_ratio_x100": 200},
            "worst_avg_us": 16500,
            "worst_p50_us": 16000,
            "worst_p90_us": 19500,
            "worst_p99_us": 22000,
            "worst_max_us": 25000,
            "worst_det_us": 6200,
            "worst_spike_ratio_x100": 156,
            "worst_guaranteed_fps_x10": 400,
            "rows": [{
                "label": "node_a",
                "avg_us": 16500,
                "p50_us": 16000,
                "p90_us": 19500,
                "p99_us": 22000,
                "max_us": 25000,
                "max_det_us": 6200,
                "spike_ratio_x100": 156,
                "guaranteed_fps_x10": 400,
                "passed": true
            }]
        });

        let ota_apply = json!({
            "format": "gaia.ota-apply-verify",
            "version": 1,
            "pass": true,
            "verified": true,
            "byte_exact": true,
            "manifest_cross_checked": true,
            "sector_size": 4096,
            "total_sectors": 16,
            "copied_sectors": 12,
            "erased_sectors": 2,
            "written_sectors": 2,
            "reconstructed_size_bytes": 65536,
            "patch_sha256": "33".repeat(32),
            "reconstructed_sha256": "44".repeat(32),
            "expected_sha256": "44".repeat(32)
        });

        let mcu_calib = json!({
            "format": "gaia.mcu-calib-gate",
            "version": 1,
            "pass": true,
            "verified": true,
            "camera_id": 0,
            "seq": 1,
            "source": "factory",
            "width": 640,
            "height": 480,
            "hfov_deg_x100": 5460,
            "vfov_deg_x100": 4231,
            "focal_ratio_x1000": 1000,
            "reproj_err_milli_px": 180,
            "blob_size_bytes": 128,
            "blob_crc32c": "a1b2c3d4",
            "blob_sha256": "55".repeat(32)
        });

        let nvs_pack = json!({
            "format": "gaia.nvs-pack",
            "version": 1,
            "pass": true,
            "verified": true,
            "namespace": "factory",
            "calib_key": "calib_dmca",
            "partition_size_bytes": 24576,
            "page_count": 6,
            "active_pages": 1,
            "empty_spare_pages": 5,
            "entry_count": 4,
            "calib_dmca_crc32c": "a1b2c3d4",
            "nvs_crc32c": "deadbeef",
            "nvs_sha256": "66".repeat(32)
        });

        let html = render_release_html(&ReleaseHtmlInputs {
            bundle: &bundle,
            sha256sums: &sums,
            flash_manifest: None,
            ota_catalog: None,
            sbom: None,
            policy: Some(&pol),
            fleet_budget: None,
            section_map: Some(&smap),
            bench: Some(&bench),
            clip_manifest: Some(&clip),
            elf_repro: Some(&repro),
            bench_compare_svg: Some(svg_chart),
            hardware_proof: Some(&hw_ver),
            soak_summary: None,
            web_bundle_manifest: Some(&web_man),
            image_inspect: None,
            image_inspect_svg: None,
            bloat_diff: Some(&bloat),
            bloat_diff_svg: Some(bloat_svg),
            symbol_audit: Some(&audit),
            firmware_sbom: None,
            memory_budget: None,
            memory_budget_svg: None,
            stack_budget: None,
            stack_budget_svg: None,
            elf_strings_audit: None,
            partition_table: None,
            mcu_image_pack: None,
            flash_image_compose: None,
            ota_sector_diff: None,
            mcu_budget_diff: Some(&mcu_bdiff),
            mcu_latency_gate: Some(&mcu_lat),
            ota_apply_verify: Some(&ota_apply),
            mcu_calib_gate: Some(&mcu_calib),
            nvs_pack: Some(&nvs_pack),
            mcu_fleet_manifest: Some(&json!({
                "format": "gaia.mcu-fleet-manifest",
                "version": 1,
                "product": "demo",
                "release_version": "1.2.3",
                "git_rev": "deadbeef01",
                "target_count": 2,
                "architecture_count": 2,
                "architectures": ["riscv32imafc-unknown-none-elf", "xtensa-esp32s3-none-elf"],
                "fleet_worst_max_us": 20000,
                "fleet_floor_fps_x10": 500,
                "all_pass": true,
                "pass": true,
                "verified": true,
                "targets": [{
                    "target_triple": "riscv32imafc-unknown-none-elf",
                    "role": "vision-node",
                    "memory": {
                        "flash_headroom_bytes": 1048576,
                        "sram_headroom_bytes": 131072,
                        "psram_used_bytes": 0
                    },
                    "digests": {
                        "app_sha256": "11".repeat(32),
                        "factory_image_sha256": "22".repeat(32),
                        "nvs_sha256": "33".repeat(32),
                        "ota_delta_sha256": "44".repeat(32),
                        "dmca_crc32c": "cafebabe"
                    },
                    "worst_max_us": 20000,
                    "floor_fps_x10": 500,
                    "passed": true
                }]
            })),
            release_merkle_seal: Some(&json!({
                "format": "gaia.release-merkle-seal",
                "version": 1,
                "pass": true,
                "verified": true,
                "leaf_count": 7,
                "tree_depth": 3,
                "total_bytes": 32768,
                "merkle_root_sha256": "fe".repeat(32),
                "leaves": [{
                    "leaf_index": 0,
                    "logical_name": "flash-image.bin",
                    "byte_len": 16384,
                    "sha256": "aa".repeat(32),
                    "leaf_hash_sha256": "bb".repeat(32),
                    "merkle_proof": ["cc".repeat(32), "dd".repeat(32), "ee".repeat(32)]
                }]
            })),
            mcu_quad_stability_gate: Some(&json!({
                "format": "gaia.mcu-quad-stability-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 1,
                "total_frames_ok": 240,
                "total_tags_observed": 480,
                "worst_jitter_max_mpx": 1420,
                "worst_skew_max_pct_x100": 490,
                "total_pose_flips": 0,
                "total_drift_events": 0,
                "total_skew_rejects": 1,
                "targets": [{
                    "label": "cam-0",
                    "frames_ok": 240,
                    "tags_observed": 480,
                    "corner_jitter_mpx": { "avg_mpx": 450, "p50_mpx": 400, "p90_mpx": 850, "p99_mpx": 1150, "max_mpx": 1420 },
                    "opp_side_skew_pct_x100": { "avg_pct_x100": 180, "p90_pct_x100": 340, "max_pct_x100": 490 },
                    "pose_flip_count": 0,
                    "drift_events": 0,
                    "skew_rejects": 1,
                    "passed": true
                }]
            })),
            boot_health_pack: Some(&json!({
                "format": "gaia.boot-health-pack",
                "version": 1,
                "pass": true,
                "verified": true,
                "magic": "DMBH",
                "wire_version": 1,
                "blob_file": "boot.dmbh.bin",
                "blob_size_bytes": 64,
                "seq": 0,
                "active_slot": "A",
                "state": "confirmed",
                "boot_attempts": 0,
                "max_boot_attempts": 3,
                "last_reset_reason": "power_on",
                "rollback_count": 0,
                "stable_frames_required": 150,
                "app_size_bytes": 16384,
                "app_sha256": "12".repeat(32),
                "confirmed_image_crc32c": "89abcdef",
                "pending_image_crc32c": "00000000",
                "blob_crc32c": "76543210",
                "blob_sha256": "34".repeat(32)
            })),
            mcu_link_health_gate: Some(&json!({
                "format": "gaia.mcu-link-health-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 1,
                "passed_targets": 1,
                "failed_targets": 0,
                "primary_transport": "usb_ncm",
                "transports": ["usb_ncm"],
                "worst_rtt_avg_us": 5400,
                "worst_rtt_p50_us": 5100,
                "worst_rtt_p90_us": 7200,
                "worst_rtt_p99_us": 8900,
                "worst_rtt_max_us": 9700,
                "worst_browser_hdr_rtt_us": 9700,
                "worst_loss_permille": 0,
                "total_crc_errors": 0,
                "total_api_ok": 8,
                "total_api_total": 8,
                "all_burst_ok": true,
                "total_preview_jpeg_bytes": 18432,
                "targets": [{
                    "label": "node-ncm",
                    "transport": "usb_ncm",
                    "rtt_us": { "avg_us": 5400, "p50_us": 5100, "p90_us": 7200, "p99_us": 8900, "max_us": 9700 },
                    "crc_errors": 0,
                    "loss_permille": 0,
                    "browser_hdr_rtt_us": 9700,
                    "api_ok_count": 8,
                    "api_total": 8,
                    "concurrent_burst_ok": true,
                    "preview_jpeg_bytes": 18432,
                    "passed": true
                }]
            })),
            mcu_optics_gate: Some(&json!({
                "format": "gaia.mcu-optics-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 1,
                "passed_targets": 1,
                "failed_targets": 0,
                "floor_sharpness_p50_x100": 1420,
                "peak_sharpness_max_x100": 1680,
                "all_focus_peaked": true,
                "worst_exposure_us": 3800,
                "worst_ae_gain_q8": 288,
                "worst_highlight_clip_permille": 12,
                "all_motion_blur_capped": true,
                "all_awb_settled": true,
                "representative_cct_kelvin": 5400,
                "targets": [{
                    "label": "cam-front",
                    "focus": {
                        "sharpness": { "avg_x100": 1430, "p50_x100": 1420, "p90_x100": 1540, "p99_x100": 1610, "max_x100": 1680 },
                        "peaked": true
                    },
                    "ae": {
                        "exposure_us": 3800,
                        "gain_q8": 288,
                        "anti_flicker_hz": 60,
                        "motion_blur_capped": true,
                        "clipped_highlight_permille": 12
                    },
                    "awb": {
                        "gains_q8": [332, 256, 308],
                        "cct_kelvin_est": 5400,
                        "settled": true
                    },
                    "passed": true
                }]
            })),
            mcu_clock_sync_gate: Some(&json!({
                "format": "gaia.mcu-clock-sync-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 1,
                "passed_targets": 1,
                "failed_targets": 0,
                "all_locked": true,
                "worst_residual_p99_us": 120,
                "worst_residual_max_us": 160,
                "worst_rtt_p99_us": 4200,
                "worst_rtt_max_us": 4800,
                "worst_abs_drift_ppm_q8": 384,
                "worst_trigger_skew_max_us": 180,
                "total_triggers_armed": 240,
                "total_triggers_missed": 0,
                "targets": [{
                    "label": "node-a",
                    "lock_state": "locked",
                    "residual_us": { "avg_us": 60, "p50_us": 55, "p90_us": 95, "p99_us": 120, "max_us": 160 },
                    "rtt_us": { "avg_us": 2600, "p50_us": 2500, "p90_us": 3400, "p99_us": 4200, "max_us": 4800 },
                    "drift_ppm_q8": -384,
                    "trigger_skew_max_us": 180,
                    "triggers_armed": 240,
                    "triggers_missed": 0,
                    "passed": true
                }]
            })),
            mcu_frame_budget_gate: Some(&json!({
                "format": "gaia.mcu-frame-budget-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 1,
                "passed_targets": 1,
                "failed_targets": 0,
                "all_camera_healthy": true,
                "worst_total_p99_us": 22900,
                "worst_total_max_us": 24800,
                "worst_detect_max_us": 6400,
                "worst_overrun_permille": 0,
                "total_frames": 3000,
                "total_deadline_overruns": 0,
                "total_shed_discovery": 0,
                "total_shed_encode": 1,
                "union_active_fault_mask": 0,
                "union_sticky_fault_mask": 0,
                "total_recovery_attempts": 0,
                "worst_floor_fps_x10": 403,
                "targets": [{
                    "label": "cam-front",
                    "target_period_us": 33333,
                    "total_us": { "avg_us": 16800, "p50_us": 16200, "p90_us": 20400, "p99_us": 22900, "max_us": 24800 },
                    "detect_us": { "avg_us": 5100, "p50_us": 4900, "p90_us": 5800, "p99_us": 6200, "max_us": 6400 },
                    "deadline_overruns": 0,
                    "frames_total": 3000,
                    "overrun_permille": 0,
                    "floor_fps_x10": 403,
                    "shed_discovery_count": 0,
                    "shed_encode_count": 1,
                    "camera_fault_state": "healthy",
                    "active_fault_mask": 0,
                    "sticky_fault_mask": 0,
                    "recovery_attempts": 0,
                    "passed": true
                }]
            })),
            mcu_ota_rollout_gate: Some(&json!({
                "format": "gaia.mcu-ota-rollout-gate",
                "version": 1,
                "product": "demo",
                "pass": true,
                "passed": true,
                "verified": true,
                "target_count": 2,
                "passed_targets": 2,
                "failed_targets": 0,
                "primary_phase": "commit",
                "confirmed_count": 2,
                "rollback_count": 0,
                "all_confirmed": true,
                "worst_boot_attempt": 1,
                "floor_uptime_ms": 45000,
                "floor_healthy_ticks": 30,
                "distinct_staged_crc32c": ["89abcdef"],
                "targets": [{
                    "label": "node-a",
                    "phase": "commit",
                    "slot_state": "confirmed",
                    "boot_attempt": 1,
                    "max_trial_boots": 3,
                    "uptime_ms": 45000,
                    "required_uptime_ms": 30000,
                    "healthy_ticks": 30,
                    "required_healthy_ticks": 20,
                    "rollback_reason": "none",
                    "staged_image_crc32c": "89abcdef",
                    "passed": true
                }]
            })),
            mcu_watchdog_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-watchdog-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "passed_targets": 1,
                        "failed_targets": 0,
                        "total_tasks": 2,
                        "total_critical_tasks": 2,
                        "total_starvation_events": 0,
                        "union_hung_critical_mask": 0,
                        "total_overdue_count": 0,
                        "worst_critical_utilization_permille": 650,
                        "worst_critical_gap_p99_ms": 210,
                        "worst_critical_gap_max_ms": 260,
                        "floor_soak_duration_ms": 90000,
                        "targets": [{
                            "label": "node-a",
                            "task_count": 2,
                            "critical_task_count": 2,
                            "hung_critical_mask": 0,
                            "wdt_starvation_events": 0,
                            "soak_duration_ms": 90000,
                            "total_overdue_count": 0,
                            "worst_critical_utilization_permille": 650,
                            "worst_critical_gap_p99_ms": 210,
                            "worst_critical_gap_max_ms": 260,
                            "tasks": [{
                                "name": "detect",
                                "critical": true,
                                "timeout_ms": 400,
                                "heartbeat_gap_ms": { "avg_ms": 90, "p50_ms": 85, "p90_ms": 160, "p99_ms": 210, "max_ms": 260 },
                                "overdue_count": 0,
                                "utilization_permille": 650,
                                "passed": true
                            }],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("watchdog json"),
            ),
            mcu_thermal_power_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-thermal-power-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 2,
                        "passed_targets": 2,
                        "failed_targets": 0,
                        "worst_zone": "warm",
                        "worst_temp_p99_c_x10": 635,
                        "worst_temp_max_c_x10": 645,
                        "worst_thermal_rise_c_x10": 405,
                        "worst_power_p99_mw": 2950,
                        "worst_power_max_mw": 3100,
                        "worst_throttle_permille": 25,
                        "total_time_in_throttle_ms": 3000,
                        "total_critical_entries": 0,
                        "floor_soak_duration_ms": 90000,
                        "targets": [{
                            "label": "node-b",
                            "zone": "warm",
                            "temp_c_x10": { "avg": 595, "p50": 590, "p90": 620, "p99": 635, "max": 645 },
                            "power_mw": { "avg": 2600, "p50": 2550, "p90": 2800, "p99": 2950, "max": 3100 },
                            "ambient_c_x10": 240,
                            "thermal_rise_c_x10": 405,
                            "time_in_throttle_ms": 3000,
                            "soak_duration_ms": 120000,
                            "throttle_permille": 25,
                            "critical_entries": 0,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("thermal power json"),
            ),
            mcu_nvram_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-nvram-health-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 2,
                        "passed_targets": 2,
                        "failed_targets": 0,
                        "total_slot_capacity": 64,
                        "total_valid_records": 17,
                        "worst_occupancy_permille": 375,
                        "total_corrupt_discarded": 0,
                        "total_wraps": 1,
                        "total_boot_events": 4,
                        "total_wdt_starve_events": 0,
                        "total_camera_fault_events": 1,
                        "total_thermal_critical_events": 0,
                        "total_ota_rollback_events": 0,
                        "total_link_failover_events": 1,
                        "targets": [{
                            "label": "node-a",
                            "slot_capacity": 32,
                            "valid_records": 12,
                            "occupancy_permille": 375,
                            "corrupt_discarded": 0,
                            "wraps": 1,
                            "boot_events": 3,
                            "wdt_starve_events": 0,
                            "camera_fault_events": 1,
                            "thermal_critical_events": 0,
                            "ota_rollback_events": 0,
                            "link_failover_events": 0,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("nvram health json"),
            ),
            mcu_alert_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-alert-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 2,
                        "passed_targets": 2,
                        "failed_targets": 0,
                        "healthy_targets": 2,
                        "unhealthy_targets": 0,
                        "worst_severity": "warning",
                        "combined_alert_bitmask": 2304,
                        "total_fatal_count": 0,
                        "total_critical_count": 0,
                        "total_warning_count": 1,
                        "total_active_alerts": 2,
                        "targets": [{
                            "label": "node-b",
                            "highest_severity": "warning",
                            "alert_bitmask": 2304,
                            "fatal_count": 0,
                            "critical_count": 0,
                            "warning_count": 1,
                            "healthy_for_production": true,
                            "alerts": [
                                { "code": "clock_unlocked", "severity": "warning", "subsystem": "clock", "value_u32": 1 },
                                { "code": "awb_unsettled", "severity": "info", "subsystem": "awb", "value_u32": 5200 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("alert gate json"),
            ),
            mcu_calib_session_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-calib-session-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 2,
                        "passed_targets": 2,
                        "failed_targets": 0,
                        "converged_targets": 2,
                        "unconverged_targets": 0,
                        "floor_cells_covered": 32,
                        "floor_shots_accepted": 30,
                        "worst_reprojection_rms_mpx": 210,
                        "worst_reprojection_max_mpx": 540,
                        "common_scale_mask": 7,
                        "common_tilt_mask": 15,
                        "targets": [{
                            "label": "cam-b",
                            "grid_mask": 4294967295,
                            "cells_covered": 32,
                            "coverage_permille": 666,
                            "shots_accepted": 30,
                            "scale_mask": 7,
                            "tilt_mask": 15,
                            "reprojection_rms_mpx": 210,
                            "reprojection_max_mpx": 540,
                            "fx_x10": 6125,
                            "fy_x10": 6118,
                            "k1_x10000": -2150,
                            "k2_x10000": 420,
                            "converged": true,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("calib session json"),
            ),
            mcu_power_rails_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-power-rails-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 2,
                        "passed_targets": 2,
                        "failed_targets": 0,
                        "total_rails": 3,
                        "total_faulted_rails": 0,
                        "worst_total_power_mw": 4120,
                        "worst_poe_utilization_permille": 318,
                        "combined_faulted_rail_mask": 0,
                        "total_brownout_events": 0,
                        "worst_health": "nominal",
                        "targets": [{
                            "label": "node-b",
                            "total_power_mw": 4120,
                            "poe_class_budget_mw": 12950,
                            "poe_utilization_permille": 318,
                            "faulted_rail_mask": 0,
                            "brownout_imminent": false,
                            "brownout_events": 0,
                            "worst_health": "nominal",
                            "rail_count": 2,
                            "faulted_rail_count": 0,
                            "passed": true,
                            "rails": [{
                                "name": "3V3_SOC",
                                "critical": true,
                                "nominal_mv": 3300,
                                "lowest_mv": 3240,
                                "peak_mv": 3330,
                                "undervolt_floor_mv": 3135,
                                "overvolt_ceiling_mv": 3465,
                                "power_mw": { "avg": 1720, "p50": 1700, "p90": 1820, "p99": 1890, "max": 1920 },
                                "health": "nominal",
                                "passed": true
                            }]
                        }]
                    }"#,
                )
                .expect("power rails json"),
            ),
            mcu_fleet_peers_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-fleet-peers-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "passed_targets": 1,
                        "failed_targets": 0,
                        "floor_online_peers": 3,
                        "total_online_peers": 3,
                        "total_degraded_peers": 0,
                        "total_stale_evicted": 0,
                        "coordinators_present": 1,
                        "worst_rtt_p99_us": 3400,
                        "worst_rtt_max_us": 3600,
                        "worst_temp_max_c_x10": 595,
                        "targets": [{
                            "label": "fleet",
                            "online_peers": 3,
                            "degraded_peers": 0,
                            "stale_evicted": 0,
                            "coordinator_id": 1,
                            "rtt_us": { "avg": 2400, "p50": 2200, "p90": 3100, "p99": 3400, "max": 3600 },
                            "temp_c_x10": { "avg": 555, "p50": 550, "p90": 585, "p99": 595, "max": 595 },
                            "peer_count": 1,
                            "stale_peer_count": 0,
                            "passed": true,
                            "peers": [{
                                "peer_id": 1,
                                "name_tag": "cam-lead",
                                "ipv4": "10.0.0.11",
                                "transport": "ethernet",
                                "role": "coordinator",
                                "alert_bitmask": 0,
                                "highest_severity": "none",
                                "degraded": false,
                                "temp_c_x10": 520,
                                "fps_x10": 412,
                                "rtt_us": 1400,
                                "stale": false
                            }]
                        }]
                    }"#,
                )
                .expect("fleet peers json"),
            ),
            mcu_stage_profiler_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-stage-profiler-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "passed_targets": 1,
                        "failed_targets": 0,
                        "worst_total_p99_us": 18500,
                        "worst_total_max_us": 21200,
                        "worst_lifetime_max_us": 22400,
                        "total_spike_count": 0,
                        "worst_unaccounted_us": 600,
                        "worst_dominant_stage": "det",
                        "worst_dominant_stage_us": 13000,
                        "worst_dominant_share_permille": 613,
                        "targets": [{
                            "label": "pipeline",
                            "total": { "avg_us": 17400, "p50_us": 17100, "p90_us": 18000, "p99_us": 18500, "max_us": 21200, "lifetime_max_us": 22400 },
                            "spike_threshold_us": 40000,
                            "spike_count": 0,
                            "stage_count": 2,
                            "stages": [
                                { "tag": "wait", "avg_us": 1400, "p50_us": 1300, "p90_us": 1800, "p99_us": 2000, "max_us": 2400, "lifetime_max_us": 2600 },
                                { "tag": "det", "avg_us": 11200, "p50_us": 11000, "p90_us": 12100, "p99_us": 12600, "max_us": 13200, "lifetime_max_us": 13800 }
                            ],
                            "worst_frame": {
                                "frame_idx": 84,
                                "total_us": 21200,
                                "dominant_stage": "det",
                                "dominant_stage_us": 13000,
                                "dominant_share_permille": 613,
                                "unaccounted_us": 600,
                                "stage_us": [
                                    { "tag": "wait", "us": 2200 },
                                    { "tag": "det", "us": 13000 }
                                ]
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("stage profiler json"),
            ),
            mcu_frame_pacer_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-frame-pacer-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "passed_targets": 1,
                        "failed_targets": 0,
                        "worst_pacing_verdict": "locked",
                        "floor_on_time_permille": 1000,
                        "total_severe_slip_frames": 0,
                        "total_vsync_timeout_count": 0,
                        "total_underrun_count": 0,
                        "worst_frame_period_p99_us": 33600,
                        "worst_frame_period_max_us": 33800,
                        "worst_capture_wait_max_us": 2600,
                        "worst_display_vsync_max_us": 1600,
                        "targets": [{
                            "label": "pacer",
                            "nominal_period_us": 33333,
                            "frames": 120,
                            "on_time_frames": 120,
                            "jitter_frames": 0,
                            "single_slip_frames": 0,
                            "double_slip_frames": 0,
                            "severe_slip_frames": 0,
                            "vsync_timeout_count": 0,
                            "underrun_count": 0,
                            "on_time_permille": 1000,
                            "pacing_verdict": "locked",
                            "frame_period_us": { "avg_us": 33340, "p50_us": 33333, "p90_us": 33450, "p99_us": 33600, "max_us": 33800, "lifetime_max_us": 34000 },
                            "capture_wait_us": { "avg_us": 2100, "p50_us": 2050, "p90_us": 2300, "p99_us": 2450, "max_us": 2600, "lifetime_max_us": 2800 },
                            "display_vsync_us": { "avg_us": 1200, "p50_us": 1150, "p90_us": 1350, "p99_us": 1450, "max_us": 1600, "lifetime_max_us": 1700 },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("frame pacer json"),
            ),
            mcu_memory_headroom_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-memory-headroom-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "passed_targets": 1,
                        "failed_targets": 0,
                        "psram_present_targets": 1,
                        "worst_health": "nominal",
                        "worst_sram_util_permille": 540,
                        "worst_psram_util_permille": 280,
                        "worst_stack_util_permille": 500,
                        "worst_heap_frag_permille": 250,
                        "total_oom_events": 0,
                        "total_lifetime_oom_events": 0,
                        "targets": [{
                            "label": "memory",
                            "health": "nominal",
                            "samples": 120,
                            "oom_events": 0,
                            "lifetime_oom_events": 0,
                            "sram": {
                                "present": true,
                                "total_bytes": 524288,
                                "used_bytes": 262144,
                                "free_bytes": 262144,
                                "largest_free_bytes": 204800,
                                "util_permille": 500,
                                "window_max_util_permille": 540,
                                "frag_permille": 218,
                                "window_max_frag_permille": 250,
                                "used_kb": { "avg": 248, "p50": 246, "p90": 262, "p99": 270, "max": 276, "lifetime_max": 280 }
                            },
                            "psram": {
                                "present": true,
                                "total_bytes": 16777216,
                                "used_bytes": 4194304,
                                "free_bytes": 12582912,
                                "largest_free_bytes": 10485760,
                                "util_permille": 250,
                                "window_max_util_permille": 280,
                                "frag_permille": 166,
                                "window_max_frag_permille": 190,
                                "used_kb": { "avg": 3950, "p50": 3900, "p90": 4120, "p99": 4300, "max": 4500, "lifetime_max": 4600 }
                            },
                            "stack": {
                                "util_permille": 468,
                                "window_max_util_permille": 500,
                                "cores": [
                                    { "core": 0, "total_bytes": 32768, "used_bytes": 15360, "util_permille": 468, "lifetime_peak_bytes": 16384 },
                                    { "core": 1, "total_bytes": 16384, "used_bytes": 6144, "util_permille": 375, "lifetime_peak_bytes": 6656 }
                                ],
                                "peak_bytes": { "avg": 14800, "p50": 14500, "p90": 15600, "p99": 16000, "max": 16384, "lifetime_max": 16384 }
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("memory headroom json"),
            ),
            mcu_exposure_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-exposure-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "worst_health": "nominal",
                        "total_frames": 120,
                        "total_budget_exceeded_frames": 0,
                        "total_clipped_frames": 0,
                        "total_saturated_gain_frames": 0,
                        "total_underexposed_frames": 0,
                        "total_fault_frames": 0,
                        "total_lifetime_fault_frames": 0,
                        "worst_exposure_p99_us": 9500,
                        "worst_exposure_max_us": 10000,
                        "worst_gain_q8_max": 768,
                        "worst_mean_luma_max": 140,
                        "targets": [{
                            "label": "cam-0",
                            "health": "nominal",
                            "window": {
                                "frames": 120,
                                "budget_exceeded_frames": 0,
                                "clipped_frames": 0,
                                "saturated_gain_frames": 0,
                                "underexposed_frames": 0,
                                "fault_frames": 0
                            },
                            "lifetime": {
                                "frames": 360,
                                "fault_frames": 0
                            },
                            "exposure_us": { "samples": 120, "avg": 8250, "p50": 8000, "p90": 9000, "p99": 9500, "max": 10000, "lifetime_max": 11000 },
                            "gain_q8": { "samples": 120, "avg": 512, "p50": 512, "p90": 576, "p99": 640, "max": 768, "lifetime_max": 768 },
                            "mean_luma": { "samples": 120, "avg": 122, "p50": 120, "p90": 130, "p99": 136, "max": 140, "lifetime_max": 145 },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("exposure json"),
            ),
            mcu_max_latency_sla_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-max-latency-sla-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "passed": true,
                        "verified": true,
                        "target_count": 1,
                        "worst_verdict": "compliant",
                        "worst_recommended_action": "none",
                        "floor_compliance_permille": 1000,
                        "floor_lifetime_compliance_permille": 1000,
                        "total_frames": 120,
                        "total_breach_frames": 0,
                        "total_stage_breach_count": 0,
                        "worst_consecutive_breach_streak": 0,
                        "worst_loop_window_max_us": 24800,
                        "targets": [{
                            "label": "node-0",
                            "verdict": "compliant",
                            "recommended_action": "none",
                            "loop_max_budget_us": 33333,
                            "compliance_permille": 1000,
                            "breach_frames": 0,
                            "loop_window_max_us": 24800,
                            "max_breach_streak": 0,
                            "worst_offender_stage": "",
                            "stages": [
                                { "idx": 0, "tag": "wait", "max_budget_us": 4000, "window_max_us": 1500, "lifetime_max_us": 1800, "breach_count": 0, "consecutive_breach_streak": 0, "worst_breach_excess_us": 0 },
                                { "idx": 1, "tag": "det", "max_budget_us": 20000, "window_max_us": 14200, "lifetime_max_us": 15000, "breach_count": 0, "consecutive_breach_streak": 0, "worst_breach_excess_us": 0 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("sla json"),
            ),
            mcu_core_balance_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-core-balance-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_health": "balanced",
                        "floor_parallel_efficiency_permille": 960,
                        "floor_lifetime_parallel_efficiency_permille": 950,
                        "worst_core0_p99_permille": 550,
                        "worst_core0_max_permille": 560,
                        "worst_core1_p99_permille": 530,
                        "worst_core1_max_permille": 540,
                        "worst_imbalance_p99_permille": 88,
                        "worst_imbalance_max_permille": 100,
                        "total_starved_peer_frames": 0,
                        "total_saturated_core0_frames": 0,
                        "total_saturated_core1_frames": 0,
                        "total_saturated_frames": 0,
                        "total_skewed_frames": 0,
                        "targets": [{
                            "label": "target-0",
                            "health": "balanced",
                            "parallel_efficiency_permille": 960,
                            "lifetime_parallel_efficiency_permille": 950,
                            "window": { "frames": 120, "saturated_core0_frames": 0, "saturated_core1_frames": 0, "starved_peer_frames": 0, "skewed_frames": 0 },
                            "core0_permille": { "p50": 508, "p99": 550, "max": 560 },
                            "core1_permille": { "p50": 488, "p99": 530, "max": 540 },
                            "imbalance_permille": { "p50": 40, "p99": 88, "max": 100 },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("smp json"),
            ),
            mcu_dma_contention_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-dma-contention-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_health": "clear",
                        "worst_bus_util_p99_permille": 320,
                        "worst_bus_util_max_permille": 350,
                        "worst_stall_p99_us": 260,
                        "worst_stall_max_us": 300,
                        "worst_peak_kib_per_s": 56000,
                        "total_underruns": 0,
                        "total_timeouts": 0,
                        "total_lifetime_underruns": 0,
                        "total_lifetime_timeouts": 0,
                        "targets": [{
                            "label": "target-0",
                            "health": "clear",
                            "bus_budget_kib_per_s": 160000,
                            "peak_kib_per_s": 56000,
                            "dominant_channel": "csi",
                            "underruns": 0,
                            "timeouts": 0,
                            "lifetime_underruns": 0,
                            "lifetime_timeouts": 0,
                            "bus_util_permille": { "p50": 280, "p99": 320, "max": 350 },
                            "stall_us": { "p50": 180, "p99": 260, "max": 300 },
                            "channels": [
                                { "idx": 0, "name": "csi", "window_kib": 18432, "window_peak_stall_us": 300, "lifetime_peak_stall_us": 310, "underruns": 0, "timeouts": 0, "lifetime_underruns": 0, "lifetime_timeouts": 0 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("dma json"),
            ),
            mcu_health_rollup_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-health-rollup-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_overall": "ok",
                        "floor_health_score_permille": 1000,
                        "floor_active_subsystems": 16,
                        "common_active_subsystem_mask": 65535,
                        "common_active_subsystem_mask_hex": "0xffff",
                        "total_ok_count": 16,
                        "total_warn_count": 0,
                        "total_degraded_count": 0,
                        "total_critical_count": 0,
                        "worst_subsystem": "",
                        "targets": [{
                            "label": "target-0",
                            "overall": "ok",
                            "health_score_permille": 1000,
                            "active_count": 16,
                            "ok_count": 16,
                            "warn_count": 0,
                            "degraded_count": 0,
                            "critical_count": 0,
                            "active_subsystem_mask": 65535,
                            "active_subsystem_mask_hex": "0xffff",
                            "worst_subsystem": "",
                            "subsystems": [
                                { "id": 0, "name": "power", "verdict": "ok", "detail": 308 },
                                { "id": 15, "name": "mode", "verdict": "ok", "detail": 0 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("rollup json"),
            ),
            mcu_work_scheduler_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-work-scheduler-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_health": "balanced",
                        "total_frames_planned": 120,
                        "total_grants": 144,
                        "total_deferrals": 12,
                        "total_deadline_overrides": 0,
                        "total_heavy_collisions_avoided": 6,
                        "worst_deadline_overrides": 0,
                        "worst_deferral_p99_frames": 1,
                        "worst_deferral_max_frames": 2,
                        "worst_job_ewma_cost_us": 2200,
                        "floor_headroom_p50_us": 3400,
                        "targets": [{
                            "label": "target-0",
                            "health": "balanced",
                            "job_count": 4,
                            "frames_planned": 120,
                            "total_grants": 144,
                            "total_deferrals": 12,
                            "total_deadline_overrides": 0,
                            "heavy_collisions_avoided": 6,
                            "headroom_us": { "p50": 3400, "p99": 4600, "max": 5200 },
                            "defer_age_frames": { "p99": 1, "max": 2 },
                            "worst_job_ewma_cost_us": 2200,
                            "jobs": [
                                { "id": 0, "tag": "ae", "cadence_frames": 2, "max_defer_frames": 4, "priority": 220, "ewma_cost_us": 420, "last_actual_us": 410, "max_actual_us": 480, "grants": 60, "deferrals": 0, "deadline_overrides": 0, "max_defer_age": 0 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("work scheduler json"),
            ),
            mcu_fleet_beacons_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-fleet-beacons-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_overall": "ok",
                        "floor_online_nodes": 3,
                        "total_online_nodes": 3,
                        "total_stale_nodes": 0,
                        "total_ok_nodes": 3,
                        "total_warn_nodes": 0,
                        "total_degraded_nodes": 0,
                        "total_critical_nodes": 0,
                        "floor_fleet_health_score_permille": 1000,
                        "worst_loop_max_us": 16800,
                        "worst_det_max_us": 6200,
                        "worst_temp_max_c_x10": 545,
                        "total_seq_gaps": 0,
                        "total_out_of_order": 0,
                        "total_decode_errors": 0,
                        "targets": [{
                            "label": "target-0",
                            "online_nodes": 3,
                            "stale_nodes": 0,
                            "ok_nodes": 3,
                            "warn_nodes": 0,
                            "degraded_nodes": 0,
                            "critical_nodes": 0,
                            "worst_overall": "ok",
                            "worst_node_hash": 287454020,
                            "worst_node_hash_hex": "0x11223344",
                            "worst_loop_max_us": 16800,
                            "worst_det_max_us": 6200,
                            "fleet_health_score_permille": 1000,
                            "loop_max_us": { "samples": 3, "avg": 15200, "p50": 15200, "p90": 16800, "p99": 16800, "max": 16800 },
                            "temp_c_x10": { "samples": 3, "avg": 510, "p50": 510, "p90": 545, "p99": 545, "max": 545 },
                            "nodes": [
                                { "node_id_hash": 287454020, "node_id_hash_hex": "0x11223344", "stale": false, "age_ms": 120, "seq": 120, "beacons_received": 120, "seq_gaps": 0, "out_of_order": 0, "overall_verdict": "ok", "health_score_permille": 1000, "active_subsystem_mask": 65535, "active_subsystem_mask_hex": "0xffff", "verdict_packed": 0, "fps_x10": 600, "det_p50_us": 4800, "det_max_us": 6200, "loop_p50_us": 14000, "loop_p99_us": 16200, "loop_max_us": 16800, "temp_c_x10": 545, "sram_util_permille": 520, "active_tags": 3 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("fleet beacons json"),
            ),
            mcu_vision_compliance_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-vision-compliance-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_overall": "pass",
                        "floor_vision_score_permille": 1000,
                        "floor_active_count": 6,
                        "common_active_mask": 63,
                        "common_active_mask_hex": "0x3f",
                        "total_pass_count": 6,
                        "total_warn_count": 0,
                        "total_fail_count": 0,
                        "worst_check": "",
                        "targets": [{
                            "label": "target-0",
                            "overall": "pass",
                            "vision_score_permille": 1000,
                            "active_count": 6,
                            "pass_count": 6,
                            "warn_count": 0,
                            "fail_count": 0,
                            "active_check_mask": 63,
                            "active_check_mask_hex": "0x3f",
                            "worst_check": "",
                            "checks": [
                                { "id": 0, "name": "pose",     "verdict": "pass", "detail": 200 },
                                { "id": 1, "name": "coplanar", "verdict": "pass", "detail": 1000 },
                                { "id": 2, "name": "latency",  "verdict": "pass", "detail": 1000 },
                                { "id": 3, "name": "pacer",    "verdict": "pass", "detail": 1000 },
                                { "id": 4, "name": "ae",       "verdict": "pass", "detail": 8500 },
                                { "id": 5, "name": "sync",     "verdict": "pass", "detail": 1000 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("vision compliance json"),
            ),
            mcu_vision_budget_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-vision-budget-gate",
                        "version": 1,
                        "product": "demo",
                        "pass": true,
                        "verified": true,
                        "worst_verdict": "on_budget",
                        "dominant_stage": "detect",
                        "worst_loop_utilization_permille": 620,
                        "worst_total_p99_us": 12400,
                        "worst_total_max_us": 12800,
                        "worst_total_lifetime_max_us": 13100,
                        "worst_overrun_rate_permille": 0,
                        "total_overrun_frames": 0,
                        "total_window_frames": 120,
                        "targets": [{
                            "label": "target-0",
                            "verdict": "on_budget",
                            "dominant_stage": "detect",
                            "target_period_us": 20000,
                            "loop_utilization_permille": 620,
                            "overrun_rate_permille": 0,
                            "total_us": { "samples": 120, "avg": 11800, "p50": 11700, "p90": 12000, "p99": 12400, "max": 12800, "lifetime_max": 13100 },
                            "headroom_us": { "samples": 120, "avg": 8200, "p50": 8300, "p90": 8500, "p99": 8700, "max": 9000, "lifetime_max": 9200 },
                            "stages": {
                                "detect":  { "samples": 120, "avg": 6400, "p50": 6350, "p90": 6550, "p99": 6700, "max": 6900, "lifetime_max": 7000 },
                                "pose":    { "samples": 120, "avg": 2000, "p50": 1950, "p90": 2100, "p99": 2200, "max": 2300, "lifetime_max": 2400 },
                                "overlay": { "samples": 120, "avg": 800,  "p50": 780,  "p90": 850,  "p99": 900,  "max": 950,  "lifetime_max": 1000 },
                                "encode":  { "samples": 120, "avg": 2100, "p50": 2050, "p90": 2200, "p99": 2300, "max": 2400, "lifetime_max": 2500 },
                                "comms":   { "samples": 120, "avg": 500,  "p50": 480,  "p90": 540,  "p99": 580,  "max": 620,  "lifetime_max": 650 }
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("vision budget json"),
            ),
            mcu_camera_integrity_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-camera-integrity-gate",
                        "version": 1,
                        "product": "demo",
                        "passed": true,
                        "worst_verdict": "clean",
                        "worst_drop_rate_permille": 0,
                        "worst_crc_err_rate_permille": 0,
                        "worst_sof_skip_count": 0,
                        "worst_dma_underrun_count": 0,
                        "worst_stale_frame_count": 0,
                        "worst_jitter_p99_us": 250,
                        "worst_jitter_max_us": 320,
                        "worst_jitter_lifetime_max_us": 400,
                        "targets": [{
                            "target": "camera",
                            "verdict": "clean",
                            "total_frames": 120,
                            "drop_rate_permille": 0,
                            "frame_drop_count": 0,
                            "crc_err_rate_permille": 0,
                            "crc_err_count": 0,
                            "sof_skip_count": 0,
                            "dma_underrun_count": 0,
                            "stale_frame_count": 0,
                            "clean_streak": 240,
                            "max_clean_streak": 240,
                            "jitter_us": { "samples": 120, "avg": 110, "p50": 100, "p90": 180, "p99": 250, "max": 320, "lifetime_max": 400 },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("camera integrity json"),
            ),
            mcu_relay_link_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-relay-link-gate",
                        "version": 1,
                        "product": "demo",
                        "passed": true,
                        "worst_verdict": "healthy",
                        "total_enabled_sinks": 2,
                        "total_stale_sinks": 0,
                        "worst_crc_err_rate_permille": 0,
                        "worst_drop_rate_permille": 0,
                        "worst_tx_p99_us": 1800,
                        "worst_tx_max_us": 2100,
                        "worst_tx_lifetime_max_us": 2300,
                        "total_tx_throughput_kbps": 1200,
                        "targets": [{
                            "target": "relay",
                            "verdict": "healthy",
                            "enabled_sinks": 2,
                            "stale_sinks": 0,
                            "total_frames": 120,
                            "total_acked": 120,
                            "total_crc_errors": 0,
                            "total_drops": 0,
                            "crc_err_rate_permille": 0,
                            "drop_rate_permille": 0,
                            "tx_throughput_kbps": 1200,
                            "latency_us": { "samples": 120, "avg": 1150, "p50": 1100, "p90": 1450, "p99": 1800, "max": 2100, "lifetime_max": 2300 },
                            "sinks": [
                                { "index": 0, "tag": "link_a", "frames_sent": 60, "frames_acked": 60, "bytes_sent": 75000, "crc_err_count": 0, "crc_err_rate_permille": 0, "drop_count": 0, "drop_rate_permille": 0, "last_seen_ms": 4190, "stale": false },
                                { "index": 1, "tag": "link_b", "frames_sent": 60, "frames_acked": 60, "bytes_sent": 75000, "crc_err_count": 0, "crc_err_rate_permille": 0, "drop_count": 0, "drop_rate_permille": 0, "last_seen_ms": 4200, "stale": false }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("relay link json"),
            ),
            mcu_display_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-display-health-gate",
                        "version": 1,
                        "product": "demo",
                        "passed": true,
                        "worst_verdict": "smooth",
                        "floor_refresh_fps_x10": 600,
                        "total_frames_committed": 120,
                        "total_underrun_count": 0,
                        "total_vsync_timeout_count": 0,
                        "total_skipped_commits": 0,
                        "worst_dirty_area_permille": 350,
                        "worst_vsync_wait_p99_us": 1800,
                        "worst_vsync_wait_max_us": 2100,
                        "worst_vsync_wait_lifetime_max_us": 2400,
                        "worst_redraw_p99_us": 6800,
                        "worst_redraw_max_us": 7500,
                        "worst_redraw_lifetime_max_us": 8200,
                        "targets": [{
                            "label": "display",
                            "verdict": "smooth",
                            "target_period_us": 16667,
                            "fb_pixels": 384000,
                            "window_samples": 120,
                            "windows_completed": 2,
                            "frames_committed": 120,
                            "underrun_count": 0,
                            "vsync_timeout_count": 0,
                            "skipped_commits": 0,
                            "refresh_fps_x10": 600,
                            "dirty_area_permille": 350,
                            "window": { "events": 120, "frames_committed": 120, "underrun_count": 0, "vsync_timeout_count": 0, "skipped_commits": 0, "dirty_area_permille": 350 },
                            "vsync_wait_us": { "samples": 120, "avg": 950, "p50": 900, "p90": 1400, "p99": 1800, "max": 2100, "lifetime_max": 2400 },
                            "redraw_us": { "samples": 120, "avg": 4500, "p50": 4200, "p90": 5800, "p99": 6800, "max": 7500, "lifetime_max": 8200 },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("display health json"),
            ),
            mcu_media_receipt_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-media-receipt-gate",
                        "version": 1,
                        "product": "demo",
                        "passed": true,
                        "worst_overall": "nominal",
                        "worst_stage": "none",
                        "floor_media_score_permille": 1000,
                        "floor_active_stages": 4,
                        "common_active_stage_mask": 15,
                        "total_nominal_count": 4,
                        "total_degraded_count": 0,
                        "total_critical_count": 0,
                        "worst_total_max_us": 12800,
                        "total_crc_errors": 0,
                        "total_underruns": 0,
                        "targets": [{
                            "label": "media",
                            "overall": "nominal",
                            "worst_stage": "none",
                            "active_stage_mask": 15,
                            "active_stages": 4,
                            "nominal_count": 4,
                            "degraded_count": 0,
                            "critical_count": 0,
                            "media_score_permille": 1000,
                            "worst_total_max_us": 12800,
                            "total_crc_errors": 0,
                            "total_underruns": 0,
                            "stages": {
                                "vision": { "present": true, "verdict": "nominal", "detail": 12800 },
                                "camera": { "present": true, "verdict": "nominal", "detail": 0 },
                                "relay": { "present": true, "verdict": "nominal", "detail": 0 },
                                "display": { "present": true, "verdict": "nominal", "detail": 7500 }
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("media receipt json"),
            ),
            mcu_node_executive_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-node-executive-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "ready",
                        "floor_executive_score_permille": 1000,
                        "floor_active_domains": 4,
                        "common_active_domain_mask": 15,
                        "total_ready_domains": 4,
                        "total_degraded_domains": 0,
                        "total_blocked_domains": 0,
                        "worst_latency_us": 9500,
                        "total_fault_events": 0,
                        "targets": [{
                            "label": "exec",
                            "overall": "ready",
                            "worst_domain": "none",
                            "worst_sub": "none",
                            "active_domain_mask": 15,
                            "active_domains": 4,
                            "ready_count": 4,
                            "degraded_count": 0,
                            "blocked_count": 0,
                            "executive_score_permille": 1000,
                            "worst_latency_us": 9500,
                            "total_fault_events": 0,
                            "domains": {
                                "vision": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
                                "media": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
                                "runtime": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" },
                                "platform": { "present": true, "verdict": "ready", "score_permille": 1000, "worst_sub": "none" }
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("node executive json"),
            ),
            mcu_fleet_executive_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-fleet-executive-gate",
                        "version": 1,
                        "passed": true,
                        "worst_verdict": "ready",
                        "worst_node_id": "none",
                        "floor_ready_nodes": 2,
                        "floor_fleet_score_permille": 1000,
                        "total_active_nodes": 2,
                        "total_ready_nodes": 2,
                        "total_degraded_nodes": 0,
                        "total_blocked_nodes": 0,
                        "total_stale_nodes": 0,
                        "worst_latency_us": 5000,
                        "worst_window_max_us": 5000,
                        "worst_lifetime_max_us": 5000,
                        "total_fault_events": 0,
                        "targets": [{
                            "label": "fleet",
                            "verdict": "ready",
                            "worst_node_id": "none",
                            "active_nodes": 2,
                            "ready_nodes": 2,
                            "degraded_nodes": 0,
                            "blocked_nodes": 0,
                            "stale_nodes": 0,
                            "fleet_score_permille": 1000,
                            "worst_latency_us": 5000,
                            "total_fault_events": 0,
                            "latency_us": {
                                "samples": 4,
                                "avg": 4500,
                                "p50": 4500,
                                "p90": 5000,
                                "p99": 5000,
                                "max": 5000,
                                "lifetime_max": 5000
                            },
                            "passed": true
                        }]
                    }"#,
                )
                .expect("fleet executive json"),
            ),
            mcu_ops_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-ops-health-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "ready",
                        "worst_monitor": "none",
                        "floor_ops_score_permille": 1000,
                        "floor_active_monitors": 4,
                        "total_active_monitors": 4,
                        "total_ready_monitors": 4,
                        "total_degraded_monitors": 0,
                        "total_critical_monitors": 0,
                        "worst_throttle_level": 0,
                        "total_brownouts": 0,
                        "total_net_conflicts": 0,
                        "targets": [{
                            "label": "ops",
                            "overall": "ready",
                            "worst_monitor": "none",
                            "active_monitor_mask": 15,
                            "active_monitor_count": 4,
                            "ready_count": 4,
                            "degraded_count": 0,
                            "critical_count": 0,
                            "ops_score_permille": 1000,
                            "max_throttle_level": 0,
                            "total_brownouts": 0,
                            "total_net_conflicts": 0,
                            "monitors": [
                                { "name": "calib", "present": true, "verdict": "ready", "detail": 4 },
                                { "name": "timesync", "present": true, "verdict": "ready", "detail": 18 },
                                { "name": "netstack", "present": true, "verdict": "ready", "detail": 42 },
                                { "name": "pwrtherm", "present": true, "verdict": "ready", "detail": 2150 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("ops health json"),
            ),
            mcu_reliability_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-reliability-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "healthy",
                        "worst_monitor": "none",
                        "floor_reliability_score_permille": 1000,
                        "floor_active_monitors": 3,
                        "total_active_monitors": 3,
                        "total_healthy_monitors": 3,
                        "total_degraded_monitors": 0,
                        "total_faulted_monitors": 0,
                        "worst_wear_permille": 120,
                        "total_rollbacks": 0,
                        "total_unexpected_resets": 0,
                        "targets": [{
                            "label": "rel",
                            "overall": "healthy",
                            "worst_monitor": "none",
                            "active_monitor_mask": 7,
                            "active_monitor_count": 3,
                            "healthy_count": 3,
                            "degraded_count": 0,
                            "faulted_count": 0,
                            "reliability_score_permille": 1000,
                            "max_wear_permille": 120,
                            "total_rollbacks": 0,
                            "total_unexpected_resets": 0,
                            "monitors": [
                                { "name": "storage", "present": true, "verdict": "healthy", "detail": 120 },
                                { "name": "ota", "present": true, "verdict": "healthy", "detail": 0 },
                                { "name": "watchdog", "present": true, "verdict": "healthy", "detail": 45 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("reliability json"),
            ),
            mcu_peripherals_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-peripherals-health-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "nominal",
                        "worst_monitor": "none",
                        "floor_peripherals_score_permille": 1000,
                        "floor_active_monitors": 3,
                        "total_active_monitors": 3,
                        "total_nominal_monitors": 3,
                        "total_degraded_monitors": 0,
                        "total_faulted_monitors": 0,
                        "worst_motion_blur_risk_permille": 35,
                        "total_i2c_errors": 0,
                        "worst_touch_p99_us": 4200,
                        "targets": [{
                            "label": "periph",
                            "overall": "nominal",
                            "worst_monitor": "none",
                            "active_monitor_mask": 7,
                            "active_monitor_count": 3,
                            "nominal_count": 3,
                            "degraded_count": 0,
                            "faulted_count": 0,
                            "peripherals_score_permille": 1000,
                            "motion_blur_risk_permille": 35,
                            "total_i2c_errors": 0,
                            "worst_touch_p99_us": 4200,
                            "monitors": [
                                { "name": "imu", "present": true, "verdict": "nominal", "detail": 35 },
                                { "name": "touch", "present": true, "verdict": "nominal", "detail": 4200 },
                                { "name": "i2c", "present": true, "verdict": "nominal", "detail": 0 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("peripherals health json"),
            ),
            mcu_full_node_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-full-node-health-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "nominal",
                        "worst_domain": "none",
                        "floor_full_score_permille": 1000,
                        "floor_domain_score_permille": 980,
                        "floor_active_domains": 7,
                        "total_active_domains": 7,
                        "total_nominal_domains": 7,
                        "total_degraded_domains": 0,
                        "total_faulted_domains": 0,
                        "total_faults": 0,
                        "targets": [{
                            "label": "full",
                            "overall": "nominal",
                            "worst_domain": "none",
                            "active_domain_mask": 127,
                            "active_domain_count": 7,
                            "nominal_count": 7,
                            "degraded_count": 0,
                            "faulted_count": 0,
                            "full_score_permille": 1000,
                            "floor_domain_score_permille": 980,
                            "total_faults": 0,
                            "domains": [
                                { "name": "vision", "present": true, "verdict": "nominal", "score_permille": 1000 },
                                { "name": "media", "present": true, "verdict": "nominal", "score_permille": 1000 },
                                { "name": "runtime", "present": true, "verdict": "nominal", "score_permille": 1000 },
                                { "name": "platform", "present": true, "verdict": "nominal", "score_permille": 980 },
                                { "name": "ops", "present": true, "verdict": "nominal", "score_permille": 1000 },
                                { "name": "reliability", "present": true, "verdict": "nominal", "score_permille": 990 },
                                { "name": "peripherals", "present": true, "verdict": "nominal", "score_permille": 1000 }
                            ],
                            "passed": true
                        }]
                    }"#,
                )
                .expect("full node health json"),
            ),
            mcu_full_fleet_health_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-full-fleet-health-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "nominal",
                        "worst_node_id": "none",
                        "worst_domain": "none",
                        "floor_fleet_full_score_permille": 1000,
                        "floor_total_nodes": 3,
                        "floor_union_active_domains": 7,
                        "total_nominal_nodes": 3,
                        "total_degraded_nodes": 0,
                        "total_faulted_nodes": 0,
                        "total_stale_nodes": 0,
                        "total_fleet_faults": 0,
                        "targets": [{
                            "target": "fleet",
                            "overall": "nominal",
                            "worst_node_id": "none",
                            "worst_domain": "none",
                            "now_ms": 12000,
                            "total_nodes": 3,
                            "active_nodes": 3,
                            "nominal_nodes": 3,
                            "degraded_nodes": 0,
                            "faulted_nodes": 0,
                            "stale_nodes": 0,
                            "fleet_full_score_permille": 1000,
                            "total_fleet_faults": 0,
                            "union_active_domain_mask": 127,
                            "union_active_domains": 7,
                            "domain_capacity": 7,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("full fleet health json"),
            ),
            mcu_vision_pacing_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-vision-pacing-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "locked",
                        "worst_action": "hold",
                        "floor_active_monitors": 2,
                        "floor_headroom_us": 10833,
                        "worst_loop_p99_us": 22500,
                        "worst_loop_max_us": 24800,
                        "worst_det_p99_us": 6200,
                        "worst_det_max_us": 6800,
                        "total_spike_frames": 0,
                        "targets": [{
                            "target": "cam0",
                            "overall": "locked",
                            "active_mask": 3,
                            "active_monitors": 2,
                            "current_vts": 1120,
                            "current_period_us": 33333,
                            "recommended_action": "hold",
                            "recommended_vts": 1120,
                            "dominant_stage_tag": "detect",
                            "worst_spike_stage_tag": "",
                            "loop_p99_us": 22500,
                            "loop_max_us": 24800,
                            "det_p99_us": 6200,
                            "det_max_us": 6800,
                            "headroom_us": 10833,
                            "spike_frame_count": 0,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("vision pacing json"),
            ),
            mcu_compute_efficiency_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-compute-efficiency-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "optimal",
                        "floor_active_monitors": 2,
                        "floor_score_permille": 1000,
                        "floor_bus_mode": "quad",
                        "floor_bus_width_bits": 4,
                        "floor_flash_mhz": 80,
                        "worst_xip_stall_p99_us": 180,
                        "worst_xip_stall_max_us": 240,
                        "worst_core_util_p99_permille": 540,
                        "worst_imbalance_max_permille": 85,
                        "worst_barrier_wait_p99_us": 220,
                        "primary_bottleneck_tag": "none",
                        "targets": [{
                            "target": "mcu0",
                            "overall": "optimal",
                            "active_mask": 3,
                            "active_monitors": 2,
                            "compute_efficiency_score_permille": 1000,
                            "actual_bus_mode": "quad",
                            "actual_bus_width_bits": 4,
                            "actual_flash_mhz": 80,
                            "theoretical_xip_peak_kb_s": 40000,
                            "xip_stall_p99_us": 180,
                            "xip_stall_max_us": 240,
                            "core0_util_p99_permille": 540,
                            "core1_util_p99_permille": 500,
                            "imbalance_max_permille": 85,
                            "barrier_wait_p99_us": 220,
                            "primary_bottleneck_tag": "none",
                            "passed": true
                        }]
                    }"#,
                )
                .expect("compute efficiency json"),
            ),
            mcu_display_subsystem_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-display-subsystem-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "clean",
                        "floor_active_monitors": 3,
                        "floor_score_permille": 1000,
                        "floor_spi_overlap_permille": 920,
                        "total_underruns": 0,
                        "total_tear_events": 0,
                        "worst_commit_or_wait_p99_us": 2400,
                        "worst_monitor_tag": "none",
                        "targets": [{
                            "target": "disp0",
                            "overall": "clean",
                            "active_monitor_mask": 7,
                            "active_monitors": 3,
                            "clean_count": 3,
                            "degraded_count": 0,
                            "faulted_count": 0,
                            "display_score_permille": 1000,
                            "worst_monitor_tag": "none",
                            "total_underruns": 0,
                            "total_tear_events": 0,
                            "worst_commit_or_wait_p99_us": 2400,
                            "spi_overlap_permille": 920,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("display subsystem json"),
            ),
            mcu_arch_audit_gate: Some(
                &serde_json::from_str::<Value>(
                    r#"{
                        "format": "gaia.mcu-arch-audit-gate",
                        "version": 1,
                        "passed": true,
                        "worst_overall": "optimal",
                        "floor_active_monitors": 3,
                        "floor_score_permille": 1000,
                        "floor_bus_mode": "quad",
                        "floor_flash_mhz": 80,
                        "floor_hot_iram_text_bytes": 16384,
                        "total_ext_spills": 0,
                        "worst_abs_heap_delta_bytes": 0,
                        "worst_imbalance_max_permille": 85,
                        "worst_xip_stall_p99_us": 180,
                        "worst_monitor_tag": "none",
                        "targets": [{
                            "target": "arch0",
                            "overall": "optimal",
                            "active_monitor_mask": 7,
                            "active_monitors": 3,
                            "optimal_count": 3,
                            "bottlenecked_count": 0,
                            "faulted_count": 0,
                            "arch_score_permille": 1000,
                            "worst_monitor_tag": "none",
                            "actual_bus_mode": "quad",
                            "actual_flash_mhz": 80,
                            "hot_iram_text_bytes": 16384,
                            "total_ext_spills": 0,
                            "max_abs_heap_delta_bytes": 0,
                            "imbalance_max_permille": 85,
                            "xip_stall_p99_us": 180,
                            "passed": true
                        }]
                    }"#,
                )
                .expect("arch audit json"),
            ),
        });

        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("#0d1117"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("POLICY PASS (1/1)"));
        assert!(html.contains("HW-PROOF: PASS (abababababab)"));
        assert!(html.contains("DOSSIER SIGNED"));
        assert!(html.contains("WEB-UI: 1 assets (512 / 4096 B)"));
        assert!(html.contains("BLOAT: PASS (flash +128 B, RAM -32 B)"));
        assert!(html.contains("SYM-AUDIT: PASS (0 offending)"));
        assert!(html.contains("MCU-DIFF: PASS (flash +2048 B, SRAM +512 B, +0 bad sym)"));
        assert!(html.contains("LATENCY: PASS (MAX 25000 us, FLOOR 40.0 FPS)"));
        assert!(html.contains("OTA-APPLY: PASS (BYTE-EXACT, 12C/2E/2W)"));
        assert!(html.contains("CALIB: PASS (cam#0 640x480, 180 mpx, 128 B DMCA)"));
        assert!(html.contains("NVS: PASS (6 pages, 4 entries, 24576 (24.0 KiB))"));
        assert!(html.contains("FLEET: PASS (2 targets, 2 arch, MAX 20000 us, FLOOR 50.0 FPS)"));
        assert!(html.contains("SEAL: PASS (root fefefefefefe, 7 leaves)"));
        assert!(html.contains("QUAD: PASS (jitter 1.42px, skew 4.90%, 0 flips)"));
        assert!(html.contains("BOOT: PASS (slot A, 64 B DMBH)"));
        assert!(html.contains("LINK: PASS (usb_ncm, RTT 9.7ms, 0 CRC)"));
        assert!(html.contains("OPTICS: PASS (sharp 14.20, clip 1.2%, AWB 5400K)"));
        assert!(html.contains("CLOCK: PASS (locked, p99 120us, skew 180us, 0 miss)"));
        assert!(html.contains("BUDGET: PASS (total 24800us, det 6400us, 0 ovr, cam healthy)"));
        assert!(html.contains("ROLLOUT: PASS (2/2 confirmed, 0 rb, boot #1, 45000ms)"));
        assert!(html.contains("WATCHDOG: PASS (2 tasks, util 65.0%, 0 starve, soak 90000ms)"));
        assert!(html.contains("THERMAL: PASS (warm, 64.5C, 3100mW, thr 2.5%, 0 crit)"));
        assert!(html.contains("NVRAM: PASS (17/64 valid, 0 corrupt, 0 wdt, 0 therm, 0 rb)"));
        assert!(html.contains("ALERTS: PASS (warning, 0x00000900, 0F/0C/1W)"));
        assert!(html.contains("CALIB-SES: PASS (32/48 cells, 30 shots, RMS 0.210px, MAX 0.540px)"));
        assert!(html.contains("RAILS: PASS (4120mW, PoE 31.8%, 0 faulted, 0 bo)"));
        assert!(html.contains("PEERS: PASS (3 online, 0 deg, coord 1/1, RTT p99 3.4ms, 59.5C)"));
        assert!(html.contains("STAGES: PASS (p99 18.5ms, max 21.2ms, dom det 61.3%, 0 spikes)"));
        assert!(
            html.contains("PACER: PASS (locked, 100.0% on-time, max 33.8ms, 0 sev, 0 to, 0 ur)")
        );
        assert!(html.contains(
            "MEM: PASS (nominal, SRAM 54.0%, PSRAM 28.0%, stack 50.0%, frag 25.0%, 0 OOM)"
        ));
        assert!(
            html.contains(
                "AE: PASS (nominal, p99 9.50 ms, max 10.00 ms, 0 budget, 0 clip, 0 faults)"
            )
        );
        assert!(
            html.contains("SLA: PASS (compliant, 100.0% comp, 0 breach, streak 0, action none)")
        );
        assert!(html.contains("SMP: PASS (balanced, eff 96.0%, imb p99 8.8%, 0 starve, 0 sat)"));
        assert!(html.contains(
            "DMA: PASS (clear, util p99 32.0%, stall p99 260 us, max 300 us, 0 ur, 0 to)"
        ));
        assert!(html.contains("ROLLUP: PASS (ok, score 100.0%, 16/16 0xffff, 0W/0D/0C)"));
        assert!(
            html.contains("SCHED: PASS (balanced, 0 ovr, def p99 1f/max 2f, ewma 2200 us, 6 col)")
        );
        assert!(html.contains(
            "BEACONS: PASS (ok, 3 online/0 stale, score 100.0%, loop 16800 us, det 6200 us, 0 crit)"
        ));
        assert!(html.contains("VISION: PASS (pass, score 100.0%, 6/6 0x3f, 6P/0W/0F)"));
        assert!(html.contains(
            "BUDGET: PASS (on_budget, util 62.0%, p99 12400 us, max 12800 us, dom detect, ovr 0.0%)"
        ));
        assert!(
            html.contains("CAM-INT: PASS (clean, drop 0.0%, crc 0.0%, sof 0, dma 0, jP99 250 us)")
        );
        assert!(html.contains(
            "RELAY: PASS (healthy, 2s/0 stale, crc 0.0%, drop 0.0%, txP99 1800 us, 1200 kbps)"
        ));
        assert!(
            html.contains(
                "DISP: PASS (smooth, 60.0 FPS, 0 ur, 0 to, vsP99 1800 us, rdP99 6800 us)"
            )
        );
        assert!(html.contains(
            "MEDIA: PASS (nominal, score 100.0%, 4/4 0x0f, 4N/0D/0C, max 12800 us, 0 crc, 0 ur)"
        ));
        assert!(html.contains(
            "EXEC: PASS (ready, score 100.0%, 4/4 0x0f, 4R/0D/0B, lat 9500 us, 0 faults)"
        ));
        assert!(html.contains(
            "FLEET-EX: PASS (ready, score 100.0%, 2/2R 0D/0B/0S, lat 5000 us, life 5000 us)"
        ));
        assert!(
            html.contains("OPS: PASS (ready, score 100.0%, 4/4, 4R/0D/0C, thr 0, brn 0, conf 0)")
        );
        assert!(
            html.contains(
                "REL: PASS (healthy, score 100.0%, 3/3, 3H/0D/0F, wear 12.0%, rb 0, rst 0)"
            )
        );
        assert!(html.contains(
            "PERIPH: PASS (nominal, score 100.0%, 3/3, 3N/0D/0F, blur 3.5%, i2c 0, touch 4200 us)"
        ));
        assert!(html.contains(
            "FULL-NODE: PASS (nominal, score 100.0%, dom 98.0%, 7/7, 7N/0D/0F, 0 faults)"
        ));
        assert!(
            html.contains(
                "FULL-FLEET: PASS (nominal, score 100.0%, 3N/0D/0F/0S, 7/7 dom, 0 faults)"
            )
        );
        assert!(html.contains(
            "V-PACE: PASS (locked, hdrm 10833 us, loop 24800 us, det 6800 us, 0 spk, hold)"
        ));
        assert!(html.contains(
            "COMPUTE-EFF: PASS (optimal, score 100.0%, quad@80MHz, stall 240 us, core 54.0%, imb 8.5%, bar 220 us, none)"
        ));
        assert!(html.contains(
            "DISP-SUB: PASS (clean, score 100.0%, 3/3, 0 ur, 0 tear, p99 2400 us, spi 92.0%)"
        ));
        assert!(html.contains(
            "ARCH-AUDIT: PASS (optimal, score 100.0%, 3/3, quad@80MHz, iram 16384 B, 0 sp, 0 hd, imb 8.5%, xip 180 us)"
        ));
        assert!(html.contains("MCU 3-Monitor Architectural Audit Gate"));
        assert!(html.contains("MCU 3-Monitor Display Subsystem Health Gate"));
        assert!(html.contains("MCU Compute Efficiency Receipt Gate"));
        assert!(html.contains("MCU Vision Pacing Receipt Gate"));
        assert!(html.contains("MCU 7-Domain Full-Fleet Health Gate"));
        assert!(html.contains("MCU 7-Domain Full-Node Health Gate"));
        assert!(html.contains("MCU 3-Monitor Peripherals Health Gate"));
        assert!(html.contains("MCU 3-Monitor Persistence &amp; Reliability Gate"));
        assert!(html.contains("MCU 4-Monitor Operations Health Gate"));
        assert!(html.contains("MCU Multi-Node Fleet Executive Rollup Gate"));
        assert!(html.contains("MCU 4-Domain Node Executive Receipt Gate"));
        assert!(html.contains("MCU 4-Stage Media Pipeline Receipt Gate"));
        assert!(html.contains("MCU Display Pipeline Commit &amp; VSYNC Health Gate"));
        assert!(html.contains("MCU Multi-Sink Relay Link Health Gate"));
        assert!(html.contains("MCU Camera Frame Integrity Gate"));
        assert!(html.contains("MCU Vision Pipeline Budget Gate"));
        assert!(html.contains("MCU Vision Compliance Gate"));
        assert!(html.contains("MCU Fleet Health Beacons Gate"));
        assert!(html.contains("MCU Anti-Collision Work Scheduler Gate"));
        assert!(html.contains("MCU 16-Subsystem Health Rollup Gate"));
        assert!(html.contains("MCU DMA Bus Contention &amp; Underrun Gate"));
        assert!(html.contains("MCU Dual-Core Load Balance &amp; Parallel Efficiency Gate"));
        assert!(html.contains("MCU Hard Worst-Case MAX Latency SLA Guard Gate"));
        assert!(html.contains("MCU AE/AWB Exposure Telemetry Gate"));
        assert!(html.contains("MCU SRAM/PSRAM &amp; Stack Memory Headroom Gate"));
        assert!(html.contains("Camera/Display Frame Pacer Discipline &amp; VSYNC Slip Gate"));
        assert!(
            html.contains("Multi-Stage Pipeline Latency Profiler &amp; Spike Attribution Gate")
        );
        assert!(html.contains("Multi-MCU Fleet Peer Health, Coordinator &amp; RTT Gate"));
        assert!(html.contains("Multi-Rail Power, Brownout &amp; PoE Budget Readiness Gate"));
        assert!(
            html.contains("Factory Camera Calibration Coverage &amp; Reprojection Readiness Gate")
        );
        assert!(html.contains("Active Diagnostic Alert Readiness Gate"));
        assert!(html.contains("Retention-RAM / NVRAM Crash &amp; Event Ring Readiness Gate"));
        assert!(html.contains("SoC Thermal &amp; Power-Envelope Readiness Gate"));
        assert!(html.contains("Multi-Task Cooperative Watchdog &amp; Soak Readiness Gate"));
        assert!(html.contains("Canary-to-Fleet A/B OTA Rollout Readiness Gate"));
        assert!(html.contains("VSYNC Frame-Budget &amp; Fault-Free Camera Readiness Gate"));
        assert!(html.contains("Multi-MCU Fleet Clock-Discipline &amp; Synchronized Trigger Gate"));
        assert!(html.contains("Factory Optics &amp; AE/AWB Readiness Gate"));
        assert!(html.contains("Multi-Transport Link &amp; Browser-Smoke Readiness Gate"));
        assert!(html.contains("Factory A/B OTA Boot-Health Blob"));
        assert!(html.contains("89abcdef"));
        assert!(html.contains("76543210"));
        assert!(html.contains("Quad Corner-Stability &amp; 3D Pose-Flip Quality Gate"));
        assert!(html.contains("SHA-256 Merkle Release Bundle Seal"));
        assert!(html.contains("Multi-Architecture MCU Fleet Release Matrix"));
        assert!(html.contains("riscv32imafc-unknown-none-elf"));
        assert!(html.contains("cafebabe"));
        assert!(html.contains("ESP-IDF NVS v2 Factory Provisioning Partition"));
        assert!(html.contains("deadbeef"));
        assert!(html.contains("Factory Camera Calibration &amp; 128 B DMCA v1 Blob"));
        assert!(html.contains("a1b2c3d4"));
        assert!(html.contains("GSPD v1 Offline OTA Round-Trip Apply Verification"));
        assert!(html.contains("BYTE-EXACT: true"));
        assert!(html.contains("MANIFEST CROSS-CHECKED"));
        assert!(html.contains("MCU Budget &amp; Symbol-Hygiene Regression Diff"));
        assert!(html.contains("- __aeabi_dadd"));
        assert!(html.contains("Hard Worst-Case MAX Frame-Time &amp; Latency Gate"));
        assert!(html.contains("FLOOR 40.0 FPS"));
        assert!(html.contains("SPIKE 1.56x"));
        assert!(html.contains("ELF Symbol Bloat Diff &amp; Waterfall"));
        assert!(html.contains("dsp::filter_step"));
        assert!(html.contains("Gaia ELF Flash Bloat Waterfall"));
        assert!(html.contains("ELF Hot-Path Symbol Audit"));
        assert!(html.contains("Zero forbidden symbols detected."));
        assert!(html.contains("Embedded Web UI Bundle"));
        assert!(html.contains("87.5% free"));
        assert!(html.contains(&"ef".repeat(32)));
        assert!(html.contains("Hardware Verification Proof"));
        assert!(html.contains("Multi-MCU Benchmark Comparison Chart"));
        assert!(html.contains("<svg width=\"200\" height=\"40\">"));
        assert!(html.contains("REPRO: PASS"));
        assert!(html.contains("CLIP: tags-r8 (160x120 R8, 1f)"));
        assert!(html.contains("Build Reproducibility"));
        assert!(html.contains("Verified Vision Clip Fixture"));
        assert!(html.contains("<code>dsp</code>"));
        assert!(html.contains("AVG (us)"));
        assert!(html.contains("P50 (us)"));
        assert!(html.contains("P90 (us)"));
        assert!(html.contains("P99 (us)"));
        assert!(html.contains("MAX (us)"));
        assert!(html.contains("MAX Det (us)"));
        assert!(html.contains("Spike (MAX/P50)"));
        assert!(html.contains("Floor FPS"));
        assert!(!html.contains("MIN (us)"));
        assert!(!html.contains("min (us)"));
        assert!(!html.contains("min_us"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
    }

    #[test]
    fn report_release_html_rejects_mcu_latency_gate_with_forbidden_min_key() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let rel_dir = tmp.path().join("release");
        std::fs::create_dir_all(&rel_dir).expect("mkdir release");
        let bundle = FirmwareBundle {
            format: BUNDLE_FORMAT.into(),
            version: BUNDLE_VERSION,
            product: "demo".into(),
            images: Vec::new(),
            totals: FleetTotals {
                image_count: 0,
                elf_bytes: 0,
                text_bytes: 0,
                rodata_bytes: 0,
                data_bytes: 0,
                bss_bytes: 0,
                flash_bytes: 0,
                ram_bytes: 0,
                image_bytes: 0,
            },
        };
        let bundle_bytes = serde_json::to_vec_pretty(&bundle).expect("bundle json");
        std::fs::write(rel_dir.join("fleet-manifest.json"), &bundle_bytes).expect("w bundle");
        std::fs::write(
            rel_dir.join("SHA256SUMS"),
            format!("{}  fleet-manifest.json\n", "aa".repeat(32)),
        )
        .expect("w sums");

        let bad_lat_path = tmp.path().join("bad-latency.json");
        std::fs::write(
            &bad_lat_path,
            serde_json::to_vec_pretty(&json!({
                "format": "gaia.mcu-latency-gate",
                "version": 1,
                "product": "demo",
                "passed": true,
                "row_count": 1,
                "passed_rows": 1,
                "failed_rows": 0,
                "worst_avg_us": 10000,
                "worst_p50_us": 10000,
                "worst_p90_us": 11000,
                "worst_p99_us": 12000,
                "worst_max_us": 13000,
                "worst_spike_ratio_x100": 130,
                "worst_guaranteed_fps_x10": 769,
                "rows": [{
                    "label": "node_a",
                    "min_us": 8000,
                    "avg_us": 10000,
                    "p50_us": 10000,
                    "p90_us": 11000,
                    "p99_us": 12000,
                    "max_us": 13000,
                    "spike_ratio_x100": 130,
                    "guaranteed_fps_x10": 769,
                    "passed": true
                }]
            }))
            .expect("bad lat json"),
        )
        .expect("w bad lat");

        let store_path = tmp.path().join("store");
        let store = Store::open(&store_path).expect("open store");
        let rel_tree = Tree {
            object: store.put_tree(&rel_dir).expect("put rel tree").into(),
            entries: Vec::new(),
        };
        let bad_lat = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bad_lat_path).expect("put bad lat").into(),
        };

        let err = report_release_html(
            &store_path.display().to_string(),
            rel_tree,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(&bad_lat),
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            &Ctx::new(),
        )
        .expect_err("mcu_latency_gate with min_us must fail closed");
        let msg = err.to_string();
        assert!(
            msg.contains("forbidden `min` latency metric key"),
            "unexpected error: {msg}"
        );
    }
}
