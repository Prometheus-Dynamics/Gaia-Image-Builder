//! `gaia.report.bench-trend`: pure-Rust, zero-unsafe multi-MCU benchmark
//! progression reporter and regression gate across an ordered sequence of
//! commit snapshots.
//!
//! Accepts any mix of:
//! - `gaia.fleet-bench-gate` v1 (`bench-gate.json`),
//! - Daedalus `FleetBenchTable::to_json()` (`{"rows":[...]}`), and
//! - flat benchmark record arrays (`[{"board", "width", "height", "avg_us",
//!   "p50_us", "p90_us", "p99_us", "max_us", "fps"}]`).
//!
//! Intentionally omits `min` latency in both JSON and Markdown, computes
//! first-to-latest FPS and `p50`/`p99` deltas across every `(board, WxH)`
//! series, enforces optional `max_p99_regression_pct` and `max_fps_drop_pct`
//! gates, and emits deterministic `bench-trend.json` (`gaia.bench-trend` v1)
//! and PR-ready `bench-trend.md`.

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.bench-trend";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "bench-trend.json";
const SUMMARY_FILE: &str = "bench-trend.md";

/// Schema identifier of [`BenchTrendReport`].
pub const BENCH_TREND_FORMAT: &str = "gaia.bench-trend";
/// Schema version of [`BenchTrendReport`].
pub const BENCH_TREND_VERSION: u32 = 1;

#[derive(Debug, Clone, Deserialize)]
struct RawRow {
    #[serde(alias = "device_id")]
    board: String,
    width: u32,
    height: u32,
    #[serde(default)]
    fourcc: Option<String>,
    #[serde(default)]
    fps: Option<f64>,
    #[serde(default)]
    fps_x10: Option<u32>,
    avg_us: u64,
    p50_us: u64,
    p90_us: u64,
    p99_us: u64,
    max_us: u64,
    #[serde(default)]
    sram_headroom_kb: Option<u32>,
    #[serde(default)]
    psram_headroom_kb: Option<u32>,
    #[serde(default)]
    peak_chip_temp_c_x10: Option<i16>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawDoc {
    Table { rows: Vec<RawRow> },
    List(Vec<RawRow>),
}

/// Metadata for one ordered benchmark snapshot in [`BenchTrendReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchTrendSnapshotMeta {
    pub label: String,
    pub sha256: String,
    pub row_count: usize,
}

/// One commit-snapshot measurement point in a [`BenchTrendSeries`] (omitting `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchTrendSample {
    pub label: String,
    pub fps_x10: u32,
    pub avg_us: u64,
    pub p50_us: u64,
    pub p90_us: u64,
    pub p99_us: u64,
    pub max_us: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sram_headroom_kb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub psram_headroom_kb: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_chip_temp_c_x10: Option<i16>,
}

/// Multi-snapshot performance progression for one `(board, width, height)` series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchTrendSeries {
    pub board: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
    pub first_label: String,
    pub latest_label: String,
    pub first_fps_x10: u32,
    pub latest_fps_x10: u32,
    pub fps_x10_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps_pct_change: Option<String>,
    pub first_p50_us: u64,
    pub latest_p50_us: u64,
    pub p50_us_delta: i64,
    pub first_p99_us: u64,
    pub latest_p99_us: u64,
    pub p99_us_delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p99_pct_change: Option<String>,
    pub passed: bool,
    pub samples: Vec<BenchTrendSample>,
}

/// Deterministic multi-MCU benchmark trend report (`bench-trend.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchTrendReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub snapshot_count: usize,
    pub series_count: usize,
    pub snapshots: Vec<BenchTrendSnapshotMeta>,
    pub series: Vec<BenchTrendSeries>,
}

