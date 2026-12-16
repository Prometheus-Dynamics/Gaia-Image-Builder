//! `gaia.firmware.proof-ingest`: pure-Rust, zero-unsafe, fail-closed hardware
//! proof-bundle ingestion bridge.
//!
//! Directly ingests a captured hardware proof-bundle `Tree` (e.g. from lab
//! test harnesses):
//! - `proof-summary.json` (schema-neutral manifest listing captured artifact
//!   paths & expected SHA-256 digests, overall pass/fail verdict, optional
//!   product/flashed-image metadata, and optional anomaly counts),
//! - `soak-gate.json` (continuous soak durations, heartbeat gaps, frame/line
//!   counts, fault counters, and `AVG`/`P50`/`P90`/`P99`/`MAX` latency
//!   percentiles — strictly omitting `min`),
//! - `bench-table.json` (per-board `(board, width, height, fourcc, fps,
//!   avg_us, p50_us, p90_us, p99_us, max_us)` — strictly omitting `min`),
//! - `captures/*` (raw captured artifacts verified against `proof-summary.json`).
//!
//! Security & fail-closed invariants:
//! - Rejects ANY symlink anywhere inside the proof-bundle directory tree.
//! - Rejects path traversal (`..`, absolute paths, backslashes, NUL bytes).
//! - Verifies EVERY SHA-256 digest declared in `proof-summary.json` against
//!   the actual on-disk bytes (and rejects empty digest manifests or unindexed
//!   files when `strict_manifest` is enabled).
//! - Rejects forged `passed: true` / `verified: true`: independently recomputes
//!   pass/fail from underlying fault counters (`panics`, `backtraces`,
//!   `underruns`, `drops`/`dropped_frames`, `csi_errors`, `seq_gaps`,
//!   `anomalies`), per-board soak verdicts, and per-row benchmark sanity
//!   (`p50 <= p90 <= p99 <= max`, `passed == true`).
//!
//! Emits three normalized, cross-store byte-reproducible artifacts ready to
//! wire straight into `gaia.report.fleet-html` and `gaia.check.fleet-policy`
//! with zero glue scripts:
//! - `hardware_proof`: `hardware-proof.json` (`gaia.hardware-proof` v1)
//! - `soak_summary`: `soak-summary.json` (`gaia.soak-summary` v1)
//! - `bench_rows`: `bench-rows.json` (`gaia.bench-compare` v1)

use crate::hardware_proof::{
    HARDWARE_PROOF_FORMAT, HARDWARE_PROOF_VERSION, HardwareProofAnomalies, HardwareProofBenchRow,
    HardwareProofFlashedImage, HardwareProofReport, HardwareProofSoak, compute_dossier_sha256,
};
use crate::soak_summary::{
    SOAK_SUMMARY_FORMAT, SOAK_SUMMARY_VERSION, SoakBoardSummary, SoakFaultCounts, SoakSummaryReport,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

const NAME: &str = "gaia.firmware.proof-ingest";
const RECIPE_VERSION: u32 = 2;
const SUMMARY_NAME: &str = "proof-summary.json";
const SOAK_GATE_NAME: &str = "soak-gate.json";
const BENCH_TABLE_NAME: &str = "bench-table.json";
const COMPANION_HW_PROOF_NAME: &str = "gaia-hardware-proof.json";
const COMPANION_HTML_REPORT_NAME: &str = "proof-report.html";
const HW_PROOF_OUT: &str = "hardware-proof.json";
const SOAK_OUT: &str = "soak-summary.json";
const BENCH_OUT: &str = "bench-rows.json";

/// Normalized outputs produced by [`ingest_proof_bundle_dir`].
#[derive(Debug, Clone)]
pub struct IngestedProofBundle {
    pub hardware_proof: HardwareProofReport,
    pub soak_summary: SoakSummaryReport,
    pub bench_compare: Value,
    pub verified_file_count: usize,
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

pub(crate) fn normalize_rel_path(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\\') || trimmed.contains('\0') {
        return Err(format!(
            "{label} `{raw}` is empty or contains illegal characters"
        ));
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        return Err(format!("{label} `{raw}` must be relative"));
    }
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => {
                parts.push(
                    s.to_str()
                        .ok_or_else(|| format!("{label} `{raw}` is not valid UTF-8"))?
                        .to_string(),
                );
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "{label} `{raw}` contains forbidden path traversal component"
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err(format!("{label} `{raw}` resolved to an empty path"));
    }
    Ok(parts.join("/"))
}

fn walk_no_symlinks(root: &Path) -> Result<BTreeSet<String>, String> {
    fn visit(base: &Path, cur: &Path, out: &mut BTreeSet<String>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(cur)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if meta.file_type().is_symlink() {
                let rel = p
                    .strip_prefix(base)
                    .ok()
                    .and_then(|r| r.to_str())
                    .unwrap_or("<path>");
                return Err(format!("symlink `{rel}` is forbidden inside proof bundle"));
            }
            if meta.is_dir() {
                visit(base, &p, out)?;
            } else if meta.is_file() {
                let rel = p
                    .strip_prefix(base)
                    .map_err(|e| format!("relative path error: {e}"))?
                    .to_str()
                    .ok_or_else(|| "non-UTF-8 path in proof bundle".to_string())?
                    .replace('\\', "/");
                out.insert(rel);
            } else {
                return Err("non-regular special file is forbidden inside proof bundle".into());
            }
        }
        Ok(())
    }

    let root_meta =
        std::fs::symlink_metadata(root).map_err(|e| format!("stat proof bundle root: {e}"))?;
    if root_meta.file_type().is_symlink() || !root_meta.is_dir() {
        return Err("proof bundle root must be a real directory (not a symlink)".into());
    }
    let mut files = BTreeSet::new();
    visit(root, root, &mut files)?;
    Ok(files)
}

