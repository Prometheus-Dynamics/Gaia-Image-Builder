//! `gaia.size.diff`: compares two `gaia.elf-size` v1 JSON reports (`baseline`
//! vs `current`), computes deterministic section and symbol deltas, enforces
//! optional flash and static-RAM regression caps for CI gates, and emits both
//! `elf-size-diff.json` (`report`) and `elf-size-diff.txt` (`text`).
//!
//! Regression cap semantics for `max_flash_regression_bytes` and
//! `max_ram_regression_bytes`:
//! - `< 0` (for example `-1`): cap disabled.
//! - `0`: strict zero-regression gate (any positive growth fails).
//! - `> 0`: inclusive byte growth allowance (`delta > cap` fails).

use crate::elf::{ElfReport, FORMAT as ELF_FORMAT, SectionCategory, VERSION as ELF_VERSION};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.size.diff";
const RECIPE_VERSION: u32 = 1;
const DIFF_FILE: &str = "elf-size-diff.json";
const SUMMARY_FILE: &str = "elf-size-diff.txt";

/// Schema identifier of [`ElfDiffReport`].
pub const DIFF_FORMAT: &str = "gaia.elf-size-diff";
/// Schema version of [`ElfDiffReport`].
pub const DIFF_VERSION: u32 = 1;

/// Baseline, current, and signed delta (`current - baseline`) in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricDelta {
    pub baseline: u64,
    pub current: u64,
    pub delta: i64,
}

impl MetricDelta {
    /// Builds a [`MetricDelta`] from baseline and current byte totals.
    pub fn new(baseline: u64, current: u64) -> Self {
        Self {
            baseline,
            current,
            delta: signed_delta(baseline, current),
        }
    }
}

/// Per-section size delta across baseline and current ELF reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionDelta {
    pub name: String,
    pub category: SectionCategory,
    pub baseline: u64,
    pub current: u64,
    pub delta: i64,
}

/// Per-symbol size delta across baseline and current ELF reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolDelta {
    pub name: String,
    pub section: String,
    pub category: SectionCategory,
    pub baseline: u64,
    pub current: u64,
    pub delta: i64,
}

/// Per-crate size delta across baseline and current ELF reports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateDelta {
    pub name: String,
    pub flash: MetricDelta,
    pub ram: MetricDelta,
    pub symbol_count: MetricDelta,
}

/// Deterministic ELF size diff report (`elf-size-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfDiffReport {
    pub format: String,
    pub version: u32,
    pub baseline_elf: String,
    pub baseline_sha256: String,
    pub current_elf: String,
    pub current_sha256: String,
    pub text: MetricDelta,
    pub rodata: MetricDelta,
    pub data: MetricDelta,
    pub bss: MetricDelta,
    pub flash: MetricDelta,
    pub ram: MetricDelta,
    pub sections: Vec<SectionDelta>,
    pub top_growing: Vec<SymbolDelta>,
    pub top_shrinking: Vec<SymbolDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crates: Vec<CrateDelta>,
}

fn signed_delta(baseline: u64, current: u64) -> i64 {
    let change = i128::from(current) - i128::from(baseline);
    i64::try_from(change).unwrap_or(if change < 0 { i64::MIN } else { i64::MAX })
}

fn fmt_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

