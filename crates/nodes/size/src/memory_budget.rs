//! `gaia.firmware.memory-budget` & `gaia.check.memory-budget`: pure-Rust,
//! zero-unsafe ELF32/ELF64 per-region memory headroom analyzer and CI gate
//! (schema `gaia.memory-budget` v1).
//!
//! Directly parses ELF32/ELF64 section headers (`.text`, `.rodata`, `.data`,
//! `.bss`, `.iram*`, `.dram*`, `.noinit`, `.psram*`, `.rtc*`, etc. — zero
//! external `size`/`objdump` tools) and evaluates caller-defined memory
//! regions (`flash`, `iram`, `dram`, `psram`, `rtc_fast`, etc.) with
//! `limit_bytes`, `warn_pct`, and `fail_pct` thresholds.
//!
//! Emits three deterministic, cross-store byte-reproducible artifacts with zero
//! host paths and zero timestamps:
//! - `report`: `memory-budget.json` (`gaia.memory-budget` v1)
//! - `summary`: `memory-budget.md` (PR-ready Markdown headroom table)
//! - `svg`: `memory-budget.svg` (dark-mode stacked headroom bar chart)

use crate::elf::{SectionCategory, analyze, machine_name, section_matches_pattern};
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

const GEN_NAME: &str = "gaia.firmware.memory-budget";
const CHECK_NAME: &str = "gaia.check.memory-budget";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "memory-budget.json";
const SUMMARY_FILE: &str = "memory-budget.md";
const SVG_FILE: &str = "memory-budget.svg";

/// Schema identifier of [`MemoryBudgetReport`].
pub const MEMORY_BUDGET_FORMAT: &str = "gaia.memory-budget";
/// Schema version of [`MemoryBudgetReport`].
pub const MEMORY_BUDGET_VERSION: u32 = 1;

/// Pass / warn / fail status for one memory region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MemoryBudgetStatus {
    Pass,
    Warn,
    Fail,
}

impl MemoryBudgetStatus {
    /// Uppercase badge string for Markdown/SVG output.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

/// Caller-defined memory region budget specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemoryRegionSpec {
    pub name: String,
    pub limit_bytes: u64,
    /// Warning utilization threshold in tenths of a percent (`800` = `80.0%`).
    pub warn_pct_x10: u32,
    /// Failure utilization threshold in tenths of a percent (`1000` = `100.0%`).
    pub fail_pct_x10: u32,
    /// Section name patterns (exact or trailing `*`, e.g. `.iram*`, `.text*`).
    pub sections: Vec<String>,
    /// Optional inclusive start VMA address for address-range matching.
    pub addr_start: Option<u64>,
    /// Optional exclusive end VMA address for address-range matching.
    pub addr_end: Option<u64>,
}

/// One ELF `SHF_ALLOC` section matched into a memory region (or unassigned).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRegionSection {
    pub name: String,
    pub category: SectionCategory,
    pub addr_hex: String,
    pub size_bytes: u64,
}

/// Evaluated headroom & section breakdown for one memory region.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryRegionResult {
    pub name: String,
    pub status: MemoryBudgetStatus,
    pub limit_bytes: u64,
    pub used_bytes: u64,
    pub headroom_bytes: i64,
    pub used_pct_x10: u32,
    pub warn_pct_x10: u32,
    pub fail_pct_x10: u32,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub other_bytes: u64,
    pub section_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<MemoryRegionSection>,
}

/// Deterministic ELF per-region memory budget report (`memory-budget.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryBudgetReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub arch: String,
    pub class: String,
    pub endian: String,
    pub elf_sha256: String,
    pub region_count: usize,
    pub pass_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
    pub total_limit_bytes: u64,
    pub total_used_bytes: u64,
    pub total_headroom_bytes: i64,
    pub regions: Vec<MemoryRegionResult>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unassigned_sections: Vec<MemoryRegionSection>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

fn default_patterns_for_region(name: &str) -> Vec<String> {
    match name.to_ascii_lowercase().as_str() {
        "flash" | "rom" | "irom" | "drom" => {
            vec![".text*".into(), ".rodata*".into(), ".data*".into()]
        }
        "iram" | "itcm" => vec![".iram*".into(), ".vectors*".into(), ".fastcode*".into()],
        "dram" | "sram" | "ram" | "dtcm" => vec![
            ".dram*".into(),
            ".data*".into(),
            ".bss*".into(),
            ".noinit*".into(),
            ".rwdata*".into(),
        ],
        "psram" | "extram" | "ext_ram" => vec![".psram*".into(), ".ext_ram*".into()],
        "rtc_fast" | "rtc_slow" | "rtc" => vec![".rtc*".into()],
        _ => Vec::new(),
    }
}

