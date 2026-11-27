//! `gaia.check.fleet-bench`: pure-Rust, zero-unsafe Stretch-Ladder performance
//! gate for multi-MCU benchmark JSON files.
//!
//! Accepts either Daedalus's `FleetBenchTable::to_json()` (`{"rows":[...]}` with
//! `device_id`, `fps_x10`, `avg_us`, `p50_us`, `p90_us`, `p99_us`, `max_us`,
//! headroom, and peak temperature fields) OR flat benchmark record arrays
//! (`[{"board", "width", "height", "avg_us", "p50_us", "p90_us", "p99_us",
//! "max_us", "fps"}]`) — intentionally omitting `min` latency — checks every
//! row against per-board / per-resolution `min_fps` and `max_p99_us`
//! thresholds, and emits deterministic `bench-gate.json` and PR-ready
//! `bench-report.md`.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.check.fleet-bench";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "bench-gate.json";
const SUMMARY_FILE: &str = "bench-report.md";

/// Schema identifier of [`FleetBenchGateReport`].
pub const FLEET_BENCH_FORMAT: &str = "gaia.fleet-bench-gate";
/// Schema version of [`FleetBenchGateReport`].
pub const FLEET_BENCH_VERSION: u32 = 1;

/// Raw benchmark row accepting both Daedalus `FleetBenchTable` rows and flat
/// `{board, width, height, avg_us, p50_us, p90_us, p99_us, max_us, fps}` JSON.
#[derive(Debug, Clone, Deserialize)]
struct RawBenchRow {
    #[serde(alias = "device_id")]
    board: String,
    width: u32,
    height: u32,
    #[serde(default)]
    fourcc: Option<String>,
    #[serde(default)]
    samples: Option<u64>,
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
enum RawBenchDoc {
    Table { rows: Vec<RawBenchRow> },
    List(Vec<RawBenchRow>),
}

/// One threshold rule matching a board, resolution, `(board, resolution)`, or
/// default fallback.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct BenchThresholdRule {
    #[serde(default)]
    pub board: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub min_fps: Option<f64>,
    #[serde(default)]
    pub max_p99_us: Option<u64>,
}

/// Fleet benchmark threshold specification parsed from JSON.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct BenchThresholds {
    #[serde(default)]
    pub default: Option<BenchThresholdRule>,
    #[serde(default)]
    pub rules: Vec<BenchThresholdRule>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawThresholds {
    Config(BenchThresholds),
    List(Vec<BenchThresholdRule>),
}

/// One evaluated benchmark row in [`FleetBenchGateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchGateRow {
    pub board: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub samples: Option<u64>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_fps_x10: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_p99_us: Option<u64>,
    pub passed: bool,
}

/// Deterministic fleet benchmark gate report (`bench-gate.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBenchGateReport {
    pub format: String,
    pub version: u32,
    pub bench_sha256: String,
    pub passed: bool,
    pub row_count: usize,
    pub rows: Vec<BenchGateRow>,
}

fn fps_to_x10(fps: f64, label: &str) -> Result<u32, String> {
    if !fps.is_finite() || fps < 0.0 {
        return Err(format!("{label}: fps must be finite and >= 0, got {fps}"));
    }
    let scaled = (fps * 10.0).round();
    if scaled > f64::from(u32::MAX) {
        return Err(format!("{label}: fps {fps} overflows u32 tenths"));
    }
    Ok(scaled as u32)
}

/// Parses benchmark thresholds from JSON (either `{"default":..., "rules":[...]}`
/// or a JSON array `[...]`, or empty for report-only).
pub fn parse_bench_thresholds(text: &str) -> Result<BenchThresholds, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(BenchThresholds::default());
    }
    let parsed: RawThresholds =
        serde_json::from_str(trimmed).map_err(|e| format!("parsing bench thresholds JSON: {e}"))?;
    let cfg = match parsed {
        RawThresholds::Config(c) => c,
        RawThresholds::List(rules) => BenchThresholds {
            default: None,
            rules,
        },
    };
    let validate_rule = |r: &BenchThresholdRule, label: &str| -> Result<(), String> {
        if r.width.is_some() != r.height.is_some() {
            return Err(format!(
                "{label}: `width` and `height` must both be set or both omitted"
            ));
        }
        if let Some(fps) = r.min_fps {
            let _ = fps_to_x10(fps, label)?;
        }
        Ok(())
    };
    if let Some(def) = &cfg.default {
        validate_rule(def, "thresholds.default")?;
    }
    for (idx, r) in cfg.rules.iter().enumerate() {
        validate_rule(r, &format!("thresholds.rules[{idx}]"))?;
    }
    Ok(cfg)
}

