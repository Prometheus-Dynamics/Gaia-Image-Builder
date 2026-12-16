//! `gaia.report.bench-compare`: pure-Rust, zero-unsafe, deterministic
//! cross-target and baseline-vs-candidate multi-MCU benchmark comparator
//! (`bench-compare.json` + `bench-compare.md` + dark-mode `bench-compare.svg`,
//! schema `gaia.bench-compare` v1).
//!
//! Computes per-`(board, width, height, fourcc)`:
//! - `AVG`, `P50`, `P90`, `P99`, `MAX` latency in microseconds (strictly omitting `min`),
//! - `FPS` (`fps_x10`),
//! - baseline-vs-candidate speedup ratios (`FPS`, `AVG`, `P50`, `P99` in `x`),
//! - per-resolution cross-target MCU speedup leaderboard (relative to the slowest
//!   target at that resolution), and
//! - hardware efficiency metrics: `FPS / MHz` and `FPS / KiB heap`.
//!
//! Emits deterministic JSON, Markdown, and a standalone dark-mode SVG bar
//! comparison chart with zero external dependencies, zero timestamps, and zero
//! host paths.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.bench-compare";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "bench-compare.json";
const SUMMARY_FILE: &str = "bench-compare.md";
const CHART_FILE: &str = "bench-compare.svg";

/// Schema identifier of [`BenchCompareReport`].
pub const BENCH_COMPARE_FORMAT: &str = "gaia.bench-compare";
/// Schema version of [`BenchCompareReport`].
pub const BENCH_COMPARE_VERSION: u32 = 1;

/// Optional per-board hardware specs (`cpu_mhz`, `heap_kb`) used to compute
/// `FPS / MHz` and `FPS / KiB heap` when not embedded in benchmark rows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BoardHardwareSpec {
    pub cpu_mhz: Option<u32>,
    pub heap_kb: Option<u32>,
}

/// Measured latency, throughput, and efficiency snapshot for one side
/// (`baseline` or `candidate`), strictly omitting `min`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchComparePoint {
    pub fps_x10: u32,
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heap_kb: Option<u32>,
    /// `FPS / MHz` scaled by 1000 (e.g. `175` = `0.175 FPS/MHz`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_per_mhz_x1000: Option<u64>,
    /// `FPS / KiB heap` scaled by 1000 (e.g. `438` = `0.438 FPS/KiB`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_per_kib_heap_x1000: Option<u64>,
}

/// Baseline-vs-candidate comparison row for one `(board, width, height, fourcc)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchCompareRow {
    pub board: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<BenchComparePoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate: Option<BenchComparePoint>,
    /// `candidate_fps / baseline_fps` scaled by 100 (`135` = `1.35x`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_speedup_x100: Option<u32>,
    /// `baseline_avg_us / candidate_avg_us` scaled by 100 (`125` = `1.25x`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avg_speedup_x100: Option<u32>,
    /// `baseline_p50_us / candidate_p50_us` scaled by 100 (`128` = `1.28x`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_speedup_x100: Option<u32>,
    /// `baseline_p99_us / candidate_p99_us` scaled by 100 (`131` = `1.31x`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_speedup_x100: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p50_ratio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_ratio: Option<String>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// One MCU entry inside a per-resolution [`BenchResolutionRanking`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchRankingEntry {
    pub rank: usize,
    pub board: String,
    pub fps_x10: u32,
    pub relative_speedup_x100: u32,
    pub relative_ratio: String,
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_mhz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heap_kb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_per_mhz_x1000: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_per_kib_heap_x1000: Option<u64>,
}

/// Cross-target MCU speedup & efficiency leaderboard for one `(width, height, fourcc)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchResolutionRanking {
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
    pub reference_board: String,
    pub entries: Vec<BenchRankingEntry>,
}

/// Deterministic cross-target / baseline-vs-candidate benchmark report (`bench-compare.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchCompareReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub baseline_label: String,
    pub candidate_label: String,
    pub baseline_sha256: String,
    pub candidate_sha256: String,
    pub passed: bool,
    pub row_count: usize,
    pub compared_count: usize,
    pub rows: Vec<BenchCompareRow>,
    pub rankings: Vec<BenchResolutionRanking>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regressions: Vec<String>,
}

