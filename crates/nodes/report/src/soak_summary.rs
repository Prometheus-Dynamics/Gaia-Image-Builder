//! `gaia.firmware.soak-summary`: pure-Rust, zero-unsafe, fail-closed verifier
//! and summarizer for multi-board serial fleet-capture soak trees (schema
//! `gaia.soak-summary` v1).
//!
//! Expected capture tree layout:
//! - `fleet-capture-summary.json`: capture manifest describing the recorded
//!   serial streams (ports, serial identifiers, filenames, expected line counts).
//! - One or more `*.jsonl` NDJSON log files where each line is a JSON object
//!   with `{ "ts_ms": <u64>, "seq": <u64>, "port": "...", "serial": "...", "line": "..." }`.
//!
//! Fail-closed checks:
//! 1. Zero symlinks, zero path traversal, and zero non-regular files inside the
//!    capture tree.
//! 2. `fleet-capture-summary.json` is present and valid JSON, and every declared
//!    stream file exists with an exact matching line count.
//! 3. Strictly monotonic `seq` (detecting duplicates, regressions, and sequence
//!    gaps) and non-decreasing `ts_ms` on every serial stream.
//! 4. Zero panics, backtraces, underruns, frame drops, or camera/CSI errors.
//! 5. Optional minimum soak duration and maximum heartbeat gap ceilings.
//! 6. Extracts per-board soak duration, max heartbeat gap, frame count, and
//!    `AVG`/`P50`/`P90`/`P99`/`MAX` latency in microseconds (strictly omitting
//!    `min`).

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path};

const NAME: &str = "gaia.firmware.soak-summary";
const RECIPE_VERSION: u32 = 2;
const SUMMARY_INPUT_FILE: &str = "fleet-capture-summary.json";
const REPORT_FILE: &str = "soak-summary.json";
const MARKDOWN_FILE: &str = "soak-summary.md";

/// Schema identifier of [`SoakSummaryReport`].
pub const SOAK_SUMMARY_FORMAT: &str = "gaia.soak-summary";
/// Schema version of [`SoakSummaryReport`].
pub const SOAK_SUMMARY_VERSION: u32 = 1;

/// Per-board fault counters inside [`SoakBoardSummary`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoakFaultCounts {
    pub panics: u64,
    pub backtraces: u64,
    pub underruns: u64,
    pub drops: u64,
    pub csi_errors: u64,
    pub seq_gaps: u64,
}

impl SoakFaultCounts {
    /// Total count across all fault categories.
    pub fn total(&self) -> u64 {
        self.panics
            .saturating_add(self.backtraces)
            .saturating_add(self.underruns)
            .saturating_add(self.drops)
            .saturating_add(self.csi_errors)
            .saturating_add(self.seq_gaps)
    }
}

/// Per-board soak verification summary (strictly omitting `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoakBoardSummary {
    pub file: String,
    pub board: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serial: Option<String>,
    pub line_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_line_count: Option<u64>,
    pub first_seq: u64,
    pub last_seq: u64,
    pub first_ts_ms: u64,
    pub last_ts_ms: u64,
    pub soak_duration_ms: u64,
    pub max_heartbeat_gap_ms: u64,
    pub frame_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_x10: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p90_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_us: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_us: Option<u64>,
    pub faults: SoakFaultCounts,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fault_samples: Vec<String>,
}

/// Deterministic multi-board serial soak verification report (`soak-summary.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SoakSummaryReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub capture_summary_sha256: String,
    pub board_count: usize,
    pub total_lines: u64,
    pub total_frames: u64,
    pub shortest_soak_duration_ms: u64,
    pub max_heartbeat_gap_ms: u64,
    pub total_faults: u64,
    pub faults: SoakFaultCounts,
    pub boards: Vec<SoakBoardSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

#[derive(Debug, Default)]
struct DeclaredStreamMeta {
    board: Option<String>,
    port: Option<String>,
    serial: Option<String>,
    expected_lines: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CaptureLineRecord {
    ts_ms: u64,
    seq: u64,
    #[serde(default)]
    port: Option<String>,
    #[serde(default)]
    serial: Option<String>,
    line: String,
}

fn is_plain_relpath(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\\')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

fn collect_capture_files(
    root: &Path,
    rel_prefix: &str,
    out: &mut Vec<String>,
) -> Result<(), String> {
    let dir = if rel_prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_prefix)
    };
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| format!("reading capture directory `{rel_prefix}`: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating capture directory `{rel_prefix}`: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in capture tree".into());
        };
        let rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|e| format!("stat `{rel}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink `{rel}` is forbidden in capture tree"));
        }
        if meta.is_dir() {
            collect_capture_files(root, &rel, out)?;
        } else if meta.is_file() {
            out.push(rel);
        } else {
            return Err(format!(
                "non-regular file `{rel}` is forbidden in capture tree"
            ));
        }
    }
    Ok(())
}