fn parse_byte_value(v: &Value, field: &str) -> Result<u64, String> {
    if let Some(n) = v.as_u64() {
        return Ok(n);
    }
    let Some(s) = v.as_str() else {
        return Err(format!(
            "`{field}` must be a positive integer or size string"
        ));
    };
    let s = s.trim();
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        return u64::from_str_radix(hex, 16)
            .map_err(|_| format!("invalid hex `{field}` value `{s}`"));
    }
    let upper = s.to_ascii_uppercase();
    let (digits, mult) = if let Some(d) = upper
        .strip_suffix("MIB")
        .or_else(|| upper.strip_suffix('M'))
    {
        (d, 1024u64 * 1024)
    } else if let Some(d) = upper
        .strip_suffix("KIB")
        .or_else(|| upper.strip_suffix('K'))
    {
        (d, 1024u64)
    } else if let Some(d) = upper.strip_suffix('B') {
        (d, 1u64)
    } else {
        (upper.as_str(), 1u64)
    };
    let base: u64 = digits
        .trim()
        .parse()
        .map_err(|_| format!("invalid `{field}` size `{s}`"))?;
    base.checked_mul(mult)
        .ok_or_else(|| format!("`{field}` size `{s}` overflows u64"))
}

fn parse_pct_x10(v: Option<&Value>, default_x10: u32, field: &str) -> Result<u32, String> {
    let Some(v) = v else {
        return Ok(default_x10);
    };
    let f = v
        .as_f64()
        .ok_or_else(|| format!("`{field}` must be a numeric percentage (0..=100)"))?;
    if !f.is_finite() || f <= 0.0 || f > 100.0 {
        return Err(format!("`{field}` ({f}) must be in (0, 100]"));
    }
    let scaled = (f * 10.0).round() as u32;
    Ok(scaled.clamp(1, 1000))
}

/// Parses a JSON specification of memory regions into validated
/// [`MemoryRegionSpec`] entries.
///
/// Accepts either a JSON array of region objects:
/// `[{"name":"flash","limit_bytes":"1M","warn_pct":80,"fail_pct":95,"sections":[".text*",".rodata*",".data*"]}]`
/// or a JSON object mapping region names to configs:
/// `{"flash":{"limit_bytes":1048576,"warn_pct":80,"fail_pct":95}}`.
pub fn parse_memory_regions_json(raw: &str) -> Result<Vec<MemoryRegionSpec>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("regions_json must not be empty".into());
    }
    let val: Value =
        serde_json::from_str(trimmed).map_err(|e| format!("parsing regions_json: {e}"))?;

    let mut raw_entries: Vec<(String, &Value)> = Vec::new();
    if let Some(arr) = val.as_array() {
        for (idx, item) in arr.iter().enumerate() {
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("regions_json[{idx}] is missing non-empty `name`"))?;
            raw_entries.push((name.to_string(), item));
        }
    } else if let Some(map) = val.as_object() {
        for (name, item) in map {
            let clean = name.trim();
            if clean.is_empty() {
                return Err("regions_json contains an empty region name".into());
            }
            raw_entries.push((clean.to_string(), item));
        }
    } else {
        return Err("regions_json must be a JSON array or object of memory regions".into());
    }

    if raw_entries.is_empty() {
        return Err("regions_json must define at least one memory region".into());
    }

    let mut seen = BTreeSet::new();
    let mut specs = Vec::with_capacity(raw_entries.len());
    for (name, obj) in raw_entries {
        if !seen.insert(name.clone()) {
            return Err(format!("duplicate memory region `{name}` in regions_json"));
        }
        let limit_val = obj
            .get("limit_bytes")
            .or_else(|| obj.get("limit"))
            .ok_or_else(|| format!("region `{name}` is missing `limit_bytes`"))?;
        let limit_bytes = parse_byte_value(limit_val, &format!("{name}.limit_bytes"))?;
        if limit_bytes == 0 {
            return Err(format!("region `{name}` limit_bytes must be > 0"));
        }
        let warn_pct_x10 = parse_pct_x10(obj.get("warn_pct"), 800, &format!("{name}.warn_pct"))?;
        let fail_pct_x10 = parse_pct_x10(obj.get("fail_pct"), 1000, &format!("{name}.fail_pct"))?;
        if warn_pct_x10 > fail_pct_x10 {
            return Err(format!(
                "region `{name}` warn_pct ({}.{}%) exceeds fail_pct ({}.{}%)",
                warn_pct_x10 / 10,
                warn_pct_x10 % 10,
                fail_pct_x10 / 10,
                fail_pct_x10 % 10
            ));
        }

        let mut sections: Vec<String> = match obj.get("sections") {
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let s = item
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| {
                            format!("region `{name}`.sections entries must be non-empty strings")
                        })?;
                    out.push(s.to_string());
                }
                out
            }
            Some(_) => {
                return Err(format!(
                    "region `{name}`.sections must be an array of section patterns"
                ));
            }
            None => default_patterns_for_region(&name),
        };
        sections.sort();
        sections.dedup();

        let addr_start = match obj.get("addr_start") {
            Some(v) => Some(parse_byte_value(v, &format!("{name}.addr_start"))?),
            None => None,
        };
        let addr_end = match obj.get("addr_end") {
            Some(v) => Some(parse_byte_value(v, &format!("{name}.addr_end"))?),
            None => None,
        };
        if let (Some(s), Some(e)) = (addr_start, addr_end)
            && s >= e
        {
            return Err(format!(
                "region `{name}` addr_start ({s:#x}) must be < addr_end ({e:#x})"
            ));
        }
        if addr_start.is_some() != addr_end.is_some() {
            return Err(format!(
                "region `{name}` must specify both `addr_start` and `addr_end` or neither"
            ));
        }
        if sections.is_empty() && addr_start.is_none() {
            return Err(format!(
                "region `{name}` has no section patterns and no addr_start/addr_end range"
            ));
        }

        specs.push(MemoryRegionSpec {
            name,
            limit_bytes,
            warn_pct_x10,
            fail_pct_x10,
            sections,
            addr_start,
            addr_end,
        });
    }

    Ok(specs)
}