/// Parses optional per-board hardware specs of the form
/// `board_a:mhz=168,heap_kb=64; board_b:mhz=240,heap_kb=96`.
pub fn parse_board_specs(raw: &str) -> Result<BTreeMap<String, BoardHardwareSpec>, String> {
    let mut map: BTreeMap<String, BoardHardwareSpec> = BTreeMap::new();
    for entry in raw.split([';', '\n']) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name_raw, kv_list)) = entry.split_once(':') else {
            return Err(format!(
                "invalid board_specs entry `{entry}` (expected `<board>:mhz=<MHz>,heap_kb=<KiB>`)"
            ));
        };
        let name = name_raw.trim();
        if name.is_empty() {
            return Err(format!("empty board name in board_specs entry `{entry}`"));
        }
        let mut spec = BoardHardwareSpec::default();
        let mut any = false;
        for kv in kv_list.split(',') {
            let kv = kv.trim();
            if kv.is_empty() {
                continue;
            }
            let Some((k, v)) = kv.split_once('=') else {
                return Err(format!(
                    "invalid key=value `{kv}` in board_specs entry `{entry}`"
                ));
            };
            let parsed: u32 = v
                .trim()
                .parse()
                .map_err(|_| format!("invalid positive integer `{v}` in board_specs"))?;
            if parsed == 0 {
                return Err(format!("board_specs `{k}` must be > 0"));
            }
            match k.trim() {
                "mhz" | "cpu_mhz" | "clock_mhz" => {
                    spec.cpu_mhz = Some(parsed);
                    any = true;
                }
                "heap_kb" | "heap_kib" | "sram_kb" => {
                    spec.heap_kb = Some(parsed);
                    any = true;
                }
                other => {
                    return Err(format!(
                        "unknown board_specs key `{other}` (expected `mhz` or `heap_kb`)"
                    ));
                }
            }
        }
        if !any {
            return Err(format!(
                "board_specs entry `{entry}` must specify at least `mhz=` or `heap_kb=`"
            ));
        }
        map.insert(name.to_string(), spec);
    }
    Ok(map)
}

fn canonical_specs_key(specs: &BTreeMap<String, BoardHardwareSpec>) -> String {
    let mut out = String::new();
    for (name, s) in specs {
        let _ = write!(out, "{name}:");
        if let Some(m) = s.cpu_mhz {
            let _ = write!(out, "mhz={m},");
        }
        if let Some(h) = s.heap_kb {
            let _ = write!(out, "heap_kb={h},");
        }
        out.push(';');
    }
    out
}

fn read_fps_x10(v: &Value) -> u32 {
    if let Some(x10) = v.get("fps_x10").and_then(Value::as_u64) {
        return x10.min(u64::from(u32::MAX)) as u32;
    }
    if let Some(f) = v.get("fps").and_then(Value::as_f64)
        && f.is_finite()
        && f >= 0.0
    {
        return (f * 10.0).round().min(f64::from(u32::MAX)) as u32;
    }
    0
}

fn read_opt_u32(v: &Value, keys: &[&str]) -> Option<u32> {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64)
            && n > 0
        {
            return Some(n.min(u64::from(u32::MAX)) as u32);
        }
    }
    None
}

fn scale_div(num: u128, den: u128) -> u64 {
    if den == 0 {
        return 0;
    }
    ((num + den / 2) / den).min(u128::from(u64::MAX)) as u64
}

fn ratio_x100(num: u64, den: u64) -> Option<u32> {
    if num == 0 || den == 0 {
        return None;
    }
    let val = scale_div(u128::from(num).saturating_mul(100), u128::from(den));
    Some(val.min(u64::from(u32::MAX)) as u32)
}

fn fmt_ratio_x100(x100: u32) -> String {
    format!("{}.{:02}x", x100 / 100, x100 % 100)
}

fn fmt_fps_x10(x10: u32) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

fn fmt_x1000(x1000: u64) -> String {
    format!("{}.{:03}", x1000 / 1000, x1000 % 1000)
}

#[allow(clippy::too_many_arguments)]
fn make_point(
    fps_x10: u32,
    avg_us: u64,
    p50_us: u64,
    p90_us: u64,
    p99_us: u64,
    max_us: u64,
    cpu_mhz: Option<u32>,
    heap_kb: Option<u32>,
) -> BenchComparePoint {
    // fps = fps_x10 / 10, so fps_per_unit * 1000 = fps_x10 * 100 / unit
    let fps_per_mhz_x1000 = cpu_mhz
        .filter(|&m| m > 0)
        .map(|m| scale_div(u128::from(fps_x10).saturating_mul(100), u128::from(m)));
    let fps_per_kib_heap_x1000 = heap_kb
        .filter(|&h| h > 0)
        .map(|h| scale_div(u128::from(fps_x10).saturating_mul(100), u128::from(h)));
    BenchComparePoint {
        fps_x10,
        avg_us,
        p50_us,
        p90_us,
        p99_us,
        max_us,
        cpu_mhz,
        heap_kb,
        fps_per_mhz_x1000,
        fps_per_kib_heap_x1000,
    }
}

type RowKey = (String, u32, u32, Option<String>);

