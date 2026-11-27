//! `gaia.report.hardware-proof`: pure-Rust, zero-unsafe, tamper-evident
//! hardware verification dossier (`hardware-proof.json` + `hardware-proof.md` +
//! standalone dark-mode `hardware-proof.html`, schema `gaia.hardware-proof` v1).
//!
//! Unites:
//! - a verified `gaia.flash-manifest` v1 (exact flashed image SHA-256,
//!   Castagnoli CRC-32C, flash offset, format, USB VID:PID),
//! - an optional verified `gaia.clip-bundle` v1 or `gaia.clip-bundle-verify` v1
//!   manifest (exact recorded vision clip SHA-256, CRC-32C, geometry, frames),
//! - an optional `gaia.elf-repro` v1 reproducibility report, and
//! - hardware Daedalus benchmark + anomaly telemetry (`gaia.bench-trend` v1,
//!   `gaia.fleet-bench-gate` v1, or raw bench/anomaly JSON — strictly recording
//!   `AVG`/`P50`/`P90`/`P99`/`MAX` and `FPS`, strictly omitting `min`, and
//!   enforcing zero dropped frames, zero underruns, and zero anomalies).
//!
//! Computes a canonical tamper-evident `dossier_sha256` over all sorted input
//! artifact SHA-256 digests and the evaluated verdict. Zero host paths, zero
//! timestamps, zero external assets, and byte-identical across fresh stores.

use crate::clip_bundle::{
    CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION, CLIP_VERIFY_FORMAT, CLIP_VERIFY_VERSION, ClipManifest,
    ClipVerifyReport, validate_frame_geometry,
};
use crate::flash_manifest::{
    FLASH_MANIFEST_FORMAT, FLASH_MANIFEST_VERSION, FlashManifest, UsbMatch,
};
use crate::release_html::escape_html;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.hardware-proof";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "hardware-proof.json";
const SUMMARY_FILE: &str = "hardware-proof.md";
const HTML_FILE: &str = "hardware-proof.html";

/// Schema identifier of [`HardwareProofReport`].
pub const HARDWARE_PROOF_FORMAT: &str = "gaia.hardware-proof";
/// Schema version of [`HardwareProofReport`].
pub const HARDWARE_PROOF_VERSION: u32 = 1;

const DARK_CSS: &str = r#":root{--bg:#0d1117;--card:#161b22;--border:#30363d;--text:#e6edf3;--muted:#8b949e;--pass:#2ea043;--fail:#f85149;--warn:#d29922;--accent:#58a6ff}
*{box-sizing:border-box}
body{margin:0;padding:24px;background:var(--bg);color:var(--text);font-family:ui-sans-serif,-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;line-height:1.5}
.wrap{max-width:1180px;margin:0 auto}
header{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px;border-bottom:1px solid var(--border);padding-bottom:16px;margin-bottom:20px}
h1{margin:0;font-size:1.55rem}
h2{margin:0 0 12px 0;font-size:1.12rem;color:var(--accent)}
.kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(170px,1fr));gap:12px;margin-bottom:20px}
.kpi,.card{background:var(--card);border:1px solid var(--border);border-radius:8px;padding:14px 16px}
.card{margin-bottom:18px;overflow-x:auto}
.kpi .lbl{font-size:.76rem;color:var(--muted);text-transform:uppercase;letter-spacing:.04em}
.kpi .val{font-size:1.25rem;font-weight:700;margin-top:4px}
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
.note{color:var(--muted);font-size:.84rem;margin:6px 0 0 0}
ul.viol{margin:6px 0 0 18px;padding:0;color:#ff7b72}
footer{margin-top:24px;color:var(--muted);font-size:.78rem;border-top:1px solid var(--border);padding-top:12px}
"#;

/// Flashed firmware image provenance record inside [`HardwareProofReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofFlashedImage {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    pub image_format: String,
    pub flash_offset_hex: String,
    pub image_path: String,
    pub size_bytes: u64,
    pub crc32c: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub usb_match: Vec<UsbMatch>,
}

/// Verified recorded camera/vision clip provenance inside [`HardwareProofReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofClip {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub fourcc: String,
    pub frame_count: u32,
    pub fps_x10: u32,
    pub frame_bytes: u64,
    pub total_bytes: u64,
    pub crc32c: String,
    pub sha256: String,
    pub manifest_sha256: String,
    pub verified_report: bool,
}

/// Deterministic build reproducibility provenance inside [`HardwareProofReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofRepro {
    pub mode: String,
    pub reproducible: bool,
    pub whole_file_identical: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_segments_identical: Option<bool>,
    pub first_sha256: String,
    pub second_sha256: String,
    pub total_sections: usize,
    pub identical_sections: usize,
    pub diff_sections: usize,
    pub ignored_diff_sections: usize,
    pub report_sha256: String,
}

/// One hardware benchmark observation row inside [`HardwareProofReport`]
/// (strictly omitting `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofBenchRow {
    pub board: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fourcc: Option<String>,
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
    pub dropped_frames: u64,
    pub underruns: u64,
    pub anomaly_count: u64,
    pub passed: bool,
}

/// Aggregated drop/underrun/anomaly summary inside [`HardwareProofReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofAnomalies {
    pub total_dropped_frames: u64,
    pub total_underruns: u64,
    pub total_anomalies: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<String>,
    pub zero_anomalies: bool,
}

/// Deterministic tamper-evident hardware verification dossier (`hardware-proof.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProofReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub passed: bool,
    pub dossier_sha256: String,
    pub input_digests: BTreeMap<String, String>,
    pub flash_manifest_product: String,
    pub flashed_images: Vec<HardwareProofFlashedImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<HardwareProofClip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_repro: Option<HardwareProofRepro>,
    pub bench_format: String,
    pub bench_rows: Vec<HardwareProofBenchRow>,
    pub anomalies: HardwareProofAnomalies,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Raw inputs for [`assemble_hardware_proof`].
