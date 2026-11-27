//! `gaia.report.fleet-matrix`: pure-Rust, zero-unsafe, deterministic cross-target
//! firmware comparison matrix (`fleet-matrix.json` + `fleet-matrix.md`, schema
//! `gaia.fleet-matrix` v1).
//!
//! Unites in one single-glance fleet artifact:
//! - per-target identity (name, chip, target triple, arch/ISA, float ABI),
//! - flash/RAM section breakdown (`.text`, `.rodata`, `.data`, `.bss`) and
//!   per-crate `gaia.section-map` v1 attribution,
//! - per-target budget headroom (optional caps & `gaia.fleet-budget` v1 deltas),
//! - hardware `flash-manifest.json` & `ota-manifest.json` (with `OFW1`) status,
//! - release companion status (`sbom.json`, `clip-manifest.json`, `elf-repro.json`),
//! - multi-MCU benchmark metrics (`AVG`/`P50`/`P90`/`P99`/`MAX` and `FPS`,
//!   strictly omitting `min`).
//!
//! Zero host paths, zero timestamps, fan-in order independent, and byte-identical
//! across fresh stores.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::flash_manifest::{FLASH_MANIFEST_FILE, FlashManifest};
use crate::ota_manifest::{OTA_CATALOG_FILE, OtaCatalog};
use crate::release::{CLIP_MANIFEST_RELEASE_FILE, ELF_REPRO_RELEASE_FILE};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.fleet-matrix";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "fleet-matrix.json";
const SUMMARY_FILE: &str = "fleet-matrix.md";
const SECTION_MAP_FILE: &str = "section-map.json";

/// Schema identifier of [`FleetMatrixReport`].
pub const FLEET_MATRIX_FORMAT: &str = "gaia.fleet-matrix";
/// Schema version of [`FleetMatrixReport`].
pub const FLEET_MATRIX_VERSION: u32 = 1;

/// Per-target optional flash/RAM budget caps (`target_caps`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetBudgetCap {
    pub flash_cap_bytes: Option<u64>,
    pub ram_cap_bytes: Option<u64>,
}

/// Latest benchmark metrics for one `(target, width, height, fourcc)` entry
/// inside [`FleetMatrixTarget`] (strictly omitting `min`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMatrixBench {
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
    pub passed: bool,
}

/// One target row in [`FleetMatrixReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMatrixTarget {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isa: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_abi: Option<String>,
    pub elf_sha256: String,
    pub image_kind: String,
    pub image_size_bytes: u64,
    pub image_sha256: String,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub section_map_crate_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_crate: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_cap_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_used_pct_x10: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_cap_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_headroom_bytes: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_used_pct_x10: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_delta: Option<i64>,
    pub flash_manifest_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_offset_hex: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_format: Option<String>,
    pub ota_manifest_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ota_version: Option<String>,
    pub ota_ofw1_present: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub benchmarks: Vec<FleetMatrixBench>,
}

/// Deterministic cross-target firmware comparison matrix (`fleet-matrix.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMatrixReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub target_count: usize,
    pub total_text_bytes: u64,
    pub total_rodata_bytes: u64,
    pub total_data_bytes: u64,
    pub total_bss_bytes: u64,
    pub total_flash_bytes: u64,
    pub total_ram_bytes: u64,
    pub total_image_bytes: u64,
    pub flash_manifest_present: bool,
    pub ota_manifest_present: bool,
    pub sbom_present: bool,
    pub clip_manifest_present: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elf_repro_reproducible: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_budget_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bench_passed: Option<bool>,
    pub targets: Vec<FleetMatrixTarget>,
}

fn parse_byte_spec(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty byte cap".into());
    }
    let lower = s.to_ascii_lowercase();
    let (digits, mult) = if let Some(d) = lower.strip_suffix("mib") {
        (d, 1024u64 * 1024)
    } else if let Some(d) = lower.strip_suffix("kib") {
        (d, 1024u64)
    } else if let Some(d) = lower.strip_suffix('m') {
        (d, 1024u64 * 1024)
    } else if let Some(d) = lower.strip_suffix('k') {
        (d, 1024u64)
    } else {
        (lower.as_str(), 1u64)
    };
    let val: u64 = digits
        .trim()
        .parse()
        .map_err(|_| format!("invalid byte cap `{raw}`"))?;
    if val == 0 {
        return Err(format!("byte cap `{raw}` must be > 0"));
    }
    val.checked_mul(mult)
        .ok_or_else(|| format!("byte cap `{raw}` overflows u64"))
}