/// Computes a deterministic [`ElfDiffReport`] comparing `baseline` to `current`.
///
/// `sections` are ordered by absolute delta descending, then name and category
/// ascending. `top_growing` (`delta > 0`) and `top_shrinking` (`delta < 0`) are
/// each capped at `top_symbols`.
pub fn diff_reports(
    baseline: &ElfReport,
    current: &ElfReport,
    top_symbols: usize,
) -> ElfDiffReport {
    let mut sec_map: BTreeMap<(String, SectionCategory), (u64, u64)> = BTreeMap::new();
    for s in &baseline.sections {
        let entry = sec_map
            .entry((s.name.clone(), s.category))
            .or_insert((0, 0));
        entry.0 = entry.0.saturating_add(s.size);
    }
    for s in &current.sections {
        let entry = sec_map
            .entry((s.name.clone(), s.category))
            .or_insert((0, 0));
        entry.1 = entry.1.saturating_add(s.size);
    }
    let mut sections: Vec<SectionDelta> = sec_map
        .into_iter()
        .map(|((name, category), (base, cur))| SectionDelta {
            name,
            category,
            baseline: base,
            current: cur,
            delta: signed_delta(base, cur),
        })
        .collect();
    sections.sort_by(|a, b| {
        b.delta
            .unsigned_abs()
            .cmp(&a.delta.unsigned_abs())
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.category.cmp(&b.category))
    });

    let mut sym_map: BTreeMap<(String, String, SectionCategory), (u64, u64)> = BTreeMap::new();
    for s in &baseline.top_symbols {
        let entry = sym_map
            .entry((s.name.clone(), s.section.clone(), s.category))
            .or_insert((0, 0));
        entry.0 = entry.0.saturating_add(s.size);
    }
    for s in &current.top_symbols {
        let entry = sym_map
            .entry((s.name.clone(), s.section.clone(), s.category))
            .or_insert((0, 0));
        entry.1 = entry.1.saturating_add(s.size);
    }

    let mut top_growing = Vec::new();
    let mut top_shrinking = Vec::new();
    for ((name, section, category), (base, cur)) in sym_map {
        let delta = signed_delta(base, cur);
        if delta > 0 {
            top_growing.push(SymbolDelta {
                name,
                section,
                category,
                baseline: base,
                current: cur,
                delta,
            });
        } else if delta < 0 {
            top_shrinking.push(SymbolDelta {
                name,
                section,
                category,
                baseline: base,
                current: cur,
                delta,
            });
        }
    }

    top_growing.sort_by(|a, b| {
        b.delta
            .cmp(&a.delta)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.section.cmp(&b.section))
            .then_with(|| a.category.cmp(&b.category))
    });
    top_growing.truncate(top_symbols);

    top_shrinking.sort_by(|a, b| {
        a.delta
            .cmp(&b.delta)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.section.cmp(&b.section))
            .then_with(|| a.category.cmp(&b.category))
    });
    top_shrinking.truncate(top_symbols);

    #[derive(Default)]
    struct CrateAcc {
        base_flash: u64,
        base_ram: u64,
        base_syms: u64,
        cur_flash: u64,
        cur_ram: u64,
        cur_syms: u64,
    }
    let mut crate_map: BTreeMap<String, CrateAcc> = BTreeMap::new();
    for c in &baseline.crates {
        let entry = crate_map.entry(c.name.clone()).or_default();
        entry.base_flash = entry.base_flash.saturating_add(c.flash_bytes);
        entry.base_ram = entry.base_ram.saturating_add(c.ram_bytes);
        entry.base_syms = entry.base_syms.saturating_add(c.symbol_count);
    }
    for c in &current.crates {
        let entry = crate_map.entry(c.name.clone()).or_default();
        entry.cur_flash = entry.cur_flash.saturating_add(c.flash_bytes);
        entry.cur_ram = entry.cur_ram.saturating_add(c.ram_bytes);
        entry.cur_syms = entry.cur_syms.saturating_add(c.symbol_count);
    }
    let mut crates: Vec<CrateDelta> = crate_map
        .into_iter()
        .map(|(name, acc)| CrateDelta {
            name,
            flash: MetricDelta::new(acc.base_flash, acc.cur_flash),
            ram: MetricDelta::new(acc.base_ram, acc.cur_ram),
            symbol_count: MetricDelta::new(acc.base_syms, acc.cur_syms),
        })
        .collect();
    crates.sort_by(|a, b| {
        let a_mag = a.flash.delta.unsigned_abs().max(a.ram.delta.unsigned_abs());
        let b_mag = b.flash.delta.unsigned_abs().max(b.ram.delta.unsigned_abs());
        b_mag
            .cmp(&a_mag)
            .then_with(|| {
                b.flash
                    .delta
                    .unsigned_abs()
                    .cmp(&a.flash.delta.unsigned_abs())
            })
            .then_with(|| a.name.cmp(&b.name))
    });

    ElfDiffReport {
        format: DIFF_FORMAT.into(),
        version: DIFF_VERSION,
        baseline_elf: baseline.elf.clone(),
        baseline_sha256: baseline.elf_sha256.clone(),
        current_elf: current.elf.clone(),
        current_sha256: current.elf_sha256.clone(),
        text: MetricDelta::new(baseline.text_bytes, current.text_bytes),
        rodata: MetricDelta::new(baseline.rodata_bytes, current.rodata_bytes),
        data: MetricDelta::new(baseline.data_bytes, current.data_bytes),
        bss: MetricDelta::new(baseline.bss_bytes, current.bss_bytes),
        flash: MetricDelta::new(baseline.flash_bytes, current.flash_bytes),
        ram: MetricDelta::new(baseline.ram_bytes, current.ram_bytes),
        sections,
        top_growing,
        top_shrinking,
        crates,
    }
}