fn section_matches_region(sec_name: &str, sec_addr: u64, spec: &MemoryRegionSpec) -> bool {
    let by_name = spec
        .sections
        .iter()
        .any(|pat| section_matches_pattern(sec_name, pat));
    let by_addr = match (spec.addr_start, spec.addr_end) {
        (Some(start), Some(end)) => sec_addr >= start && sec_addr < end,
        _ => false,
    };
    by_name || by_addr
}

/// Evaluates an ELF32/ELF64 binary's `SHF_ALLOC` sections against caller-defined
/// memory regions, producing a deterministic [`MemoryBudgetReport`].
pub fn evaluate_memory_budget_bytes(
    elf_bytes: &[u8],
    regions: &[MemoryRegionSpec],
) -> Result<MemoryBudgetReport, String> {
    if regions.is_empty() {
        return Err("at least one memory region is required".into());
    }
    let elf_sha256 = Digest::of_bytes(elf_bytes).hex();
    let parsed = analyze("firmware.elf", &elf_sha256, elf_bytes, 0)?;

    let mut matched_section_indices: BTreeSet<usize> = BTreeSet::new();
    let mut results = Vec::with_capacity(regions.len());
    let mut pass_count = 0usize;
    let mut warn_count = 0usize;
    let mut fail_count = 0usize;
    let mut total_limit_bytes = 0u64;
    let mut total_used_bytes = 0u64;
    let mut violations = Vec::new();

    for spec in regions {
        let mut used_bytes = 0u64;
        let mut text_bytes = 0u64;
        let mut rodata_bytes = 0u64;
        let mut data_bytes = 0u64;
        let mut bss_bytes = 0u64;
        let mut other_bytes = 0u64;
        let mut matched = Vec::new();

        for (idx, sec) in parsed.sections.iter().enumerate() {
            if section_matches_region(&sec.name, sec.addr, spec) {
                matched_section_indices.insert(idx);
                used_bytes = used_bytes.saturating_add(sec.size);
                match sec.category {
                    SectionCategory::Text => text_bytes = text_bytes.saturating_add(sec.size),
                    SectionCategory::Rodata => rodata_bytes = rodata_bytes.saturating_add(sec.size),
                    SectionCategory::Data => data_bytes = data_bytes.saturating_add(sec.size),
                    SectionCategory::Bss => bss_bytes = bss_bytes.saturating_add(sec.size),
                    SectionCategory::Other => other_bytes = other_bytes.saturating_add(sec.size),
                }
                matched.push(MemoryRegionSection {
                    name: sec.name.clone(),
                    category: sec.category,
                    addr_hex: format!("{:#010x}", sec.addr),
                    size_bytes: sec.size,
                });
            }
        }
        matched.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.addr_hex.cmp(&b.addr_hex))
        });

        let headroom_i128 = i128::from(spec.limit_bytes) - i128::from(used_bytes);
        let headroom_bytes = headroom_i128.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        let pct_x10_u128 = (u128::from(used_bytes) * 1000 + u128::from(spec.limit_bytes) / 2)
            / u128::from(spec.limit_bytes);
        let used_pct_x10 = pct_x10_u128.min(u128::from(u32::MAX)) as u32;

        let over_limit = used_bytes > spec.limit_bytes;
        let over_fail_pct = u128::from(used_bytes) * 1000
            > u128::from(spec.limit_bytes) * u128::from(spec.fail_pct_x10);
        let over_warn_pct = u128::from(used_bytes) * 1000
            >= u128::from(spec.limit_bytes) * u128::from(spec.warn_pct_x10);

        let status = if over_limit || over_fail_pct {
            fail_count += 1;
            violations.push(format!(
                "region `{}` used {} B / {} B ({}.{}%, fail threshold {}.{}%, headroom {:+} B)",
                spec.name,
                used_bytes,
                spec.limit_bytes,
                used_pct_x10 / 10,
                used_pct_x10 % 10,
                spec.fail_pct_x10 / 10,
                spec.fail_pct_x10 % 10,
                headroom_bytes
            ));
            MemoryBudgetStatus::Fail
        } else if over_warn_pct {
            warn_count += 1;
            MemoryBudgetStatus::Warn
        } else {
            pass_count += 1;
            MemoryBudgetStatus::Pass
        };

        total_limit_bytes = total_limit_bytes.saturating_add(spec.limit_bytes);
        total_used_bytes = total_used_bytes.saturating_add(used_bytes);

        results.push(MemoryRegionResult {
            name: spec.name.clone(),
            status,
            limit_bytes: spec.limit_bytes,
            used_bytes,
            headroom_bytes,
            used_pct_x10,
            warn_pct_x10: spec.warn_pct_x10,
            fail_pct_x10: spec.fail_pct_x10,
            text_bytes,
            rodata_bytes,
            data_bytes,
            bss_bytes,
            other_bytes,
            section_patterns: spec.sections.clone(),
            sections: matched,
        });
    }

    let mut unassigned_sections = Vec::new();
    for (idx, sec) in parsed.sections.iter().enumerate() {
        if !matched_section_indices.contains(&idx) && sec.size > 0 {
            unassigned_sections.push(MemoryRegionSection {
                name: sec.name.clone(),
                category: sec.category,
                addr_hex: format!("{:#010x}", sec.addr),
                size_bytes: sec.size,
            });
        }
    }
    unassigned_sections.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });

    let total_headroom_bytes = (i128::from(total_limit_bytes) - i128::from(total_used_bytes))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;

    Ok(MemoryBudgetReport {
        format: MEMORY_BUDGET_FORMAT.into(),
        version: MEMORY_BUDGET_VERSION,
        passed: fail_count == 0,
        arch: machine_name(parsed.machine).into(),
        class: parsed.class,
        endian: parsed.endian,
        elf_sha256,
        region_count: results.len(),
        pass_count,
        warn_count,
        fail_count,
        total_limit_bytes,
        total_used_bytes,
        total_headroom_bytes,
        regions: results,
        unassigned_sections,
        violations,
    })
}