fn parse_bench_snapshot(
    bytes: &[u8],
    specs: &BTreeMap<String, BoardHardwareSpec>,
) -> Result<BTreeMap<RowKey, BenchComparePoint>, String> {
    let val: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing benchmark JSON: {e}"))?;
    let mut out: BTreeMap<RowKey, BenchComparePoint> = BTreeMap::new();

    let mut insert_one = |board: String,
                          width: u32,
                          height: u32,
                          fourcc: Option<String>,
                          obj: &Value,
                          fallback_fps_x10: u32|
     -> Result<(), String> {
        let board_trim = board.trim().to_string();
        if board_trim.is_empty() {
            return Err("benchmark row has empty board name".into());
        }
        let spec = specs.get(&board_trim);
        let cpu_mhz = read_opt_u32(obj, &["cpu_mhz", "clock_mhz", "freq_mhz"])
            .or_else(|| spec.and_then(|s| s.cpu_mhz));
        let heap_kb = read_opt_u32(obj, &["heap_kb", "heap_used_kb", "sram_used_kb", "ram_kb"])
            .or_else(|| spec.and_then(|s| s.heap_kb));
        let fps = {
            let f = read_fps_x10(obj);
            if f > 0 { f } else { fallback_fps_x10 }
        };
        let point = make_point(
            fps,
            obj.get("avg_us").and_then(Value::as_u64).unwrap_or(0),
            obj.get("p50_us").and_then(Value::as_u64).unwrap_or(0),
            obj.get("p90_us").and_then(Value::as_u64).unwrap_or(0),
            obj.get("p99_us").and_then(Value::as_u64).unwrap_or(0),
            obj.get("max_us").and_then(Value::as_u64).unwrap_or(0),
            cpu_mhz,
            heap_kb,
        );
        let key = (board_trim, width, height, fourcc);
        if out.insert(key.clone(), point).is_some() {
            return Err(format!(
                "duplicate benchmark entry for `{}` ({}x{})",
                key.0, key.1, key.2
            ));
        }
        Ok(())
    };

    if val.get("format").and_then(Value::as_str) == Some("gaia.bench-trend") {
        let Some(series) = val.get("series").and_then(Value::as_array) else {
            return Err("`gaia.bench-trend` missing `series` array".into());
        };
        for s in series {
            let board = s
                .get("board")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let w = s.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let h = s.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            let fc = s.get("fourcc").and_then(Value::as_str).map(String::from);
            let fallback_fps = s.get("latest_fps_x10").and_then(Value::as_u64).unwrap_or(0) as u32;
            let latest = s
                .get("samples")
                .and_then(Value::as_array)
                .and_then(|arr| arr.last())
                .unwrap_or(s);
            insert_one(board, w, h, fc, latest, fallback_fps)?;
        }
    } else if let Some(rows) = val.get("rows").and_then(Value::as_array) {
        for r in rows {
            let board = r
                .get("board")
                .or_else(|| r.get("device_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let w = r.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let h = r.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            let fc = r.get("fourcc").and_then(Value::as_str).map(String::from);
            insert_one(board, w, h, fc, r, 0)?;
        }
    } else if let Some(arr) = val.as_array() {
        for r in arr {
            let board = r
                .get("board")
                .or_else(|| r.get("device_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let w = r.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let h = r.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            let fc = r.get("fourcc").and_then(Value::as_str).map(String::from);
            insert_one(board, w, h, fc, r, 0)?;
        }
    } else {
        return Err(
            "benchmark artifact must be a JSON array, `{ \"rows\": [...] }`, or `gaia.bench-trend` v1"
                .into(),
        );
    }

    if out.is_empty() {
        return Err("benchmark snapshot contains no rows".into());
    }
    Ok(out)
}

/// Evaluates baseline vs candidate multi-MCU benchmark snapshots into a
/// deterministic [`BenchCompareReport`].
#[allow(clippy::too_many_arguments)]
pub fn evaluate_bench_compare_bytes(
    product: &str,
    baseline_bytes: &[u8],
    baseline_sha256: &str,
    baseline_label: &str,
    candidate_bytes: &[u8],
    candidate_sha256: &str,
    candidate_label: &str,
    specs: &BTreeMap<String, BoardHardwareSpec>,
    max_p99_regression_pct: f64,
    max_fps_drop_pct: f64,
) -> Result<BenchCompareReport, String> {
    let product_trim = product.trim();
    if product_trim.is_empty() {
        return Err("`product` must not be empty".into());
    }
    let b_label = if baseline_label.trim().is_empty() {
        "baseline"
    } else {
        baseline_label.trim()
    };
    let c_label = if candidate_label.trim().is_empty() {
        "candidate"
    } else {
        candidate_label.trim()
    };

    let base_map = parse_bench_snapshot(baseline_bytes, specs)?;
    let cand_map = parse_bench_snapshot(candidate_bytes, specs)?;

    let mut keys: BTreeSet<RowKey> = BTreeSet::new();
    keys.extend(base_map.keys().cloned());
    keys.extend(cand_map.keys().cloned());

    let mut rows = Vec::with_capacity(keys.len());
    let mut compared_count = 0usize;
    let mut regressions = Vec::new();

    for key in keys {
        let b = base_map.get(&key).cloned();
        let c = cand_map.get(&key).cloned();
        let (fps_sp, avg_sp, p50_sp, p99_sp, row_passed, notes) = match (&b, &c) {
            (Some(bp), Some(cp)) => {
                compared_count += 1;
                let fps_s = ratio_x100(u64::from(cp.fps_x10), u64::from(bp.fps_x10));
                let avg_s = ratio_x100(bp.avg_us, cp.avg_us);
                let p50_s = ratio_x100(bp.p50_us, cp.p50_us);
                let p99_s = ratio_x100(bp.p99_us, cp.p99_us);
                let mut ok = true;
                let mut ns = Vec::new();
                if max_p99_regression_pct > 0.0 && bp.p99_us > 0 && cp.p99_us > bp.p99_us {
                    let pct = ((cp.p99_us - bp.p99_us) as f64) * 100.0 / (bp.p99_us as f64);
                    if pct > max_p99_regression_pct {
                        ok = false;
                        let msg = format!(
                            "`{}` ({}x{}) P99 regressed +{pct:.1}% ({} -> {} us, cap +{max_p99_regression_pct:.1}%)",
                            key.0, key.1, key.2, bp.p99_us, cp.p99_us
                        );
                        ns.push(msg.clone());
                        regressions.push(msg);
                    }
                }
                if max_fps_drop_pct > 0.0 && bp.fps_x10 > 0 && cp.fps_x10 < bp.fps_x10 {
                    let pct = f64::from(bp.fps_x10 - cp.fps_x10) * 100.0 / f64::from(bp.fps_x10);
                    if pct > max_fps_drop_pct {
                        ok = false;
                        let msg = format!(
                            "`{}` ({}x{}) FPS dropped -{pct:.1}% ({} -> {}, cap -{max_fps_drop_pct:.1}%)",
                            key.0,
                            key.1,
                            key.2,
                            fmt_fps_x10(bp.fps_x10),
                            fmt_fps_x10(cp.fps_x10)
                        );
                        ns.push(msg.clone());
                        regressions.push(msg);
                    }
                }
                (fps_s, avg_s, p50_s, p99_s, ok, ns)
            }
            (Some(_), None) => (
                None,
                None,
                None,
                None,
                true,
                vec!["only in baseline".into()],
            ),
            (None, Some(_)) => (
                None,
                None,
                None,
                None,
                true,
                vec!["only in candidate".into()],
            ),
            (None, None) => unreachable!(),
        };
        rows.push(BenchCompareRow {
            board: key.0,
            width: key.1,
            height: key.2,
            fourcc: key.3,
            baseline: b,
            candidate: c,
            fps_speedup_x100: fps_sp,
            avg_speedup_x100: avg_sp,
            p50_speedup_x100: p50_sp,
            p99_speedup_x100: p99_sp,
            fps_ratio: fps_sp.map(fmt_ratio_x100),
            p50_ratio: p50_sp.map(fmt_ratio_x100),
            p99_ratio: p99_sp.map(fmt_ratio_x100),
            passed: row_passed,
            note: (!notes.is_empty()).then(|| notes.join("; ")),
        });
    }

    // Build per-resolution cross-target MCU leaderboards from candidate (falling back to baseline).
    type ResKey = (u32, u32, Option<String>);
    let mut by_res: BTreeMap<ResKey, Vec<(&str, &BenchComparePoint)>> = BTreeMap::new();
    for r in &rows {
        if let Some(pt) = r.candidate.as_ref().or(r.baseline.as_ref()) {
            by_res
                .entry((r.width, r.height, r.fourcc.clone()))
                .or_default()
                .push((r.board.as_str(), pt));
        }
    }

    let mut rankings = Vec::with_capacity(by_res.len());
    for ((w, h, fc), mut list) in by_res {
        // Fastest first: highest FPS, then lowest P99, then alphabetical board.
        list.sort_by(|a, b| {
            b.1.fps_x10
                .cmp(&a.1.fps_x10)
                .then_with(|| a.1.p99_us.cmp(&b.1.p99_us))
                .then_with(|| a.0.cmp(b.0))
        });
        let (ref_board, ref_pt) = list
            .last()
            .copied()
            .expect("non-empty resolution leaderboard");
        let entries = list
            .iter()
            .enumerate()
            .map(|(idx, (board, pt))| {
                let rel_x100 =
                    ratio_x100(u64::from(pt.fps_x10), u64::from(ref_pt.fps_x10)).unwrap_or(100);
                BenchRankingEntry {
                    rank: idx + 1,
                    board: (*board).to_string(),
                    fps_x10: pt.fps_x10,
                    relative_speedup_x100: rel_x100,
                    relative_ratio: fmt_ratio_x100(rel_x100),
                    avg_us: pt.avg_us,
                    p50_us: pt.p50_us,
                    p90_us: pt.p90_us,
                    p99_us: pt.p99_us,
                    max_us: pt.max_us,
                    cpu_mhz: pt.cpu_mhz,
                    heap_kb: pt.heap_kb,
                    fps_per_mhz_x1000: pt.fps_per_mhz_x1000,
                    fps_per_kib_heap_x1000: pt.fps_per_kib_heap_x1000,
                }
            })
            .collect();
        rankings.push(BenchResolutionRanking {
            width: w,
            height: h,
            fourcc: fc,
            reference_board: ref_board.to_string(),
            entries,
        });
    }

    Ok(BenchCompareReport {
        format: BENCH_COMPARE_FORMAT.into(),
        version: BENCH_COMPARE_VERSION,
        product: product_trim.to_string(),
        baseline_label: b_label.to_string(),
        candidate_label: c_label.to_string(),
        baseline_sha256: baseline_sha256.to_string(),
        candidate_sha256: candidate_sha256.to_string(),
        passed: regressions.is_empty(),
        row_count: rows.len(),
        compared_count,
        rows,
        rankings,
        regressions,
    })
}

/// Renders [`BenchCompareReport`] as deterministic Markdown (strictly omitting `min`).
pub fn render_bench_compare_markdown(report: &BenchCompareReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Multi-MCU Benchmark Comparison: `{}` (`{}` vs `{}`)\n",
        report.product, report.baseline_label, report.candidate_label
    );
    let _ = writeln!(
        out,
        "- **Status:** {} | **Rows:** {} ({} paired) | **Baseline:** `{}` | **Candidate:** `{}`\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.row_count,
        report.compared_count,
        report
            .baseline_sha256
            .get(..12)
            .unwrap_or(&report.baseline_sha256),
        report
            .candidate_sha256
            .get(..12)
            .unwrap_or(&report.candidate_sha256)
    );

    out.push_str("## Baseline vs Candidate (AVG / P50 / P90 / P99 / MAX)\n\n");
    out.push_str("| Board | Resolution | FOURCC | Base FPS | Cand FPS | FPS Speedup | Cand AVG (us) | Cand P50 (us) | Cand P90 (us) | Cand P99 (us) | Cand MAX (us) | P99 Speedup | FPS/MHz | FPS/KiB Heap | Status |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for r in &report.rows {
        let bf = r
            .baseline
            .as_ref()
            .map(|p| fmt_fps_x10(p.fps_x10))
            .unwrap_or_else(|| "-".into());
        let pt = r.candidate.as_ref().or(r.baseline.as_ref());
        let cf = r
            .candidate
            .as_ref()
            .map(|p| fmt_fps_x10(p.fps_x10))
            .unwrap_or_else(|| "-".into());
        let (avg, p50, p90, p99, max, fpm, fph) = match pt {
            Some(p) => (
                p.avg_us.to_string(),
                p.p50_us.to_string(),
                p.p90_us.to_string(),
                p.p99_us.to_string(),
                p.max_us.to_string(),
                p.fps_per_mhz_x1000
                    .map(fmt_x1000)
                    .unwrap_or_else(|| "-".into()),
                p.fps_per_kib_heap_x1000
                    .map(fmt_x1000)
                    .unwrap_or_else(|| "-".into()),
            ),
            None => (
                "-".into(),
                "-".into(),
                "-".into(),
                "-".into(),
                "-".into(),
                "-".into(),
                "-".into(),
            ),
        };
        let _ = writeln!(
            out,
            "| `{}` | {}x{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.board,
            r.width,
            r.height,
            r.fourcc.as_deref().unwrap_or("-"),
            bf,
            cf,
            r.fps_ratio.as_deref().unwrap_or("-"),
            avg,
            p50,
            p90,
            p99,
            max,
            r.p99_ratio.as_deref().unwrap_or("-"),
            fpm,
            fph,
            if r.passed { "PASS" } else { "FAIL" }
        );
    }

    if !report.rankings.is_empty() {
        out.push_str("\n## Cross-Target MCU Efficiency & Speedup Leaderboard\n");
        for rk in &report.rankings {
            let fc = rk.fourcc.as_deref().unwrap_or("-");
            let _ = writeln!(
                out,
                "\n### {}x{} ({fc}) — Reference: `{}` (1.00x)\n",
                rk.width, rk.height, rk.reference_board
            );
            out.push_str("| Rank | Board | FPS | Speedup vs Ref | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | CPU (MHz) | FPS/MHz | Heap (KiB) | FPS/KiB Heap |\n");
            out.push_str("| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n");
            for e in &rk.entries {
                let mhz = e
                    .cpu_mhz
                    .map(|m| m.to_string())
                    .unwrap_or_else(|| "-".into());
                let fpm = e
                    .fps_per_mhz_x1000
                    .map(fmt_x1000)
                    .unwrap_or_else(|| "-".into());
                let heap = e
                    .heap_kb
                    .map(|h| h.to_string())
                    .unwrap_or_else(|| "-".into());
                let fph = e
                    .fps_per_kib_heap_x1000
                    .map(fmt_x1000)
                    .unwrap_or_else(|| "-".into());
                let _ = writeln!(
                    out,
                    "| {} | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    e.rank,
                    e.board,
                    fmt_fps_x10(e.fps_x10),
                    e.relative_ratio,
                    e.avg_us,
                    e.p50_us,
                    e.p90_us,
                    e.p99_us,
                    e.max_us,
                    mhz,
                    fpm,
                    heap,
                    fph
                );
            }
        }
    }

    out
}

fn escape_xml(input: &str) -> String {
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

/// Renders [`BenchCompareReport`] as a standalone dark-mode SVG bar comparison
/// chart (`bench-compare.svg`, strictly omitting `min`).
pub fn render_bench_compare_svg(report: &BenchCompareReport) -> String {
    let width: u32 = 960;
    let header_h: u32 = 76;
    let row_h: u32 = 66;
    let footer_h: u32 = 34;
    let height: u32 = header_h + (report.rows.len() as u32).max(1) * row_h + footer_h;

    let label_x: u32 = 24;
    let bar_x: u32 = 230;
    let bar_max_w: u32 = 460;

    let max_fps = report
        .rows
        .iter()
        .flat_map(|r| {
            [
                r.baseline.as_ref().map(|p| p.fps_x10).unwrap_or(0),
                r.candidate.as_ref().map(|p| p.fps_x10).unwrap_or(0),
            ]
        })
        .max()
        .unwrap_or(10)
        .max(10);

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    );
    let _ = writeln!(
        out,
        "<rect width=\"{width}\" height=\"{height}\" fill=\"#0d1117\" rx=\"10\"/>"
    );
    let _ = writeln!(
        out,
        "<rect x=\"12\" y=\"12\" width=\"{}\" height=\"{}\" fill=\"#161b22\" stroke=\"#30363d\" rx=\"8\"/>",
        width - 24,
        height - 24
    );

    let title = format!(
        "Gaia Multi-MCU Benchmark Compare: {} ({} vs {})",
        report.product, report.baseline_label, report.candidate_label
    );
    let _ = writeln!(
        out,
        "<text x=\"{label_x}\" y=\"38\" fill=\"#e6edf3\" font-family=\"ui-sans-serif,system-ui,sans-serif\" font-size=\"16\" font-weight=\"700\">{}</text>",
        escape_xml(&title)
    );
    // Legend
    let _ = writeln!(
        out,
        "<rect x=\"{label_x}\" y=\"50\" width=\"12\" height=\"10\" fill=\"#6e7681\" rx=\"2\"/>"
    );
    let _ = writeln!(
        out,
        "<text x=\"{}\" y=\"59\" fill=\"#8b949e\" font-family=\"ui-sans-serif,system-ui,sans-serif\" font-size=\"11\">{}</text>",
        label_x + 18,
        escape_xml(&report.baseline_label)
    );
    let _ = writeln!(
        out,
        "<rect x=\"180\" y=\"50\" width=\"12\" height=\"10\" fill=\"#58a6ff\" rx=\"2\"/>"
    );
    let _ = writeln!(
        out,
        "<text x=\"198\" y=\"59\" fill=\"#8b949e\" font-family=\"ui-sans-serif,system-ui,sans-serif\" font-size=\"11\">{}</text>",
        escape_xml(&report.candidate_label)
    );
    let _ = writeln!(
        out,
        "<text x=\"{}\" y=\"59\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"11\">Metrics: FPS, Speedup (x), AVG/P50/P90/P99/MAX (us), FPS/MHz, FPS/KiB</text>",
        340
    );

    // Subtle vertical gridlines at 25%, 50%, 75%, 100%
    for frac in 1..=4u32 {
        let gx = bar_x + (bar_max_w * frac) / 4;
        let _ = writeln!(
            out,
            "<line x1=\"{gx}\" y1=\"{header_h}\" x2=\"{gx}\" y2=\"{}\" stroke=\"#21262d\" stroke-width=\"1\"/>",
            height - footer_h
        );
    }

    for (idx, r) in report.rows.iter().enumerate() {
        let y = header_h + (idx as u32) * row_h;
        let row_label = format!(
            "{} ({}x{}{})",
            r.board,
            r.width,
            r.height,
            r.fourcc
                .as_deref()
                .map(|f| format!(" {f}"))
                .unwrap_or_default()
        );
        let _ = writeln!(
            out,
            "<text x=\"{label_x}\" y=\"{}\" fill=\"#e6edf3\" font-family=\"ui-monospace,monospace\" font-size=\"12\" font-weight=\"600\">{}</text>",
            y + 22,
            escape_xml(&row_label)
        );

        let pt = r.candidate.as_ref().or(r.baseline.as_ref());
        if let Some(p) = pt {
            let eff = match (p.fps_per_mhz_x1000, p.fps_per_kib_heap_x1000) {
                (Some(m), Some(h)) => {
                    format!("{} FPS/MHz | {} FPS/KiB", fmt_x1000(m), fmt_x1000(h))
                }
                (Some(m), None) => format!("{} FPS/MHz", fmt_x1000(m)),
                (None, Some(h)) => format!("{} FPS/KiB", fmt_x1000(h)),
                (None, None) => {
                    format!("P50 {} / P99 {} / MAX {} us", p.p50_us, p.p99_us, p.max_us)
                }
            };
            let _ = writeln!(
                out,
                "<text x=\"{label_x}\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"10\">{}</text>",
                y + 40,
                escape_xml(&eff)
            );
        }

        // Baseline bar
        if let Some(bp) = &r.baseline {
            let bw =
                ((u64::from(bp.fps_x10) * u64::from(bar_max_w)) / u64::from(max_fps)).max(4) as u32;
            let _ = writeln!(
                out,
                "<rect x=\"{bar_x}\" y=\"{}\" width=\"{bw}\" height=\"14\" fill=\"#6e7681\" rx=\"3\"/>",
                y + 10
            );
            let _ = writeln!(
                out,
                "<text x=\"{}\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{} fps (P99 {} us)</text>",
                bar_x + bw + 8,
                y + 21,
                fmt_fps_x10(bp.fps_x10),
                bp.p99_us
            );
        }

        // Candidate bar
        if let Some(cp) = &r.candidate {
            let cw =
                ((u64::from(cp.fps_x10) * u64::from(bar_max_w)) / u64::from(max_fps)).max(4) as u32;
            let fill = if !r.passed {
                "#f85149"
            } else if r.fps_speedup_x100.is_some_and(|s| s >= 105) {
                "#3fb950"
            } else {
                "#58a6ff"
            };
            let _ = writeln!(
                out,
                "<rect x=\"{bar_x}\" y=\"{}\" width=\"{cw}\" height=\"16\" fill=\"{fill}\" rx=\"3\"/>",
                y + 28
            );
            let sp = r
                .fps_ratio
                .as_deref()
                .map(|s| format!(" [{s}]"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "<text x=\"{}\" y=\"{}\" fill=\"#e6edf3\" font-family=\"ui-monospace,monospace\" font-size=\"11\" font-weight=\"600\">{} fps{sp} (AVG {} / P50 {} / P99 {} / MAX {} us)</text>",
                bar_x + cw + 8,
                y + 40,
                fmt_fps_x10(cp.fps_x10),
                cp.avg_us,
                cp.p50_us,
                cp.p99_us,
                cp.max_us
            );
        }
    }

    let _ = writeln!(
        out,
        "<text x=\"{label_x}\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"10\">Generated deterministically by gaia.report.bench-compare (zero external assets, zero timestamps)</text>",
        height - 16
    );
    out.push_str("</svg>\n");
    out
}

/// Deterministic cross-target / baseline-vs-candidate multi-MCU benchmark
/// comparison node emitting `bench-compare.json` (`report`),
/// `bench-compare.md` (`summary`), and dark-mode `bench-compare.svg` (`chart`).
#[node(
    id = "gaia.report.bench-compare",
    inputs(
        store,
        product,
        baseline,
        candidate,
        baseline_label,
        candidate_label,
        board_specs,
        max_p99_regression_pct,
        max_fps_drop_pct
    ),
    outputs(report, summary, chart)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_bench_compare(
    store: &str,
    product: &str,
    baseline: Artifact,
    candidate: Artifact,
    baseline_label: &str,
    candidate_label: &str,
    board_specs: &str,
    max_p99_regression_pct: f64,
    max_fps_drop_pct: f64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let product_trim = product.trim();
    if product_trim.is_empty() {
        return Err(fail("`product` must not be empty".into()));
    }
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` artifact is not in the store".into()))?;
    let cand_obj = candidate
        .object
        .object_ref()
        .ok_or_else(|| fail("`candidate` artifact is not in the store".into()))?;
    let parsed_specs = parse_board_specs(board_specs).map_err(fail)?;
    let specs_key = canonical_specs_key(&parsed_specs);
    let b_lbl = if baseline_label.trim().is_empty() {
        "baseline"
    } else {
        baseline_label.trim()
    };
    let c_lbl = if candidate_label.trim().is_empty() {
        "candidate"
    } else {
        candidate_label.trim()
    };

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product_trim)
        .config("baseline_label", b_lbl)
        .config("candidate_label", c_lbl)
        .config("board_specs", &specs_key)
        .config(
            "max_p99_regression_pct",
            format!("{max_p99_regression_pct:.4}"),
        )
        .config("max_fps_drop_pct", format!("{max_fps_drop_pct:.4}"))
        .input("baseline", base_obj.digest)
        .input("candidate", cand_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("chart", Path::new(CHART_FILE)),
        ],
        |work| {
            let base_bytes = std::fs::read(store.path(&base_obj))
                .map_err(|e| fail(format!("reading baseline: {e}")))?;
            let cand_bytes = std::fs::read(store.path(&cand_obj))
                .map_err(|e| fail(format!("reading candidate: {e}")))?;
            let report = evaluate_bench_compare_bytes(
                product_trim,
                &base_bytes,
                &base_obj.digest.hex(),
                b_lbl,
                &cand_bytes,
                &cand_obj.digest.hex(),
                c_lbl,
                &parsed_specs,
                max_p99_regression_pct,
                max_fps_drop_pct,
            )
            .map_err(fail)?;

            if !report.passed {
                return Err(fail(format!(
                    "benchmark comparison regression ({} issue(s)):\n  - {}",
                    report.regressions.len(),
                    report.regressions.join("\n  - ")
                )));
            }

            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_bench_compare_markdown(&report);
            let svg = render_bench_compare_svg(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(CHART_FILE), svg)
                .map_err(|e| fail(format!("writing {CHART_FILE}: {e}")))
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
        Artifact {
            kind: ArtifactKind::parse("svg"),
            object: made.outputs["chart"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_multi_mcu_benchmarks_computes_speedup_efficiency_svg_and_omits_min() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let base_path = work.path().join("base.json");
        let cand_path = work.path().join("cand.json");
        std::fs::write(
            &base_path,
            r#"[
              {"board":"arm_node","width":160,"height":120,"fourcc":"R8","fps":24.0,"avg_us":41600,"p50_us":41000,"p90_us":43000,"p99_us":45000,"max_us":47000},
              {"board":"rv_node","width":160,"height":120,"fourcc":"R8","fps":32.0,"avg_us":31250,"p50_us":31000,"p90_us":32500,"p99_us":34000,"max_us":35500}
            ]"#,
        )
        .expect("write base");
        std::fs::write(
            &cand_path,
            r#"[
              {"board":"arm_node","width":160,"height":120,"fourcc":"R8","fps":30.0,"avg_us":33300,"p50_us":33000,"p90_us":34200,"p99_us":35600,"max_us":37000},
              {"board":"rv_node","width":160,"height":120,"fourcc":"R8","fps":48.0,"avg_us":20800,"p50_us":20500,"p90_us":21500,"p99_us":22400,"max_us":23600}
            ]"#,
        )
        .expect("write cand");

        let specs = "arm_node:mhz=168,heap_kb=64; rv_node:mhz=240,heap_kb=96";
        let run = |store: &Store, sp: &str| {
            let b = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&base_path).expect("put b").into(),
            };
            let c = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&cand_path).expect("put c").into(),
            };
            report_bench_compare(
                sp,
                "vision-fleet",
                b,
                c,
                "v1",
                "v2",
                specs,
                5.0,
                5.0,
                &Ctx::new(),
            )
            .expect("bench compare")
        };

        let (j_a, m_a, s_a) = run(&store_a, &sa);
        let (j_b, m_b, s_b) = run(&store_b, &sb);
        assert_eq!(j_a.object, j_b.object);
        assert_eq!(m_a.object, m_b.object);
        assert_eq!(s_a.object, s_b.object);

        let rep: BenchCompareReport = serde_json::from_slice(
            &std::fs::read(j_a.object.path_in(&store_a).expect("j")).expect("read j"),
        )
        .expect("parse json");
        assert_eq!(rep.format, BENCH_COMPARE_FORMAT);
        assert_eq!(rep.version, BENCH_COMPARE_VERSION);
        assert!(rep.passed);
        assert_eq!(rep.compared_count, 2);
        // arm_node: 30 / 24 = 1.25x; rv_node: 48 / 32 = 1.50x
        assert_eq!(rep.rows[0].board, "arm_node");
        assert_eq!(rep.rows[0].fps_ratio.as_deref(), Some("1.25x"));
        assert_eq!(rep.rows[1].board, "rv_node");
        assert_eq!(rep.rows[1].fps_ratio.as_deref(), Some("1.50x"));
        // Efficiency on rv_node: 48.0 / 240 MHz = 0.200 FPS/MHz, 48.0 / 96 KiB = 0.500 FPS/KiB
        let rv_cand = rep.rows[1].candidate.as_ref().expect("rv cand");
        assert_eq!(rv_cand.fps_per_mhz_x1000, Some(200));
        assert_eq!(rv_cand.fps_per_kib_heap_x1000, Some(500));

        // Cross-target ranking: rv_node (48.0 fps = 1.60x vs arm_node 30.0 fps)
        assert_eq!(rep.rankings.len(), 1);
        assert_eq!(rep.rankings[0].entries[0].board, "rv_node");
        assert_eq!(rep.rankings[0].entries[0].relative_ratio, "1.60x");
        assert_eq!(rep.rankings[0].entries[1].board, "arm_node");
        assert_eq!(rep.rankings[0].entries[1].relative_ratio, "1.00x");

        let md = std::fs::read_to_string(m_a.object.path_in(&store_a).expect("m")).expect("md");
        assert!(md.contains("1.50x"), "{md}");
        assert!(md.contains("1.60x"), "{md}");
        assert!(md.contains("0.200"), "{md}");
        assert!(md.contains("0.500"), "{md}");
        assert!(md.contains("FPS/MHz"), "{md}");
        assert!(md.contains("FPS/KiB Heap"), "{md}");
        assert!(!md.contains("MIN (us)"), "{md}");
        assert!(!md.contains("min (us)"), "{md}");

        let svg = std::fs::read_to_string(s_a.object.path_in(&store_a).expect("s")).expect("svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("#0d1117"));
        assert!(svg.contains("[1.50x]"));
        assert!(svg.contains("0.200 FPS/MHz"));
        assert!(!svg.contains("<script"));
        assert!(!svg.contains("MIN"));
        assert!(!svg.contains("min (us)"));

        // Regression gate fails closed when candidate regresses vs baseline.
        let b = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&cand_path).expect("put c as base").into(),
        };
        let c = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&base_path).expect("put b as cand").into(),
        };
        let err = report_bench_compare(
            &sa,
            "vision-fleet",
            b,
            c,
            "v2",
            "v1",
            specs,
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect_err("regression must fail closed");
        assert!(err.to_string().contains("P99 regressed"), "{err}");
    }
}