/// Parses optional per-target budget caps of the form
/// `target_a:flash=1048576,ram=524288; default:flash=2M,ram=512K`.
pub fn parse_target_caps(raw: &str) -> Result<BTreeMap<String, TargetBudgetCap>, String> {
    let mut caps: BTreeMap<String, TargetBudgetCap> = BTreeMap::new();
    for entry in raw.split([';', '\n']) {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name_raw, kv_list)) = entry.split_once(':') else {
            return Err(format!(
                "invalid target_caps entry `{entry}` (expected `<name>:flash=<bytes>,ram=<bytes>`)"
            ));
        };
        let name = name_raw.trim();
        if name.is_empty() {
            return Err(format!("empty target name in target_caps entry `{entry}`"));
        }
        let mut cap = TargetBudgetCap::default();
        let mut any = false;
        for kv in kv_list.split(',') {
            let kv = kv.trim();
            if kv.is_empty() {
                continue;
            }
            let Some((k, v)) = kv.split_once('=') else {
                return Err(format!(
                    "invalid key=value `{kv}` in target_caps entry `{entry}`"
                ));
            };
            match k.trim() {
                "flash" => {
                    cap.flash_cap_bytes = Some(parse_byte_spec(v)?);
                    any = true;
                }
                "ram" => {
                    cap.ram_cap_bytes = Some(parse_byte_spec(v)?);
                    any = true;
                }
                other => {
                    return Err(format!(
                        "unknown cap key `{other}` in target_caps entry `{entry}` (expected `flash` or `ram`)"
                    ));
                }
            }
        }
        if !any {
            return Err(format!(
                "target_caps entry `{entry}` must specify at least `flash=` or `ram=`"
            ));
        }
        caps.insert(name.to_string(), cap);
    }
    Ok(caps)
}

fn canonical_caps_key(caps: &BTreeMap<String, TargetBudgetCap>) -> String {
    let mut out = String::new();
    for (name, c) in caps {
        let _ = write!(out, "{name}:");
        if let Some(f) = c.flash_cap_bytes {
            let _ = write!(out, "flash={f},");
        }
        if let Some(r) = c.ram_cap_bytes {
            let _ = write!(out, "ram={r},");
        }
        out.push(';');
    }
    out
}

fn infer_float_abi(triple: Option<&str>) -> Option<String> {
    let t = triple?.to_ascii_lowercase();
    if t.contains("eabihf") {
        return Some("hard".into());
    }
    if t.contains("eabi") {
        return Some("soft".into());
    }
    if t.starts_with("riscv32") || t.starts_with("riscv64") {
        let arch = t.split('-').next().unwrap_or("");
        if arch.contains('f') || arch.contains('d') || arch.ends_with('g') || arch.contains("gc") {
            return Some("hard".into());
        }
        return Some("soft".into());
    }
    None
}

fn compute_headroom(used: u64, cap: Option<u64>) -> (Option<i64>, Option<u32>) {
    let Some(cap) = cap else {
        return (None, None);
    };
    let headroom = i128::from(cap) - i128::from(used);
    let headroom_i64 = headroom.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    let pct_x10 = if cap == 0 {
        0
    } else {
        let num = u128::from(used).saturating_mul(1000) + u128::from(cap) / 2;
        (num / u128::from(cap)).min(u128::from(u32::MAX)) as u32
    };
    (Some(headroom_i64), Some(pct_x10))
}

fn fmt_pct_x10(x10: u32) -> String {
    format!("{}.{}%", x10 / 10, x10 % 10)
}

fn fmt_fps_x10(x10: u32) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

#[derive(Debug, Default)]
struct BudgetOverlay {
    arch: Option<String>,
    isa: Option<String>,
    float_abi: Option<String>,
    flash_delta: Option<i64>,
    ram_delta: Option<i64>,
    top_crate: Option<String>,
}

#[derive(Debug, Default)]
struct SectionMapOverlay {
    arch: Option<String>,
    isa: Option<String>,
    float_abi: Option<String>,
    crate_count: usize,
    top_crate: Option<String>,
}

fn parse_budget_overlays(
    val: &Value,
) -> Result<(Option<bool>, BTreeMap<String, BudgetOverlay>), String> {
    if val.get("format").and_then(Value::as_str) != Some("gaia.fleet-budget")
        || val.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err("fleet_budget must be `gaia.fleet-budget` v1".into());
    }
    let passed = val.get("passed").and_then(Value::as_bool);
    let mut map = BTreeMap::new();
    if let Some(boards) = val.get("boards").and_then(Value::as_array) {
        for b in boards {
            let Some(name) = b.get("name").and_then(Value::as_str) else {
                continue;
            };
            let top_crate = b
                .get("crates")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("name"))
                .and_then(Value::as_str)
                .map(String::from);
            map.insert(
                name.to_string(),
                BudgetOverlay {
                    arch: b.get("arch").and_then(Value::as_str).map(String::from),
                    isa: b.get("isa").and_then(Value::as_str).map(String::from),
                    float_abi: b.get("float_abi").and_then(Value::as_str).map(String::from),
                    flash_delta: b.get("flash_delta").and_then(Value::as_i64),
                    ram_delta: b.get("ram_delta").and_then(Value::as_i64),
                    top_crate,
                },
            );
        }
    }
    Ok((passed, map))
}