fn fmt_bytes_short(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{:.2} MiB", (b as f64) / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{:.1} KiB", (b as f64) / 1024.0)
    } else {
        format!("{b} B")
    }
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

/// Renders a PR-ready Markdown memory-region headroom table (`memory-budget.md`).
pub fn render_memory_budget_markdown(report: &MemoryBudgetReport) -> String {
    let mut out = String::new();
    let verdict = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "# Firmware Memory Budget (`{}` v{}): **{verdict}**\n",
        report.format, report.version
    );
    let _ = writeln!(
        out,
        "- Arch: `{}` ({} / {}) | ELF SHA-256: `{}`",
        report.arch,
        report.class,
        report.endian,
        &report.elf_sha256[..12]
    );
    let _ = writeln!(
        out,
        "- Regions: {} total ({} pass, {} warn, {} fail)\n",
        report.region_count, report.pass_count, report.warn_count, report.fail_count
    );
    out.push_str("| Region | Status | Used (B) | Limit (B) | Headroom (B) | Util % | Warn / Fail % | Top Sections |\n");
    out.push_str("| :--- | :--- | ---: | ---: | ---: | ---: | ---: | :--- |\n");
    for r in &report.regions {
        let top = if r.sections.is_empty() {
            "-".to_string()
        } else {
            r.sections
                .iter()
                .take(3)
                .map(|s| format!("`{}` ({} B)", s.name, s.size_bytes))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let _ = writeln!(
            out,
            "| `{}` | {} | {} | {} | {:+} | {}.{}% | {}.{}% / {}.{}% | {top} |",
            r.name,
            r.status.badge(),
            r.used_bytes,
            r.limit_bytes,
            r.headroom_bytes,
            r.used_pct_x10 / 10,
            r.used_pct_x10 % 10,
            r.warn_pct_x10 / 10,
            r.warn_pct_x10 % 10,
            r.fail_pct_x10 / 10,
            r.fail_pct_x10 % 10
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

/// Renders a standalone, offline, dark-mode stacked headroom bar SVG
/// (`memory-budget.svg`) with zero scripts and zero external URLs.
pub fn render_memory_budget_svg(report: &MemoryBudgetReport) -> String {
    let width = 920u32;
    let row_h = 46u32;
    let top_pad = 72u32;
    let bottom_pad = 40u32;
    let height = top_pad + (report.regions.len() as u32).max(1) * row_h + bottom_pad;

    let label_x = 18u32;
    let bar_x = 136u32;
    let bar_w = 500u32;
    let bar_h = 22u32;
    let text_x = bar_x + bar_w + 14;

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    );
    let _ = writeln!(
        out,
        "  <rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" rx=\"8\" fill=\"#0d1117\" stroke=\"#30363d\"/>"
    );
    let badge_color = if report.passed { "#2ea043" } else { "#f85149" };
    let badge_txt = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "  <text x=\"18\" y=\"28\" fill=\"#e6edf3\" font-family=\"ui-sans-serif,sans-serif\" font-size=\"15\" font-weight=\"700\">Gaia ELF Memory Region Headroom ({})</text>",
        escape_xml(&report.arch)
    );
    let _ = writeln!(
        out,
        "  <rect x=\"{}\" y=\"12\" width=\"58\" height=\"22\" rx=\"11\" fill=\"{badge_color}\"/>",
        width - 76
    );
    let _ = writeln!(
        out,
        "  <text x=\"{}\" y=\"27\" fill=\"#ffffff\" text-anchor=\"middle\" font-family=\"ui-sans-serif,sans-serif\" font-size=\"11\" font-weight=\"700\">{badge_txt}</text>",
        width - 47
    );

    // Legend
    let legend = [
        ("#58a6ff", ".text"),
        ("#a371f7", ".rodata"),
        ("#f0883e", ".data"),
        ("#3fb950", ".bss"),
        ("#39c5cf", "other"),
        ("#d29922", "warn%"),
        ("#f85149", "fail%"),
    ];
    let mut lx = 18u32;
    for (color, lbl) in legend {
        let _ = writeln!(
            out,
            "  <rect x=\"{lx}\" y=\"42\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{color}\"/>"
        );
        let _ = writeln!(
            out,
            "  <text x=\"{}\" y=\"51\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{lbl}</text>",
            lx + 14
        );
        lx += 78;
    }

    for (idx, r) in report.regions.iter().enumerate() {
        let y = top_pad + (idx as u32) * row_h;
        let bar_y = y + 6;
        let limit = r.limit_bytes.max(1) as f64;
        let status_color = match r.status {
            MemoryBudgetStatus::Pass => "#56d364",
            MemoryBudgetStatus::Warn => "#e3b341",
            MemoryBudgetStatus::Fail => "#ff7b72",
        };
        let _ = writeln!(
            out,
            "  <text x=\"{label_x}\" y=\"{}\" fill=\"#e6edf3\" font-family=\"ui-monospace,monospace\" font-size=\"12\" font-weight=\"700\">{}</text>",
            bar_y + 15,
            escape_xml(&r.name)
        );
        // Track background
        let _ = writeln!(
            out,
            "  <rect x=\"{bar_x}\" y=\"{bar_y}\" width=\"{bar_w}\" height=\"{bar_h}\" rx=\"4\" fill=\"#161b22\" stroke=\"#30363d\"/>"
        );

        // Stacked colored segments clamped to bar_w
        let segs = [
            (r.text_bytes, "#58a6ff"),
            (r.rodata_bytes, "#a371f7"),
            (r.data_bytes, "#f0883e"),
            (r.bss_bytes, "#3fb950"),
            (r.other_bytes, "#39c5cf"),
        ];
        let mut cursor = 0.0f64;
        let max_px = bar_w as f64;
        for (bytes, color) in segs {
            if bytes == 0 || cursor >= max_px {
                continue;
            }
            let raw_w = (bytes as f64 / limit) * max_px;
            let seg_w = raw_w.min(max_px - cursor);
            if seg_w >= 0.5 {
                let _ = writeln!(
                    out,
                    "  <rect x=\"{:.1}\" y=\"{bar_y}\" width=\"{:.1}\" height=\"{bar_h}\" fill=\"{color}\"/>",
                    (bar_x as f64) + cursor,
                    seg_w
                );
                cursor += seg_w;
            }
        }
        // Red overrun stripe at right edge when used > limit
        if r.used_bytes > r.limit_bytes {
            let _ = writeln!(
                out,
                "  <rect x=\"{}\" y=\"{bar_y}\" width=\"6\" height=\"{bar_h}\" fill=\"#f85149\"/>",
                bar_x + bar_w - 6
            );
        }

        // Warn & Fail threshold vertical ticks
        let warn_x = (bar_x as f64) + (f64::from(r.warn_pct_x10) / 1000.0) * max_px;
        let fail_x = (bar_x as f64) + (f64::from(r.fail_pct_x10) / 1000.0) * max_px;
        let _ = writeln!(
            out,
            "  <line x1=\"{warn_x:.1}\" y1=\"{}\" x2=\"{warn_x:.1}\" y2=\"{}\" stroke=\"#d29922\" stroke-width=\"1.5\" stroke-dasharray=\"3,2\"/>",
            bar_y - 2,
            bar_y + bar_h + 2
        );
        let _ = writeln!(
            out,
            "  <line x1=\"{fail_x:.1}\" y1=\"{}\" x2=\"{fail_x:.1}\" y2=\"{}\" stroke=\"#f85149\" stroke-width=\"1.5\" stroke-dasharray=\"3,2\"/>",
            bar_y - 2,
            bar_y + bar_h + 2
        );

        let summary = format!(
            "[{}] {} / {} ({}.{}%)",
            r.status.badge(),
            fmt_bytes_short(r.used_bytes),
            fmt_bytes_short(r.limit_bytes),
            r.used_pct_x10 / 10,
            r.used_pct_x10 % 10
        );
        let _ = writeln!(
            out,
            "  <text x=\"{text_x}\" y=\"{}\" fill=\"{status_color}\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{}</text>",
            bar_y + 15,
            escape_xml(&summary)
        );
    }

    let _ = writeln!(
        out,
        "  <text x=\"18\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"10\">ELF {} | {} regions ({} pass, {} warn, {} fail)</text>",
        height - 12,
        &report.elf_sha256[..12],
        report.region_count,
        report.pass_count,
        report.warn_count,
        report.fail_count
    );
    out.push_str("</svg>\n");
    out
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err("artifact path does not exist".into());
    }
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if meta.file_type().is_symlink() {
                return Err("symlink inside artifact tree is forbidden".into());
            }
            if meta.is_dir() {
                walk(&p, found)?;
            } else if meta.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    walk(path, &mut files)?;
    if files.len() == 1 {
        return Ok(files.remove(0));
    }
    Err(format!(
        "artifact directory has {} files; expected a single ELF file",
        files.len()
    ))
}