fn effective_thresholds(
    board: &str,
    width: u32,
    height: u32,
    cfg: &BenchThresholds,
) -> Result<(Option<u32>, Option<u64>), String> {
    let mut min_fps: Option<f64> = None;
    let mut max_p99_us: Option<u64> = None;

    // Apply from least-specific to most-specific so specific rules override general ones.
    let mut apply = |r: &BenchThresholdRule| {
        if let Some(f) = r.min_fps {
            min_fps = Some(f);
        }
        if let Some(p) = r.max_p99_us {
            max_p99_us = Some(p);
        }
    };

    if let Some(def) = &cfg.default {
        apply(def);
    }
    // Resolution-wide rules (board = None, width/height match).
    for r in &cfg.rules {
        if r.board.is_none() && r.width == Some(width) && r.height == Some(height) {
            apply(r);
        }
    }
    // Board-wide rules (board matches, width/height = None).
    for r in &cfg.rules {
        if r.board.as_deref() == Some(board) && r.width.is_none() && r.height.is_none() {
            apply(r);
        }
    }
    // Exact (board, width, height) rules.
    for r in &cfg.rules {
        if r.board.as_deref() == Some(board) && r.width == Some(width) && r.height == Some(height) {
            apply(r);
        }
    }

    let min_fps_x10 = match min_fps {
        Some(f) => Some(fps_to_x10(f, board)?),
        None => None,
    };
    Ok((min_fps_x10, max_p99_us))
}

/// Evaluates benchmark JSON bytes against `thresholds`, returning the
/// deterministic [`FleetBenchGateReport`] on pass or naming every failing
/// `(board, widthxheight)` violation.
pub fn evaluate_fleet_bench_json(
    raw_json: &[u8],
    bench_sha256: &str,
    thresholds: &BenchThresholds,
) -> Result<FleetBenchGateReport, String> {
    let doc: RawBenchDoc =
        serde_json::from_slice(raw_json).map_err(|e| format!("parsing benchmark JSON: {e}"))?;
    let raw_rows = match doc {
        RawBenchDoc::Table { rows } | RawBenchDoc::List(rows) => rows,
    };
    if raw_rows.is_empty() {
        return Err("benchmark JSON contains no rows".into());
    }

    let mut rows = Vec::with_capacity(raw_rows.len());
    let mut violations = Vec::new();

    for (idx, r) in raw_rows.into_iter().enumerate() {
        let board = r.board.trim().to_string();
        if board.is_empty() {
            return Err(format!(
                "benchmark row[{idx}] has empty `board`/`device_id`"
            ));
        }
        if r.width == 0 || r.height == 0 {
            return Err(format!(
                "benchmark row `{board}` has invalid resolution {}x{}",
                r.width, r.height
            ));
        }
        let fps_x10 = match (r.fps_x10, r.fps) {
            (Some(x10), _) => x10,
            (None, Some(f)) => fps_to_x10(f, &board)?,
            (None, None) => {
                return Err(format!(
                    "benchmark row `{board}` ({}x{}) is missing `fps` / `fps_x10`",
                    r.width, r.height
                ));
            }
        };

        let (min_fps_x10, max_p99_us) =
            effective_thresholds(&board, r.width, r.height, thresholds)?;
        let mut row_ok = true;
        if let Some(req_fps_x10) = min_fps_x10
            && fps_x10 < req_fps_x10
        {
            row_ok = false;
            violations.push(format!(
                "`{board}` ({}x{}): fps {:.1} < min_fps {:.1}",
                r.width,
                r.height,
                f64::from(fps_x10) / 10.0,
                f64::from(req_fps_x10) / 10.0
            ));
        }
        if let Some(cap_p99) = max_p99_us
            && r.p99_us > cap_p99
        {
            row_ok = false;
            violations.push(format!(
                "`{board}` ({}x{}): p99_us {} > max_p99_us {}",
                r.width, r.height, r.p99_us, cap_p99
            ));
        }

        rows.push(BenchGateRow {
            board,
            width: r.width,
            height: r.height,
            fourcc: r.fourcc.filter(|s| !s.is_empty()),
            samples: r.samples,
            fps_x10,
            avg_us: r.avg_us,
            p50_us: r.p50_us,
            p90_us: r.p90_us,
            p99_us: r.p99_us,
            max_us: r.max_us,
            sram_headroom_kb: r.sram_headroom_kb,
            psram_headroom_kb: r.psram_headroom_kb,
            peak_chip_temp_c_x10: r.peak_chip_temp_c_x10,
            min_fps_x10,
            max_p99_us,
            passed: row_ok,
        });
    }

    rows.sort_by(|a, b| {
        a.board
            .cmp(&b.board)
            .then_with(|| a.width.cmp(&b.width))
            .then_with(|| a.height.cmp(&b.height))
            .then_with(|| a.fourcc.cmp(&b.fourcc))
    });

    if !violations.is_empty() {
        return Err(format!(
            "fleet benchmark gate failed ({} violation(s)): {}",
            violations.len(),
            violations.join("; ")
        ));
    }

    Ok(FleetBenchGateReport {
        format: FLEET_BENCH_FORMAT.into(),
        version: FLEET_BENCH_VERSION,
        bench_sha256: bench_sha256.to_string(),
        passed: true,
        row_count: rows.len(),
        rows,
    })
}