fn parse_section_map_overlay(val: &Value) -> Result<(String, SectionMapOverlay), String> {
    if val.get("format").and_then(Value::as_str) != Some("gaia.section-map")
        || val.get("version").and_then(Value::as_u64) != Some(1)
    {
        return Err("section_map must be `gaia.section-map` v1".into());
    }
    let sha = val
        .get("elf_sha256")
        .and_then(Value::as_str)
        .ok_or_else(|| "section_map missing `elf_sha256`".to_string())?
        .to_string();
    let crates = val.get("crates").and_then(Value::as_array);
    let crate_count = val
        .get("crate_count")
        .and_then(Value::as_u64)
        .map(|v| v as usize)
        .or_else(|| crates.map(Vec::len))
        .unwrap_or(0);
    let top_crate = crates
        .and_then(|arr| arr.first())
        .and_then(|c| c.get("name"))
        .and_then(Value::as_str)
        .map(String::from);
    Ok((
        sha,
        SectionMapOverlay {
            arch: val.get("arch").and_then(Value::as_str).map(String::from),
            isa: val.get("isa").and_then(Value::as_str).map(String::from),
            float_abi: val
                .get("float_abi")
                .and_then(Value::as_str)
                .map(String::from),
            crate_count,
            top_crate,
        },
    ))
}

type BenchOverlayMap = BTreeMap<String, Vec<FleetMatrixBench>>;

