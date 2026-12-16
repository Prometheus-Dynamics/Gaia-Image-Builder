//! `gaia.firmware.bloat-diff`: pure-Rust, zero-unsafe symbol- and crate-level
//! ELF32/ELF64 firmware bloat comparator (schema `gaia.bloat-diff` v1).
//!
//! Compares two bare-metal ELFs (`baseline` vs `candidate`) across `.text`,
//! `.rodata`, `.data`, and `.bss`, attributing every symbol to its owning Rust
//! crate (RFC 2603 v0, legacy `_ZN...`, demangled paths, or `[c/asm]`),
//! surfacing top-N (default 20) added, grown, shrunk, and removed functions
//! alongside per-crate byte deltas, and enforcing optional fail-closed
//! `max_flash_growth_bytes` / `max_ram_growth_bytes` regression caps.
//!
//! Emits three deterministic, cross-store byte-reproducible artifacts with zero
//! host paths and zero timestamps:
//! - `report`: `bloat-diff.json` (`gaia.bloat-diff` v1)
//! - `summary`: `bloat-diff.md` (PR-ready Markdown breakdown)
//! - `svg`: `bloat-diff.svg` (dark-mode Flash waterfall chart)

use crate::bloat::extract_crate_name;
use crate::elf::{SectionCategory, analyze, machine_name};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.firmware.bloat-diff";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "bloat-diff.json";
const SUMMARY_FILE: &str = "bloat-diff.md";
const SVG_FILE: &str = "bloat-diff.svg";
const DEFAULT_TOP_N: usize = 20;

/// Schema identifier of [`BloatDiffReport`].
pub const BLOAT_DIFF_FORMAT: &str = "gaia.bloat-diff";
/// Schema version of [`BloatDiffReport`].
pub const BLOAT_DIFF_VERSION: u32 = 1;

/// Change classification for one ELF symbol between `baseline` and `candidate`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BloatSymbolStatus {
    Added,
    Grown,
    Shrunk,
    Removed,
}

impl BloatSymbolStatus {
    /// Lowercase status string matching JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Grown => "grown",
            Self::Shrunk => "shrunk",
            Self::Removed => "removed",
        }
    }
}

/// One symbol-level size delta between `baseline` and `candidate`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatSymbolDelta {
    pub name: String,
    pub crate_name: String,
    pub section: String,
    pub category: SectionCategory,
    pub status: BloatSymbolStatus,
    pub baseline_bytes: u64,
    pub candidate_bytes: u64,
    pub delta_bytes: i64,
}

/// Per-crate `.text`/`.rodata`/`.data`/`.bss`/`flash`/`ram` byte delta.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatCrateDelta {
    pub name: String,
    pub baseline_flash_bytes: u64,
    pub candidate_flash_bytes: u64,
    pub flash_delta: i64,
    pub baseline_ram_bytes: u64,
    pub candidate_ram_bytes: u64,
    pub ram_delta: i64,
    pub text_delta: i64,
    pub rodata_delta: i64,
    pub data_delta: i64,
    pub bss_delta: i64,
}

/// Optional flash and RAM growth caps for [`diff_elf_bloat_bytes`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BloatDiffCaps {
    /// Maximum allowed flash growth in bytes (`< 0` disables; `0` forbids any growth).
    pub max_flash_growth_bytes: i64,
    /// Maximum allowed RAM growth in bytes (`< 0` disables; `0` forbids any growth).
    pub max_ram_growth_bytes: i64,
}

/// Deterministic symbol- and crate-level ELF bloat diff report (`bloat-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BloatDiffReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub arch: String,
    pub baseline_sha256: String,
    pub candidate_sha256: String,
    pub baseline_text_bytes: u64,
    pub candidate_text_bytes: u64,
    pub text_delta: i64,
    pub baseline_rodata_bytes: u64,
    pub candidate_rodata_bytes: u64,
    pub rodata_delta: i64,
    pub baseline_data_bytes: u64,
    pub candidate_data_bytes: u64,
    pub data_delta: i64,
    pub baseline_bss_bytes: u64,
    pub candidate_bss_bytes: u64,
    pub bss_delta: i64,
    pub baseline_flash_bytes: u64,
    pub candidate_flash_bytes: u64,
    pub flash_delta: i64,
    pub baseline_ram_bytes: u64,
    pub candidate_ram_bytes: u64,
    pub ram_delta: i64,
    pub added_count: usize,
    pub grown_count: usize,
    pub shrunk_count: usize,
    pub removed_count: usize,
    pub unchanged_count: usize,
    pub crates: Vec<BloatCrateDelta>,
    pub top_added: Vec<BloatSymbolDelta>,
    pub top_grown: Vec<BloatSymbolDelta>,
    pub top_shrunk: Vec<BloatSymbolDelta>,
    pub top_removed: Vec<BloatSymbolDelta>,
    pub top_changes: Vec<BloatSymbolDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