/// Extracts declared `(rel_path -> (sha256, optional size_bytes))` entries from
/// `proof-summary.json`.
///
/// Accepts schema-neutral layouts:
/// - `"files": [{"path": "...", "sha256": "...", "size_bytes": ...}]`
/// - `"artifacts": [{"path": "...", "sha256": "..."}]`
/// - `"sha256"` / `"checksums"` / `"digests"`: `{"path": "64-hex"}`
fn extract_declared_digests(
    summary: &Value,
) -> Result<BTreeMap<String, (String, Option<u64>)>, String> {
    let mut out: BTreeMap<String, (String, Option<u64>)> = BTreeMap::new();
    for arr_key in ["files", "artifacts", "captures"] {
        if let Some(arr) = summary.get(arr_key).and_then(Value::as_array) {
            for (idx, item) in arr.iter().enumerate() {
                let raw_path = item
                    .get("path")
                    .or_else(|| item.get("file"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        format!("{SUMMARY_NAME}: `{arr_key}[{idx}]` is missing `path`")
                    })?;
                let sha = item
                    .get("sha256")
                    .or_else(|| item.get("digest"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_ascii_lowercase())
                    .ok_or_else(|| {
                        format!("{SUMMARY_NAME}: `{arr_key}[{idx}]` is missing `sha256`")
                    })?;
                if !is_hex64(&sha) {
                    return Err(format!(
                        "{SUMMARY_NAME}: `{arr_key}[{idx}]` (`{raw_path}`) has invalid SHA-256 `{sha}`"
                    ));
                }
                let declared_size = item.get("size_bytes").and_then(Value::as_u64);
                let rel = normalize_rel_path(raw_path, &format!("{arr_key}[{idx}].path"))?;
                if let Some((prev_sha, prev_sz)) = out.get(&rel) {
                    if prev_sha != &sha {
                        return Err(format!(
                            "{SUMMARY_NAME}: conflicting SHA-256 digests declared for `{rel}`"
                        ));
                    }
                    if let (Some(a), Some(b)) = (*prev_sz, declared_size)
                        && a != b
                    {
                        return Err(format!(
                            "{SUMMARY_NAME}: conflicting size_bytes declared for `{rel}` ({a} vs {b})"
                        ));
                    }
                }
                let merged_sz = out.get(&rel).and_then(|(_, s)| *s).or(declared_size);
                out.insert(rel, (sha, merged_sz));
            }
        }
    }
    for map_key in ["sha256", "checksums", "digests"] {
        if let Some(obj) = summary.get(map_key).and_then(Value::as_object) {
            for (raw_path, v) in obj {
                let sha = v
                    .as_str()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .ok_or_else(|| {
                        format!("{SUMMARY_NAME}: `{map_key}.{raw_path}` must be a SHA-256 string")
                    })?;
                if !is_hex64(&sha) {
                    return Err(format!(
                        "{SUMMARY_NAME}: `{map_key}.{raw_path}` has invalid SHA-256 `{sha}`"
                    ));
                }
                let rel = normalize_rel_path(raw_path, &format!("{map_key} key"))?;
                if let Some((prev_sha, _)) = out.get(&rel)
                    && prev_sha != &sha
                {
                    return Err(format!(
                        "{SUMMARY_NAME}: conflicting SHA-256 digests declared for `{rel}`"
                    ));
                }
                let prev_sz = out.get(&rel).and_then(|(_, s)| *s);
                out.insert(rel, (sha, prev_sz));
            }
        }
    }
    if out.is_empty() {
        return Err(format!(
            "{SUMMARY_NAME} declares zero file SHA-256 digests (refusing unverified bundle)"
        ));
    }
    Ok(out)
}

fn read_fps_x10(v: &Value) -> u32 {
    if let Some(x10) = v.get("fps_x10").and_then(Value::as_u64) {
        return x10.min(u64::from(u32::MAX)) as u32;
    }
    for key in ["fps", "fps_avg", "fps_latest"] {
        if let Some(f) = v.get(key).and_then(Value::as_f64)
            && f.is_finite()
            && f >= 0.0
        {
            return (f * 10.0).round().min(f64::from(u32::MAX)) as u32;
        }
    }
    0
}

fn read_opt_latency_us(v: &Value, us_key: &str, ms_key: &str) -> Option<u64> {
    if let Some(u) = v.get(us_key).and_then(Value::as_u64) {
        return Some(u);
    }
    if let Some(ms) = v.get(ms_key).and_then(Value::as_f64)
        && ms.is_finite()
        && ms >= 0.0
    {
        return Some((ms * 1000.0).round() as u64);
    }
    None
}

fn read_u64_any(v: &Value, keys: &[&str]) -> u64 {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return n;
        }
    }
    0
}