/// Checks `diff` against optional regression caps.
///
/// A negative cap disables that check. Zero enforces zero growth (`delta <= 0`).
/// A positive cap allows growth up to `cap` bytes inclusive (`delta <= cap`).
pub fn check_regression(
    diff: &ElfDiffReport,
    max_flash_regression_bytes: i64,
    max_ram_regression_bytes: i64,
) -> Result<(), String> {
    let mut violations = Vec::new();
    if max_flash_regression_bytes >= 0 && diff.flash.delta > max_flash_regression_bytes {
        violations.push(format!(
            "flash grew by {} B ({} -> {} B), exceeding regression cap of {} B",
            fmt_signed(diff.flash.delta),
            diff.flash.baseline,
            diff.flash.current,
            max_flash_regression_bytes
        ));
    }
    if max_ram_regression_bytes >= 0 && diff.ram.delta > max_ram_regression_bytes {
        violations.push(format!(
            "ram grew by {} B ({} -> {} B), exceeding regression cap of {} B",
            fmt_signed(diff.ram.delta),
            diff.ram.baseline,
            diff.ram.current,
            max_ram_regression_bytes
        ));
    }
    if violations.is_empty() {
        return Ok(());
    }
    let mut msg = violations.join("; ");
    let mut growing_crates: Vec<&CrateDelta> = diff
        .crates
        .iter()
        .filter(|c| c.flash.delta > 0 || c.ram.delta > 0)
        .collect();
    growing_crates.sort_by(|a, b| {
        b.flash
            .delta
            .cmp(&a.flash.delta)
            .then_with(|| b.ram.delta.cmp(&a.ram.delta))
            .then_with(|| a.name.cmp(&b.name))
    });
    if !growing_crates.is_empty() {
        let crate_list: Vec<String> = growing_crates
            .into_iter()
            .take(5)
            .map(|c| {
                format!(
                    "{} ({} B flash, {} B ram)",
                    c.name,
                    fmt_signed(c.flash.delta),
                    fmt_signed(c.ram.delta)
                )
            })
            .collect();
        let _ = write!(msg, "; top growing crates: {}", crate_list.join(", "));
    }
    if !diff.top_growing.is_empty() {
        let growers: Vec<String> = diff
            .top_growing
            .iter()
            .take(5)
            .map(|s| format!("{} ({} B in {})", s.name, fmt_signed(s.delta), s.section))
            .collect();
        let _ = write!(msg, "; top growing: {}", growers.join(", "));
    }
    Err(msg)
}