fn signed_delta(base: u64, cand: u64) -> i64 {
    let d = i128::from(cand) - i128::from(base);
    d.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

fn fmt_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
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

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!(
            "artifact path `{}` is not a file or directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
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
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact tree contains no regular file".into()),
        many => Err(format!(
            "artifact tree contains {} regular files (expected exactly 1)",
            many.len()
        )),
    }
}

/// Compares `baseline` and `candidate` ELF32/ELF64 binaries symbol-by-symbol
/// and crate-by-crate into a deterministic [`BloatDiffReport`].
pub fn diff_elf_bloat_bytes(
    baseline: &[u8],
    candidate: &[u8],
    top_n: usize,
    caps: BloatDiffCaps,
) -> Result<BloatDiffReport, String> {
    let base_sha = Digest::of_bytes(baseline).hex();
    let cand_sha = Digest::of_bytes(candidate).hex();

    let base_rep = analyze("baseline.elf", &base_sha, baseline, usize::MAX)
        .map_err(|e| format!("analyzing baseline ELF: {e}"))?;
    let cand_rep = analyze("candidate.elf", &cand_sha, candidate, usize::MAX)
        .map_err(|e| format!("analyzing candidate ELF: {e}"))?;

    let cap = if top_n == 0 { DEFAULT_TOP_N } else { top_n };

    // Key symbols by (name, category) so symbols moving between .text/.rodata/.data/.bss stay distinct.
    #[derive(Default)]
    struct SymAcc {
        section: String,
        base_bytes: u64,
        cand_bytes: u64,
    }
    let mut sym_map: BTreeMap<(String, SectionCategory), SymAcc> = BTreeMap::new();
    // Per-crate accumulators: [text, rodata, data, bss] for (base, cand).
    let mut crate_map: BTreeMap<String, ([u64; 4], [u64; 4])> = BTreeMap::new();

    let add_crate = |map: &mut BTreeMap<String, ([u64; 4], [u64; 4])>,
                     name: &str,
                     cat: SectionCategory,
                     sz: u64,
                     is_cand: bool| {
        let idx = match cat {
            SectionCategory::Text => 0,
            SectionCategory::Rodata => 1,
            SectionCategory::Data => 2,
            SectionCategory::Bss => 3,
            SectionCategory::Other => return,
        };
        let slot = map.entry(name.to_string()).or_insert(([0; 4], [0; 4]));
        if is_cand {
            slot.1[idx] = slot.1[idx].saturating_add(sz);
        } else {
            slot.0[idx] = slot.0[idx].saturating_add(sz);
        }
    };

    for s in &base_rep.top_symbols {
        let cr = extract_crate_name(&s.name);
        add_crate(&mut crate_map, &cr, s.category, s.size, false);
        let acc = sym_map.entry((s.name.clone(), s.category)).or_default();
        if acc.section.is_empty() {
            acc.section = s.section.clone();
        }
        acc.base_bytes = acc.base_bytes.saturating_add(s.size);
    }
    for s in &cand_rep.top_symbols {
        let cr = extract_crate_name(&s.name);
        add_crate(&mut crate_map, &cr, s.category, s.size, true);
        let acc = sym_map.entry((s.name.clone(), s.category)).or_default();
        acc.section = s.section.clone();
        acc.cand_bytes = acc.cand_bytes.saturating_add(s.size);
    }

    let mut added = Vec::new();
    let mut grown = Vec::new();
    let mut shrunk = Vec::new();
    let mut removed = Vec::new();
    let mut unchanged_count = 0usize;

    for ((name, category), acc) in sym_map {
        let delta = signed_delta(acc.base_bytes, acc.cand_bytes);
        if delta == 0 {
            unchanged_count += 1;
            continue;
        }
        let status = match (acc.base_bytes, acc.cand_bytes) {
            (0, _) => BloatSymbolStatus::Added,
            (_, 0) => BloatSymbolStatus::Removed,
            (b, c) if c > b => BloatSymbolStatus::Grown,
            _ => BloatSymbolStatus::Shrunk,
        };
        let rec = BloatSymbolDelta {
            crate_name: extract_crate_name(&name),
            name,
            section: acc.section,
            category,
            status,
            baseline_bytes: acc.base_bytes,
            candidate_bytes: acc.cand_bytes,
            delta_bytes: delta,
        };
        match status {
            BloatSymbolStatus::Added => added.push(rec),
            BloatSymbolStatus::Grown => grown.push(rec),
            BloatSymbolStatus::Shrunk => shrunk.push(rec),
            BloatSymbolStatus::Removed => removed.push(rec),
        }
    }

    let added_count = added.len();
    let grown_count = grown.len();
    let shrunk_count = shrunk.len();
    let removed_count = removed.len();

    let mut all_changes =
        Vec::with_capacity(added_count + grown_count + shrunk_count + removed_count);
    all_changes.extend(added.iter().cloned());
    all_changes.extend(grown.iter().cloned());
    all_changes.extend(shrunk.iter().cloned());
    all_changes.extend(removed.iter().cloned());

    added.sort_by(|a, b| {
        b.delta_bytes
            .cmp(&a.delta_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    grown.sort_by(|a, b| {
        b.delta_bytes
            .cmp(&a.delta_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    shrunk.sort_by(|a, b| {
        a.delta_bytes
            .cmp(&b.delta_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    removed.sort_by(|a, b| {
        a.delta_bytes
            .cmp(&b.delta_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    all_changes.sort_by(|a, b| {
        b.delta_bytes
            .unsigned_abs()
            .cmp(&a.delta_bytes.unsigned_abs())
            .then_with(|| b.delta_bytes.cmp(&a.delta_bytes))
            .then_with(|| a.name.cmp(&b.name))
    });

    added.truncate(cap);
    grown.truncate(cap);
    shrunk.truncate(cap);
    removed.truncate(cap);
    all_changes.truncate(cap);

    let mut crates: Vec<BloatCrateDelta> = crate_map
        .into_iter()
        .map(|(name, (b, c))| {
            let b_flash = b[0].saturating_add(b[1]).saturating_add(b[2]);
            let c_flash = c[0].saturating_add(c[1]).saturating_add(c[2]);
            let b_ram = b[2].saturating_add(b[3]);
            let c_ram = c[2].saturating_add(c[3]);
            BloatCrateDelta {
                name,
                baseline_flash_bytes: b_flash,
                candidate_flash_bytes: c_flash,
                flash_delta: signed_delta(b_flash, c_flash),
                baseline_ram_bytes: b_ram,
                candidate_ram_bytes: c_ram,
                ram_delta: signed_delta(b_ram, c_ram),
                text_delta: signed_delta(b[0], c[0]),
                rodata_delta: signed_delta(b[1], c[1]),
                data_delta: signed_delta(b[2], c[2]),
                bss_delta: signed_delta(b[3], c[3]),
            }
        })
        .filter(|c| c.flash_delta != 0 || c.ram_delta != 0)
        .collect();
    crates.sort_by(|a, b| {
        b.flash_delta
            .unsigned_abs()
            .cmp(&a.flash_delta.unsigned_abs())
            .then_with(|| b.ram_delta.unsigned_abs().cmp(&a.ram_delta.unsigned_abs()))
            .then_with(|| a.name.cmp(&b.name))
    });

    let text_delta = signed_delta(base_rep.text_bytes, cand_rep.text_bytes);
    let rodata_delta = signed_delta(base_rep.rodata_bytes, cand_rep.rodata_bytes);
    let data_delta = signed_delta(base_rep.data_bytes, cand_rep.data_bytes);
    let bss_delta = signed_delta(base_rep.bss_bytes, cand_rep.bss_bytes);
    let flash_delta = signed_delta(base_rep.flash_bytes, cand_rep.flash_bytes);
    let ram_delta = signed_delta(base_rep.ram_bytes, cand_rep.ram_bytes);

    let mut violations = Vec::new();
    if caps.max_flash_growth_bytes >= 0 && flash_delta > caps.max_flash_growth_bytes {
        violations.push(format!(
            "flash growth {} B exceeds max_flash_growth_bytes ({} B)",
            fmt_signed(flash_delta),
            caps.max_flash_growth_bytes
        ));
    }
    if caps.max_ram_growth_bytes >= 0 && ram_delta > caps.max_ram_growth_bytes {
        violations.push(format!(
            "RAM growth {} B exceeds max_ram_growth_bytes ({} B)",
            fmt_signed(ram_delta),
            caps.max_ram_growth_bytes
        ));
    }
    let passed = violations.is_empty();

    Ok(BloatDiffReport {
        format: BLOAT_DIFF_FORMAT.into(),
        version: BLOAT_DIFF_VERSION,
        passed,
        arch: machine_name(cand_rep.machine).into(),
        baseline_sha256: base_sha,
        candidate_sha256: cand_sha,
        baseline_text_bytes: base_rep.text_bytes,
        candidate_text_bytes: cand_rep.text_bytes,
        text_delta,
        baseline_rodata_bytes: base_rep.rodata_bytes,
        candidate_rodata_bytes: cand_rep.rodata_bytes,
        rodata_delta,
        baseline_data_bytes: base_rep.data_bytes,
        candidate_data_bytes: cand_rep.data_bytes,
        data_delta,
        baseline_bss_bytes: base_rep.bss_bytes,
        candidate_bss_bytes: cand_rep.bss_bytes,
        bss_delta,
        baseline_flash_bytes: base_rep.flash_bytes,
        candidate_flash_bytes: cand_rep.flash_bytes,
        flash_delta,
        baseline_ram_bytes: base_rep.ram_bytes,
        candidate_ram_bytes: cand_rep.ram_bytes,
        ram_delta,
        added_count,
        grown_count,
        shrunk_count,
        removed_count,
        unchanged_count,
        crates,
        top_added: added,
        top_grown: grown,
        top_shrunk: shrunk,
        top_removed: removed,
        top_changes: all_changes,
        violations,
    })
}

fn push_sym_table(out: &mut String, title: &str, rows: &[BloatSymbolDelta]) {
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(out, "\n## {title}\n");
    out.push_str("| Symbol | Crate | Section | Base (B) | Cand (B) | Delta (B) |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: |\n");
    for s in rows {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | {} | {} | {} |",
            s.name,
            s.crate_name,
            s.section,
            s.baseline_bytes,
            s.candidate_bytes,
            fmt_signed(s.delta_bytes)
        );
    }
}

/// Renders [`BloatDiffReport`] as deterministic PR-ready Markdown.
pub fn render_bloat_diff_markdown(report: &BloatDiffReport) -> String {
    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "# Firmware Symbol Bloat Diff ({}) — **{}**\n",
        report.arch,
        if report.passed { "PASS" } else { "FAIL" }
    );
    let _ = writeln!(
        out,
        "- Baseline: `{}` | Candidate: `{}`",
        &report.baseline_sha256[..12.min(report.baseline_sha256.len())],
        &report.candidate_sha256[..12.min(report.candidate_sha256.len())]
    );
    let _ = writeln!(
        out,
        "- **Flash:** {} -> {} (**{} B**) | **RAM:** {} -> {} (**{} B**)",
        report.baseline_flash_bytes,
        report.candidate_flash_bytes,
        fmt_signed(report.flash_delta),
        report.baseline_ram_bytes,
        report.candidate_ram_bytes,
        fmt_signed(report.ram_delta)
    );
    let _ = writeln!(
        out,
        "- Sections: `.text` {} B | `.rodata` {} B | `.data` {} B | `.bss` {} B",
        fmt_signed(report.text_delta),
        fmt_signed(report.rodata_delta),
        fmt_signed(report.data_delta),
        fmt_signed(report.bss_delta)
    );
    let _ = writeln!(
        out,
        "- Symbols: {} added, {} grown, {} shrunk, {} removed, {} unchanged",
        report.added_count,
        report.grown_count,
        report.shrunk_count,
        report.removed_count,
        report.unchanged_count
    );

    if !report.violations.is_empty() {
        out.push_str("\n## Budget Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }

    if !report.crates.is_empty() {
        out.push_str("\n## Per-Crate Byte Deltas\n\n");
        out.push_str("| Crate | .text | .rodata | .data | .bss | Flash Delta | RAM Delta |\n");
        out.push_str("| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
        for c in &report.crates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} |",
                c.name,
                fmt_signed(c.text_delta),
                fmt_signed(c.rodata_delta),
                fmt_signed(c.data_delta),
                fmt_signed(c.bss_delta),
                fmt_signed(c.flash_delta),
                fmt_signed(c.ram_delta)
            );
        }
    }

    push_sym_table(&mut out, "Top Added Functions / Symbols", &report.top_added);
    push_sym_table(&mut out, "Top Grown Functions / Symbols", &report.top_grown);
    push_sym_table(
        &mut out,
        "Top Shrunk Functions / Symbols",
        &report.top_shrunk,
    );
    push_sym_table(
        &mut out,
        "Top Removed Functions / Symbols",
        &report.top_removed,
    );
    out
}

/// Renders [`BloatDiffReport`] as a standalone dark-mode SVG Flash waterfall
/// chart (`bloat-diff.svg`, zero external fonts, zero timestamps, zero host paths).
pub fn render_bloat_diff_svg(report: &BloatDiffReport) -> String {
    // Waterfall steps: Baseline Flash -> per-crate flash deltas (up to 12 largest) -> Other crates -> Candidate Flash.
    let mut steps: Vec<(String, i64, bool)> = Vec::new();
    steps.push((
        "Baseline Flash".into(),
        report.baseline_flash_bytes as i64,
        true,
    ));

    let max_crates = 12usize;
    let flash_crates: Vec<&BloatCrateDelta> = report
        .crates
        .iter()
        .filter(|c| c.flash_delta != 0)
        .collect();
    let mut other_delta = 0i64;
    for (idx, c) in flash_crates.iter().enumerate() {
        if idx < max_crates {
            steps.push((c.name.clone(), c.flash_delta, false));
        } else {
            other_delta = other_delta.saturating_add(c.flash_delta);
        }
    }
    if other_delta != 0 {
        steps.push(("(other crates)".into(), other_delta, false));
    }
    // Account for any unattributed section delta so waterfall lands exactly on Candidate Flash.
    let crate_sum: i64 = flash_crates.iter().map(|c| c.flash_delta).sum();
    let unattributed = report.flash_delta.saturating_sub(crate_sum);
    if unattributed != 0 {
        steps.push(("(unattributed)".into(), unattributed, false));
    }
    steps.push((
        "Candidate Flash".into(),
        report.candidate_flash_bytes as i64,
        true,
    ));

    // Compute running min/max for waterfall X scaling.
    let mut running = 0i64;
    let mut max_val = report
        .baseline_flash_bytes
        .max(report.candidate_flash_bytes)
        .max(1) as i64;
    let mut spans: Vec<(String, i64, i64, i64, bool)> = Vec::with_capacity(steps.len());
    for (label, val, is_total) in steps {
        if is_total {
            spans.push((label, 0, val, val, true));
            running = val;
        } else {
            let start = running;
            let end = (running + val).max(0);
            max_val = max_val.max(start).max(end);
            spans.push((label, start, end, val, false));
            running = end;
        }
    }

    let width = 960u32;
    let row_h = 30u32;
    let header_h = 92u32;
    let footer_h = 28u32;
    let height = header_h + (spans.len() as u32) * row_h + footer_h;
    let chart_x = 220.0f64;
    let chart_w = 560.0f64;
    let scale = chart_w / (max_val.max(1) as f64);

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    );
    out.push_str("<style>text{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;fill:#e6edf3}.muted{fill:#8b949e;font-size:11px}.title{font-size:15px;font-weight:700}.lbl{font-size:11.5px;font-weight:600}.val{font-size:11px;fill:#c9d1d9}</style>\n");
    let _ = writeln!(
        out,
        "<rect width=\"{width}\" height=\"{height}\" rx=\"10\" fill=\"#0d1117\" stroke=\"#30363d\"/>"
    );

    let badge_col = if report.passed { "#2ea043" } else { "#f85149" };
    let badge_txt = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"30\" class=\"title\">Gaia ELF Flash Bloat Waterfall ({})</text>",
        escape_xml(&report.arch)
    );
    let _ = writeln!(
        out,
        "<rect x=\"872\" y=\"14\" width=\"64\" height=\"22\" rx=\"11\" fill=\"{badge_col}\"/><text x=\"888\" y=\"29\" class=\"lbl\">{badge_txt}</text>"
    );
    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"50\" class=\"muted\">Flash: {} -&gt; {} ({} B) | RAM: {} -&gt; {} ({} B) | .text {} | .rodata {} | .data {} | .bss {}</text>",
        report.baseline_flash_bytes,
        report.candidate_flash_bytes,
        fmt_signed(report.flash_delta),
        report.baseline_ram_bytes,
        report.candidate_ram_bytes,
        fmt_signed(report.ram_delta),
        fmt_signed(report.text_delta),
        fmt_signed(report.rodata_delta),
        fmt_signed(report.data_delta),
        fmt_signed(report.bss_delta)
    );

    // Legend
    for (lx, col, name) in [
        (24, "#58a6ff", "Total"),
        (98, "#f85149", "Growth (+B)"),
        (206, "#3fb950", "Shrink (-B)"),
    ] {
        let _ = writeln!(
            out,
            "<rect x=\"{lx}\" y=\"62\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{col}\"/><text x=\"{}\" y=\"71\" class=\"muted\">{name}</text>",
            lx + 15
        );
    }

    for (idx, (label, start, end, delta, is_total)) in spans.iter().enumerate() {
        let y = header_h + (idx as u32) * row_h;
        let lbl_trunc: String = label.chars().take(24).collect();
        let _ = writeln!(
            out,
            "<text x=\"24\" y=\"{}\" class=\"lbl\">{}</text>",
            y + 15,
            escape_xml(&lbl_trunc)
        );
        let _ = writeln!(
            out,
            "<rect x=\"{chart_x:.1}\" y=\"{}\" width=\"{chart_w:.1}\" height=\"16\" rx=\"3\" fill=\"#161b22\" stroke=\"#21262d\"/>",
            y + 3
        );
        let lo = (*start).min(*end).max(0) as f64;
        let hi = (*start).max(*end).max(0) as f64;
        let bx = chart_x + lo * scale;
        let bw = ((hi - lo) * scale).max(2.0).min(chart_w - (lo * scale));
        let col = if *is_total {
            "#58a6ff"
        } else if *delta > 0 {
            "#f85149"
        } else {
            "#3fb950"
        };
        let _ = writeln!(
            out,
            "<rect x=\"{bx:.1}\" y=\"{}\" width=\"{bw:.1}\" height=\"16\" rx=\"3\" fill=\"{col}\"/>",
            y + 3
        );
        let val_str = if *is_total {
            format!("{delta} B")
        } else {
            format!("{} B", fmt_signed(*delta))
        };
        let _ = writeln!(
            out,
            "<text x=\"794\" y=\"{}\" class=\"val\">{}</text>",
            y + 15,
            escape_xml(&val_str)
        );
    }

    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"{}\" class=\"muted\">Generated deterministically by gaia.firmware.bloat-diff — zero host paths, zero timestamps</text>",
        height - 10
    );
    out.push_str("</svg>\n");
    out
}

/// Pure-Rust symbol-level ELF32/ELF64 bloat comparator node emitting
/// `bloat-diff.json` (`report`), `bloat-diff.md` (`summary`), and dark-mode
/// waterfall `bloat-diff.svg` (`svg`), with optional fail-closed flash/RAM
/// growth regression caps.
#[node(
    id = "gaia.firmware.bloat-diff",
    inputs(
        store,
        baseline,
        candidate,
        max_flash_growth_bytes,
        max_ram_growth_bytes,
        fail_on_regression,
        top_n
    ),
    outputs(report, summary, svg)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_bloat_diff(
    store: &str,
    baseline: Artifact,
    candidate: Artifact,
    max_flash_growth_bytes: i64,
    max_ram_growth_bytes: i64,
    fail_on_regression: bool,
    top_n: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` artifact is not in the store".into()))?;
    let cand_obj = candidate
        .object
        .object_ref()
        .ok_or_else(|| fail("`candidate` artifact is not in the store".into()))?;
    let eff_top = if top_n == 0 {
        DEFAULT_TOP_N
    } else {
        usize::try_from(top_n).unwrap_or(DEFAULT_TOP_N)
    };

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("max_flash_growth_bytes", max_flash_growth_bytes.to_string())
        .config("max_ram_growth_bytes", max_ram_growth_bytes.to_string())
        .config(
            "fail_on_regression",
            if fail_on_regression { "true" } else { "false" },
        )
        .config("top_n", eff_top.to_string())
        .input("baseline", base_obj.digest)
        .input("candidate", cand_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("svg", Path::new(SVG_FILE)),
        ],
        |work| {
            let base_p = resolve_artifact_file(&store.path(&base_obj)).map_err(fail)?;
            let cand_p = resolve_artifact_file(&store.path(&cand_obj)).map_err(fail)?;
            let base_bytes =
                std::fs::read(&base_p).map_err(|e| fail(format!("reading baseline: {e}")))?;
            let cand_bytes =
                std::fs::read(&cand_p).map_err(|e| fail(format!("reading candidate: {e}")))?;

            let report = diff_elf_bloat_bytes(
                &base_bytes,
                &cand_bytes,
                eff_top,
                BloatDiffCaps {
                    max_flash_growth_bytes,
                    max_ram_growth_bytes,
                },
            )
            .map_err(fail)?;
            if fail_on_regression && !report.passed {
                return Err(fail(format!(
                    "bloat diff regression check failed:\n  - {}",
                    report.violations.join("\n  - ")
                )));
            }

            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_bloat_diff_markdown(&report);
            let svg = render_bloat_diff_svg(&report);
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::EM_RISCV;

    fn build_elf32_with_symbols(
        text_size: u32,
        rodata_size: u32,
        data_size: u32,
        bss_size: u32,
        symbols: &[(&str, u16, u32)],
    ) -> Vec<u8> {
        let mut shstr = vec![0u8];
        let add_str = |tbl: &mut Vec<u8>, s: &str| -> u32 {
            let off = tbl.len() as u32;
            tbl.extend_from_slice(s.as_bytes());
            tbl.push(0);
            off
        };
        let n_text = add_str(&mut shstr, ".text");
        let n_rodata = add_str(&mut shstr, ".rodata");
        let n_data = add_str(&mut shstr, ".data");
        let n_bss = add_str(&mut shstr, ".bss");
        let n_symtab = add_str(&mut shstr, ".symtab");
        let n_strtab = add_str(&mut shstr, ".strtab");
        let n_shstrtab = add_str(&mut shstr, ".shstrtab");

        let mut strtab = vec![0u8];
        let mut symtab = vec![0u8; 16]; // STN_UNDEF
        for &(name, shndx, size) in symbols {
            let name_off = add_str(&mut strtab, name);
            let mut rec = [0u8; 16];
            rec[0..4].copy_from_slice(&name_off.to_le_bytes());
            rec[8..12].copy_from_slice(&size.to_le_bytes());
            rec[12] = (1 << 4) | 2; // STB_GLOBAL | STT_FUNC
            rec[14..16].copy_from_slice(&shndx.to_le_bytes());
            symtab.extend_from_slice(&rec);
        }

        let mut buf = vec![0u8; 52];
        let align4 = |b: &mut Vec<u8>| {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
        };
        let off_text = buf.len() as u32;
        buf.extend(std::iter::repeat_n(0x13u8, text_size as usize));
        align4(&mut buf);
        let off_rodata = buf.len() as u32;
        buf.extend(std::iter::repeat_n(0x22u8, rodata_size as usize));
        align4(&mut buf);
        let off_data = buf.len() as u32;
        buf.extend(std::iter::repeat_n(0x33u8, data_size as usize));
        align4(&mut buf);
        let off_symtab = buf.len() as u32;
        buf.extend_from_slice(&symtab);
        align4(&mut buf);
        let off_strtab = buf.len() as u32;
        buf.extend_from_slice(&strtab);
        align4(&mut buf);
        let off_shstrtab = buf.len() as u32;
        buf.extend_from_slice(&shstr);
        align4(&mut buf);
        let shoff = buf.len() as u32;

        let push_shdr = |b: &mut Vec<u8>,
                         name: u32,
                         kind: u32,
                         flags: u32,
                         off: u32,
                         sz: u32,
                         link: u32,
                         entsize: u32| {
            let mut h = [0u8; 40];
            h[0..4].copy_from_slice(&name.to_le_bytes());
            h[4..8].copy_from_slice(&kind.to_le_bytes());
            h[8..12].copy_from_slice(&flags.to_le_bytes());
            h[16..20].copy_from_slice(&off.to_le_bytes());
            h[20..24].copy_from_slice(&sz.to_le_bytes());
            h[24..28].copy_from_slice(&link.to_le_bytes());
            h[36..40].copy_from_slice(&entsize.to_le_bytes());
            b.extend_from_slice(&h);
        };
        // 0: NULL
        push_shdr(&mut buf, 0, 0, 0, 0, 0, 0, 0);
        // 1: .text (SHF_ALLOC|SHF_EXECINSTR = 6)
        push_shdr(&mut buf, n_text, 1, 6, off_text, text_size, 0, 0);
        // 2: .rodata (SHF_ALLOC = 2)
        push_shdr(&mut buf, n_rodata, 1, 2, off_rodata, rodata_size, 0, 0);
        // 3: .data (SHF_WRITE|SHF_ALLOC = 3)
        push_shdr(&mut buf, n_data, 1, 3, off_data, data_size, 0, 0);
        // 4: .bss (SHT_NOBITS=8, SHF_WRITE|SHF_ALLOC=3)
        push_shdr(&mut buf, n_bss, 8, 3, 0, bss_size, 0, 0);
        // 5: .symtab (SHT_SYMTAB=2, link=6 .strtab, entsize=16)
        push_shdr(
            &mut buf,
            n_symtab,
            2,
            0,
            off_symtab,
            symtab.len() as u32,
            6,
            16,
        );
        // 6: .strtab (SHT_STRTAB=3)
        push_shdr(
            &mut buf,
            n_strtab,
            3,
            0,
            off_strtab,
            strtab.len() as u32,
            0,
            0,
        );
        // 7: .shstrtab (SHT_STRTAB=3)
        push_shdr(
            &mut buf,
            n_shstrtab,
            3,
            0,
            off_shstrtab,
            shstr.len() as u32,
            0,
            0,
        );

        // ELF32 LE header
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
        buf[48..50].copy_from_slice(&8u16.to_le_bytes());
        buf[50..52].copy_from_slice(&7u16.to_le_bytes());
        buf
    }

    #[test]
    fn diffs_elf_symbols_and_crates_renders_waterfall_svg_and_enforces_caps() {
        let base_elf = build_elf32_with_symbols(
            1000,
            200,
            100,
            400,
            &[
                ("_ZN3dsp7process17h1111111111111111E", 1, 600),
                ("_ZN3dsp6legacy17h2222222222222222E", 1, 200),
                ("_ZN3hal4init17h3333333333333333E", 1, 200),
                ("_ZN3dsp3LUT17h4444444444444444E", 2, 200),
                ("_ZN3hal5STATE17h5555555555555555E", 4, 400),
            ],
        );
        let cand_elf = build_elf32_with_symbols(
            1350,
            200,
            100,
            464,
            &[
                ("_ZN3dsp7process17h1111111111111111E", 1, 900), // grown +300
                // dsp::legacy removed (-200)
                ("_ZN3hal4init17h3333333333333333E", 1, 150), // shrunk -50
                ("_ZN3net7tx_loop17h6666666666666666E", 1, 300), // added +300
                ("_ZN3dsp3LUT17h4444444444444444E", 2, 200),  // unchanged
                ("_ZN3hal5STATE17h5555555555555555E", 4, 464), // grown +64 in .bss
            ],
        );

        let work = tempfile::tempdir().expect("tempdir");
        let b_p = work.path().join("base.elf");
        let c_p = work.path().join("cand.elf");
        std::fs::write(&b_p, &base_elf).expect("w base");
        std::fs::write(&c_p, &cand_elf).expect("w cand");

        let sa_path = work.path().join("a/store");
        let sb_path = work.path().join("b/store");
        let store_a = Store::open(&sa_path).expect("a");
        let store_b = Store::open(&sb_path).expect("b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let put = |store: &Store, p: &Path| Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(p).expect("put").into(),
        };

        let (ra, ma, svga) = firmware_bloat_diff(
            &sa,
            put(&store_a, &b_p),
            put(&store_a, &c_p),
            512,
            128,
            true,
            20,
            &Ctx::new(),
        )
        .expect("bloat diff a");
        let (rb, mb, svgb) = firmware_bloat_diff(
            &sb,
            put(&store_b, &b_p),
            put(&store_b, &c_p),
            512,
            128,
            true,
            20,
            &Ctx::new(),
        )
        .expect("bloat diff b");
        assert_eq!(ra.object, rb.object);
        assert_eq!(ma.object, mb.object);
        assert_eq!(svga.object, svgb.object);

        let rep: BloatDiffReport = serde_json::from_slice(
            &std::fs::read(ra.object.path_in(&store_a).expect("rep")).expect("read rep"),
        )
        .expect("parse rep");
        assert_eq!(rep.format, BLOAT_DIFF_FORMAT);
        assert_eq!(rep.version, BLOAT_DIFF_VERSION);
        assert!(rep.passed);
        assert_eq!(rep.flash_delta, 350);
        assert_eq!(rep.ram_delta, 64);
        assert_eq!(rep.added_count, 1);
        assert_eq!(rep.grown_count, 2);
        assert_eq!(rep.shrunk_count, 1);
        assert_eq!(rep.removed_count, 1);
        assert_eq!(rep.unchanged_count, 1);
        assert_eq!(rep.top_added[0].crate_name, "net");
        assert_eq!(rep.top_added[0].delta_bytes, 300);
        assert_eq!(rep.top_grown[0].crate_name, "dsp");
        assert_eq!(rep.top_grown[0].delta_bytes, 300);
        assert_eq!(rep.top_shrunk[0].crate_name, "hal");
        assert_eq!(rep.top_shrunk[0].delta_bytes, -50);
        assert_eq!(rep.top_removed[0].crate_name, "dsp");
        assert_eq!(rep.top_removed[0].delta_bytes, -200);

        let md = std::fs::read_to_string(ma.object.path_in(&store_a).expect("md")).expect("md");
        assert!(md.contains("Firmware Symbol Bloat Diff"), "{md}");
        assert!(md.contains("Top Added Functions / Symbols"), "{md}");
        assert!(md.contains("Top Grown Functions / Symbols"), "{md}");
        assert!(md.contains("Top Shrunk Functions / Symbols"), "{md}");
        assert!(md.contains("Top Removed Functions / Symbols"), "{md}");
        assert!(!md.contains(&work.path().display().to_string()));

        let svg =
            std::fs::read_to_string(svga.object.path_in(&store_a).expect("svg")).expect("svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("#0d1117"));
        assert!(svg.contains("Gaia ELF Flash Bloat Waterfall"));
        assert!(svg.contains("Baseline Flash"));
        assert!(svg.contains("Candidate Flash"));
        assert!(!svg.contains(&work.path().display().to_string()));

        // Fail-closed regression cap check: cap flash growth to 200 B when actual growth is +350 B!
        let err = firmware_bloat_diff(
            &sa,
            put(&store_a, &b_p),
            put(&store_a, &c_p),
            200,
            -1,
            true,
            20,
            &Ctx::new(),
        )
        .expect_err("flash cap breach must fail closed");
        assert!(err.to_string().contains("max_flash_growth_bytes"), "{err}");

        // Report-only mode (`fail_on_regression = false`) emits `passed: false` report for policy gating.
        let (fail_rep, _, fail_svg) = firmware_bloat_diff(
            &sa,
            put(&store_a, &b_p),
            put(&store_a, &c_p),
            200,
            32,
            false,
            20,
            &Ctx::new(),
        )
        .expect("report-only bloat diff");
        let parsed_fail: BloatDiffReport = serde_json::from_slice(
            &std::fs::read(fail_rep.object.path_in(&store_a).expect("fr")).expect("read fr"),
        )
        .expect("parse fr");
        assert!(!parsed_fail.passed);
        assert_eq!(parsed_fail.violations.len(), 2);
        let fsvg = std::fs::read_to_string(fail_svg.object.path_in(&store_a).expect("fsvg"))
            .expect("fsvg");
        assert!(fsvg.contains(">FAIL<"), "{fsvg}");
    }
}