fn parse_summary_manifest(val: &Value) -> Result<BTreeMap<String, DeclaredStreamMeta>, String> {
    let mut declared: BTreeMap<String, DeclaredStreamMeta> = BTreeMap::new();
    let list = val
        .get("streams")
        .or_else(|| val.get("boards"))
        .or_else(|| val.get("ports"))
        .or_else(|| val.get("devices"))
        .or_else(|| val.get("captures"))
        .and_then(Value::as_array);

    if let Some(arr) = list {
        for (idx, item) in arr.iter().enumerate() {
            let file_raw = item
                .get("file")
                .or_else(|| item.get("jsonl"))
                .or_else(|| item.get("path"))
                .or_else(|| item.get("log_file"))
                .and_then(Value::as_str);
            let serial = item.get("serial").and_then(Value::as_str).map(String::from);
            let file = match file_raw {
                Some(f) => {
                    if !is_plain_relpath(f) {
                        return Err(format!(
                            "{SUMMARY_INPUT_FILE} entry[{idx}] has unsafe file path `{f}`"
                        ));
                    }
                    f.to_string()
                }
                None => {
                    if let Some(s) = &serial {
                        let candidate = format!("{s}.jsonl");
                        if !is_plain_relpath(&candidate) {
                            return Err(format!(
                                "{SUMMARY_INPUT_FILE} entry[{idx}] has unsafe serial `{s}`"
                            ));
                        }
                        candidate
                    } else {
                        return Err(format!(
                            "{SUMMARY_INPUT_FILE} entry[{idx}] missing `file`/`jsonl` or `serial`"
                        ));
                    }
                }
            };
            let meta = DeclaredStreamMeta {
                board: item
                    .get("board")
                    .or_else(|| item.get("name"))
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    .map(String::from),
                port: item.get("port").and_then(Value::as_str).map(String::from),
                serial,
                expected_lines: item
                    .get("lines")
                    .or_else(|| item.get("line_count"))
                    .and_then(Value::as_u64),
            };
            declared.insert(file, meta);
        }
    }
    Ok(declared)
}

fn extract_kv_u64(lower: &str, keys: &[&str]) -> Option<u64> {
    for token in lower.split(|c: char| {
        c.is_ascii_whitespace() || matches!(c, ',' | ';' | '|' | '(' | ')' | '[' | ']' | '{' | '}')
    }) {
        let token = token.trim_matches(|c: char| matches!(c, '"' | '\''));
        if let Some((k, v)) = token.split_once('=').or_else(|| token.split_once(':')) {
            let k = k.trim_matches(|c: char| matches!(c, '"' | '\''));
            if keys.contains(&k) {
                let digits: String = v
                    .trim_matches(|c: char| matches!(c, '"' | '\''))
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(n) = digits.parse::<u64>() {
                    return Some(n);
                }
            }
        }
    }
    None
}