fn run_memory_budget(
    node_name: &'static str,
    store: &str,
    elf: Artifact,
    regions_json: &str,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(node_name))?;
    let fail = |msg: String| StepError::body(node_name, msg);

    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;
    let specs = parse_memory_regions_json(regions_json).map_err(fail)?;

    let canonical_spec: String = specs
        .iter()
        .map(|s| {
            format!(
                "{}:{}:{}:{}:{}:{:?}:{:?}",
                s.name,
                s.limit_bytes,
                s.warn_pct_x10,
                s.fail_pct_x10,
                s.sections.join(","),
                s.addr_start,
                s.addr_end
            )
        })
        .collect::<Vec<_>>()
        .join("|");

    let key = KeyBuilder::new(node_name, RECIPE_VERSION)
        .config("regions", canonical_spec)
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("elf", elf_obj.digest)
        .finish();

    let made = Step::new(&store, cx, node_name, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("svg", Path::new(SVG_FILE)),
        ],
        |work| {
            let elf_file = resolve_artifact_file(&store.path(&elf_obj)).map_err(fail)?;
            let bytes = std::fs::read(&elf_file).map_err(|e| fail(format!("reading elf: {e}")))?;
            let report = evaluate_memory_budget_bytes(&bytes, &specs).map_err(fail)?;

            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "memory budget exceeded ({} failed region(s)): {}",
                    report.fail_count,
                    report.violations.join("; ")
                )));
            }

            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push('\n');
            let md = render_memory_budget_markdown(&report);
            let svg = render_memory_budget_svg(&report);

            write_file_0644(&work.dir().join(REPORT_FILE), json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SVG_FILE), svg.as_bytes()).map_err(fail)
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
        Artifact {
            kind: ArtifactKind::parse("svg"),
            object: made.outputs["svg"].into(),
        },
    ))
}