#[derive(Debug)]
pub struct HardwareProofRawInputs<'a> {
    pub product: &'a str,
    pub flash_manifest_bytes: &'a [u8],
    pub flash_manifest_sha256: &'a str,
    pub bench_report_bytes: &'a [u8],
    pub bench_report_sha256: &'a str,
    pub clip_manifest: Option<(&'a [u8], &'a str)>,
    pub elf_repro: Option<(&'a [u8], &'a str)>,
    pub anomaly_report: Option<(&'a [u8], &'a str)>,
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_fps_x10(x10: u32) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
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

fn read_u64_any(v: &Value, keys: &[&str]) -> u64 {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return n;
        }
    }
    0
}

fn extract_anomaly_list(v: &Value, msgs: &mut Vec<String>) -> u64 {
    if let Some(n) = v
        .get("anomaly_count")
        .or_else(|| v.get("anomalies_count"))
        .and_then(Value::as_u64)
    {
        if let Some(arr) = v.get("anomalies").and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    msgs.push(s.to_string());
                } else {
                    msgs.push(item.to_string());
                }
            }
            return n.max(arr.len() as u64);
        }
        return n;
    }
    if let Some(arr) = v.get("anomalies").and_then(Value::as_array) {
        for item in arr {
            if let Some(s) = item.as_str() {
                msgs.push(s.to_string());
            } else {
                msgs.push(item.to_string());
            }
        }
        return arr.len() as u64;
    }
    if let Some(n) = v.get("anomalies").and_then(Value::as_u64) {
        return n;
    }
    0
}

fn parse_clip_input(
    bytes: &[u8],
    sha: &str,
    violations: &mut Vec<String>,
) -> Result<HardwareProofClip, String> {
    let val: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing clip_manifest: {e}"))?;
    let fmt = val.get("format").and_then(Value::as_str).unwrap_or("");
    if fmt == CLIP_BUNDLE_FORMAT {
        let man: ClipManifest =
            serde_json::from_slice(bytes).map_err(|e| format!("parsing clip-manifest: {e}"))?;
        if man.version != CLIP_BUNDLE_VERSION {
            return Err(format!(
                "clip_manifest has version {}, expected {CLIP_BUNDLE_VERSION}",
                man.version
            ));
        }
        if man.frame_count == 0 || man.frames.len() != man.frame_count as usize {
            return Err(format!(
                "clip_manifest declares {} frame(s), but lists {}",
                man.frame_count,
                man.frames.len()
            ));
        }
        validate_frame_geometry(&man.fourcc, man.width, man.height, man.frame_bytes)?;
        let expected_total = man.frame_bytes.saturating_mul(u64::from(man.frame_count));
        if man.total_bytes != expected_total {
            return Err(format!(
                "clip_manifest total_bytes={} does not match frame_bytes * frame_count ({expected_total})",
                man.total_bytes
            ));
        }
        Ok(HardwareProofClip {
            name: man.name,
            width: man.width,
            height: man.height,
            fourcc: man.fourcc,
            frame_count: man.frame_count,
            fps_x10: man.fps_x10,
            frame_bytes: man.frame_bytes,
            total_bytes: man.total_bytes,
            crc32c: man.crc32c,
            sha256: man.sha256,
            manifest_sha256: sha.to_string(),
            verified_report: false,
        })
    } else if fmt == CLIP_VERIFY_FORMAT {
        let rep: ClipVerifyReport = serde_json::from_slice(bytes)
            .map_err(|e| format!("parsing clip-verify report: {e}"))?;
        if rep.version != CLIP_VERIFY_VERSION {
            return Err(format!(
                "clip_manifest verify report has version {}, expected {CLIP_VERIFY_VERSION}",
                rep.version
            ));
        }
        if !rep.verified {
            violations.push(format!(
                "clip-bundle verification report `{}` is marked verified=false",
                rep.name
            ));
        }
        Ok(HardwareProofClip {
            name: rep.name,
            width: rep.width,
            height: rep.height,
            fourcc: rep.fourcc,
            frame_count: rep.frame_count,
            fps_x10: rep.fps_x10,
            frame_bytes: rep.frame_bytes,
            total_bytes: rep.total_bytes,
            crc32c: rep.crc32c,
            sha256: rep.sha256,
            manifest_sha256: rep.manifest_sha256,
            verified_report: true,
        })
    } else {
        Err(format!(
            "unsupported clip_manifest format `{fmt}` (expected `{CLIP_BUNDLE_FORMAT}` or `{CLIP_VERIFY_FORMAT}`)"
        ))
    }
}