fn scan_line_faults(line: &str, faults: &mut SoakFaultCounts, samples: &mut Vec<String>) {
    let lower = line.to_ascii_lowercase();
    let mut hit = false;

    if lower.contains("panicked at")
        || lower.contains("guru meditation")
        || lower.contains("abort() was called")
        || lower.contains("fatal error")
        || lower.contains("task watchdog")
        || lower.contains("wdt reset")
        || lower.contains("brownout detector")
        || lower.contains("panic:")
    {
        faults.panics = faults.panics.saturating_add(1);
        hit = true;
    }

    if lower.contains("backtrace:")
        || lower.contains("stack smashing")
        || lower.contains("core dump")
    {
        faults.backtraces = faults.backtraces.saturating_add(1);
        hit = true;
    }

    if let Some(n) = extract_kv_u64(&lower, &["underruns", "buffer_underruns", "dma_underruns"]) {
        if n > 0 {
            faults.underruns = faults.underruns.saturating_add(n);
            hit = true;
        }
    } else if lower.contains("underrun") || lower.contains("dma overflow") {
        faults.underruns = faults.underruns.saturating_add(1);
        hit = true;
    }

    if let Some(n) = extract_kv_u64(
        &lower,
        &["dropped_frames", "drops", "frame_drops", "drop_count"],
    ) {
        if n > 0 {
            faults.drops = faults.drops.saturating_add(n);
            hit = true;
        }
    } else if lower.contains("frame drop") || lower.contains("dropped frame") {
        faults.drops = faults.drops.saturating_add(1);
        hit = true;
    }

    if let Some(n) = extract_kv_u64(&lower, &["csi_errors", "csi_err", "csi_error_count"]) {
        if n > 0 {
            faults.csi_errors = faults.csi_errors.saturating_add(n);
            hit = true;
        }
    } else if lower.contains("csi error")
        || lower.contains("csi_err")
        || lower.contains("csi_crc")
        || lower.contains("csi_ecc")
        || lower.contains("csi timeout")
    {
        faults.csi_errors = faults.csi_errors.saturating_add(1);
        hit = true;
    }

    if hit && samples.len() < 8 {
        let preview: String = line.chars().take(120).collect();
        samples.push(preview);
    }
}

fn nearest_rank_percentile(sorted: &[u64], pct: u64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len() as u64;
    let rank = (n.saturating_mul(pct)).div_ceil(100).max(1) as usize;
    sorted[rank.min(sorted.len()) - 1]
}