fn parse_bench_overlays(val: &Value) -> Result<(Option<bool>, BenchOverlayMap), String> {
    let fmt = val.get("format").and_then(Value::as_str).unwrap_or("");
    let passed = val.get("passed").and_then(Value::as_bool);
    let mut map: BTreeMap<String, Vec<FleetMatrixBench>> = BTreeMap::new();

    if fmt == "gaia.bench-trend" {
        if val.get("version").and_then(Value::as_u64) != Some(1) {
            return Err("bench_trend must be `gaia.bench-trend` v1".into());
        }
        if let Some(series) = val.get("series").and_then(Value::as_array) {
            for s in series {
                let Some(board) = s.get("board").and_then(Value::as_str) else {
                    continue;
                };
                let latest = s
                    .get("samples")
                    .and_then(Value::as_array)
                    .and_then(|arr| arr.last());
                let entry = FleetMatrixBench {
                    width: s.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
                    height: s.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
                    fourcc: s.get("fourcc").and_then(Value::as_str).map(String::from),
                    fps_x10: latest
                        .and_then(|x| x.get("fps_x10"))
                        .or_else(|| s.get("latest_fps_x10"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as u32,
                    avg_us: latest
                        .and_then(|x| x.get("avg_us"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    p50_us: latest
                        .and_then(|x| x.get("p50_us"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    p90_us: latest
                        .and_then(|x| x.get("p90_us"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    p99_us: latest
                        .and_then(|x| x.get("p99_us"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    max_us: latest
                        .and_then(|x| x.get("max_us"))
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    sram_headroom_kb: latest
                        .and_then(|x| x.get("sram_headroom_kb"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    psram_headroom_kb: latest
                        .and_then(|x| x.get("psram_headroom_kb"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    peak_chip_temp_c_x10: latest
                        .and_then(|x| x.get("peak_chip_temp_c_x10"))
                        .and_then(Value::as_i64)
                        .map(|v| v as i16),
                    passed: s.get("passed").and_then(Value::as_bool).unwrap_or(true),
                };
                map.entry(board.to_string()).or_default().push(entry);
            }
        }
    } else if fmt == "gaia.fleet-bench-gate" {
        if val.get("version").and_then(Value::as_u64) != Some(1) {
            return Err("bench_trend must be `gaia.fleet-bench-gate` v1".into());
        }
        if let Some(rows) = val.get("rows").and_then(Value::as_array) {
            for r in rows {
                let Some(board) = r
                    .get("board")
                    .or_else(|| r.get("device_id"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let entry = FleetMatrixBench {
                    width: r.get("width").and_then(Value::as_u64).unwrap_or(0) as u32,
                    height: r.get("height").and_then(Value::as_u64).unwrap_or(0) as u32,
                    fourcc: r.get("fourcc").and_then(Value::as_str).map(String::from),
                    fps_x10: r.get("fps_x10").and_then(Value::as_u64).unwrap_or(0) as u32,
                    avg_us: r.get("avg_us").and_then(Value::as_u64).unwrap_or(0),
                    p50_us: r.get("p50_us").and_then(Value::as_u64).unwrap_or(0),
                    p90_us: r.get("p90_us").and_then(Value::as_u64).unwrap_or(0),
                    p99_us: r.get("p99_us").and_then(Value::as_u64).unwrap_or(0),
                    max_us: r.get("max_us").and_then(Value::as_u64).unwrap_or(0),
                    sram_headroom_kb: r
                        .get("sram_headroom_kb")
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    psram_headroom_kb: r
                        .get("psram_headroom_kb")
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    peak_chip_temp_c_x10: r
                        .get("peak_chip_temp_c_x10")
                        .and_then(Value::as_i64)
                        .map(|v| v as i16),
                    passed: r.get("passed").and_then(Value::as_bool).unwrap_or(true),
                };
                map.entry(board.to_string()).or_default().push(entry);
            }
        }
    } else {
        return Err(format!(
            "unsupported bench format `{fmt}` (expected `gaia.bench-trend` or `gaia.fleet-bench-gate`)"
        ));
    }

    for list in map.values_mut() {
        list.sort_by(|a, b| (a.width, a.height, &a.fourcc).cmp(&(b.width, b.height, &b.fourcc)));
    }
    Ok((passed, map))
}

/// Optional parsed inputs for [`assemble_fleet_matrix`].
#[derive(Debug)]
pub struct FleetMatrixInputs<'a> {
    pub bundle: &'a FirmwareBundle,
    pub flash_manifest: Option<&'a FlashManifest>,
    pub ota_catalog: Option<&'a OtaCatalog>,
    pub sbom_present: bool,
    pub clip_manifest_present: bool,
    pub elf_repro_reproducible: Option<bool>,
    pub fleet_budget: Option<&'a Value>,
    pub bench: Option<&'a Value>,
    pub section_maps: &'a [Value],
    pub target_caps: &'a BTreeMap<String, TargetBudgetCap>,
}

/// Assembles a deterministic [`FleetMatrixReport`] from parsed release and gate
/// artifacts.
pub fn assemble_fleet_matrix(inputs: &FleetMatrixInputs<'_>) -> Result<FleetMatrixReport, String> {
    let (fleet_budget_passed, budget_map) = match inputs.fleet_budget {
        Some(v) => parse_budget_overlays(v)?,
        None => (None, BTreeMap::new()),
    };
    let (bench_passed, bench_map) = match inputs.bench {
        Some(v) => parse_bench_overlays(v)?,
        None => (None, BTreeMap::new()),
    };

    let mut smap_by_sha: BTreeMap<String, SectionMapOverlay> = BTreeMap::new();
    for v in inputs.section_maps {
        let (sha, ov) = parse_section_map_overlay(v)?;
        smap_by_sha.insert(sha, ov);
    }

    let mut flash_by_name: BTreeMap<&str, (&str, &str)> = BTreeMap::new();
    if let Some(fm) = inputs.flash_manifest {
        for e in &fm.images {
            flash_by_name.insert(
                e.name.as_str(),
                (e.flash_offset_hex.as_str(), e.image_format.as_str()),
            );
        }
    }

    let mut ota_by_name: BTreeMap<&str, (&str, bool)> = BTreeMap::new();
    if let Some(ota) = inputs.ota_catalog {
        for e in &ota.entries {
            ota_by_name.insert(e.name.as_str(), (e.version.as_str(), e.ofw1.is_some()));
        }
    }

    let default_cap = inputs
        .target_caps
        .get("default")
        .or_else(|| inputs.target_caps.get("*"));

    let mut sorted_imgs: Vec<&_> = inputs.bundle.images.iter().collect();
    sorted_imgs.sort_by(|a, b| a.name.cmp(&b.name));

    let mut targets = Vec::with_capacity(sorted_imgs.len());
    for img in sorted_imgs {
        let b_ov = budget_map.get(&img.name);
        let s_ov = smap_by_sha.get(&img.elf.sha256);

        let arch = b_ov
            .and_then(|o| o.arch.clone())
            .or_else(|| s_ov.and_then(|o| o.arch.clone()));
        let isa = b_ov
            .and_then(|o| o.isa.clone())
            .or_else(|| s_ov.and_then(|o| o.isa.clone()));
        let float_abi = b_ov
            .and_then(|o| o.float_abi.clone())
            .or_else(|| s_ov.and_then(|o| o.float_abi.clone()))
            .or_else(|| infer_float_abi(img.target_triple.as_deref()));

        let cap = inputs.target_caps.get(&img.name).or(default_cap);
        let flash_cap = cap.and_then(|c| c.flash_cap_bytes);
        let ram_cap = cap.and_then(|c| c.ram_cap_bytes);
        let (flash_headroom_bytes, flash_used_pct_x10) =
            compute_headroom(img.elf.flash_bytes, flash_cap);
        let (ram_headroom_bytes, ram_used_pct_x10) = compute_headroom(img.elf.ram_bytes, ram_cap);

        let flash_info = flash_by_name.get(img.name.as_str()).copied();
        let ota_info = ota_by_name.get(img.name.as_str()).copied();

        let benchmarks = bench_map.get(&img.name).cloned().unwrap_or_default();

        targets.push(FleetMatrixTarget {
            name: img.name.clone(),
            chip: img.chip.clone(),
            target_triple: img.target_triple.clone(),
            arch,
            isa,
            float_abi,
            elf_sha256: img.elf.sha256.clone(),
            image_kind: img.image.kind.clone(),
            image_size_bytes: img.image.size_bytes,
            image_sha256: img.image.sha256.clone(),
            text_bytes: img.elf.text_bytes,
            rodata_bytes: img.elf.rodata_bytes,
            data_bytes: img.elf.data_bytes,
            bss_bytes: img.elf.bss_bytes,
            flash_bytes: img.elf.flash_bytes,
            ram_bytes: img.elf.ram_bytes,
            section_map_crate_count: s_ov.map(|o| o.crate_count),
            top_crate: s_ov
                .and_then(|o| o.top_crate.clone())
                .or_else(|| b_ov.and_then(|o| o.top_crate.clone())),
            flash_cap_bytes: flash_cap,
            flash_headroom_bytes,
            flash_used_pct_x10,
            ram_cap_bytes: ram_cap,
            ram_headroom_bytes,
            ram_used_pct_x10,
            flash_delta: b_ov.and_then(|o| o.flash_delta),
            ram_delta: b_ov.and_then(|o| o.ram_delta),
            flash_manifest_present: flash_info.is_some(),
            flash_offset_hex: flash_info.map(|(off, _)| off.to_string()),
            flash_format: flash_info.map(|(_, fmt)| fmt.to_string()),
            ota_manifest_present: ota_info.is_some(),
            ota_version: ota_info.map(|(ver, _)| ver.to_string()),
            ota_ofw1_present: ota_info.map(|(_, ofw1)| ofw1).unwrap_or(false),
            benchmarks,
        });
    }

    Ok(FleetMatrixReport {
        format: FLEET_MATRIX_FORMAT.into(),
        version: FLEET_MATRIX_VERSION,
        product: inputs.bundle.product.clone(),
        target_count: targets.len(),
        total_text_bytes: inputs.bundle.totals.text_bytes,
        total_rodata_bytes: inputs.bundle.totals.rodata_bytes,
        total_data_bytes: inputs.bundle.totals.data_bytes,
        total_bss_bytes: inputs.bundle.totals.bss_bytes,
        total_flash_bytes: inputs.bundle.totals.flash_bytes,
        total_ram_bytes: inputs.bundle.totals.ram_bytes,
        total_image_bytes: inputs.bundle.totals.image_bytes,
        flash_manifest_present: inputs.flash_manifest.is_some(),
        ota_manifest_present: inputs.ota_catalog.is_some(),
        sbom_present: inputs.sbom_present,
        clip_manifest_present: inputs.clip_manifest_present,
        elf_repro_reproducible: inputs.elf_repro_reproducible,
        fleet_budget_passed,
        bench_passed,
        targets,
    })
}

/// Renders [`FleetMatrixReport`] as a deterministic Markdown comparison matrix
/// (strictly omitting `min` latency).
pub fn render_fleet_matrix_markdown(report: &FleetMatrixReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Cross-Target Firmware Fleet Matrix: `{}`\n",
        report.product
    );

    let yn = |b: bool| if b { "yes" } else { "no" };
    let opt_pf = |o: Option<bool>| match o {
        Some(true) => "PASS",
        Some(false) => "FAIL",
        None => "n/a",
    };
    let _ = writeln!(
        out,
        "- **Targets:** {} | **Total Flash:** {} B | **Total RAM:** {} B | **Total Packed Images:** {} B",
        report.target_count,
        report.total_flash_bytes,
        report.total_ram_bytes,
        report.total_image_bytes
    );
    let _ = writeln!(
        out,
        "- **Release Manifests:** flash-manifest={} | ota-manifest={} | sbom={} | clip-fixture={}",
        yn(report.flash_manifest_present),
        yn(report.ota_manifest_present),
        yn(report.sbom_present),
        yn(report.clip_manifest_present)
    );
    let _ = writeln!(
        out,
        "- **Verification Gates:** elf-repro={} | fleet-budget={} | bench={}\n",
        opt_pf(report.elf_repro_reproducible),
        opt_pf(report.fleet_budget_passed),
        opt_pf(report.bench_passed)
    );

    out.push_str("## Footprint, ABI & Manifest Matrix\n\n");
    out.push_str("| Target | Chip | Target Triple | Float ABI | .text | .rodata | .data | .bss | Flash (B) | Flash Headroom | RAM (B) | RAM Headroom | Flash Manifest | OTA Manifest |\n");
    out.push_str("| --- | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |\n");

    for t in &report.targets {
        let chip = t.chip.as_deref().unwrap_or("-");
        let triple = t.target_triple.as_deref().unwrap_or("-");
        let abi = t.float_abi.as_deref().unwrap_or("-");
        let f_head = match (t.flash_headroom_bytes, t.flash_used_pct_x10) {
            (Some(h), Some(p)) => format!("{h:+} B ({})", fmt_pct_x10(p)),
            _ => "-".into(),
        };
        let r_head = match (t.ram_headroom_bytes, t.ram_used_pct_x10) {
            (Some(h), Some(p)) => format!("{h:+} B ({})", fmt_pct_x10(p)),
            _ => "-".into(),
        };
        let fm_cell = if t.flash_manifest_present {
            format!(
                "{} @ {}",
                t.flash_format.as_deref().unwrap_or("ok"),
                t.flash_offset_hex.as_deref().unwrap_or("0x0")
            )
        } else {
            "-".into()
        };
        let ota_cell = if t.ota_manifest_present {
            let ver = t.ota_version.as_deref().unwrap_or("ok");
            if t.ota_ofw1_present {
                format!("{ver} (OFW1)")
            } else {
                ver.to_string()
            }
        } else {
            "-".into()
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            t.name,
            chip,
            triple,
            abi,
            t.text_bytes,
            t.rodata_bytes,
            t.data_bytes,
            t.bss_bytes,
            t.flash_bytes,
            f_head,
            t.ram_bytes,
            r_head,
            fm_cell,
            ota_cell
        );
    }
    let _ = writeln!(
        out,
        "| **Total** | - | - | - | **{}** | **{}** | **{}** | **{}** | **{}** | - | **{}** | - | - | - |",
        report.total_text_bytes,
        report.total_rodata_bytes,
        report.total_data_bytes,
        report.total_bss_bytes,
        report.total_flash_bytes,
        report.total_ram_bytes
    );

    let has_bench = report.targets.iter().any(|t| !t.benchmarks.is_empty());
    if has_bench {
        out.push_str("\n## Cross-Target Benchmark Matrix (AVG / P50 / P90 / P99 / MAX)\n\n");
        out.push_str("| Target | Resolution | FOURCC | FPS | AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us) | SRAM Headroom | Status |\n");
        out.push_str(
            "| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |\n",
        );
        for t in &report.targets {
            for b in &t.benchmarks {
                let sram = b
                    .sram_headroom_kb
                    .map(|kb| format!("{kb} KiB"))
                    .unwrap_or_else(|| "-".into());
                let st = if b.passed { "PASS" } else { "FAIL" };
                let _ = writeln!(
                    out,
                    "| `{}` | {}x{} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                    t.name,
                    b.width,
                    b.height,
                    b.fourcc.as_deref().unwrap_or("-"),
                    fmt_fps_x10(b.fps_x10),
                    b.avg_us,
                    b.p50_us,
                    b.p90_us,
                    b.p99_us,
                    b.max_us,
                    sram,
                    st
                );
            }
        }
    }

    out
}

/// Generates a deterministic cross-target firmware comparison matrix
/// (`fleet-matrix.json` + `fleet-matrix.md`, schema `gaia.fleet-matrix` v1).
#[node(
    id = "gaia.report.fleet-matrix",
    inputs(store, release, fleet_budget, bench_trend, section_maps, target_caps),
    outputs(report, summary)
)]
pub fn report_fleet_matrix(
    store: &str,
    release: Tree,
    fleet_budget: Option<&Artifact>,
    bench_trend: Option<&Artifact>,
    section_maps: FanIn<'_, Artifact>,
    target_caps: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = section_maps.iter().map(|a| (*a).clone()).collect();
    build_fleet_matrix(
        store,
        &release,
        fleet_budget,
        bench_trend,
        &list,
        target_caps,
        cx,
    )
}

/// [`report_fleet_matrix`] on a slice of optional `gaia.section-map` v1 artifacts.
pub fn build_fleet_matrix(
    store: &str,
    release: &Tree,
    fleet_budget: Option<&Artifact>,
    bench_trend: Option<&Artifact>,
    section_maps: &[Artifact],
    target_caps: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let rel_obj = release
        .object
        .object_ref()
        .ok_or_else(|| fail("`release` tree is not in the store".into()))?;
    let bud_obj = match fleet_budget {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`fleet_budget` artifact is not in the store".into()))?,
        ),
        None => None,
    };
    let ben_obj = match bench_trend {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`bench_trend` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let mut smap_objs: Vec<gaia_store::ObjectRef> = Vec::with_capacity(section_maps.len());
    for (idx, a) in section_maps.iter().enumerate() {
        smap_objs.push(
            a.object
                .object_ref()
                .ok_or_else(|| fail(format!("section_maps[{idx}] is not in the store")))?,
        );
    }
    smap_objs.sort_by_key(|o| o.digest);
    smap_objs.dedup_by_key(|o| o.digest);

    let parsed_caps = parse_target_caps(target_caps).map_err(fail)?;
    let caps_key = canonical_caps_key(&parsed_caps);

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("release", rel_obj.digest)
        .config("target_caps", &caps_key);
    if let Some(o) = bud_obj {
        key = key.input("fleet_budget", o.digest);
    }
    if let Some(o) = ben_obj {
        key = key.input("bench_trend", o.digest);
    }
    for (idx, o) in smap_objs.iter().enumerate() {
        key = key.input(&format!("section_map.{idx}"), o.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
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

            let sbom_present = root.join("sbom.json").is_file();
            let clip_manifest_present = root.join(CLIP_MANIFEST_RELEASE_FILE).is_file();
            let elf_repro_reproducible = if root.join(ELF_REPRO_RELEASE_FILE).is_file() {
                let raw = std::fs::read(root.join(ELF_REPRO_RELEASE_FILE))
                    .map_err(|e| fail(format!("reading {ELF_REPRO_RELEASE_FILE}: {e}")))?;
                let val: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing {ELF_REPRO_RELEASE_FILE}: {e}")))?;
                val.get("reproducible").and_then(Value::as_bool)
            } else {
                None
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

            let mut smap_vals: Vec<Value> = Vec::new();
            if root.join(SECTION_MAP_FILE).is_file() {
                let raw = std::fs::read(root.join(SECTION_MAP_FILE))
                    .map_err(|e| fail(format!("reading {SECTION_MAP_FILE}: {e}")))?;
                smap_vals.push(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing {SECTION_MAP_FILE}: {e}")))?,
                );
            }
            for o in &smap_objs {
                let raw = std::fs::read(store.path(o))
                    .map_err(|e| fail(format!("reading section_map: {e}")))?;
                smap_vals.push(
                    serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing section_map: {e}")))?,
                );
            }

            let report = assemble_fleet_matrix(&FleetMatrixInputs {
                bundle: &bundle,
                flash_manifest: flash_manifest.as_ref(),
                ota_catalog: ota_catalog.as_ref(),
                sbom_present,
                clip_manifest_present,
                elf_repro_reproducible,
                fleet_budget: budget_val.as_ref(),
                bench: bench_val.as_ref(),
                section_maps: &smap_vals,
                target_caps: &parsed_caps,
            })
            .map_err(fail)?;

            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_fleet_matrix_markdown(&report);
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
            kind: ArtifactKind::parse("summary"),
            object: made.outputs["summary"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bundle::{FleetImageEntry, FleetTotals};
    use crate::firmware::{ElfManifestEntry, ImageManifestEntry};
    use serde_json::json;

    #[test]
    fn assembles_cross_target_matrix_with_headroom_abi_manifests_and_bench_omitting_min() {
        let bundle = FirmwareBundle {
            format: BUNDLE_FORMAT.into(),
            version: BUNDLE_VERSION,
            product: "multi-mcu-demo".into(),
            images: vec![
                FleetImageEntry {
                    name: "rv_node".into(),
                    target_triple: Some("riscv32imac-unknown-none-elf".into()),
                    chip: Some("rv32-soc".into()),
                    flash: None,
                    elf: ElfManifestEntry {
                        path: "bin/rv".into(),
                        sha256: "11".repeat(32),
                        size_bytes: 6000,
                        text_bytes: 3000,
                        rodata_bytes: 1000,
                        data_bytes: 256,
                        bss_bytes: 512,
                        flash_bytes: 4256,
                        ram_bytes: 768,
                    },
                    image: ImageManifestEntry {
                        kind: "bin".into(),
                        sha256: "22".repeat(32),
                        size_bytes: 4500,
                    },
                },
                FleetImageEntry {
                    name: "arm_node".into(),
                    target_triple: Some("thumbv7em-none-eabihf".into()),
                    chip: Some("cortex-m4".into()),
                    flash: None,
                    elf: ElfManifestEntry {
                        path: "bin/arm".into(),
                        sha256: "33".repeat(32),
                        size_bytes: 5000,
                        text_bytes: 2000,
                        rodata_bytes: 500,
                        data_bytes: 128,
                        bss_bytes: 256,
                        flash_bytes: 2628,
                        ram_bytes: 384,
                    },
                    image: ImageManifestEntry {
                        kind: "bin".into(),
                        sha256: "44".repeat(32),
                        size_bytes: 2800,
                    },
                },
            ],
            totals: FleetTotals {
                image_count: 2,
                elf_bytes: 11000,
                text_bytes: 5000,
                rodata_bytes: 1500,
                data_bytes: 384,
                bss_bytes: 768,
                flash_bytes: 6884,
                ram_bytes: 1152,
                image_bytes: 7300,
            },
        };

        let caps = parse_target_caps("arm_node:flash=64K,ram=16K; default:flash=1M,ram=256K")
            .expect("parse caps");
        let bench = json!({
            "format": "gaia.bench-trend",
            "version": 1,
            "passed": true,
            "series": [{
                "board": "rv_node",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "latest_fps_x10": 425,
                "passed": true,
                "samples": [{
                    "label": "v2",
                    "fps_x10": 425,
                    "avg_us": 23500,
                    "p50_us": 23000,
                    "p90_us": 24500,
                    "p99_us": 26000,
                    "max_us": 27500,
                    "sram_headroom_kb": 180
                }]
            }]
        });
        let smap = json!({
            "format": "gaia.section-map",
            "version": 1,
            "elf": "bin/rv",
            "elf_sha256": "11".repeat(32),
            "arch": "riscv32",
            "isa": "rv32imac",
            "float_abi": "soft",
            "crate_count": 2,
            "crates": [{"name": "vision_core", "flash_bytes": 3000}]
        });

        let matrix = assemble_fleet_matrix(&FleetMatrixInputs {
            bundle: &bundle,
            flash_manifest: None,
            ota_catalog: None,
            sbom_present: true,
            clip_manifest_present: true,
            elf_repro_reproducible: Some(true),
            fleet_budget: None,
            bench: Some(&bench),
            section_maps: &[smap],
            target_caps: &caps,
        })
        .expect("assemble matrix");

        assert_eq!(matrix.format, FLEET_MATRIX_FORMAT);
        assert_eq!(matrix.version, FLEET_MATRIX_VERSION);
        assert_eq!(matrix.target_count, 2);
        // Sorted alphabetically by name: arm_node then rv_node
        assert_eq!(matrix.targets[0].name, "arm_node");
        assert_eq!(matrix.targets[0].float_abi.as_deref(), Some("hard"));
        assert_eq!(matrix.targets[0].flash_cap_bytes, Some(65536));
        assert_eq!(matrix.targets[0].flash_headroom_bytes, Some(65536 - 2628));

        assert_eq!(matrix.targets[1].name, "rv_node");
        assert_eq!(matrix.targets[1].float_abi.as_deref(), Some("soft"));
        assert_eq!(matrix.targets[1].section_map_crate_count, Some(2));
        assert_eq!(matrix.targets[1].top_crate.as_deref(), Some("vision_core"));
        assert_eq!(matrix.targets[1].benchmarks.len(), 1);
        assert_eq!(matrix.targets[1].benchmarks[0].p99_us, 26000);

        let md = render_fleet_matrix_markdown(&matrix);
        assert!(md.contains("Cross-Target Firmware Fleet Matrix"), "{md}");
        assert!(md.contains("elf-repro=PASS"), "{md}");
        assert!(md.contains("clip-fixture=yes"), "{md}");
        assert!(
            md.contains("AVG (us) | P50 (us) | P90 (us) | P99 (us) | MAX (us)"),
            "{md}"
        );
        assert!(md.contains("180 KiB"), "{md}");
        assert!(!md.contains("MIN (us)"), "{md}");
        assert!(!md.contains("min (us)"), "{md}");
    }
}