/// Evaluates an ELF32/ELF64 binary against caller-defined memory regions
/// (`flash`, `iram`, `dram`, `psram`, `rtc_fast`, etc.), emitting
/// `memory-budget.json` (`gaia.memory-budget` v1), `memory-budget.md`, and
/// dark-mode `memory-budget.svg`.
#[node(
    id = "gaia.firmware.memory-budget",
    inputs(store, elf, regions_json, fail_on_violation),
    outputs(report, summary, svg)
)]
pub fn firmware_memory_budget(
    store: &str,
    elf: Artifact,
    regions_json: &str,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    run_memory_budget(GEN_NAME, store, elf, regions_json, fail_on_violation, cx)
}

/// Fail-closed CI gate evaluating an ELF32/ELF64 binary against caller-defined
/// memory regions. Fails the step if any region exceeds `limit_bytes` or
/// `fail_pct`; emits `memory-budget.json`, `memory-budget.md`, and
/// `memory-budget.svg` when passing.
#[node(
    id = "gaia.check.memory-budget",
    inputs(store, elf, regions_json),
    outputs(report, summary, svg)
)]
pub fn check_memory_budget(
    store: &str,
    elf: Artifact,
    regions_json: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    run_memory_budget(CHECK_NAME, store, elf, regions_json, true, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::EM_RISCV;

    fn build_region_elf(
        text: u32,
        rodata: u32,
        iram: u32,
        data: u32,
        bss: u32,
        noinit: u32,
        rtc: u32,
    ) -> Vec<u8> {
        // Minimal valid ELF32 little-endian with named SHF_ALLOC sections:
        // 0: NULL, 1: .text, 2: .rodata, 3: .iram0.text, 4: .data, 5: .bss, 6: .noinit, 7: .rtc.data, 8: .shstrtab
        let mut shstrtab = vec![0u8];
        let mut add_str = |s: &str| -> u32 {
            let off = shstrtab.len() as u32;
            shstrtab.extend_from_slice(s.as_bytes());
            shstrtab.push(0);
            off
        };
        let n_text = add_str(".text");
        let n_rodata = add_str(".rodata");
        let n_iram = add_str(".iram0.text");
        let n_data = add_str(".data");
        let n_bss = add_str(".bss");
        let n_noinit = add_str(".noinit");
        let n_rtc = add_str(".rtc.data");
        let n_shstr = add_str(".shstrtab");

        let mut buf = vec![0u8; 52];
        let mut alloc = |size: u32| -> u32 {
            let off = buf.len() as u32;
            buf.resize(buf.len() + size as usize, 0xAA);
            off
        };
        let off_text = alloc(text);
        let off_rodata = alloc(rodata);
        let off_iram = alloc(iram);
        let off_data = alloc(data);
        let off_rtc = alloc(rtc);
        let off_shstr = buf.len() as u32;
        buf.extend_from_slice(&shstrtab);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        let shoff = buf.len() as u32;

        // ELF32 header
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELFCLASS32
        buf[5] = 1; // ELFDATA2LSB
        buf[6] = 1; // EV_CURRENT
        buf[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
        buf[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());
        buf[40..42].copy_from_slice(&52u16.to_le_bytes());
        buf[46..48].copy_from_slice(&40u16.to_le_bytes());
        buf[48..50].copy_from_slice(&9u16.to_le_bytes()); // 9 sections
        buf[50..52].copy_from_slice(&8u16.to_le_bytes()); // shstrndx = 8

        let mut push_sh = |name: u32, kind: u32, flags: u32, addr: u32, off: u32, size: u32| {
            let mut sh = [0u8; 40];
            sh[0..4].copy_from_slice(&name.to_le_bytes());
            sh[4..8].copy_from_slice(&kind.to_le_bytes());
            sh[8..12].copy_from_slice(&flags.to_le_bytes());
            sh[12..16].copy_from_slice(&addr.to_le_bytes());
            sh[16..20].copy_from_slice(&off.to_le_bytes());
            sh[20..24].copy_from_slice(&size.to_le_bytes());
            buf.extend_from_slice(&sh);
        };
        const SHT_PROGBITS: u32 = 1;
        const SHT_STRTAB: u32 = 3;
        const SHT_NOBITS: u32 = 8;
        const SHF_WRITE: u32 = 1;
        const SHF_ALLOC: u32 = 2;
        const SHF_EXEC: u32 = 4;

        push_sh(0, 0, 0, 0, 0, 0);
        push_sh(
            n_text,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_EXEC,
            0x4200_0000,
            off_text,
            text,
        );
        push_sh(
            n_rodata,
            SHT_PROGBITS,
            SHF_ALLOC,
            0x3C00_0000,
            off_rodata,
            rodata,
        );
        push_sh(
            n_iram,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_EXEC,
            0x4037_8000,
            off_iram,
            iram,
        );
        push_sh(
            n_data,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_WRITE,
            0x3FC8_8000,
            off_data,
            data,
        );
        push_sh(
            n_bss,
            SHT_NOBITS,
            SHF_ALLOC | SHF_WRITE,
            0x3FC8_9000,
            0,
            bss,
        );
        push_sh(
            n_noinit,
            SHT_NOBITS,
            SHF_ALLOC | SHF_WRITE,
            0x3FC8_A000,
            0,
            noinit,
        );
        push_sh(
            n_rtc,
            SHT_PROGBITS,
            SHF_ALLOC | SHF_WRITE,
            0x5000_0000,
            off_rtc,
            rtc,
        );
        push_sh(n_shstr, SHT_STRTAB, 0, 0, off_shstr, shstrtab.len() as u32);
        buf
    }

    #[test]
    fn evaluates_regions_warn_pass_fail_renders_dark_svg_and_reproduces_across_stores() {
        let elf = build_region_elf(1200, 400, 700, 200, 300, 100, 256);
        let regions_pass = r#"[
            {"name": "flash", "limit_bytes": "4K", "warn_pct": 75, "fail_pct": 95},
            {"name": "iram", "limit_bytes": 1024, "warn_pct": 60, "fail_pct": 90},
            {"name": "dram", "limit_bytes": "2K", "warn_pct": 80, "fail_pct": 95},
            {"name": "rtc_fast", "limit_bytes": 1024, "warn_pct": 80, "fail_pct": 95}
        ]"#;

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let elf_path = root.join("fw.elf");
        std::fs::write(&elf_path, &elf).expect("write elf");

        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let run = |store: &Store, sp: &str| {
            let elf_art = Artifact {
                kind: ArtifactKind::parse("elf"),
                object: store.put_file(&elf_path).expect("put elf").into(),
            };
            check_memory_budget(sp, elf_art, regions_pass, &Ctx::new()).expect("check pass")
        };

        let (rep_a, md_a, svg_a) = run(&store_a, &sa);
        let (rep_b, md_b, svg_b) = run(&store_b, &sb);
        assert_eq!(rep_a.object, rep_b.object, "JSON must reproduce");
        assert_eq!(md_a.object, md_b.object, "MD must reproduce");
        assert_eq!(svg_a.object, svg_b.object, "SVG must reproduce");

        let report: MemoryBudgetReport = serde_json::from_slice(
            &std::fs::read(rep_a.object.path_in(&store_a).expect("rep")).expect("read rep"),
        )
        .expect("parse rep");
        assert_eq!(report.format, MEMORY_BUDGET_FORMAT);
        assert_eq!(report.version, MEMORY_BUDGET_VERSION);
        assert!(report.passed);
        assert_eq!(report.region_count, 4);
        assert_eq!(report.pass_count, 3);
        assert_eq!(report.warn_count, 1); // iram 700/1024 = 68.4% >= 60% warn!
        assert_eq!(report.fail_count, 0);
        assert_eq!(report.regions[0].used_bytes, 1800); // .text 1200 + .rodata 400 + .data 200
        assert_eq!(report.regions[1].status, MemoryBudgetStatus::Warn);
        assert_eq!(report.regions[2].used_bytes, 600); // .data 200 + .bss 300 + .noinit 100
        assert_eq!(report.regions[3].used_bytes, 256); // .rtc.data 256

        let svg = std::fs::read_to_string(svg_a.object.path_in(&store_a).expect("svg"))
            .expect("read svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.trim_end().ends_with("</svg>"));
        assert!(svg.contains("#0d1117"));
        assert!(svg.contains("Gaia ELF Memory Region Headroom"));
        assert!(svg.contains("flash"));
        assert!(svg.contains("iram"));
        assert!(!svg.contains("<script"));
        assert!(!svg.contains(&root.display().to_string()));

        // Fail closed when fail_pct or limit_bytes is exceeded!
        let regions_over = r#"[
            {"name": "iram", "limit_bytes": 512, "warn_pct": 70, "fail_pct": 90}
        ]"#;
        let elf_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&elf_path).expect("put elf").into(),
        };
        let err = check_memory_budget(&sa, elf_art.clone(), regions_over, &Ctx::new())
            .expect_err("overrun must fail closed");
        assert!(err.to_string().contains("iram"), "{err}");

        // Report-only mode emits passed=false with violations
        let (nf_rep, _, _) = firmware_memory_budget(&sa, elf_art, regions_over, false, &Ctx::new())
            .expect("report-only succeeds");
        let nf: MemoryBudgetReport = serde_json::from_slice(
            &std::fs::read(nf_rep.object.path_in(&store_a).expect("nf")).expect("read nf"),
        )
        .expect("parse nf");
        assert!(!nf.passed);
        assert_eq!(nf.fail_count, 1);
        assert_eq!(nf.violations.len(), 1);
    }
}