fn extract_frame_telemetry(
    line: &str,
    frame_samples_us: &mut Vec<u64>,
    explicit_frame_count: &mut u64,
    summary_stats: &mut Option<(u64, u64, u64, u64, u64)>,
) {
    let trimmed = line.trim();
    if trimmed.starts_with('{')
        && let Ok(val) = serde_json::from_str::<Value>(trimmed)
    {
        if let Some(f) = val
            .get("frame_us")
            .or_else(|| val.get("lat_us"))
            .or_else(|| val.get("dt_us"))
            .and_then(Value::as_u64)
            && f > 0
        {
            frame_samples_us.push(f);
        }
        if let Some(fc) = val
            .get("frames")
            .or_else(|| val.get("frame_count"))
            .and_then(Value::as_u64)
        {
            *explicit_frame_count = (*explicit_frame_count).max(fc);
        }
        if let (Some(avg), Some(p50), Some(p90), Some(p99), Some(max)) = (
            val.get("avg_us").and_then(Value::as_u64),
            val.get("p50_us").and_then(Value::as_u64),
            val.get("p90_us").and_then(Value::as_u64),
            val.get("p99_us").and_then(Value::as_u64),
            val.get("max_us").and_then(Value::as_u64),
        ) {
            *summary_stats = Some((avg, p50, p90, p99, max));
        }
        return;
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(f) = extract_kv_u64(&lower, &["frame_us", "lat_us", "dt_us"])
        && f > 0
    {
        frame_samples_us.push(f);
    }
    if let Some(fc) = extract_kv_u64(&lower, &["frames", "frame_count"]) {
        *explicit_frame_count = (*explicit_frame_count).max(fc);
    }
    if let (Some(avg), Some(p50), Some(p90), Some(p99), Some(max)) = (
        extract_kv_u64(&lower, &["avg_us"]),
        extract_kv_u64(&lower, &["p50_us"]),
        extract_kv_u64(&lower, &["p90_us"]),
        extract_kv_u64(&lower, &["p99_us"]),
        extract_kv_u64(&lower, &["max_us"]),
    ) {
        *summary_stats = Some((avg, p50, p90, p99, max));
    }
}

/// Fail-closed offline verifier and summarizer for a serial fleet-capture soak
/// directory (`fleet-capture-summary.json` + per-serial `*.jsonl`).
pub fn verify_soak_capture_dir(
    root: &Path,
    min_soak_duration_ms: u64,
    max_heartbeat_gap_ms_cap: u64,
) -> Result<SoakSummaryReport, String> {
    if !root.is_dir() {
        return Err("soak capture root is not a directory".into());
    }

    let mut files = Vec::new();
    collect_capture_files(root, "", &mut files)?;

    let summary_path = root.join(SUMMARY_INPUT_FILE);
    if !summary_path.is_file() {
        return Err(format!("capture tree is missing `{SUMMARY_INPUT_FILE}`"));
    }
    let summary_sha = file_digest(&summary_path)
        .map_err(|e| format!("digesting `{SUMMARY_INPUT_FILE}`: {e}"))?
        .hex();
    let summary_bytes =
        std::fs::read(&summary_path).map_err(|e| format!("reading `{SUMMARY_INPUT_FILE}`: {e}"))?;
    let summary_val: Value = serde_json::from_slice(&summary_bytes)
        .map_err(|e| format!("parsing `{SUMMARY_INPUT_FILE}`: {e}"))?;
    let declared = parse_summary_manifest(&summary_val)?;

    let jsonl_files: Vec<String> = files
        .iter()
        .filter(|f| f.ends_with(".jsonl"))
        .cloned()
        .collect();
    if jsonl_files.is_empty() {
        return Err("capture tree contains no `*.jsonl` serial logs".into());
    }

    let mut violations = Vec::new();
    for req_file in declared.keys() {
        if !jsonl_files.iter().any(|f| f == req_file) {
            violations.push(format!(
                "missing `{req_file}` declared in `{SUMMARY_INPUT_FILE}`"
            ));
        }
    }

    let mut boards = Vec::with_capacity(jsonl_files.len());
    let mut total_lines = 0u64;
    let mut total_frames = 0u64;
    let mut agg_faults = SoakFaultCounts::default();
    let mut shortest_soak = u64::MAX;
    let mut worst_gap = 0u64;

    for rel in &jsonl_files {
        let meta = declared.get(rel);
        let text =
            std::fs::read_to_string(root.join(rel)).map_err(|e| format!("reading `{rel}`: {e}"))?;

        let mut line_count = 0u64;
        let mut first_seq = 0u64;
        let mut last_seq = 0u64;
        let mut first_ts = 0u64;
        let mut last_ts = 0u64;
        let mut max_gap = 0u64;
        let mut port = meta.and_then(|m| m.port.clone());
        let mut serial = meta.and_then(|m| m.serial.clone());
        let mut faults = SoakFaultCounts::default();
        let mut fault_samples = Vec::new();
        let mut frame_samples_us: Vec<u64> = Vec::new();
        let mut explicit_frames = 0u64;
        let mut summary_stats: Option<(u64, u64, u64, u64, u64)> = None;
        let mut board_ok = true;

        for (idx, raw_line) in text.lines().enumerate() {
            if raw_line.trim().is_empty() {
                continue;
            }
            let rec: CaptureLineRecord = serde_json::from_str(raw_line)
                .map_err(|e| format!("`{rel}` line {}: invalid JSONL record: {e}", idx + 1))?;
            if port.is_none() {
                port = rec.port.clone();
            }
            if serial.is_none() {
                serial = rec.serial.clone();
            }
            if line_count == 0 {
                first_seq = rec.seq;
                last_seq = rec.seq;
                first_ts = rec.ts_ms;
                last_ts = rec.ts_ms;
            } else {
                if rec.seq <= last_seq {
                    return Err(format!(
                        "`{rel}` line {}: non-monotonic seq {} after {}",
                        idx + 1,
                        rec.seq,
                        last_seq
                    ));
                }
                if rec.seq > last_seq + 1 {
                    let gap = rec.seq - last_seq - 1;
                    faults.seq_gaps = faults.seq_gaps.saturating_add(gap);
                    violations.push(format!(
                        "`{rel}` sequence gap of {gap} between seq {last_seq} and {}",
                        rec.seq
                    ));
                    board_ok = false;
                }
                if rec.ts_ms < last_ts {
                    return Err(format!(
                        "`{rel}` line {}: timestamp regressed {} < {}",
                        idx + 1,
                        rec.ts_ms,
                        last_ts
                    ));
                }
                let dt = rec.ts_ms - last_ts;
                if dt > max_gap {
                    max_gap = dt;
                }
                last_seq = rec.seq;
                last_ts = rec.ts_ms;
            }
            line_count = line_count.saturating_add(1);
            scan_line_faults(&rec.line, &mut faults, &mut fault_samples);
            extract_frame_telemetry(
                &rec.line,
                &mut frame_samples_us,
                &mut explicit_frames,
                &mut summary_stats,
            );
        }

        if line_count == 0 {
            return Err(format!("`{rel}` contains zero JSONL records"));
        }

        let expected_line_count = meta.and_then(|m| m.expected_lines);
        if let Some(exp) = expected_line_count
            && line_count != exp
        {
            violations.push(format!(
                "`{rel}` line_count={line_count} does not match {SUMMARY_INPUT_FILE} expected {exp}"
            ));
            board_ok = false;
        }

        let soak_duration_ms = last_ts.saturating_sub(first_ts);
        if min_soak_duration_ms > 0 && soak_duration_ms < min_soak_duration_ms {
            violations.push(format!(
                "`{rel}` soak_duration_ms={soak_duration_ms} is below minimum {min_soak_duration_ms}"
            ));
            board_ok = false;
        }
        if max_heartbeat_gap_ms_cap > 0 && max_gap > max_heartbeat_gap_ms_cap {
            violations.push(format!(
                "`{rel}` max_heartbeat_gap_ms={max_gap} exceeds cap {max_heartbeat_gap_ms_cap}"
            ));
            board_ok = false;
        }
        if faults.total() > 0 {
            violations.push(format!(
                "`{rel}` recorded {} fault(s) (panics={}, backtraces={}, underruns={}, drops={}, csi_errors={}, seq_gaps={})",
                faults.total(),
                faults.panics,
                faults.backtraces,
                faults.underruns,
                faults.drops,
                faults.csi_errors,
                faults.seq_gaps
            ));
            board_ok = false;
        }

        let (avg_us, p50_us, p90_us, p99_us, max_us, frame_count) = if !frame_samples_us.is_empty()
        {
            frame_samples_us.sort_unstable();
            let n = frame_samples_us.len() as u64;
            let sum: u128 = frame_samples_us.iter().map(|&v| u128::from(v)).sum();
            let avg = ((sum + u128::from(n) / 2) / u128::from(n)) as u64;
            let p50 = nearest_rank_percentile(&frame_samples_us, 50);
            let p90 = nearest_rank_percentile(&frame_samples_us, 90);
            let p99 = nearest_rank_percentile(&frame_samples_us, 99);
            let max = *frame_samples_us.last().unwrap_or(&0);
            (
                Some(avg),
                Some(p50),
                Some(p90),
                Some(p99),
                Some(max),
                explicit_frames.max(n),
            )
        } else if let Some((avg, p50, p90, p99, max)) = summary_stats {
            (
                Some(avg),
                Some(p50),
                Some(p90),
                Some(p99),
                Some(max),
                explicit_frames,
            )
        } else {
            (None, None, None, None, None, explicit_frames)
        };

        let fps_x10 = if let Some(avg) = avg_us
            && avg > 0
        {
            Some(((10_000_000u64 + avg / 2) / avg).min(u64::from(u32::MAX)) as u32)
        } else if frame_count > 0 && soak_duration_ms > 0 {
            let num = u128::from(frame_count).saturating_mul(10_000);
            let den = u128::from(soak_duration_ms);
            Some(((num + den / 2) / den).min(u128::from(u32::MAX)) as u32)
        } else {
            None
        };

        let board_name = meta
            .and_then(|m| m.board.clone())
            .or_else(|| serial.clone())
            .unwrap_or_else(|| rel.trim_end_matches(".jsonl").to_string());

        total_lines = total_lines.saturating_add(line_count);
        total_frames = total_frames.saturating_add(frame_count);
        shortest_soak = shortest_soak.min(soak_duration_ms);
        worst_gap = worst_gap.max(max_gap);
        agg_faults.panics = agg_faults.panics.saturating_add(faults.panics);
        agg_faults.backtraces = agg_faults.backtraces.saturating_add(faults.backtraces);
        agg_faults.underruns = agg_faults.underruns.saturating_add(faults.underruns);
        agg_faults.drops = agg_faults.drops.saturating_add(faults.drops);
        agg_faults.csi_errors = agg_faults.csi_errors.saturating_add(faults.csi_errors);
        agg_faults.seq_gaps = agg_faults.seq_gaps.saturating_add(faults.seq_gaps);

        boards.push(SoakBoardSummary {
            file: rel.clone(),
            board: board_name,
            port,
            serial,
            line_count,
            expected_line_count,
            first_seq,
            last_seq,
            first_ts_ms: first_ts,
            last_ts_ms: last_ts,
            soak_duration_ms,
            max_heartbeat_gap_ms: max_gap,
            frame_count,
            fps_x10,
            avg_us,
            p50_us,
            p90_us,
            p99_us,
            max_us,
            faults,
            passed: board_ok,
            fault_samples,
        });
    }

    boards.sort_by(|a, b| (&a.board, &a.file).cmp(&(&b.board, &b.file)));
    if shortest_soak == u64::MAX {
        shortest_soak = 0;
    }

    let total_faults = agg_faults.total();
    let passed = violations.is_empty();

    Ok(SoakSummaryReport {
        format: SOAK_SUMMARY_FORMAT.into(),
        version: SOAK_SUMMARY_VERSION,
        passed,
        capture_summary_sha256: summary_sha,
        board_count: boards.len(),
        total_lines,
        total_frames,
        shortest_soak_duration_ms: shortest_soak,
        max_heartbeat_gap_ms: worst_gap,
        total_faults,
        faults: agg_faults,
        boards,
        violations,
    })
}

/// Renders [`SoakSummaryReport`] as deterministic Markdown (strictly omitting `min`).
pub fn render_soak_summary_markdown(report: &SoakSummaryReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Multi-Board Serial Soak Verification Summary\n");
    let _ = writeln!(
        out,
        "- **Verdict:** **{}** | **Boards:** {} | **Total Lines:** {} | **Total Frames:** {} | **Shortest Soak:** {} ms | **Max Heartbeat Gap:** {} ms | **Faults:** {}\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.board_count,
        report.total_lines,
        report.total_frames,
        report.shortest_soak_duration_ms,
        report.max_heartbeat_gap_ms,
        report.total_faults
    );

    out.push_str("| Board | Port | Serial | Lines | Soak (ms) | Max Gap (ms) | Frames | FPS | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Faults | Status |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    let opt_u64 = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
    for b in &report.boards {
        let fps = b
            .fps_x10
            .map(|x| format!("{}.{}", x / 10, x % 10))
            .unwrap_or_else(|| "-".into());
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            b.board,
            b.port.as_deref().unwrap_or("-"),
            b.serial.as_deref().unwrap_or("-"),
            b.line_count,
            b.soak_duration_ms,
            b.max_heartbeat_gap_ms,
            b.frame_count,
            fps,
            opt_u64(b.avg_us),
            opt_u64(b.p50_us),
            opt_u64(b.p90_us),
            opt_u64(b.p99_us),
            opt_u64(b.max_us),
            b.faults.total(),
            if b.passed { "PASS" } else { "FAIL" }
        );
    }

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

fn resolve_soak_root(base: &Path, subdir: Option<&str>) -> Result<std::path::PathBuf, String> {
    let Some(raw) = subdir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(base.to_path_buf());
    };
    let rel = Path::new(raw);
    let mut cur = base.to_path_buf();
    let mut saw_any = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                saw_any = true;
                cur.push(seg);
                let meta = std::fs::symlink_metadata(&cur)
                    .map_err(|e| format!("stat soak subdir `{raw}`: {e}"))?;
                if meta.file_type().is_symlink() {
                    return Err(format!("symlink in soak subdir `{raw}` is forbidden"));
                }
            }
            _ => {
                return Err(format!(
                    "`subdir` (`{raw}`) must be a plain relative path without `.` or `..`"
                ));
            }
        }
    }
    if !saw_any {
        return Ok(base.to_path_buf());
    }
    Ok(cur)
}