fn fmt_ms(us: u64) -> String {
    format!("{:.2}", (us as f64) / 1000.0)
}

fn fmt_fps_x10(x10: u32) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

/// Renders a [`FleetBenchGateReport`] as a deterministic PR-ready Markdown table
/// (avg / p50 / p90 / p99 / max latency — never `min`).
pub fn render_fleet_bench_markdown(report: &FleetBenchGateReport) -> String {
    let mut out = String::new();
    out.push_str("# Fleet Performance Benchmark Gate\n\n");
    let _ = writeln!(out, "- Input: `{}`", short_sha(&report.bench_sha256));
    let _ = writeln!(
        out,
        "- Status: {} ({} row(s))\n",
        if report.passed { "PASS" } else { "FAIL" },
        report.row_count
    );
    out.push_str(
        "| Board | Res | Format | FPS | Avg (ms) | P50 (ms) | P90 (ms) | P99 (ms) | Max (ms) | Min FPS | Max P99 (ms) | Status |\n",
    );
    out.push_str("|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---|\n");
    for r in &report.rows {
        let fmt = r.fourcc.as_deref().unwrap_or("-");
        let min_fps = r.min_fps_x10.map(fmt_fps_x10).unwrap_or_else(|| "-".into());
        let max_p99 = r.max_p99_us.map(fmt_ms).unwrap_or_else(|| "-".into());
        let status = if r.passed { "PASS" } else { "FAIL" };
        let _ = writeln!(
            out,
            "| {} | {}x{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.board,
            r.width,
            r.height,
            fmt,
            fmt_fps_x10(r.fps_x10),
            fmt_ms(r.avg_us),
            fmt_ms(r.p50_us),
            fmt_ms(r.p90_us),
            fmt_ms(r.p99_us),
            fmt_ms(r.max_us),
            min_fps,
            max_p99,
            status
        );
    }
    out
}