fn parse_labels(raw: &str) -> Vec<String> {
    raw.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn signed_delta(first: u64, latest: u64) -> i64 {
    let diff = i128::from(latest) - i128::from(first);
    i64::try_from(diff).unwrap_or(if diff < 0 { i64::MIN } else { i64::MAX })
}

fn fmt_signed(n: i64) -> String {
    if n > 0 {
        format!("+{n}")
    } else {
        n.to_string()
    }
}

fn fmt_fps(fps_x10: u32) -> String {
    format!("{}.{}", fps_x10 / 10, fps_x10 % 10)
}

fn fmt_fps_delta(delta_x10: i64) -> String {
    let sign = if delta_x10 > 0 {
        "+"
    } else if delta_x10 < 0 {
        "-"
    } else {
        ""
    };
    let mag = delta_x10.unsigned_abs();
    format!("{sign}{}.{}", mag / 10, mag % 10)
}

fn pct_change(first: u64, latest: u64) -> Option<f64> {
    if first == 0 {
        if latest == 0 { Some(0.0) } else { None }
    } else {
        Some(((latest as f64) - (first as f64)) * 100.0 / (first as f64))
    }
}

fn fmt_pct(pct: Option<f64>) -> Option<String> {
    pct.map(|p| {
        if p > 0.0 {
            format!("+{p:.2}%")
        } else {
            format!("{p:.2}%")
        }
    })
}

fn row_fps_x10(row: &RawRow, label: &str) -> Result<u32, String> {
    if let Some(x10) = row.fps_x10 {
        return Ok(x10);
    }
    if let Some(fps) = row.fps {
        if !fps.is_finite() || fps < 0.0 {
            return Err(format!(
                "{label} ({} {}x{}): fps must be finite and >= 0, got {fps}",
                row.board, row.width, row.height
            ));
        }
        let scaled = (fps * 10.0).round();
        if scaled > f64::from(u32::MAX) {
            return Err(format!(
                "{label} ({} {}x{}): fps {fps} overflows u32 tenths",
                row.board, row.width, row.height
            ));
        }
        return Ok(scaled as u32);
    }
    if row.avg_us > 0 {
        let scaled = (10_000_000.0 / (row.avg_us as f64)).round();
        return Ok(scaled.clamp(0.0, f64::from(u32::MAX)) as u32);
    }
    Err(format!(
        "{label} ({} {}x{}): missing `fps`/`fps_x10` and `avg_us == 0`",
        row.board, row.width, row.height
    ))
}

/// Evaluates an ordered sequence of `(label, bytes, sha256)` benchmark
/// snapshots into a [`BenchTrendReport`], returning `(report, violations)`.
pub fn evaluate_bench_trend_snapshots(
    product: &str,
    snapshots: &[(String, &[u8], String)],
    max_p99_regression_pct: f64,
    max_fps_drop_pct: f64,
) -> Result<(BenchTrendReport, Vec<String>), String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("`product` must be non-empty".into());
    }
    if snapshots.is_empty() {
        return Err("at least one benchmark snapshot must be provided".into());
    }
    if !max_p99_regression_pct.is_finite() {
        return Err(format!(
            "`max_p99_regression_pct` must be finite, got {max_p99_regression_pct}"
        ));
    }
    if !max_fps_drop_pct.is_finite() {
        return Err(format!(
            "`max_fps_drop_pct` must be finite, got {max_fps_drop_pct}"
        ));
    }

    let mut snap_meta = Vec::with_capacity(snapshots.len());
    type SeriesKey = (String, u32, u32);
    let mut series_map: BTreeMap<SeriesKey, (Option<String>, Vec<BenchTrendSample>)> =
        BTreeMap::new();

    for (label, bytes, sha) in snapshots {
        let parsed: RawDoc = serde_json::from_slice(bytes)
            .map_err(|e| format!("parsing benchmark snapshot `{label}`: {e}"))?;
        let rows = match parsed {
            RawDoc::Table { rows } | RawDoc::List(rows) => rows,
        };
        if rows.is_empty() {
            return Err(format!("benchmark snapshot `{label}` has zero rows"));
        }
        snap_meta.push(BenchTrendSnapshotMeta {
            label: label.clone(),
            sha256: sha.clone(),
            row_count: rows.len(),
        });
        for row in rows {
            let board = row.board.trim();
            if board.is_empty() || row.width == 0 || row.height == 0 {
                return Err(format!(
                    "snapshot `{label}` has invalid row (board=`{board}`, {}x{})",
                    row.width, row.height
                ));
            }
            if row.p50_us > row.p90_us || row.p90_us > row.p99_us || row.p99_us > row.max_us {
                return Err(format!(
                    "snapshot `{label}` ({board} {}x{}): percentiles out of order (p50={} p90={} p99={} max={})",
                    row.width, row.height, row.p50_us, row.p90_us, row.p99_us, row.max_us
                ));
            }
            let fps_x10 = row_fps_x10(&row, label)?;
            let entry = series_map
                .entry((board.to_string(), row.width, row.height))
                .or_insert_with(|| (row.fourcc.clone(), Vec::new()));
            if entry.0.is_none() && row.fourcc.is_some() {
                entry.0 = row.fourcc.clone();
            }
            entry.1.push(BenchTrendSample {
                label: label.clone(),
                fps_x10,
                avg_us: row.avg_us,
                p50_us: row.p50_us,
                p90_us: row.p90_us,
                p99_us: row.p99_us,
                max_us: row.max_us,
                sram_headroom_kb: row.sram_headroom_kb,
                psram_headroom_kb: row.psram_headroom_kb,
                peak_chip_temp_c_x10: row.peak_chip_temp_c_x10,
            });
        }
    }

    let mut violations = Vec::new();
    let mut series = Vec::with_capacity(series_map.len());
    for ((board, width, height), (fourcc, samples)) in series_map {
        let first = &samples[0];
        let latest = &samples[samples.len() - 1];
        let fps_x10_delta = signed_delta(u64::from(first.fps_x10), u64::from(latest.fps_x10));
        let p50_us_delta = signed_delta(first.p50_us, latest.p50_us);
        let p99_us_delta = signed_delta(first.p99_us, latest.p99_us);
        let fps_pct = pct_change(u64::from(first.fps_x10), u64::from(latest.fps_x10));
        let p99_pct = pct_change(first.p99_us, latest.p99_us);

        let mut row_passed = true;
        if samples.len() >= 2 {
            if max_p99_regression_pct >= 0.0 && p99_us_delta > 0 {
                let exceeds = match p99_pct {
                    Some(p) => p > max_p99_regression_pct,
                    None => true,
                };
                if exceeds {
                    row_passed = false;
                    violations.push(format!(
                        "`{board}` ({width}x{height}) p99 regressed from {} us ({}) to {} us ({}) ({}, limit +{max_p99_regression_pct:.2}%)",
                        first.p99_us,
                        first.label,
                        latest.p99_us,
                        latest.label,
                        fmt_pct(p99_pct).unwrap_or_else(|| "+inf%".into())
                    ));
                }
            }
            if max_fps_drop_pct >= 0.0 && fps_x10_delta < 0 {
                let drop_pct = fps_pct.map(|p| -p);
                let exceeds = match drop_pct {
                    Some(d) => d > max_fps_drop_pct,
                    None => true,
                };
                if exceeds {
                    row_passed = false;
                    violations.push(format!(
                        "`{board}` ({width}x{height}) FPS dropped from {} ({}) to {} ({}) ({}, limit -{max_fps_drop_pct:.2}%)",
                        fmt_fps(first.fps_x10),
                        first.label,
                        fmt_fps(latest.fps_x10),
                        latest.label,
                        fmt_pct(fps_pct).unwrap_or_else(|| "-inf%".into())
                    ));
                }
            }
        }

        series.push(BenchTrendSeries {
            board,
            width,
            height,
            fourcc,
            first_label: first.label.clone(),
            latest_label: latest.label.clone(),
            first_fps_x10: first.fps_x10,
            latest_fps_x10: latest.fps_x10,
            fps_x10_delta,
            fps_pct_change: fmt_pct(fps_pct),
            first_p50_us: first.p50_us,
            latest_p50_us: latest.p50_us,
            p50_us_delta,
            first_p99_us: first.p99_us,
            latest_p99_us: latest.p99_us,
            p99_us_delta,
            p99_pct_change: fmt_pct(p99_pct),
            passed: row_passed,
            samples,
        });
    }

    let report = BenchTrendReport {
        format: BENCH_TREND_FORMAT.into(),
        version: BENCH_TREND_VERSION,
        product: product.into(),
        passed: violations.is_empty(),
        snapshot_count: snap_meta.len(),
        series_count: series.len(),
        snapshots: snap_meta,
        series,
    };
    Ok((report, violations))
}