/// Fail-closed verifier and summarizer node for a serial fleet-capture soak
/// `Tree` (`fleet-capture-summary.json` + per-serial `*.jsonl`), emitting
/// `soak-summary.json` (`report`) and `soak-summary.md` (`summary`).
#[node(
    id = "gaia.firmware.soak-summary",
    inputs(
        store,
        capture,
        subdir,
        min_soak_duration_ms,
        max_heartbeat_gap_ms,
        fail_on_violation
    ),
    outputs(report, summary)
)]
pub fn firmware_soak_summary(
    store: &str,
    capture: Tree,
    subdir: Option<&String>,
    min_soak_duration_ms: u64,
    max_heartbeat_gap_ms: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let cap_obj = capture
        .object
        .object_ref()
        .ok_or_else(|| fail("`capture` tree is not in the store".into()))?;
    let clean_subdir = subdir.map(|s| s.trim()).filter(|s| !s.is_empty());

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("min_soak_duration_ms", min_soak_duration_ms.to_string())
        .config("max_heartbeat_gap_ms", max_heartbeat_gap_ms.to_string())
        .config(
            "fail_on_violation",
            if fail_on_violation { "true" } else { "false" },
        )
        .input("capture", cap_obj.digest);
    if let Some(sub) = clean_subdir {
        key = key.config("subdir", sub);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(MARKDOWN_FILE)),
        ],
        |work| {
            let root = resolve_soak_root(&store.path(&cap_obj), clean_subdir).map_err(fail)?;
            let report = verify_soak_capture_dir(&root, min_soak_duration_ms, max_heartbeat_gap_ms)
                .map_err(fail)?;
            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "soak verification failed ({} violation(s)):\n  - {}",
                    report.violations.len(),
                    report.violations.join("\n  - ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_soak_summary_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(MARKDOWN_FILE), md)
                .map_err(|e| fail(format!("writing {MARKDOWN_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("summary"),
            object: made.outputs["summary"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verifies_soak_capture_tree_computes_percentiles_omitting_min_and_catches_faults() {
        let work = tempfile::tempdir().expect("tempdir");
        let cap_dir = work.path().join("capture");
        std::fs::create_dir_all(&cap_dir).expect("mkdir");

        let summary = json!({
            "streams": [
                {"board": "rv_node", "port": "/dev/ttyACM0", "serial": "SER001", "file": "SER001.jsonl", "lines": 5},
                {"board": "arm_node", "port": "/dev/ttyACM1", "serial": "SER002", "file": "SER002.jsonl", "lines": 4}
            ]
        });
        std::fs::write(
            cap_dir.join(SUMMARY_INPUT_FILE),
            serde_json::to_vec_pretty(&summary).expect("sum"),
        )
        .expect("w sum");

        let ser1 = [
            r#"{"ts_ms":1000,"seq":1,"port":"/dev/ttyACM0","serial":"SER001","line":"boot ok dropped_frames=0 underruns=0 csi_errors=0"}"#,
            r#"{"ts_ms":2000,"seq":2,"port":"/dev/ttyACM0","serial":"SER001","line":"frame_us=22000 frames=1"}"#,
            r#"{"ts_ms":3000,"seq":3,"port":"/dev/ttyACM0","serial":"SER001","line":"frame_us=23000 frames=2"}"#,
            r#"{"ts_ms":4200,"seq":4,"port":"/dev/ttyACM0","serial":"SER001","line":"frame_us=24000 frames=3"}"#,
            r#"{"ts_ms":5000,"seq":5,"port":"/dev/ttyACM0","serial":"SER001","line":"frame_us=27000 frames=4"}"#,
        ]
        .join("\n");
        std::fs::write(cap_dir.join("SER001.jsonl"), format!("{ser1}\n")).expect("w ser1");

        let ser2 = [
            r#"{"ts_ms":1000,"seq":10,"port":"/dev/ttyACM1","serial":"SER002","line":"ready drops=0 underruns=0"}"#,
            r#"{"ts_ms":2500,"seq":11,"port":"/dev/ttyACM1","serial":"SER002","line":"{\"avg_us\":30000,\"p50_us\":29500,\"p90_us\":31000,\"p99_us\":32500,\"max_us\":34000,\"frames\":50}"}"#,
            r#"{"ts_ms":4000,"seq":12,"port":"/dev/ttyACM1","serial":"SER002","line":"heartbeat ok"}"#,
            r#"{"ts_ms":5500,"seq":13,"port":"/dev/ttyACM1","serial":"SER002","line":"heartbeat ok"}"#,
        ]
        .join("\n");
        std::fs::write(cap_dir.join("SER002.jsonl"), format!("{ser2}\n")).expect("w ser2");

        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let ta = Tree {
            object: store_a.put_tree(&cap_dir).expect("put a").into(),
            entries: Vec::new(),
        };
        let tb = Tree {
            object: store_b.put_tree(&cap_dir).expect("put b").into(),
            entries: Vec::new(),
        };

        let (ra, ma) =
            firmware_soak_summary(&sa, ta, None, 3000, 2000, true, &Ctx::new()).expect("soak a");
        let (rb, mb) =
            firmware_soak_summary(&sb, tb, None, 3000, 2000, true, &Ctx::new()).expect("soak b");
        assert_eq!(ra.object, rb.object);
        assert_eq!(ma.object, mb.object);

        let parsed: SoakSummaryReport = serde_json::from_slice(
            &std::fs::read(ra.object.path_in(&store_a).expect("r")).expect("read r"),
        )
        .expect("parse r");
        assert_eq!(parsed.format, SOAK_SUMMARY_FORMAT);
        assert_eq!(parsed.version, SOAK_SUMMARY_VERSION);
        assert!(parsed.passed);
        assert_eq!(parsed.board_count, 2);
        assert_eq!(parsed.total_lines, 9);
        assert_eq!(parsed.total_frames, 54);
        assert_eq!(parsed.shortest_soak_duration_ms, 4000);
        assert_eq!(parsed.max_heartbeat_gap_ms, 1500);
        assert_eq!(parsed.total_faults, 0);

        // Boards sorted alphabetically: arm_node then rv_node
        assert_eq!(parsed.boards[0].board, "arm_node");
        assert_eq!(parsed.boards[0].p99_us, Some(32500));
        assert_eq!(parsed.boards[1].board, "rv_node");
        assert_eq!(parsed.boards[1].avg_us, Some(24000));
        assert_eq!(parsed.boards[1].p50_us, Some(23000));
        assert_eq!(parsed.boards[1].max_us, Some(27000));

        let md = std::fs::read_to_string(ma.object.path_in(&store_a).expect("m")).expect("md");
        assert!(
            md.contains("AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us)"),
            "{md}"
        );
        assert!(!md.contains("MIN (us)"), "{md}");
        assert!(!md.contains("min (us)"), "{md}");

        // 1) Panic / CSI error / underrun fails closed.
        let bad_dir = work.path().join("bad-fault");
        std::fs::create_dir_all(&bad_dir).expect("mkdir");
        gaia_store::copy_file(
            cap_dir.join(SUMMARY_INPUT_FILE),
            bad_dir.join(SUMMARY_INPUT_FILE),
        )
        .expect("cp sum");
        gaia_store::copy_file(cap_dir.join("SER002.jsonl"), bad_dir.join("SER002.jsonl"))
            .expect("cp ser2");
        let bad_ser1 = ser1.replace(
            "frame_us=27000 frames=4",
            "Guru Meditation Error: panic + csi_err",
        );
        std::fs::write(bad_dir.join("SER001.jsonl"), format!("{bad_ser1}\n")).expect("w bad");
        let bad_rep = verify_soak_capture_dir(&bad_dir, 0, 0).expect("report with violations");
        assert!(!bad_rep.passed);
        assert_eq!(bad_rep.faults.panics, 1);
        assert_eq!(bad_rep.faults.csi_errors, 1);

        // 2) Non-monotonic seq fails immediately.
        let seq_dir = work.path().join("bad-seq");
        std::fs::create_dir_all(&seq_dir).expect("mkdir");
        gaia_store::copy_file(
            cap_dir.join(SUMMARY_INPUT_FILE),
            seq_dir.join(SUMMARY_INPUT_FILE),
        )
        .expect("cp sum");
        gaia_store::copy_file(cap_dir.join("SER002.jsonl"), seq_dir.join("SER002.jsonl"))
            .expect("cp ser2");
        let bad_seq = ser1.replace("\"seq\":4", "\"seq\":2");
        std::fs::write(seq_dir.join("SER001.jsonl"), format!("{bad_seq}\n")).expect("w bad seq");
        let err_seq = verify_soak_capture_dir(&seq_dir, 0, 0).expect_err("non-monotonic must fail");
        assert!(err_seq.contains("non-monotonic seq"), "{err_seq}");

        // 3) Symlink inside capture tree fails closed.
        let sym_dir = work.path().join("bad-sym");
        std::fs::create_dir_all(&sym_dir).expect("mkdir");
        gaia_store::copy_file(
            cap_dir.join(SUMMARY_INPUT_FILE),
            sym_dir.join(SUMMARY_INPUT_FILE),
        )
        .expect("cp sum");
        std::os::unix::fs::symlink(cap_dir.join("SER001.jsonl"), sym_dir.join("SER001.jsonl"))
            .expect("symlink");
        let err_sym = verify_soak_capture_dir(&sym_dir, 0, 0).expect_err("symlink must fail");
        assert!(err_sym.contains("symlink"), "{err_sym}");
    }
}