/// Evaluates a multi-MCU benchmark JSON artifact against per-board and
/// per-resolution `min_fps` and `max_p99_us` thresholds, emitting
/// `bench-gate.json` (`report`) and `bench-report.md` (`summary`).
#[node(
    id = "gaia.check.fleet-bench",
    inputs(store, bench, thresholds),
    outputs(report, summary)
)]
pub fn check_fleet_bench(
    store: &str,
    bench: Artifact,
    thresholds: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let bench_obj = bench
        .object
        .object_ref()
        .ok_or_else(|| fail("`bench` artifact is not in the store".into()))?;
    let parsed_thresholds = parse_bench_thresholds(thresholds).map_err(fail)?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("thresholds", thresholds.trim())
        .input("bench", bench_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let raw = std::fs::read(store.path(&bench_obj))
                .map_err(|e| fail(format!("reading bench JSON: {e}")))?;
            let report =
                evaluate_fleet_bench_json(&raw, &bench_obj.digest.hex(), &parsed_thresholds)
                    .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing bench gate report: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            let md = render_fleet_bench_markdown(&report);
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

    const DAEDALUS_BENCH_JSON: &str = r#"{
  "rows": [
    {
      "device_id": "board-hd",
      "width": 1920,
      "height": 1080,
      "fourcc": "RAW8",
      "samples": 120,
      "fps_x10": 312,
      "avg_us": 31800,
      "p50_us": 31500,
      "p90_us": 32400,
      "p99_us": 33100,
      "max_us": 34500,
      "sram_headroom_kb": 512,
      "psram_headroom_kb": 28672,
      "peak_chip_temp_c_x10": 510
    },
    {
      "device_id": "board-fast",
      "width": 640,
      "height": 480,
      "fourcc": "RAW8",
      "samples": 240,
      "fps_x10": 2415,
      "avg_us": 3900,
      "p50_us": 3850,
      "p90_us": 4000,
      "p99_us": 4100,
      "max_us": 4300,
      "sram_headroom_kb": 384,
      "psram_headroom_kb": 7168,
      "peak_chip_temp_c_x10": 465
    }
  ]
}"#;

    const SIMPLE_BENCH_JSON: &str = r#"[
  {
    "board": "node-alpha",
    "width": 320,
    "height": 240,
    "avg_us": 14000,
    "p50_us": 13800,
    "p90_us": 15000,
    "p99_us": 16200,
    "max_us": 18000,
    "fps": 62.5
  }
]"#;

    #[test]
    fn gates_daedalus_and_simple_bench_json_reproducibly_and_catches_violations() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let bench_file = work.path().join("fleet-bench.json");
        std::fs::write(&bench_file, DAEDALUS_BENCH_JSON).expect("write");
        let bench_a = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&bench_file).expect("put a").into(),
        };
        let bench_b = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_b.put_file(&bench_file).expect("put b").into(),
        };

        let rules = r#"{
  "default": { "min_fps": 25.0, "max_p99_us": 40000 },
  "rules": [
    { "board": "board-fast", "width": 640, "height": 480, "min_fps": 240.0, "max_p99_us": 4200 },
    { "board": "board-hd", "min_fps": 30.0, "max_p99_us": 34000 }
  ]
}"#;

        let (rep_a1, md_a1) =
            check_fleet_bench(&sa, bench_a.clone(), rules, &Ctx::new()).expect("pass a1");
        let (rep_a2, md_a2) =
            check_fleet_bench(&sa, bench_a.clone(), rules, &Ctx::new()).expect("pass a2");
        assert_eq!(rep_a1.object, rep_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (rep_b, md_b) = check_fleet_bench(&sb, bench_b, rules, &Ctx::new()).expect("pass b");
        assert_eq!(rep_a1.object, rep_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let json_text = std::fs::read_to_string(rep_a1.object.path_in(&store_a).expect("in store"))
            .expect("read");
        assert!(!json_text.contains("min_us"), "must never emit min_us");
        let parsed: FleetBenchGateReport = serde_json::from_str(&json_text).expect("json");
        assert_eq!(parsed.format, FLEET_BENCH_FORMAT);
        assert_eq!(parsed.version, FLEET_BENCH_VERSION);
        assert!(parsed.passed);
        assert_eq!(parsed.row_count, 2);
        // Sorted by board name: board-fast first, board-hd second.
        assert_eq!(parsed.rows[0].board, "board-fast");
        assert_eq!(parsed.rows[0].fps_x10, 2415);
        assert_eq!(parsed.rows[0].min_fps_x10, Some(2400));
        assert_eq!(parsed.rows[1].board, "board-hd");
        assert_eq!(parsed.rows[1].p99_us, 33100);

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Fleet Performance Benchmark Gate"), "{md}");
        assert!(
            md.contains("| board-fast | 640x480 | RAW8 | 241.5 | 3.90 | 3.85 | 4.00 | 4.10 | 4.30 | 240.0 | 4.20 | PASS |"),
            "{md}"
        );
        assert!(!md.contains(&work.path().display().to_string()));

        // Tighter thresholds catch both FPS and P99 violations at once.
        let tight = r#"[
  { "board": "board-fast", "width": 640, "height": 480, "min_fps": 250.0 },
  { "board": "board-hd", "max_p99_us": 30000 }
]"#;
        let err = check_fleet_bench(&sa, bench_a, tight, &Ctx::new())
            .expect_err("tight thresholds must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("`board-fast` (640x480): fps 241.5 < min_fps 250.0"),
            "{msg}"
        );
        assert!(
            msg.contains("`board-hd` (1920x1080): p99_us 33100 > max_p99_us 30000"),
            "{msg}"
        );

        // Simple flat record format works identically.
        let simple_file = work.path().join("simple.json");
        std::fs::write(&simple_file, SIMPLE_BENCH_JSON).expect("write simple");
        let simple_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&simple_file).expect("put simple").into(),
        };
        let (s_rep, _) = check_fleet_bench(
            &sa,
            simple_art,
            r#"{"default":{"min_fps":60.0,"max_p99_us":17000}}"#,
            &Ctx::new(),
        )
        .expect("simple format passes");
        let s_parsed: FleetBenchGateReport = serde_json::from_slice(
            &std::fs::read(s_rep.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(s_parsed.rows[0].board, "node-alpha");
        assert_eq!(s_parsed.rows[0].fps_x10, 625);

        let records = step_records(&logs_dir(&store_a));
        let first_two: Vec<bool> = records.iter().take(2).map(|r| r.made).collect();
        assert_eq!(first_two, [true, false]);
    }
}