/// Renders [`BenchTrendReport`] as a deterministic, PR-ready Markdown
/// multi-MCU performance progression table (explicitly omitting `min` latency).
pub fn render_bench_trend_markdown(report: &BenchTrendReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# Multi-MCU Benchmark Trend: `{}`\n", report.product);
    let _ = writeln!(
        out,
        "**Verdict:** {verdict} ({} snapshots, {} series)\n",
        report.snapshot_count, report.series_count
    );
    for (idx, snap) in report.snapshots.iter().enumerate() {
        let short = snap.sha256.get(..12).unwrap_or(&snap.sha256);
        let _ = writeln!(
            out,
            "{}. `{}` (`{short}`, {} rows)",
            idx + 1,
            snap.label,
            snap.row_count
        );
    }
    out.push_str("\n## First-to-Latest Progression\n\n");
    out.push_str(
        "| Board | Resolution | FPS (first -> latest) | FPS Delta | p50 (us) | p90 (us) | p99 (us) | p99 Delta | max (us) | Status |\n",
    );
    out.push_str("|---|---|---|---:|---:|---:|---:|---:|---:|---|\n");
    for s in &report.series {
        let latest = &s.samples[s.samples.len() - 1];
        let fps_delta = match &s.fps_pct_change {
            Some(pct) => format!("{} ({pct})", fmt_fps_delta(s.fps_x10_delta)),
            None => fmt_fps_delta(s.fps_x10_delta),
        };
        let p99_delta = match &s.p99_pct_change {
            Some(pct) => format!("{} ({pct})", fmt_signed(s.p99_us_delta)),
            None => fmt_signed(s.p99_us_delta),
        };
        let status = if s.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| `{}` | {}x{} | {} -> {} | {} | {} | {} | {} | {} | {} | {} |",
            s.board,
            s.width,
            s.height,
            fmt_fps(s.first_fps_x10),
            fmt_fps(s.latest_fps_x10),
            fps_delta,
            latest.p50_us,
            latest.p90_us,
            latest.p99_us,
            p99_delta,
            latest.max_us,
            status
        );
    }

    out.push_str("\n## Snapshot Samples\n\n");
    out.push_str(
        "| Board | Resolution | Snapshot | FPS | avg (us) | p50 (us) | p90 (us) | p99 (us) | max (us) |\n",
    );
    out.push_str("|---|---|---|---:|---:|---:|---:|---:|---:|\n");
    for s in &report.series {
        for sample in &s.samples {
            let _ = writeln!(
                out,
                "| `{}` | {}x{} | `{}` | {} | {} | {} | {} | {} | {} |",
                s.board,
                s.width,
                s.height,
                sample.label,
                fmt_fps(sample.fps_x10),
                sample.avg_us,
                sample.p50_us,
                sample.p90_us,
                sample.p99_us,
                sample.max_us
            );
        }
    }
    out
}