fn parse_repro_input(
    bytes: &[u8],
    sha: &str,
    violations: &mut Vec<String>,
) -> Result<HardwareProofRepro, String> {
    let val: Value =
        serde_json::from_slice(bytes).map_err(|e| format!("parsing elf_repro: {e}"))?;
    if val.get("format").and_then(Value::as_str) != Some("gaia.elf-repro")
        || val.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err("elf_repro must be `gaia.elf-repro` v1".into());
    }
    let reproducible = val
        .get("reproducible")
        .and_then(Value::as_bool)
        .ok_or_else(|| "elf_repro missing boolean `reproducible`".to_string())?;
    let diff_sections = val
        .get("diff_sections")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    if !reproducible {
        violations.push(format!(
            "ELF reproducibility failed ({diff_sections} differing section(s))"
        ));
    }
    Ok(HardwareProofRepro {
        mode: val
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("elf")
            .to_string(),
        reproducible,
        whole_file_identical: val
            .get("whole_file_identical")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        load_segments_identical: val.get("load_segments_identical").and_then(Value::as_bool),
        first_sha256: val
            .get("first_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        second_sha256: val
            .get("second_sha256")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        total_sections: val
            .get("total_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        identical_sections: val
            .get("identical_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        diff_sections,
        ignored_diff_sections: val
            .get("ignored_diff_sections")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize,
        report_sha256: sha.to_string(),
    })
}

fn parse_bench_row(
    obj: &Value,
    default_board: Option<&str>,
    anomaly_msgs: &mut Vec<String>,
) -> HardwareProofBenchRow {
    let board = obj
        .get("board")
        .or_else(|| obj.get("device_id"))
        .and_then(Value::as_str)
        .or(default_board)
        .unwrap_or("target")
        .to_string();
    let dropped_frames = read_u64_any(obj, &["dropped_frames", "drops", "frame_drops"]);
    let underruns = read_u64_any(obj, &["underruns", "buffer_underruns", "dma_underruns"]);
    let anomaly_count = extract_anomaly_list(obj, anomaly_msgs);
    let base_passed = obj.get("passed").and_then(Value::as_bool).unwrap_or(true);
    let passed = base_passed && dropped_frames == 0 && underruns == 0 && anomaly_count == 0;
    HardwareProofBenchRow {
        board,
        width: obj.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
        height: obj.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
        fourcc: obj.get("fourcc").and_then(Value::as_str).map(String::from),
        fps_x10: read_fps_x10(obj),
        avg_us: obj.get("avg_us").and_then(Value::as_u64).unwrap_or(0),
        p50_us: obj.get("p50_us").and_then(Value::as_u64).unwrap_or(0),
        p90_us: obj.get("p90_us").and_then(Value::as_u64).unwrap_or(0),
        p99_us: obj.get("p99_us").and_then(Value::as_u64).unwrap_or(0),
        max_us: obj.get("max_us").and_then(Value::as_u64).unwrap_or(0),
        sram_headroom_kb: obj
            .get("sram_headroom_kb")
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        psram_headroom_kb: obj
            .get("psram_headroom_kb")
            .and_then(Value::as_u64)
            .map(|v| v as u32),
        peak_chip_temp_c_x10: obj
            .get("peak_chip_temp_c_x10")
            .and_then(Value::as_i64)
            .map(|v| v as i16),
        dropped_frames,
        underruns,
        anomaly_count,
        passed,
    }
}

/// Assembles a deterministic, tamper-evident [`HardwareProofReport`].
pub fn assemble_hardware_proof(
    inputs: &HardwareProofRawInputs<'_>,
) -> Result<HardwareProofReport, String> {
    let product = inputs.product.trim();
    if product.is_empty() {
        return Err("`product` must not be empty".into());
    }

    let fm: FlashManifest = serde_json::from_slice(inputs.flash_manifest_bytes)
        .map_err(|e| format!("parsing flash_manifest: {e}"))?;
    if fm.format != FLASH_MANIFEST_FORMAT || fm.version != FLASH_MANIFEST_VERSION {
        return Err(format!(
            "flash_manifest has format `{}` version {}, expected `{FLASH_MANIFEST_FORMAT}` version {FLASH_MANIFEST_VERSION}",
            fm.format, fm.version
        ));
    }
    if fm.images.is_empty() {
        return Err("flash_manifest contains no flashed images".into());
    }

    let mut flashed_images: Vec<HardwareProofFlashedImage> = fm
        .images
        .iter()
        .map(|e| HardwareProofFlashedImage {
            name: e.name.clone(),
            chip: e.chip.clone(),
            image_format: e.image_format.clone(),
            flash_offset_hex: e.flash_offset_hex.clone(),
            image_path: e.image_path.clone(),
            size_bytes: e.size_bytes,
            crc32c: e.crc32c.clone(),
            sha256: e.sha256.clone(),
            usb_match: e.usb_match.clone(),
        })
        .collect();
    flashed_images.sort_by(|a, b| a.name.cmp(&b.name));

    let mut input_digests = BTreeMap::new();
    input_digests.insert("flash_manifest".into(), inputs.flash_manifest_sha256.into());
    input_digests.insert("bench_report".into(), inputs.bench_report_sha256.into());

    let mut violations = Vec::new();

    let clip = match inputs.clip_manifest {
        Some((bytes, sha)) => {
            input_digests.insert("clip_manifest".into(), sha.into());
            Some(parse_clip_input(bytes, sha, &mut violations)?)
        }
        None => None,
    };

    let elf_repro = match inputs.elf_repro {
        Some((bytes, sha)) => {
            input_digests.insert("elf_repro".into(), sha.into());
            Some(parse_repro_input(bytes, sha, &mut violations)?)
        }
        None => None,
    };

    let bench_val: Value = serde_json::from_slice(inputs.bench_report_bytes)
        .map_err(|e| format!("parsing bench_report: {e}"))?;
    let bench_format = bench_val
        .get("format")
        .and_then(Value::as_str)
        .unwrap_or("raw-bench")
        .to_string();

    let mut anomaly_msgs: Vec<String> = Vec::new();
    let mut bench_rows: Vec<HardwareProofBenchRow> = Vec::new();
    let mut top_drops = 0u64;
    let mut top_underruns = 0u64;
    let mut top_anomalies = 0u64;

    if bench_format == "gaia.bench-trend" {
        if let Some(series) = bench_val.get("series").and_then(Value::as_array) {
            for s in series {
                let board = s.get("board").and_then(Value::as_str).unwrap_or("target");
                let latest = s
                    .get("samples")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.last());
                let mut row = if let Some(lat) = latest {
                    parse_bench_row(lat, Some(board), &mut anomaly_msgs)
                } else {
                    parse_bench_row(s, Some(board), &mut anomaly_msgs)
                };
                if row.width == 0 {
                    row.width = s.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
                }
                if row.height == 0 {
                    row.height = s.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
                }
                if row.fourcc.is_none() {
                    row.fourcc = s.get("fourcc").and_then(Value::as_str).map(String::from);
                }
                if row.fps_x10 == 0 {
                    row.fps_x10 =
                        s.get("latest_fps_x10").and_then(Value::as_u64).unwrap_or(0) as u32;
                }
                if s.get("passed").and_then(Value::as_bool) == Some(false) {
                    row.passed = false;
                }
                bench_rows.push(row);
            }
        }
        if bench_val.get("passed").and_then(Value::as_bool) == Some(false) {
            violations.push("bench_report `gaia.bench-trend` is marked passed=false".into());
        }
        top_drops = read_u64_any(&bench_val, &["dropped_frames", "drops", "frame_drops"]);
        top_underruns = read_u64_any(
            &bench_val,
            &["underruns", "buffer_underruns", "dma_underruns"],
        );
        top_anomalies = extract_anomaly_list(&bench_val, &mut anomaly_msgs);
    } else if let Some(rows) = bench_val.get("rows").and_then(Value::as_array) {
        for r in rows {
            bench_rows.push(parse_bench_row(r, None, &mut anomaly_msgs));
        }
        if bench_val.get("passed").and_then(Value::as_bool) == Some(false) {
            violations.push(format!(
                "bench_report `{bench_format}` is marked passed=false"
            ));
        }
        top_drops = read_u64_any(&bench_val, &["dropped_frames", "drops", "frame_drops"]);
        top_underruns = read_u64_any(
            &bench_val,
            &["underruns", "buffer_underruns", "dma_underruns"],
        );
        top_anomalies = extract_anomaly_list(&bench_val, &mut anomaly_msgs);
    } else if let Some(arr) = bench_val.as_array() {
        for r in arr {
            bench_rows.push(parse_bench_row(r, None, &mut anomaly_msgs));
        }
    } else if bench_val.is_object() {
        bench_rows.push(parse_bench_row(&bench_val, None, &mut anomaly_msgs));
    } else {
        return Err("bench_report must be a JSON object or array".into());
    }

    if bench_rows.is_empty() {
        return Err("bench_report contains no benchmark rows".into());
    }

    bench_rows.sort_by(|a, b| {
        (&a.board, a.width, a.height, &a.fourcc).cmp(&(&b.board, b.width, b.height, &b.fourcc))
    });

    let mut sep_drops = 0u64;
    let mut sep_underruns = 0u64;
    let mut sep_anomalies = 0u64;
    if let Some((bytes, sha)) = inputs.anomaly_report {
        input_digests.insert("anomaly_report".into(), sha.into());
        let aval: Value =
            serde_json::from_slice(bytes).map_err(|e| format!("parsing anomaly_report: {e}"))?;
        sep_drops = read_u64_any(&aval, &["dropped_frames", "drops", "frame_drops"]);
        sep_underruns = read_u64_any(&aval, &["underruns", "buffer_underruns", "dma_underruns"]);
        sep_anomalies = extract_anomaly_list(&aval, &mut anomaly_msgs);
        if aval.get("passed").and_then(Value::as_bool) == Some(false) {
            violations.push("anomaly_report is marked passed=false".into());
        }
    }

    let row_drops: u64 = bench_rows
        .iter()
        .map(|r| r.dropped_frames)
        .fold(0u64, u64::saturating_add);
    let row_underruns: u64 = bench_rows
        .iter()
        .map(|r| r.underruns)
        .fold(0u64, u64::saturating_add);
    let row_anomalies: u64 = bench_rows
        .iter()
        .map(|r| r.anomaly_count)
        .fold(0u64, u64::saturating_add);

    let total_dropped_frames = row_drops
        .saturating_add(top_drops)
        .saturating_add(sep_drops);
    let total_underruns = row_underruns
        .saturating_add(top_underruns)
        .saturating_add(sep_underruns);
    let total_anomalies = row_anomalies
        .saturating_add(top_anomalies)
        .saturating_add(sep_anomalies);
    let zero_anomalies = total_dropped_frames == 0 && total_underruns == 0 && total_anomalies == 0;

    if total_dropped_frames > 0 {
        violations.push(format!(
            "dropped_frames = {total_dropped_frames} (expected 0)"
        ));
    }
    if total_underruns > 0 {
        violations.push(format!("underruns = {total_underruns} (expected 0)"));
    }
    if total_anomalies > 0 {
        violations.push(format!("anomalies = {total_anomalies} (expected 0)"));
    }
    for r in &bench_rows {
        if !r.passed {
            violations.push(format!(
                "bench row `{}` ({}x{}) did not pass",
                r.board, r.width, r.height
            ));
        }
    }

    let passed = violations.is_empty();

    // Tamper-evident canonical dossier SHA-256 over sorted input digests + product + verdict.
    let mut canon = String::new();
    let _ = writeln!(canon, "{HARDWARE_PROOF_FORMAT}:{HARDWARE_PROOF_VERSION}");
    let _ = writeln!(canon, "product={product}");
    let _ = writeln!(canon, "passed={passed}");
    for (k, v) in &input_digests {
        let _ = writeln!(canon, "input.{k}={v}");
    }
    let dossier_sha256 = Digest::of_bytes(canon.as_bytes()).hex();

    Ok(HardwareProofReport {
        format: HARDWARE_PROOF_FORMAT.into(),
        version: HARDWARE_PROOF_VERSION,
        product: product.to_string(),
        passed,
        dossier_sha256,
        input_digests,
        flash_manifest_product: fm.product,
        flashed_images,
        clip,
        elf_repro,
        bench_format,
        bench_rows,
        anomalies: HardwareProofAnomalies {
            total_dropped_frames,
            total_underruns,
            total_anomalies,
            messages: anomaly_msgs,
            zero_anomalies,
        },
        violations,
    })
}

/// Renders [`HardwareProofReport`] as a deterministic Markdown dossier
/// (strictly omitting `min`).
pub fn render_hardware_proof_markdown(report: &HardwareProofReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Hardware Verification Proof Dossier: `{}`\n",
        report.product
    );
    let _ = writeln!(
        out,
        "- **Verdict:** **{verdict}** | **Dossier SHA-256:** `{}`",
        report.dossier_sha256
    );
    let _ = writeln!(
        out,
        "- **Zero Drops/Underruns/Anomalies:** {} (drops={}, underruns={}, anomalies={})",
        if report.anomalies.zero_anomalies {
            "PASS"
        } else {
            "FAIL"
        },
        report.anomalies.total_dropped_frames,
        report.anomalies.total_underruns,
        report.anomalies.total_anomalies
    );
    if let Some(repro) = &report.elf_repro {
        let _ = writeln!(
            out,
            "- **Build Reproducibility (`gaia.elf-repro`):** {} ({}/{} sections identical, {} diff, {} ignored)",
            if repro.reproducible { "PASS" } else { "FAIL" },
            repro.identical_sections,
            repro.total_sections,
            repro.diff_sections,
            repro.ignored_diff_sections
        );
    }
    if let Some(clip) = &report.clip {
        let _ = writeln!(
            out,
            "- **Verified Clip Fixture:** `{}` ({}x{} {}, {} frames @ {} fps, CRC-32C `{}`, SHA-256 `{}`)",
            clip.name,
            clip.width,
            clip.height,
            clip.fourcc,
            clip.frame_count,
            fmt_fps_x10(clip.fps_x10),
            clip.crc32c,
            short_sha(&clip.sha256)
        );
    }
    out.push('\n');

    out.push_str("## Flashed Firmware Provenance (`gaia.flash-manifest` v1)\n\n");
    out.push_str(
        "| Image | Chip | Format | Offset | Size (B) | CRC-32C | SHA-256 | USB VID:PID |\n",
    );
    out.push_str("| --- | --- | --- | --- | ---: | --- | --- | --- |\n");
    for img in &report.flashed_images {
        let usb = if img.usb_match.is_empty() {
            "-".to_string()
        } else {
            img.usb_match
                .iter()
                .map(|u| format!("{}:{}", u.vid, u.pid))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | `{}` | `{}` | {} | `{}` | `{}` | `{}` |",
            img.name,
            img.chip.as_deref().unwrap_or("-"),
            img.image_format,
            img.flash_offset_hex,
            img.size_bytes,
            img.crc32c,
            short_sha(&img.sha256),
            usb
        );
    }

    out.push_str("\n## Hardware Benchmark & Anomaly Telemetry (AVG / P50 / P90 / P99 / MAX)\n\n");
    out.push_str("| Board | Resolution | FOURCC | FPS | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | Drops | Underruns | Anomalies | Status |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n");
    for r in &report.bench_rows {
        let _ = writeln!(
            out,
            "| `{}` | {}x{} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            r.board,
            r.width,
            r.height,
            r.fourcc.as_deref().unwrap_or("-"),
            fmt_fps_x10(r.fps_x10),
            r.avg_us,
            r.p50_us,
            r.p90_us,
            r.p99_us,
            r.max_us,
            r.dropped_frames,
            r.underruns,
            r.anomaly_count,
            if r.passed { "PASS" } else { "FAIL" }
        );
    }

    out.push_str("\n## Input Artifact Digests\n\n");
    out.push_str("| Input | SHA-256 |\n| --- | --- |\n");
    for (k, v) in &report.input_digests {
        let _ = writeln!(out, "| `{k}` | `{v}` |");
    }

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }

    out
}