/// Renders an [`ElfDiffReport`] as a deterministic human-readable text summary.
pub fn render_diff_text(diff: &ElfDiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "baseline: {} (sha256 {})",
        diff.baseline_elf,
        short_sha(&diff.baseline_sha256)
    );
    let _ = writeln!(
        out,
        "current:  {} (sha256 {})",
        diff.current_elf,
        short_sha(&diff.current_sha256)
    );
    out.push_str("\nmetric    baseline     current       delta\n");
    for (label, m) in [
        ("text", diff.text),
        ("rodata", diff.rodata),
        ("data", diff.data),
        ("bss", diff.bss),
        ("flash", diff.flash),
        ("ram", diff.ram),
    ] {
        let _ = writeln!(
            out,
            "{label:<8} {:>9} {:>11} {:>11}",
            m.baseline,
            m.current,
            fmt_signed(m.delta)
        );
    }

    let changed_sections: Vec<&SectionDelta> =
        diff.sections.iter().filter(|s| s.delta != 0).collect();
    out.push_str("\nsection deltas:\n");
    if changed_sections.is_empty() {
        out.push_str("  (none)\n");
    } else {
        for s in changed_sections {
            let _ = writeln!(
                out,
                "  {:<24} {:<6} {:>9} -> {:>9} ({} B)",
                s.name,
                s.category.as_str(),
                s.baseline,
                s.current,
                fmt_signed(s.delta)
            );
        }
    }

    let changed_crates: Vec<&CrateDelta> = diff
        .crates
        .iter()
        .filter(|c| c.flash.delta != 0 || c.ram.delta != 0)
        .collect();
    if !changed_crates.is_empty() {
        out.push_str("\ncrate deltas:\n");
        out.push_str("    flash delta   ram delta  crate\n");
        for c in changed_crates.into_iter().take(15) {
            let _ = writeln!(
                out,
                "  {:>11} B {:>9} B  {}",
                fmt_signed(c.flash.delta),
                fmt_signed(c.ram.delta),
                c.name
            );
        }
    }

    if !diff.top_growing.is_empty() {
        out.push_str("\ntop growing symbols:\n");
        for s in &diff.top_growing {
            let _ = writeln!(
                out,
                "  {:>10} B  {:<16} {}",
                fmt_signed(s.delta),
                s.section,
                s.name
            );
        }
    }
    if !diff.top_shrinking.is_empty() {
        out.push_str("\ntop shrinking symbols:\n");
        for s in &diff.top_shrinking {
            let _ = writeln!(
                out,
                "  {:>10} B  {:<16} {}",
                fmt_signed(s.delta),
                s.section,
                s.name
            );
        }
    }
    out
}

fn read_elf_report(store: &Store, artifact: &Artifact, label: &str) -> Result<ElfReport, String> {
    let path = artifact
        .object
        .path_in(store)
        .ok_or_else(|| format!("`{label}` report is not in the store"))?;
    let raw = std::fs::read(&path).map_err(|e| format!("reading `{label}` report: {e}"))?;
    let report: ElfReport =
        serde_json::from_slice(&raw).map_err(|e| format!("parsing `{label}` report: {e}"))?;
    if report.format != ELF_FORMAT || report.version != ELF_VERSION {
        return Err(format!(
            "`{label}` has format `{}` version {}, expected `{ELF_FORMAT}` version {ELF_VERSION}",
            report.format, report.version
        ));
    }
    Ok(report)
}

/// Compares `baseline` and `current` `gaia.elf-size` JSON reports, enforces
/// optional flash/RAM regression caps, and emits `diff` (`elf-size-diff.json`)
/// and `summary` (`elf-size-diff.txt`).
#[node(
    id = "gaia.size.diff",
    inputs(
        store,
        baseline,
        current,
        max_flash_regression_bytes,
        max_ram_regression_bytes,
        top_symbols
    ),
    outputs(diff, summary)
)]
pub fn size_diff(
    store: &str,
    baseline: Artifact,
    current: Artifact,
    max_flash_regression_bytes: i64,
    max_ram_regression_bytes: i64,
    top_symbols: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` report is not in the store".into()))?;
    let cur_obj = current
        .object
        .object_ref()
        .ok_or_else(|| fail("`current` report is not in the store".into()))?;
    let top_n = usize::try_from(top_symbols).unwrap_or(usize::MAX);

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config(
            "max_flash_regression_bytes",
            max_flash_regression_bytes.to_string(),
        )
        .config(
            "max_ram_regression_bytes",
            max_ram_regression_bytes.to_string(),
        )
        .config("top_symbols", top_symbols.to_string())
        .input("baseline", base_obj.digest)
        .input("current", cur_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("diff", Path::new(DIFF_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let base_report = read_elf_report(&store, &baseline, "baseline").map_err(fail)?;
            let cur_report = read_elf_report(&store, &current, "current").map_err(fail)?;
            let diff = diff_reports(&base_report, &cur_report, top_n);
            check_regression(&diff, max_flash_regression_bytes, max_ram_regression_bytes)
                .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing diff: {e}")))?;
            std::fs::write(work.dir().join(DIFF_FILE), json)
                .map_err(|e| fail(format!("writing {DIFF_FILE}: {e}")))?;
            let text = render_diff_text(&diff);
            std::fs::write(work.dir().join(SUMMARY_FILE), text)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["diff"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("text"),
            object: made.outputs["summary"].into(),
        },
    ))
}