fn read_opt_u64_any(v: &Value, keys: &[&str]) -> Option<u64> {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn parse_soak_gate(
    soak_val: &Value,
    soak_sha: &str,
    summary_sha: &str,
    max_resets_limit: u64,
) -> Result<SoakSummaryReport, String> {
    // If it is already a canonical `gaia.soak-summary` v1, still recompute & enforce invariants!
    let declared_pass = soak_val
        .get("passed")
        .or_else(|| soak_val.get("pass"))
        .and_then(Value::as_bool);
    if declared_pass == Some(false) {
        return Err(format!(
            "{SOAK_GATE_NAME} reports `passed: false` (refusing failing soak gate)"
        ));
    }

    let raw_boards = soak_val
        .get("boards")
        .or_else(|| soak_val.get("streams"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{SOAK_GATE_NAME} is missing `boards` array"))?;
    if raw_boards.is_empty() {
        return Err(format!("{SOAK_GATE_NAME} has an empty `boards` array"));
    }

    let mut boards = Vec::with_capacity(raw_boards.len());
    let mut total_lines = 0u64;
    let mut total_frames = 0u64;
    let mut shortest_soak = u64::MAX;
    let mut max_gap = 0u64;
    let mut agg_faults = SoakFaultCounts::default();

    for (idx, b) in raw_boards.iter().enumerate() {
        let board = b
            .get("board")
            .or_else(|| b.get("name"))
            .or_else(|| b.get("device_id"))
            .or_else(|| b.get("serial"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{SOAK_GATE_NAME}: boards[{idx}] is missing `board` name"))?
            .to_string();
        let file = b
            .get("file")
            .or_else(|| b.get("log"))
            .or_else(|| b.get("path"))
            .and_then(Value::as_str)
            .unwrap_or(&board)
            .to_string();
        let port = b.get("port").and_then(Value::as_str).map(String::from);
        let serial = b.get("serial").and_then(Value::as_str).map(String::from);
        let line_count = read_u64_any(b, &["line_count", "lines"]);
        let telem = b.get("telemetry").unwrap_or(b);
        let frame_count = {
            let direct = read_u64_any(b, &["frame_count", "frames"]);
            if direct > 0 {
                direct
            } else {
                let samples = read_u64_any(telem, &["samples"]);
                if samples > 0 { samples } else { line_count }
            }
        };
        let soak_duration_ms = read_u64_any(b, &["soak_duration_ms", "duration_ms"]);
        let max_heartbeat_gap_ms = read_u64_any(b, &["max_heartbeat_gap_ms", "max_gap_ms"]);
        let reconnects = read_u64_any(b, &["reconnects", "resets"]);

        // Faults can live under nested `faults` object OR flat fields on the board entry.
        let fsrc = b.get("faults").unwrap_or(b);
        let faults = SoakFaultCounts {
            panics: read_u64_any(fsrc, &["panics"]),
            backtraces: read_u64_any(fsrc, &["backtraces"]),
            underruns: read_u64_any(fsrc, &["underruns"]),
            drops: read_u64_any(fsrc, &["drops", "dropped_frames"]),
            csi_errors: read_u64_any(fsrc, &["csi_errors"]),
            seq_gaps: read_u64_any(fsrc, &["seq_gaps"]),
        };
        let extra_anomalies = read_u64_any(b, &["anomalies", "anomaly_count", "errors"]);

        let board_declared_pass = b
            .get("passed")
            .or_else(|| b.get("pass"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !board_declared_pass {
            return Err(format!(
                "{SOAK_GATE_NAME}: board `{board}` failed (`passed: false`)"
            ));
        }
        if faults.total() > 0 || extra_anomalies > 0 {
            return Err(format!(
                "{SOAK_GATE_NAME}: board `{board}` has non-zero faults/anomalies (faults={}, anomalies={extra_anomalies}); forged `passed: true` refused",
                faults.total()
            ));
        }
        if reconnects > max_resets_limit {
            return Err(format!(
                "{SOAK_GATE_NAME}: board `{board}` had {reconnects} reconnect(s)/reset(s) exceeding limit {max_resets_limit}; forged `passed: true` refused"
            ));
        }

        let avg_us = read_opt_latency_us(telem, "avg_us", "avg_ms")
            .or_else(|| read_opt_latency_us(b, "avg_us", "avg_ms"));
        let p50_us = read_opt_latency_us(telem, "p50_us", "p50_ms")
            .or_else(|| read_opt_latency_us(b, "p50_us", "p50_ms"));
        let p90_us = read_opt_latency_us(telem, "p90_us", "p90_ms")
            .or_else(|| read_opt_latency_us(b, "p90_us", "p90_ms"));
        let p99_us = read_opt_latency_us(telem, "p99_us", "p99_ms")
            .or_else(|| read_opt_latency_us(b, "p99_us", "p99_ms"));
        let max_us = read_opt_latency_us(telem, "max_us", "max_ms")
            .or_else(|| read_opt_latency_us(b, "max_us", "max_ms"));
        if let (Some(p50), Some(p99)) = (p50_us, p99_us)
            && p99 < p50
        {
            return Err(format!(
                "{SOAK_GATE_NAME}: board `{board}` has invalid percentiles (p99_us={p99} < p50_us={p50})"
            ));
        }
        if let (Some(p99), Some(max)) = (p99_us, max_us)
            && max < p99
        {
            return Err(format!(
                "{SOAK_GATE_NAME}: board `{board}` has invalid percentiles (max_us={max} < p99_us={p99})"
            ));
        }
        let fps_x10 = {
            let f = read_fps_x10(telem);
            let f = if f > 0 { f } else { read_fps_x10(b) };
            (f > 0).then_some(f)
        };

        total_lines = total_lines.saturating_add(line_count);
        total_frames = total_frames.saturating_add(frame_count);
        shortest_soak = shortest_soak.min(soak_duration_ms);
        max_gap = max_gap.max(max_heartbeat_gap_ms);
        agg_faults.panics = agg_faults.panics.saturating_add(faults.panics);
        agg_faults.backtraces = agg_faults.backtraces.saturating_add(faults.backtraces);
        agg_faults.underruns = agg_faults.underruns.saturating_add(faults.underruns);
        agg_faults.drops = agg_faults.drops.saturating_add(faults.drops);
        agg_faults.csi_errors = agg_faults.csi_errors.saturating_add(faults.csi_errors);
        agg_faults.seq_gaps = agg_faults.seq_gaps.saturating_add(faults.seq_gaps);

        boards.push(SoakBoardSummary {
            file,
            board,
            port,
            serial,
            line_count,
            expected_line_count: read_opt_u64_any(b, &["expected_line_count"]),
            first_seq: read_u64_any(b, &["first_seq"]),
            last_seq: read_u64_any(b, &["last_seq"]),
            first_ts_ms: read_u64_any(b, &["first_ts_ms"]),
            last_ts_ms: read_u64_any(b, &["last_ts_ms"]),
            soak_duration_ms,
            max_heartbeat_gap_ms,
            frame_count,
            fps_x10,
            avg_us,
            p50_us,
            p90_us,
            p99_us,
            max_us,
            faults,
            passed: true,
            fault_samples: Vec::new(),
        });
    }

    // Also check top-level fault counters to prevent forging passed=true while hiding summary faults.
    let top_faults = soak_val.get("faults").unwrap_or(soak_val);
    let top_total = read_u64_any(soak_val, &["total_faults", "failed_boards"])
        .saturating_add(read_u64_any(top_faults, &["panics"]))
        .saturating_add(read_u64_any(top_faults, &["backtraces"]))
        .saturating_add(read_u64_any(top_faults, &["underruns"]))
        .saturating_add(read_u64_any(top_faults, &["drops", "dropped_frames"]))
        .saturating_add(read_u64_any(top_faults, &["csi_errors"]))
        .saturating_add(read_u64_any(top_faults, &["seq_gaps"]));
    if top_total > 0 {
        return Err(format!(
            "{SOAK_GATE_NAME}: top-level fault/failure counters are non-zero ({top_total}); forged `passed: true` refused"
        ));
    }

    boards.sort_by(|a, b| a.board.cmp(&b.board).then_with(|| a.file.cmp(&b.file)));
    if shortest_soak == u64::MAX {
        shortest_soak = 0;
    }

    let _ = soak_sha;
    Ok(SoakSummaryReport {
        format: SOAK_SUMMARY_FORMAT.into(),
        version: SOAK_SUMMARY_VERSION,
        passed: true,
        capture_summary_sha256: summary_sha.to_string(),
        board_count: boards.len(),
        total_lines,
        total_frames,
        shortest_soak_duration_ms: shortest_soak,
        max_heartbeat_gap_ms: max_gap,
        total_faults: 0,
        faults: agg_faults,
        boards,
        violations: Vec::new(),
    })
}

fn parse_bench_table(bench_val: &Value) -> Result<(Vec<HardwareProofBenchRow>, Value), String> {
    if bench_val
        .get("passed")
        .or_else(|| bench_val.get("pass"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err(format!(
            "{BENCH_TABLE_NAME} reports `passed: false` (refusing failing benchmark table)"
        ));
    }

    let raw_rows = bench_val
        .get("rows")
        .or_else(|| bench_val.get("benchmarks"))
        .or_else(|| bench_val.get("entries"))
        .and_then(Value::as_array)
        .ok_or_else(|| format!("{BENCH_TABLE_NAME} is missing `rows` array"))?;
    if raw_rows.is_empty() {
        return Err(format!("{BENCH_TABLE_NAME} has an empty `rows` array"));
    }

    let mut hw_rows = Vec::with_capacity(raw_rows.len());
    let mut cmp_rows = Vec::with_capacity(raw_rows.len());

    for (idx, r) in raw_rows.iter().enumerate() {
        let board = r
            .get("board")
            .or_else(|| r.get("target"))
            .or_else(|| r.get("device_id"))
            .or_else(|| r.get("serial"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("{BENCH_TABLE_NAME}: rows[{idx}] is missing `board`"))?
            .to_string();
        let width = read_u64_any(r, &["width"]).min(u64::from(u32::MAX)) as u32;
        let height = read_u64_any(r, &["height"]).min(u64::from(u32::MAX)) as u32;
        let fourcc = r
            .get("fourcc")
            .or_else(|| r.get("pixel_format"))
            .and_then(Value::as_str)
            .map(String::from);

        // Support either flat row metrics OR nested `candidate` object (us or ms, strictly omitting `min`!).
        let m = r.get("candidate").unwrap_or(r);
        let fps_x10 = read_fps_x10(m);
        let avg_us = read_opt_latency_us(m, "avg_us", "avg_ms").unwrap_or(0);
        let p50_us = read_opt_latency_us(m, "p50_us", "p50_ms").unwrap_or(0);
        let p90_us = read_opt_latency_us(m, "p90_us", "p90_ms").unwrap_or(0);
        let p99_us = read_opt_latency_us(m, "p99_us", "p99_ms").unwrap_or(0);
        let max_us = read_opt_latency_us(m, "max_us", "max_ms").unwrap_or(0);

        let dropped = read_u64_any(r, &["dropped_frames", "drops"]);
        let underruns = read_u64_any(r, &["underruns"]);
        let anomalies = read_u64_any(r, &["anomaly_count", "anomalies"]);
        let row_pass = r
            .get("passed")
            .or_else(|| r.get("pass"))
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if !row_pass {
            return Err(format!(
                "{BENCH_TABLE_NAME}: row `{board}` ({width}x{height}) failed (`passed: false`)"
            ));
        }
        if dropped > 0 || underruns > 0 || anomalies > 0 {
            return Err(format!(
                "{BENCH_TABLE_NAME}: row `{board}` has non-zero drops/underruns/anomalies ({dropped}/{underruns}/{anomalies}); forged `passed: true` refused"
            ));
        }
        if avg_us == 0 || p50_us == 0 || p90_us == 0 || p99_us == 0 || max_us == 0 {
            return Err(format!(
                "{BENCH_TABLE_NAME}: row `{board}` must report non-zero AVG/P50/P90/P99/MAX latency"
            ));
        }
        if !(p50_us <= p90_us && p90_us <= p99_us && p99_us <= max_us) {
            return Err(format!(
                "{BENCH_TABLE_NAME}: row `{board}` has non-monotonic percentiles (p50={p50_us}, p90={p90_us}, p99={p99_us}, max={max_us})"
            ));
        }

        let sram_headroom_kb = read_opt_u64_any(r, &["sram_headroom_kb"])
            .or_else(|| read_opt_u64_any(r, &["heap_bytes"]).map(|b| b / 1024))
            .map(|v| v.min(u64::from(u32::MAX)) as u32);
        let psram_headroom_kb =
            read_opt_u64_any(r, &["psram_headroom_kb"]).map(|v| v.min(u64::from(u32::MAX)) as u32);
        let peak_chip_temp_c_x10 = r
            .get("peak_chip_temp_c_x10")
            .and_then(Value::as_i64)
            .map(|v| v.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16);

        let base_pt = r.get("baseline").and_then(|b| {
            let b_avg = read_opt_latency_us(b, "avg_us", "avg_ms").unwrap_or(0);
            if b_avg == 0 {
                return None;
            }
            Some(json!({
                "fps_x10": read_fps_x10(b),
                "avg_us": b_avg,
                "p50_us": read_opt_latency_us(b, "p50_us", "p50_ms").unwrap_or(0),
                "p90_us": read_opt_latency_us(b, "p90_us", "p90_ms").unwrap_or(0),
                "p99_us": read_opt_latency_us(b, "p99_us", "p99_ms").unwrap_or(0),
                "max_us": read_opt_latency_us(b, "max_us", "max_ms").unwrap_or(0),
            }))
        });
        let fps_ratio = r.get("fps_ratio").and_then(Value::as_str).map(String::from);

        hw_rows.push(HardwareProofBenchRow {
            board: board.clone(),
            width,
            height,
            fourcc: fourcc.clone(),
            fps_x10,
            avg_us,
            p50_us,
            p90_us,
            p99_us,
            max_us,
            sram_headroom_kb,
            psram_headroom_kb,
            peak_chip_temp_c_x10,
            dropped_frames: 0,
            underruns: 0,
            anomaly_count: 0,
            passed: true,
        });

        let mut cmp_row = json!({
            "board": board,
            "width": width,
            "height": height,
            "candidate": {
                "fps_x10": fps_x10,
                "avg_us": avg_us,
                "p50_us": p50_us,
                "p90_us": p90_us,
                "p99_us": p99_us,
                "max_us": max_us,
            },
            "passed": true
        });
        if let Some(obj) = cmp_row.as_object_mut() {
            if let Some(f) = fourcc {
                obj.insert("fourcc".into(), Value::String(f));
            }
            if let Some(bp) = base_pt {
                obj.insert("baseline".into(), bp);
            }
            if let Some(ratio) = fps_ratio {
                obj.insert("fps_ratio".into(), Value::String(ratio));
            }
        }
        cmp_rows.push(cmp_row);
    }

    hw_rows.sort_by(|a, b| {
        a.board
            .cmp(&b.board)
            .then_with(|| a.width.cmp(&b.width))
            .then_with(|| a.height.cmp(&b.height))
            .then_with(|| a.fourcc.cmp(&b.fourcc))
    });
    cmp_rows.sort_by(|a, b| {
        let key = |v: &Value| {
            (
                v.get("board")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                v.get("width").and_then(Value::as_u64).unwrap_or(0),
                v.get("height").and_then(Value::as_u64).unwrap_or(0),
                v.get("fourcc")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            )
        };
        key(a).cmp(&key(b))
    });

    let bench_compare = json!({
        "format": "gaia.bench-compare",
        "version": 1,
        "passed": true,
        "row_count": cmp_rows.len(),
        "rows": cmp_rows,
    });
    Ok((hw_rows, bench_compare))
}

fn extract_flashed_images(summary: &Value) -> Vec<HardwareProofFlashedImage> {
    let mut out = Vec::new();
    let Some(arr) = summary.get("flashed_images").and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let Some(name) = item.get("name").and_then(Value::as_str) else {
            continue;
        };
        let sha = item
            .get("sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if !is_hex64(&sha) {
            continue;
        }
        out.push(HardwareProofFlashedImage {
            name: name.to_string(),
            chip: item.get("chip").and_then(Value::as_str).map(String::from),
            image_format: item
                .get("image_format")
                .and_then(Value::as_str)
                .unwrap_or("bin")
                .to_string(),
            flash_offset_hex: item
                .get("flash_offset_hex")
                .and_then(Value::as_str)
                .unwrap_or("0x0")
                .to_string(),
            image_path: item
                .get("image_path")
                .and_then(Value::as_str)
                .unwrap_or(name)
                .to_string(),
            size_bytes: item.get("size_bytes").and_then(Value::as_u64).unwrap_or(0),
            crc32c: item
                .get("crc32c")
                .and_then(Value::as_str)
                .unwrap_or("00000000")
                .to_string(),
            sha256: sha,
            usb_match: Vec::new(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn verify_companion_hardware_proof(
    raw: &[u8],
    summary_sha: &str,
    files: &BTreeMap<String, Vec<u8>>,
    max_resets_limit: u64,
) -> Result<(), String> {
    let val: Value = serde_json::from_slice(raw)
        .map_err(|e| format!("parsing `{COMPANION_HW_PROOF_NAME}`: {e}"))?;
    if val
        .get("passed")
        .or_else(|| val.get("pass"))
        .or_else(|| val.get("verified"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err(format!(
            "`{COMPANION_HW_PROOF_NAME}` reports failed/unverified status"
        ));
    }
    if val.get("verified").and_then(Value::as_bool) == Some(false) {
        return Err(format!(
            "`{COMPANION_HW_PROOF_NAME}` reports verified=false"
        ));
    }
    if let Some(decl_sum) = val
        .get("proof_summary_sha256")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
    {
        if !is_hex64(&decl_sum) {
            return Err(format!(
                "`{COMPANION_HW_PROOF_NAME}` has invalid proof_summary_sha256 `{decl_sum}`"
            ));
        }
        if decl_sum != summary_sha {
            return Err(format!(
                "`{COMPANION_HW_PROOF_NAME}` proof_summary_sha256 mismatch (declared `{decl_sum}`, actual `{summary_sha}`)"
            ));
        }
    }
    let resets = read_u64_any(&val, &["total_resets"]);
    if resets > max_resets_limit {
        return Err(format!(
            "`{COMPANION_HW_PROOF_NAME}` reports total_resets={resets} exceeding limit {max_resets_limit}"
        ));
    }
    if let Some(map) = val.get("sha256_checksums").and_then(Value::as_object) {
        for (raw_path, v) in map {
            let rel = normalize_rel_path(raw_path, "gaia-hardware-proof.sha256_checksums")?;
            let expected = v
                .as_str()
                .map(|s| s.trim().to_ascii_lowercase())
                .ok_or_else(|| {
                    format!("`{COMPANION_HW_PROOF_NAME}` checksum for `{rel}` is not a string")
                })?;
            if !is_hex64(&expected) {
                return Err(format!(
                    "`{COMPANION_HW_PROOF_NAME}` checksum for `{rel}` is invalid SHA-256"
                ));
            }
            let Some(bytes) = files.get(&rel) else {
                return Err(format!(
                    "`{COMPANION_HW_PROOF_NAME}` references missing file `{rel}`"
                ));
            };
            let actual = Digest::of_bytes(bytes).hex();
            if actual != expected {
                return Err(format!(
                    "`{COMPANION_HW_PROOF_NAME}` SHA-256 mismatch for `{rel}` (declared `{expected}`, actual `{actual}`)"
                ));
            }
        }
    }
    Ok(())
}

/// Fail-closed in-memory ingestion and verification of a hardware proof bundle
/// represented as a normalized `rel_path -> raw_bytes` map (shared by both
/// directory-based `gaia.firmware.proof-ingest` and zero-external-tar
/// `gaia.firmware.proof-archive-ingest`).
pub fn ingest_proof_bundle_files(
    files: &BTreeMap<String, Vec<u8>>,
    product_override: &str,
    strict_manifest: bool,
) -> Result<IngestedProofBundle, String> {
    let Some(summary_raw) = files.get(SUMMARY_NAME) else {
        return Err(format!("proof bundle is missing required `{SUMMARY_NAME}`"));
    };
    let summary_sha = Digest::of_bytes(summary_raw).hex();
    let summary: Value = serde_json::from_slice(summary_raw)
        .map_err(|e| format!("parsing `{SUMMARY_NAME}`: {e}"))?;

    // Reject explicit top-level fail or top-level anomalies/resets.
    if summary
        .get("passed")
        .or_else(|| summary.get("verified"))
        .or_else(|| summary.get("pass"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Err(format!(
            "{SUMMARY_NAME} reports `passed: false` (refusing failing hardware proof bundle)"
        ));
    }
    let summary_anom = read_u64_any(
        &summary,
        &[
            "total_faults",
            "faults",
            "dropped_frames",
            "drops",
            "underruns",
            "anomalies",
            "anomaly_count",
            "failed_boards",
        ],
    );
    if summary_anom > 0 {
        return Err(format!(
            "{SUMMARY_NAME} reports non-zero faults/anomalies ({summary_anom}); forged `passed: true` refused"
        ));
    }
    let max_resets_limit = read_u64_any(&summary, &["max_resets_limit"]);
    let total_resets = read_u64_any(&summary, &["total_resets"]);
    if total_resets > max_resets_limit {
        return Err(format!(
            "{SUMMARY_NAME} reports total_resets={total_resets} exceeding max_resets_limit={max_resets_limit}; forged `passed: true` refused"
        ));
    }

    // Verify EVERY declared SHA-256 (and optional size_bytes) against real bytes!
    let declared = extract_declared_digests(&summary)?;
    let mut input_digests = BTreeMap::new();
    input_digests.insert(SUMMARY_NAME.to_string(), summary_sha.clone());

    for (rel, (expected_sha, expected_size)) in &declared {
        let Some(bytes) = files.get(rel) else {
            return Err(format!(
                "{SUMMARY_NAME}: declared file `{rel}` is missing from proof bundle"
            ));
        };
        if let Some(exp_sz) = expected_size
            && bytes.len() as u64 != *exp_sz
        {
            return Err(format!(
                "size mismatch for `{rel}`: declared {exp_sz} B, actual {} B",
                bytes.len()
            ));
        }
        let actual_sha = Digest::of_bytes(bytes).hex();
        if actual_sha != *expected_sha {
            return Err(format!(
                "SHA-256 mismatch for `{rel}`: declared `{expected_sha}`, actual `{actual_sha}`"
            ));
        }
        input_digests.insert(rel.clone(), actual_sha);
    }

    // Verify optional companion files (`gaia-hardware-proof.json`, `proof-report.html`).
    if let Some(hw_raw) = files.get(COMPANION_HW_PROOF_NAME) {
        verify_companion_hardware_proof(hw_raw, &summary_sha, files, max_resets_limit)?;
        input_digests.insert(
            COMPANION_HW_PROOF_NAME.to_string(),
            Digest::of_bytes(hw_raw).hex(),
        );
    }
    if let Some(html_raw) = files.get(COMPANION_HTML_REPORT_NAME) {
        if std::str::from_utf8(html_raw).is_err() {
            return Err(format!("`{COMPANION_HTML_REPORT_NAME}` is not valid UTF-8"));
        }
        input_digests.insert(
            COMPANION_HTML_REPORT_NAME.to_string(),
            Digest::of_bytes(html_raw).hex(),
        );
    }

    if strict_manifest {
        for actual in files.keys() {
            let is_allowed_companion = actual == SUMMARY_NAME
                || actual == COMPANION_HW_PROOF_NAME
                || actual == COMPANION_HTML_REPORT_NAME;
            if !is_allowed_companion && !declared.contains_key(actual) {
                return Err(format!(
                    "unindexed extra file `{actual}` inside proof bundle (not listed in `{SUMMARY_NAME}`)"
                ));
            }
        }
    }

    // Parse & verify soak-gate.json.
    let soak_summary = if let Some(raw) = files.get(SOAK_GATE_NAME) {
        let Some((soak_sha, _)) = declared.get(SOAK_GATE_NAME) else {
            return Err(format!(
                "`{SOAK_GATE_NAME}` is present but missing from `{SUMMARY_NAME}` SHA-256 digests"
            ));
        };
        let val: Value =
            serde_json::from_slice(raw).map_err(|e| format!("parsing `{SOAK_GATE_NAME}`: {e}"))?;
        parse_soak_gate(&val, soak_sha, &summary_sha, max_resets_limit)?
    } else {
        return Err(format!(
            "proof bundle is missing required `{SOAK_GATE_NAME}`"
        ));
    };

    // Parse & verify bench-table.json.
    let (bench_rows, bench_compare) = if let Some(raw) = files.get(BENCH_TABLE_NAME) {
        if !declared.contains_key(BENCH_TABLE_NAME) {
            return Err(format!(
                "`{BENCH_TABLE_NAME}` is present but missing from `{SUMMARY_NAME}` SHA-256 digests"
            ));
        }
        let val: Value = serde_json::from_slice(raw)
            .map_err(|e| format!("parsing `{BENCH_TABLE_NAME}`: {e}"))?;
        parse_bench_table(&val)?
    } else {
        return Err(format!(
            "proof bundle is missing required `{BENCH_TABLE_NAME}`"
        ));
    };

    let product = if !product_override.trim().is_empty() {
        product_override.trim().to_string()
    } else {
        summary
            .get("product")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("fleet-proof")
            .to_string()
    };

    let flashed_images = extract_flashed_images(&summary);
    let soak_sha = declared[SOAK_GATE_NAME].0.clone();
    let soak_block = HardwareProofSoak {
        board_count: soak_summary.board_count,
        total_lines: soak_summary.total_lines,
        total_frames: soak_summary.total_frames,
        shortest_soak_duration_ms: soak_summary.shortest_soak_duration_ms,
        max_heartbeat_gap_ms: soak_summary.max_heartbeat_gap_ms,
        total_faults: 0,
        panics: 0,
        backtraces: 0,
        underruns: 0,
        drops: 0,
        csi_errors: 0,
        seq_gaps: 0,
        passed: true,
        report_sha256: soak_sha,
    };

    let dossier_sha256 = compute_dossier_sha256(&product, true, &input_digests);
    let hardware_proof = HardwareProofReport {
        format: HARDWARE_PROOF_FORMAT.into(),
        version: HARDWARE_PROOF_VERSION,
        product: product.clone(),
        passed: true,
        dossier_sha256,
        input_digests,
        flash_manifest_product: product,
        flashed_images,
        clip: None,
        elf_repro: None,
        soak: Some(soak_block),
        bench_format: "gaia.bench-compare".into(),
        bench_rows,
        anomalies: HardwareProofAnomalies {
            total_dropped_frames: 0,
            total_underruns: 0,
            total_anomalies: 0,
            messages: Vec::new(),
            zero_anomalies: true,
        },
        violations: Vec::new(),
    };

    Ok(IngestedProofBundle {
        hardware_proof,
        soak_summary,
        bench_compare,
        verified_file_count: declared.len(),
    })
}

/// Fail-closed ingestion and verification of a hardware proof-bundle directory.
pub fn ingest_proof_bundle_dir(
    root: &Path,
    product_override: &str,
    strict_manifest: bool,
) -> Result<IngestedProofBundle, String> {
    let actual_files = walk_no_symlinks(root)?;
    let mut map = BTreeMap::new();
    for rel in actual_files {
        let bytes = std::fs::read(root.join(&rel)).map_err(|e| format!("reading `{rel}`: {e}"))?;
        map.insert(rel, bytes);
    }
    ingest_proof_bundle_files(&map, product_override, strict_manifest)
}

/// Fail-closed hardware proof-bundle ingestion node. Verifies every declared
/// SHA-256 in `proof-summary.json`, rejects symlinks/traversal/tamper/forged
/// passes, and emits normalized `hardware_proof` (`gaia.hardware-proof` v1),
/// `soak_summary` (`gaia.soak-summary` v1), and `bench_rows`
/// (`gaia.bench-compare` v1) artifacts ready to wire straight into
/// `gaia.report.fleet-html` and `gaia.check.fleet-policy`.
#[node(
    id = "gaia.firmware.proof-ingest",
    inputs(store, bundle, subdir, product, strict_manifest),
    outputs(hardware_proof, soak_summary, bench_rows)
)]
pub fn firmware_proof_ingest(
    store: &str,
    bundle: Tree,
    subdir: &str,
    product: &str,
    strict_manifest: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let clean_subdir = if subdir.trim().is_empty() {
        String::new()
    } else {
        normalize_rel_path(subdir, "subdir").map_err(fail)?
    };

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("subdir", &clean_subdir)
        .config("product", product.trim())
        .config("strict_manifest", strict_manifest.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("hardware_proof", Path::new(HW_PROOF_OUT)),
            ("soak_summary", Path::new(SOAK_OUT)),
            ("bench_rows", Path::new(BENCH_OUT)),
        ],
        |work| {
            let root = if clean_subdir.is_empty() {
                store.path(&bun_obj)
            } else {
                store.path(&bun_obj).join(&clean_subdir)
            };
            let ingested =
                ingest_proof_bundle_dir(&root, product, strict_manifest).map_err(fail)?;

            let mut hw_json = serde_json::to_string_pretty(&ingested.hardware_proof)
                .map_err(|e| fail(format!("serializing {HW_PROOF_OUT}: {e}")))?;
            hw_json.push('\n');
            let mut soak_json = serde_json::to_string_pretty(&ingested.soak_summary)
                .map_err(|e| fail(format!("serializing {SOAK_OUT}: {e}")))?;
            soak_json.push('\n');
            let mut bench_json = serde_json::to_string_pretty(&ingested.bench_compare)
                .map_err(|e| fail(format!("serializing {BENCH_OUT}: {e}")))?;
            bench_json.push('\n');

            write_file_0644(&work.dir().join(HW_PROOF_OUT), hw_json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SOAK_OUT), soak_json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(BENCH_OUT), bench_json.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["hardware_proof"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["soak_summary"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["bench_rows"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_html::{FleetHtmlArtifacts, build_fleet_html};
    use crate::fleet_matrix::{
        FLEET_MATRIX_FORMAT, FLEET_MATRIX_VERSION, FleetMatrixReport, FleetMatrixTarget,
    };
    use gaia_store::file_digest;
    use std::os::unix::fs::symlink;

    fn build_valid_proof_bundle(dir: &Path) {
        std::fs::create_dir_all(dir.join("captures")).expect("mkdir captures");
        let cap_bytes = b"ts_ms=1000 seq=1 ok\nts_ms=2000 seq=2 ok\n";
        std::fs::write(dir.join("captures/node_a.log"), cap_bytes).expect("w cap");

        let soak = json!({
            "passed": true,
            "boards": [{
                "board": "node_a",
                "file": "captures/node_a.log",
                "port": "/dev/ttyACM0",
                "serial": "SER100",
                "line_count": 120,
                "soak_duration_ms": 60000,
                "max_heartbeat_gap_ms": 300,
                "frame_count": 1800,
                "fps": 30.0,
                "avg_us": 28500,
                "p50_us": 28100,
                "p90_us": 29400,
                "p99_us": 30200,
                "max_us": 31800,
                "min_us": 19000, // intentionally present in raw capture; must be strictly omitted in output!
                "faults": {"panics": 0, "backtraces": 0, "underruns": 0, "drops": 0, "csi_errors": 0, "seq_gaps": 0},
                "passed": true
            }]
        });
        std::fs::write(
            dir.join(SOAK_GATE_NAME),
            serde_json::to_vec_pretty(&soak).expect("json"),
        )
        .expect("w soak");

        let bench = json!({
            "passed": true,
            "rows": [{
                "board": "node_a",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "fps": 30.0,
                "avg_us": 28500,
                "p50_us": 28100,
                "p90_us": 29400,
                "p99_us": 30200,
                "max_us": 31800,
                "min_us": 19000,
                "dropped_frames": 0,
                "underruns": 0,
                "anomaly_count": 0,
                "passed": true
            }]
        });
        std::fs::write(
            dir.join(BENCH_TABLE_NAME),
            serde_json::to_vec_pretty(&bench).expect("json"),
        )
        .expect("w bench");

        let sha_cap = file_digest(&dir.join("captures/node_a.log"))
            .expect("h cap")
            .hex();
        let sha_soak = file_digest(&dir.join(SOAK_GATE_NAME))
            .expect("h soak")
            .hex();
        let sha_bench = file_digest(&dir.join(BENCH_TABLE_NAME))
            .expect("h bench")
            .hex();

        let summary = json!({
            "product": "lab-fleet",
            "passed": true,
            "flashed_images": [{
                "name": "node_a",
                "chip": "rv32-soc",
                "image_format": "esp-merged",
                "flash_offset_hex": "0x0",
                "image_path": "images/node_a.bin",
                "size_bytes": 65536,
                "crc32c": "12345678",
                "sha256": "aa".repeat(32)
            }],
            "files": [
                {"path": "captures/node_a.log", "sha256": sha_cap},
                {"path": "soak-gate.json", "sha256": sha_soak},
                {"path": "bench-table.json", "sha256": sha_bench}
            ]
        });
        std::fs::write(
            dir.join(SUMMARY_NAME),
            serde_json::to_vec_pretty(&summary).expect("json"),
        )
        .expect("w summary");
    }

    #[test]
    fn ingests_verifies_feeds_fleet_html_reproducibly_and_fails_closed_on_tamper_symlink_traversal_forged_pass()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let good = root.join("good-bundle");
        build_valid_proof_bundle(&good);

        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let mat = FleetMatrixReport {
            format: FLEET_MATRIX_FORMAT.into(),
            version: FLEET_MATRIX_VERSION,
            product: "lab-fleet".into(),
            target_count: 1,
            total_text_bytes: 1024,
            total_rodata_bytes: 256,
            total_data_bytes: 64,
            total_bss_bytes: 128,
            total_flash_bytes: 1344,
            total_ram_bytes: 192,
            total_image_bytes: 65536,
            flash_manifest_present: true,
            ota_manifest_present: false,
            sbom_present: false,
            clip_manifest_present: false,
            elf_repro_reproducible: Some(true),
            fleet_budget_passed: Some(true),
            bench_passed: Some(true),
            targets: vec![FleetMatrixTarget {
                name: "node_a".into(),
                chip: Some("rv32-soc".into()),
                target_triple: Some("riscv32imac-unknown-none-elf".into()),
                arch: Some("riscv32".into()),
                isa: Some("rv32imac".into()),
                float_abi: Some("soft".into()),
                elf_sha256: "11".repeat(32),
                image_kind: "bin".into(),
                image_size_bytes: 65536,
                image_sha256: "aa".repeat(32),
                text_bytes: 1024,
                rodata_bytes: 256,
                data_bytes: 64,
                bss_bytes: 128,
                flash_bytes: 1344,
                ram_bytes: 192,
                section_map_crate_count: None,
                top_crate: None,
                flash_cap_bytes: None,
                flash_headroom_bytes: None,
                flash_used_pct_x10: None,
                ram_cap_bytes: None,
                ram_headroom_bytes: None,
                ram_used_pct_x10: None,
                flash_delta: None,
                ram_delta: None,
                flash_manifest_present: true,
                flash_offset_hex: Some("0x0".into()),
                flash_format: Some("esp-merged".into()),
                ota_manifest_present: false,
                ota_version: None,
                ota_ofw1_present: false,
                benchmarks: Vec::new(),
            }],
        };
        let mat_path = root.join("fleet-matrix.json");
        std::fs::write(&mat_path, serde_json::to_vec(&mat).expect("json")).expect("w mat");

        let run = |store: &Store, sp: &str| {
            let bun = Tree {
                object: store.put_tree(&good).expect("put good").into(),
                entries: Vec::new(),
            };
            let (hw, soak, bench) =
                firmware_proof_ingest(sp, bun, "", "", true, &Ctx::new()).expect("ingest pass");
            let mat_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&mat_path).expect("put mat").into(),
            };
            // Drop straight into gaia.report.fleet-html with ZERO glue scripts!
            let html = build_fleet_html(
                sp,
                &mat_art,
                &FleetHtmlArtifacts {
                    hardware_proof: Some(&hw),
                    bench_compare: Some(&bench),
                    soak_summary: Some(&soak),
                    ..Default::default()
                },
                &Ctx::new(),
            )
            .expect("fleet html direct drop-in");
            (hw, soak, bench, html)
        };

        let (hw_a, soak_a, bench_a, html_a) = run(&store_a, &sa);
        let (hw_b, soak_b, bench_b, html_b) = run(&store_b, &sb);
        assert_eq!(hw_a.object, hw_b.object);
        assert_eq!(soak_a.object, soak_b.object);
        assert_eq!(bench_a.object, bench_b.object);
        assert_eq!(html_a.object, html_b.object);

        let bench_txt =
            std::fs::read_to_string(bench_a.object.path_in(&store_a).expect("b")).expect("read b");
        assert!(!bench_txt.contains("min_us"), "must strictly omit min_us");
        let soak_txt =
            std::fs::read_to_string(soak_a.object.path_in(&store_a).expect("s")).expect("read s");
        assert!(!soak_txt.contains("min_us"), "must strictly omit min_us");
        let html_txt =
            std::fs::read_to_string(html_a.object.path_in(&store_a).expect("h")).expect("read h");
        assert!(html_txt.contains("HW-PROOF: PASS"));
        assert!(html_txt.contains("SOAK: PASS (60000 ms, 0 faults)"));
        assert!(html_txt.contains("28500"));
        assert!(!html_txt.contains("MIN (us)"));
        assert!(!html_txt.contains("min (us)"));
        assert!(!html_txt.contains("<script"));
        assert!(!html_txt.contains(&root.display().to_string()));

        // 1) Fail-closed on SHA-256 tamper in captures/*
        let tampered = root.join("tampered-bundle");
        build_valid_proof_bundle(&tampered);
        std::fs::write(tampered.join("captures/node_a.log"), b"corrupted").expect("tamper");
        let err = ingest_proof_bundle_dir(&tampered, "", true).expect_err("tamper must fail");
        assert!(err.contains("SHA-256 mismatch"), "{err}");

        // 2) Fail-closed on symlink inside bundle
        let sym_dir = root.join("symlink-bundle");
        build_valid_proof_bundle(&sym_dir);
        symlink(
            good.join("captures/node_a.log"),
            sym_dir.join("captures/evil.log"),
        )
        .expect("symlink");
        let err = ingest_proof_bundle_dir(&sym_dir, "", true).expect_err("symlink must fail");
        assert!(err.contains("symlink"), "{err}");

        // 3) Fail-closed on path traversal in proof-summary.json
        let trav_dir = root.join("traversal-bundle");
        build_valid_proof_bundle(&trav_dir);
        let bad_sum = json!({
            "passed": true,
            "files": [{"path": "../etc/passwd", "sha256": "aa".repeat(32)}]
        });
        std::fs::write(
            trav_dir.join(SUMMARY_NAME),
            serde_json::to_vec(&bad_sum).expect("json"),
        )
        .expect("w bad sum");
        let err = ingest_proof_bundle_dir(&trav_dir, "", true).expect_err("traversal must fail");
        assert!(err.contains("traversal"), "{err}");

        // 4) Fail-closed on forged passed:true with non-zero drops in soak-gate.json!
        let forged = root.join("forged-bundle");
        build_valid_proof_bundle(&forged);
        let forged_soak = json!({
            "passed": true,
            "boards": [{
                "board": "node_a",
                "line_count": 120,
                "soak_duration_ms": 60000,
                "frame_count": 1800,
                "faults": {"panics": 0, "backtraces": 0, "underruns": 0, "drops": 2, "csi_errors": 0, "seq_gaps": 0},
                "passed": true
            }]
        });
        std::fs::write(
            forged.join(SOAK_GATE_NAME),
            serde_json::to_vec_pretty(&forged_soak).expect("json"),
        )
        .expect("w forged soak");
        // Re-hash soak-gate.json so SHA-256 matches, proving we catch the FORGED pass!
        let sha_cap = file_digest(&forged.join("captures/node_a.log"))
            .expect("h")
            .hex();
        let sha_soak = file_digest(&forged.join(SOAK_GATE_NAME)).expect("h").hex();
        let sha_bench = file_digest(&forged.join(BENCH_TABLE_NAME))
            .expect("h")
            .hex();
        std::fs::write(
            forged.join(SUMMARY_NAME),
            serde_json::to_vec_pretty(&json!({
                "passed": true,
                "files": [
                    {"path": "captures/node_a.log", "sha256": sha_cap},
                    {"path": "soak-gate.json", "sha256": sha_soak},
                    {"path": "bench-table.json", "sha256": sha_bench}
                ]
            }))
            .expect("json"),
        )
        .expect("w forged sum");
        let err = ingest_proof_bundle_dir(&forged, "", true).expect_err("forged pass must fail");
        assert!(err.contains("forged"), "{err}");

        // 5) Fail-closed on unindexed extra file in strict_manifest mode
        let extra = root.join("extra-bundle");
        build_valid_proof_bundle(&extra);
        std::fs::write(extra.join("captures/untracked.log"), b"sneaky").expect("w extra");
        let err = ingest_proof_bundle_dir(&extra, "", true).expect_err("extra file must fail");
        assert!(err.contains("unindexed"), "{err}");
    }
}