/// Compares an ordered fan-in of benchmark snapshots (`gaia.fleet-bench-gate`,
/// Daedalus `FleetBenchTable`, or flat arrays) across commits into deterministic
/// `bench-trend.json` and PR-ready `bench-trend.md` (omitting `min` latency).
#[node(
    id = "gaia.report.bench-trend",
    inputs(
        store,
        product,
        snapshots,
        labels,
        max_p99_regression_pct,
        max_fps_drop_pct
    ),
    outputs(report, summary)
)]
pub fn report_bench_trend(
    store: &str,
    product: &str,
    snapshots: FanIn<'_, Artifact>,
    labels: &str,
    max_p99_regression_pct: f64,
    max_fps_drop_pct: f64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = snapshots.iter().map(|a| (*a).clone()).collect();
    evaluate_bench_trend(
        store,
        product,
        &list,
        labels,
        max_p99_regression_pct,
        max_fps_drop_pct,
        cx,
    )
}

/// Slice helper for [`report_bench_trend`] when callers already hold ordered
/// snapshot artifacts.
pub fn evaluate_bench_trend(
    store: &str,
    product: &str,
    snapshots: &[Artifact],
    labels: &str,
    max_p99_regression_pct: f64,
    max_fps_drop_pct: f64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    if snapshots.is_empty() {
        return Err(fail(
            "at least one benchmark snapshot must be provided".into(),
        ));
    }
    if !max_p99_regression_pct.is_finite() || !max_fps_drop_pct.is_finite() {
        return Err(fail(
            "`max_p99_regression_pct` and `max_fps_drop_pct` must be finite".into(),
        ));
    }

    let given_labels = parse_labels(labels);
    if !given_labels.is_empty() && given_labels.len() != snapshots.len() {
        return Err(fail(format!(
            "`labels` lists {} label(s), but {} snapshot(s) were given",
            given_labels.len(),
            snapshots.len()
        )));
    }
    let resolved_labels: Vec<String> = if given_labels.is_empty() {
        (1..=snapshots.len()).map(|i| format!("snap-{i}")).collect()
    } else {
        given_labels
    };

    let mut snap_objs = Vec::with_capacity(snapshots.len());
    for (idx, art) in snapshots.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("snapshots[{idx}] is not in the store")))?;
        snap_objs.push(obj);
    }

    let norm_f = |v: f64| if v == 0.0 { 0.0f64 } else { v };
    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product)
        .config("labels", resolved_labels.join(","))
        .config(
            "max_p99_regression_pct",
            format!("{:.6}", norm_f(max_p99_regression_pct)),
        )
        .config(
            "max_fps_drop_pct",
            format!("{:.6}", norm_f(max_fps_drop_pct)),
        );
    for (idx, obj) in snap_objs.iter().enumerate() {
        key = key.input(&format!("snapshot[{idx}]"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let mut owned = Vec::with_capacity(snap_objs.len());
            for (obj, label) in snap_objs.iter().zip(&resolved_labels) {
                let path = store.path(obj);
                let bytes = std::fs::read(&path)
                    .map_err(|e| fail(format!("reading snapshot `{label}`: {e}")))?;
                let sha = file_digest(&path)
                    .map_err(|e| fail(format!("digesting snapshot `{label}`: {e}")))?
                    .hex();
                owned.push((label.clone(), bytes, sha));
            }
            let refs: Vec<(String, &[u8], String)> = owned
                .iter()
                .map(|(l, b, s)| (l.clone(), b.as_slice(), s.clone()))
                .collect();
            let (report, violations) = evaluate_bench_trend_snapshots(
                product,
                &refs,
                max_p99_regression_pct,
                max_fps_drop_pct,
            )
            .map_err(fail)?;
            if !violations.is_empty() {
                return Err(fail(format!(
                    "benchmark trend regression for `{product}`: {}",
                    violations.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_bench_trend_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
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

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{logs_dir, step_records};

    #[test]
    fn tracks_multi_commit_progression_reproducibly_omits_min_and_gates_regressions() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        // Mix all three accepted formats across 3 ordered commits:
        // Commit 1 (Daedalus FleetBenchTable), Commit 2 (flat array), Commit 3 (bench-gate.json).
        let snap1 = r#"{"rows":[
            {"device_id":"mcu-alpha","width":160,"height":120,"fps_x10":200,"avg_us":45000,"p50_us":44000,"p90_us":48000,"p99_us":50000,"max_us":52000},
            {"device_id":"mcu-beta","width":320,"height":240,"fps_x10":100,"avg_us":95000,"p50_us":92000,"p90_us":98000,"p99_us":100000,"max_us":105000}
        ]}"#;
        let snap2 = r#"[
            {"board":"mcu-alpha","width":160,"height":120,"fps":24.5,"avg_us":38000,"p50_us":37000,"p90_us":41000,"p99_us":42000,"max_us":44000},
            {"board":"mcu-beta","width":320,"height":240,"fps":12.0,"avg_us":82000,"p50_us":80000,"p90_us":86000,"p99_us":88000,"max_us":91000}
        ]"#;
        let snap3 = r#"{"format":"gaia.fleet-bench-gate","version":1,"bench_sha256":"abc","passed":true,"row_count":2,"rows":[
            {"board":"mcu-alpha","width":160,"height":120,"fps_x10":300,"avg_us":31000,"p50_us":30000,"p90_us":33000,"p99_us":35000,"max_us":37000,"passed":true},
            {"board":"mcu-beta","width":320,"height":240,"fps_x10":150,"avg_us":65000,"p50_us":64000,"p90_us":68000,"p99_us":70000,"max_us":73000,"passed":true}
        ]}"#;

        let put = |store: &Store, name: &str, body: &str| {
            let p = work.path().join(name);
            std::fs::write(&p, body).expect("write");
            Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&p).expect("put").into(),
            }
        };
        let snaps_a = vec![
            put(&store_a, "s1.json", snap1),
            put(&store_a, "s2.json", snap2),
            put(&store_a, "s3.json", snap3),
        ];
        let snaps_b = vec![
            put(&store_b, "s1.json", snap1),
            put(&store_b, "s2.json", snap2),
            put(&store_b, "s3.json", snap3),
        ];

        let (rep_a1, md_a1) = evaluate_bench_trend(
            &sa,
            "vision-fleet",
            &snaps_a,
            "c01-base,c02-simd,c03-lut",
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect("trend a1");
        let (rep_a2, md_a2) = evaluate_bench_trend(
            &sa,
            "vision-fleet",
            &snaps_a,
            "c01-base,c02-simd,c03-lut",
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect("trend a2 cache hit");
        assert_eq!(rep_a1.object, rep_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (rep_b, md_b) = evaluate_bench_trend(
            &sb,
            "vision-fleet",
            &snaps_b,
            "c01-base,c02-simd,c03-lut",
            5.0,
            5.0,
            &Ctx::new(),
        )
        .expect("trend b");
        assert_eq!(rep_a1.object, rep_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let raw_json = std::fs::read_to_string(rep_a1.object.path_in(&store_a).expect("in store"))
            .expect("read json");
        assert!(!raw_json.contains("\"min_us\""), "{raw_json}");
        let parsed: BenchTrendReport = serde_json::from_str(&raw_json).expect("json");
        assert_eq!(parsed.format, BENCH_TREND_FORMAT);
        assert_eq!(parsed.version, BENCH_TREND_VERSION);
        assert!(parsed.passed);
        assert_eq!(parsed.snapshot_count, 3);
        assert_eq!(parsed.series_count, 2);
        assert_eq!(parsed.series[0].board, "mcu-alpha");
        assert_eq!(parsed.series[0].fps_x10_delta, 100);
        assert_eq!(parsed.series[0].fps_pct_change.as_deref(), Some("+50.00%"));
        assert_eq!(parsed.series[0].p99_us_delta, -15_000);
        assert_eq!(parsed.series[0].p99_pct_change.as_deref(), Some("-30.00%"));
        assert_eq!(parsed.series[0].samples.len(), 3);

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("md in store"))
            .expect("read md");
        assert!(
            md.contains("# Multi-MCU Benchmark Trend: `vision-fleet`"),
            "{md}"
        );
        assert!(md.contains("20.0 -> 30.0 | +10.0 (+50.00%)"), "{md}");
        assert!(md.contains("-15000 (-30.00%)"), "{md}");
        assert!(!md.contains("min (us)"), "{md}");
        assert!(!md.contains(&work.path().display().to_string()));

        // Regression check fails closed when p99 increases or FPS drops past cap.
        let regressed = r#"[{"board":"mcu-alpha","width":160,"height":120,"fps":15.0,"avg_us":58000,"p50_us":56000,"p90_us":60000,"p99_us":65000,"max_us":70000}]"#;
        let reg_art = put(&store_a, "reg.json", regressed);
        let err = evaluate_bench_trend(
            &sa,
            "vision-fleet",
            &[snaps_a[0].clone(), reg_art],
            "base,regressed",
            10.0,
            10.0,
            &Ctx::new(),
        )
        .expect_err("regression must fail");
        let msg = err.to_string();
        assert!(msg.contains("p99 regressed"), "{msg}");
        assert!(msg.contains("FPS dropped"), "{msg}");

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().take(2).map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }
}