/// Renders [`HardwareProofReport`] as a zero-dependency, self-contained
/// dark-mode HTML dossier (`hardware-proof.html`, strictly omitting `min`).
pub fn render_hardware_proof_html(report: &HardwareProofReport) -> String {
    let mut out = String::with_capacity(6144);
    let prod = escape_html(&report.product);
    let (v_cls, v_txt) = if report.passed {
        ("pass", "HARDWARE PROOF: PASS")
    } else {
        ("fail", "HARDWARE PROOF: FAIL")
    };

    let _ = writeln!(out, "<!DOCTYPE html>\n<html lang=\"en\">\n<head>");
    let _ = writeln!(out, "<meta charset=\"utf-8\">");
    let _ = writeln!(
        out,
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
    );
    let _ = writeln!(out, "<title>Gaia Hardware Proof: {prod}</title>");
    let _ = writeln!(
        out,
        "<style>\n{DARK_CSS}</style>\n</head>\n<body>\n<div class=\"wrap\">"
    );

    let _ = write!(
        out,
        "<header><div><h1>Gaia Hardware Proof Dossier: <code>{prod}</code></h1>"
    );
    let _ = write!(
        out,
        "<p class=\"note\">Dossier SHA-256: <code>{}</code></p></div><div>",
        escape_html(&report.dossier_sha256)
    );
    let _ = write!(out, "<span class=\"pill {v_cls}\">{v_txt}</span> ");
    if report.anomalies.zero_anomalies {
        out.push_str("<span class=\"pill pass\">ZERO ANOMALIES</span> ");
    } else {
        out.push_str("<span class=\"pill fail\">ANOMALIES DETECTED</span> ");
    }
    if let Some(repro) = &report.elf_repro {
        if repro.reproducible {
            out.push_str("<span class=\"pill pass\">REPRO: PASS</span> ");
        } else {
            out.push_str("<span class=\"pill fail\">REPRO: FAIL</span> ");
        }
    }
    if let Some(clip) = &report.clip {
        let _ = write!(
            out,
            "<span class=\"pill info\">CLIP: {} ({}x{} {}, {}f)</span>",
            escape_html(&clip.name),
            clip.width,
            clip.height,
            escape_html(&clip.fourcc),
            clip.frame_count
        );
    }
    out.push_str("</div></header>\n");

    // KPIs
    out.push_str("<section class=\"kpis\">\n");
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Flashed Images</div><div class=\"val\">{}</div></div>",
        report.flashed_images.len()
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Bench Observations</div><div class=\"val\">{}</div></div>",
        report.bench_rows.len()
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Dropped Frames</div><div class=\"val\">{}</div></div>",
        report.anomalies.total_dropped_frames
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Underruns</div><div class=\"val\">{}</div></div>",
        report.anomalies.total_underruns
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Anomalies</div><div class=\"val\">{}</div></div>",
        report.anomalies.total_anomalies
    );
    out.push_str("</section>\n");

    if !report.violations.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>Violations</h2>\n<ul class=\"viol\">\n");
        for v in &report.violations {
            let _ = writeln!(out, "<li>{}</li>", escape_html(v));
        }
        out.push_str("</ul>\n</section>\n");
    }

    // Flashed Images
    out.push_str("<section class=\"card\">\n<h2>Flashed Firmware Provenance (<code>gaia.flash-manifest</code> v1)</h2>\n");
    out.push_str("<table><thead><tr><th>Image</th><th>Chip</th><th>Format</th><th>Offset</th><th class=\"num\">Size (B)</th><th>CRC-32C</th><th>SHA-256</th><th>USB VID:PID</th></tr></thead><tbody>\n");
    for img in &report.flashed_images {
        let usb = if img.usb_match.is_empty() {
            "-".to_string()
        } else {
            img.usb_match
                .iter()
                .map(|u| format!("{}:{}", u.vid, u.pid))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(&img.name),
            escape_html(img.chip.as_deref().unwrap_or("-")),
            escape_html(&img.image_format),
            escape_html(&img.flash_offset_hex),
            img.size_bytes,
            escape_html(&img.crc32c),
            escape_html(short_sha(&img.sha256)),
            escape_html(&usb)
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    // Optional Clip Fixture
    if let Some(clip) = &report.clip {
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Verified Vision Clip Fixture: <code>{}</code></h2>",
            escape_html(&clip.name)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Geometry: <code>{}x{}</code> <code>{}</code> | Frames: {} @ {} fps ({} B/frame, {} B total) | Clip CRC-32C: <code>{}</code> | Clip SHA-256: <code>{}</code> | Manifest SHA-256: <code>{}</code></p>\n</section>",
            clip.width,
            clip.height,
            escape_html(&clip.fourcc),
            clip.frame_count,
            fmt_fps_x10(clip.fps_x10),
            clip.frame_bytes,
            clip.total_bytes,
            escape_html(&clip.crc32c),
            escape_html(short_sha(&clip.sha256)),
            escape_html(short_sha(&clip.manifest_sha256))
        );
    }

    // Optional ELF Repro
    if let Some(repro) = &report.elf_repro {
        let (rcls, rtxt) = if repro.reproducible {
            ("pass", "REPRODUCIBLE")
        } else {
            ("fail", "DRIFT DETECTED")
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Build Reproducibility (<code>gaia.elf-repro</code> v1) <span class=\"pill {rcls}\">{rtxt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Mode: <code>{}</code> | First: <code>{}</code> | Second: <code>{}</code> | Whole-file: <code>{}</code> | Sections: {}/{} identical, {} diff, {} ignored</p>\n</section>",
            escape_html(&repro.mode),
            escape_html(short_sha(&repro.first_sha256)),
            escape_html(short_sha(&repro.second_sha256)),
            if repro.whole_file_identical {
                "yes"
            } else {
                "no"
            },
            repro.identical_sections,
            repro.total_sections,
            repro.diff_sections,
            repro.ignored_diff_sections
        );
    }

    // Hardware Bench & Anomaly Table (strictly omitting `min`!)
    out.push_str("<section class=\"card\">\n<h2>Hardware Benchmark &amp; Anomaly Telemetry (AVG / P50 / P90 / P99 / MAX)</h2>\n");
    out.push_str("<table><thead><tr><th>Board</th><th>Resolution</th><th>FOURCC</th><th class=\"num\">FPS</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">Drops</th><th class=\"num\">Underruns</th><th class=\"num\">Anomalies</th><th>Status</th></tr></thead><tbody>\n");
    for r in &report.bench_rows {
        let (cls, st) = if r.passed {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td>{}x{}</td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><span class=\"pill {cls}\">{st}</span></td></tr>",
            escape_html(&r.board),
            r.width,
            r.height,
            escape_html(r.fourcc.as_deref().unwrap_or("-")),
            fmt_fps_x10(r.fps_x10),
            r.avg_us,
            r.p50_us,
            r.p90_us,
            r.p99_us,
            r.max_us,
            r.dropped_frames,
            r.underruns,
            r.anomaly_count
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    // Input Digests
    out.push_str("<section class=\"card\">\n<h2>Tamper-Evident Input Artifact Digests</h2>\n");
    out.push_str("<table><thead><tr><th>Input</th><th>SHA-256</th></tr></thead><tbody>\n");
    for (k, v) in &report.input_digests {
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(k),
            escape_html(v)
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    out.push_str("<footer>Generated deterministically by <code>gaia.report.hardware-proof</code> — zero external assets, zero timestamps, zero host paths.</footer>\n");
    out.push_str("</div>\n</body>\n</html>\n");
    out
}

/// Emits a deterministic, tamper-evident hardware verification dossier
/// (`hardware-proof.json`, `hardware-proof.md`, and dark-mode
/// `hardware-proof.html`).
#[node(
    id = "gaia.report.hardware-proof",
    inputs(
        store,
        product,
        flash_manifest,
        bench_report,
        clip_manifest,
        elf_repro,
        anomaly_report,
        fail_on_violation
    ),
    outputs(report, summary, html)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_hardware_proof(
    store: &str,
    product: &str,
    flash_manifest: Artifact,
    bench_report: Artifact,
    clip_manifest: Option<&Artifact>,
    elf_repro: Option<&Artifact>,
    anomaly_report: Option<&Artifact>,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let product_trim = product.trim();
    if product_trim.is_empty() {
        return Err(fail("`product` must not be empty".into()));
    }

    let fm_obj = flash_manifest
        .object
        .object_ref()
        .ok_or_else(|| fail("`flash_manifest` artifact is not in the store".into()))?;
    let ben_obj = bench_report
        .object
        .object_ref()
        .ok_or_else(|| fail("`bench_report` artifact is not in the store".into()))?;
    let opt_obj =
        |label: &str, art: Option<&Artifact>| -> Result<Option<gaia_store::ObjectRef>, StepError> {
            match art {
                Some(a) => Ok(Some(a.object.object_ref().ok_or_else(|| {
                    fail(format!("`{label}` artifact is not in the store"))
                })?)),
                None => Ok(None),
            }
        };
    let clip_obj = opt_obj("clip_manifest", clip_manifest)?;
    let repro_obj = opt_obj("elf_repro", elf_repro)?;
    let anom_obj = opt_obj("anomaly_report", anomaly_report)?;

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product_trim)
        .config(
            "fail_on_violation",
            if fail_on_violation { "true" } else { "false" },
        )
        .input("flash_manifest", fm_obj.digest)
        .input("bench_report", ben_obj.digest);
    if let Some(o) = clip_obj {
        key = key.input("clip_manifest", o.digest);
    }
    if let Some(o) = repro_obj {
        key = key.input("elf_repro", o.digest);
    }
    if let Some(o) = anom_obj {
        key = key.input("anomaly_report", o.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("html", Path::new(HTML_FILE)),
        ],
        |work| {
            let fm_bytes = std::fs::read(store.path(&fm_obj))
                .map_err(|e| fail(format!("reading flash_manifest: {e}")))?;
            let ben_bytes = std::fs::read(store.path(&ben_obj))
                .map_err(|e| fail(format!("reading bench_report: {e}")))?;
            let clip_buf = match clip_obj {
                Some(o) => Some((
                    std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading clip_manifest: {e}")))?,
                    o.digest.hex(),
                )),
                None => None,
            };
            let repro_buf = match repro_obj {
                Some(o) => Some((
                    std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading elf_repro: {e}")))?,
                    o.digest.hex(),
                )),
                None => None,
            };
            let anom_buf = match anom_obj {
                Some(o) => Some((
                    std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading anomaly_report: {e}")))?,
                    o.digest.hex(),
                )),
                None => None,
            };

            let fm_sha = fm_obj.digest.hex();
            let ben_sha = ben_obj.digest.hex();
            let report = assemble_hardware_proof(&HardwareProofRawInputs {
                product: product_trim,
                flash_manifest_bytes: &fm_bytes,
                flash_manifest_sha256: &fm_sha,
                bench_report_bytes: &ben_bytes,
                bench_report_sha256: &ben_sha,
                clip_manifest: clip_buf.as_ref().map(|(b, s)| (b.as_slice(), s.as_str())),
                elf_repro: repro_buf.as_ref().map(|(b, s)| (b.as_slice(), s.as_str())),
                anomaly_report: anom_buf.as_ref().map(|(b, s)| (b.as_slice(), s.as_str())),
            })
            .map_err(fail)?;

            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "hardware verification proof failed ({} violation(s)):\n  - {}",
                    report.violations.len(),
                    report.violations.join("\n  - ")
                )));
            }

            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_hardware_proof_markdown(&report);
            let html = render_hardware_proof_html(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(HTML_FILE), html)
                .map_err(|e| fail(format!("writing {HTML_FILE}: {e}")))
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
            kind: ArtifactKind::parse("html"),
            object: made.outputs["html"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flash_manifest::{FlashImageEntry, FlashManifest};
    use serde_json::json;

    #[test]
    fn builds_reproducible_hardware_proof_omits_min_and_fails_closed_on_drops_or_anomalies() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let fm = FlashManifest {
            format: FLASH_MANIFEST_FORMAT.into(),
            version: FLASH_MANIFEST_VERSION,
            product: "bench-lab".into(),
            image_count: 1,
            images: vec![FlashImageEntry {
                name: "rv_node".into(),
                chip: Some("rv32-soc".into()),
                target_triple: Some("riscv32imac-unknown-none-elf".into()),
                image_path: "images/rv_node.bin".into(),
                image_format: "esp-merged".into(),
                flash_offset_hex: "0x0".into(),
                size_bytes: 16384,
                sha256: "aa".repeat(32),
                crc32c: "1234abcd".into(),
                flash_size: Some("4MB".into()),
                flash_mode: Some("dio".into()),
                flash_freq: Some("40m".into()),
                baud: Some(460800),
                usb_match: vec![UsbMatch {
                    vid: "0x303a".into(),
                    pid: "0x1001".into(),
                }],
            }],
        };
        let fm_path = work.path().join("flash-manifest.json");
        std::fs::write(&fm_path, serde_json::to_vec_pretty(&fm).expect("fm json")).expect("w fm");

        let bench_ok = json!({
            "format": "gaia.bench-trend",
            "version": 1,
            "passed": true,
            "series": [{
                "board": "rv_node",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "latest_fps_x10": 420,
                "passed": true,
                "samples": [{
                    "label": "v1",
                    "fps_x10": 420,
                    "avg_us": 23800,
                    "p50_us": 23500,
                    "p90_us": 24800,
                    "p99_us": 26100,
                    "max_us": 27200,
                    "dropped_frames": 0,
                    "underruns": 0
                }]
            }]
        });
        let bench_path = work.path().join("bench-ok.json");
        std::fs::write(
            &bench_path,
            serde_json::to_vec_pretty(&bench_ok).expect("bench json"),
        )
        .expect("w bench");

        let clip_ok = ClipVerifyReport {
            format: CLIP_VERIFY_FORMAT.into(),
            version: CLIP_VERIFY_VERSION,
            verified: true,
            name: "tags-r8".into(),
            width: 160,
            height: 120,
            fourcc: "R8".into(),
            frame_count: 2,
            fps_x10: 300,
            frame_bytes: 19200,
            total_bytes: 38400,
            sha256: "bb".repeat(32),
            crc32c: "deadbeef".into(),
            manifest_sha256: "cc".repeat(32),
        };
        let clip_path = work.path().join("clip-verify.json");
        std::fs::write(
            &clip_path,
            serde_json::to_vec_pretty(&clip_ok).expect("clip json"),
        )
        .expect("w clip");

        let repro_ok = json!({
            "format": "gaia.elf-repro",
            "version": 1,
            "mode": "elf32-le",
            "reproducible": true,
            "whole_file_identical": false,
            "load_segments_identical": true,
            "first_sha256": "11".repeat(32),
            "second_sha256": "22".repeat(32),
            "total_sections": 4,
            "identical_sections": 3,
            "diff_sections": 0,
            "ignored_diff_sections": 1
        });
        let repro_path = work.path().join("elf-repro.json");
        std::fs::write(
            &repro_path,
            serde_json::to_vec_pretty(&repro_ok).expect("repro json"),
        )
        .expect("w repro");

        let anom_ok = json!({
            "dropped_frames": 0,
            "underruns": 0,
            "anomalies": [],
            "passed": true
        });
        let anom_ok_path = work.path().join("anom-ok.json");
        std::fs::write(
            &anom_ok_path,
            serde_json::to_vec_pretty(&anom_ok).expect("anom json"),
        )
        .expect("w anom ok");

        let run = |store: &Store, sp: &str| {
            let fm_a = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&fm_path).expect("put fm").into(),
            };
            let ben_a = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&bench_path).expect("put ben").into(),
            };
            let clip_a = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&clip_path).expect("put clip").into(),
            };
            let repro_a = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&repro_path).expect("put repro").into(),
            };
            let anom_a = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&anom_ok_path).expect("put anom").into(),
            };
            report_hardware_proof(
                sp,
                "bench-lab-<script>",
                fm_a,
                ben_a,
                Some(&clip_a),
                Some(&repro_a),
                Some(&anom_a),
                true,
                &Ctx::new(),
            )
            .expect("proof pass")
        };

        let (j_a, m_a, h_a) = run(&store_a, &sa);
        let (j_b, m_b, h_b) = run(&store_b, &sb);
        assert_eq!(j_a.object, j_b.object);
        assert_eq!(m_a.object, m_b.object);
        assert_eq!(h_a.object, h_b.object);

        let parsed: HardwareProofReport = serde_json::from_slice(
            &std::fs::read(j_a.object.path_in(&store_a).expect("j")).expect("read j"),
        )
        .expect("parse proof");
        assert_eq!(parsed.format, HARDWARE_PROOF_FORMAT);
        assert_eq!(parsed.version, HARDWARE_PROOF_VERSION);
        assert!(parsed.passed);
        assert!(parsed.anomalies.zero_anomalies);
        assert_eq!(parsed.input_digests.len(), 5);
        assert_eq!(parsed.dossier_sha256.len(), 64);

        let md = std::fs::read_to_string(m_a.object.path_in(&store_a).expect("m")).expect("md");
        assert!(
            md.contains("AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us)"),
            "{md}"
        );
        assert!(!md.contains("MIN (us)"));
        assert!(!md.contains("min (us)"));

        let html = std::fs::read_to_string(h_a.object.path_in(&store_a).expect("h")).expect("h");
        assert!(html.contains("#0d1117"));
        assert!(html.contains("HARDWARE PROOF: PASS"));
        assert!(html.contains("ZERO ANOMALIES"));
        assert!(html.contains("REPRO: PASS"));
        assert!(html.contains("CLIP: tags-r8 (160x120 R8, 2f)"));
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        assert!(!html.contains("MIN (us)"));
        assert!(!html.contains("min (us)"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));

        // Fail-closed when underrun or anomaly occurs!
        let anom_bad = json!({
            "dropped_frames": 1,
            "underruns": 2,
            "anomalies": ["dma overflow"],
            "passed": false
        });
        let anom_bad_path = work.path().join("anom-bad.json");
        std::fs::write(
            &anom_bad_path,
            serde_json::to_vec_pretty(&anom_bad).expect("bad anom"),
        )
        .expect("w bad anom");
        let fm_a = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&fm_path).expect("put fm").into(),
        };
        let ben_a = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&bench_path).expect("put ben").into(),
        };
        let bad_a = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&anom_bad_path).expect("put bad").into(),
        };
        let err = report_hardware_proof(
            &sa,
            "bench-lab",
            fm_a,
            ben_a,
            None,
            None,
            Some(&bad_a),
            true,
            &Ctx::new(),
        )
        .expect_err("drops/underruns/anomalies must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("dropped_frames = 1"), "{msg}");
        assert!(msg.contains("underruns = 2"), "{msg}");
        assert!(msg.contains("anomalies = 1"), "{msg}");
    }
}
