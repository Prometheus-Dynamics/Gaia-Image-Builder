//! `gaia.check.fleet-budget`: compares a multi-board firmware fleet (fan-in of
//! `gaia.size.elf` reports) against an optional committed `gaia.fleet-budget`
//! v1 baseline JSON, enforces configurable per-board and fleet-wide flash/RAM
//! byte and percentage growth caps, and emits deterministic `fleet-budget.json`
//! and PR-ready `fleet-summary.md` showing every MCU's architecture, ISA,
//! float ABI, footprint, and delta vs baseline.
//!
//! Cap semantics:
//! - `max_flash_growth_bytes`, `max_ram_growth_bytes`: per-board byte growth
//!   caps for boards present in both baseline and current (`< 0` disables,
//!   `0` strict zero-growth, `> 0` inclusive cap).
//! - `max_total_flash_growth_bytes`, `max_total_ram_growth_bytes`: fleet-wide
//!   byte growth caps (`< 0` disables, `0` strict zero-growth, `> 0` inclusive).
//! - `max_pct_growth`: percentage growth cap (`< 0.0` disables, `0.0` strict
//!   zero-growth, `> 0.0` inclusive percent growth allowed on each matched
//!   board's flash/RAM and on fleet total flash/RAM).

use crate::bloat::CrateSummary;
use crate::diff::{CrateDelta, MetricDelta, SymbolDelta};
use crate::elf::{
    ElfReport, FORMAT as ELF_FORMAT, SectionCategory, SymbolSummary, VERSION as ELF_VERSION,
    machine_name,
};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.check.fleet-budget";
const RECIPE_VERSION: u32 = 2;
const REPORT_FILE: &str = "fleet-budget.json";
const SUMMARY_FILE: &str = "fleet-summary.md";
const MAX_ATTRIBUTED_GROWERS: usize = 5;

/// Schema identifier of [`FleetBudgetReport`].
pub const FLEET_BUDGET_FORMAT: &str = "gaia.fleet-budget";
/// Schema version of [`FleetBudgetReport`].
pub const FLEET_BUDGET_VERSION: u32 = 1;

/// Per-board ELF footprint, ISA/ABI metadata, and optional delta vs baseline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBudgetBoard {
    pub name: String,
    pub arch: String,
    pub class: String,
    pub endian: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isa: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_abi: Option<String>,
    pub elf_sha256: String,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_flash_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ram_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_pct_delta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_pct_delta: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crates: Vec<CrateSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_symbols: Vec<SymbolSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_growing_crates: Vec<CrateDelta>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_growing_symbols: Vec<SymbolDelta>,
}

/// Fleet-wide aggregated flash/RAM totals and optional delta vs baseline.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBudgetTotals {
    pub board_count: usize,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_flash_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_ram_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_delta: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_pct_delta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ram_pct_delta: Option<String>,
}

/// Deterministic fleet budget report (`fleet-budget.json`), which also serves
/// directly as the committed baseline for subsequent CI runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetBudgetReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_sha256: Option<String>,
    pub passed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added_boards: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_boards: Vec<String>,
    pub boards: Vec<FleetBudgetBoard>,
    pub totals: FleetBudgetTotals,
}

/// Regression caps for [`check_budget_caps`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FleetBudgetCaps {
    pub max_flash_growth_bytes: i64,
    pub max_ram_growth_bytes: i64,
    pub max_total_flash_growth_bytes: i64,
    pub max_total_ram_growth_bytes: i64,
    pub max_pct_growth: f64,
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

fn pct_growth(baseline: u64, delta: i64) -> Option<f64> {
    if baseline == 0 {
        if delta == 0 { Some(0.0) } else { None }
    } else {
        Some((delta as f64) * 100.0 / (baseline as f64))
    }
}

fn fmt_pct_delta(baseline: u64, delta: i64) -> String {
    match pct_growth(baseline, delta) {
        Some(pct) if pct > 0.0 => format!("+{pct:.2}%"),
        Some(pct) => format!("{pct:.2}%"),
        None => "+inf%".into(),
    }
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn compute_growing_crates(base: &[CrateSummary], cur: &[CrateSummary]) -> Vec<CrateDelta> {
    if base.is_empty() || cur.is_empty() {
        return Vec::new();
    }
    let mut map: BTreeMap<String, (u64, u64, u64, u64, u64, u64)> = BTreeMap::new();
    for c in base {
        let e = map.entry(c.name.clone()).or_insert((0, 0, 0, 0, 0, 0));
        e.0 = e.0.saturating_add(c.flash_bytes);
        e.2 = e.2.saturating_add(c.ram_bytes);
        e.4 = e.4.saturating_add(c.symbol_count);
    }
    for c in cur {
        let e = map.entry(c.name.clone()).or_insert((0, 0, 0, 0, 0, 0));
        e.1 = e.1.saturating_add(c.flash_bytes);
        e.3 = e.3.saturating_add(c.ram_bytes);
        e.5 = e.5.saturating_add(c.symbol_count);
    }
    let mut growing: Vec<CrateDelta> = map
        .into_iter()
        .map(|(name, (bf, cf, br, cr, bs, cs))| CrateDelta {
            name,
            flash: MetricDelta::new(bf, cf),
            ram: MetricDelta::new(br, cr),
            symbol_count: MetricDelta::new(bs, cs),
        })
        .filter(|d| d.flash.delta > 0 || d.ram.delta > 0)
        .collect();
    growing.sort_by(|a, b| {
        let a_gain = a.flash.delta.max(0).saturating_add(a.ram.delta.max(0));
        let b_gain = b.flash.delta.max(0).saturating_add(b.ram.delta.max(0));
        b_gain
            .cmp(&a_gain)
            .then_with(|| b.flash.delta.cmp(&a.flash.delta))
            .then_with(|| b.ram.delta.cmp(&a.ram.delta))
            .then_with(|| a.name.cmp(&b.name))
    });
    growing.truncate(MAX_ATTRIBUTED_GROWERS);
    growing
}

fn compute_growing_symbols(base: &[SymbolSummary], cur: &[SymbolSummary]) -> Vec<SymbolDelta> {
    if base.is_empty() || cur.is_empty() {
        return Vec::new();
    }
    let mut map: BTreeMap<(String, String, SectionCategory), (u64, u64)> = BTreeMap::new();
    for s in base {
        let e = map
            .entry((s.name.clone(), s.section.clone(), s.category))
            .or_insert((0, 0));
        e.0 = e.0.saturating_add(s.size);
    }
    for s in cur {
        let e = map
            .entry((s.name.clone(), s.section.clone(), s.category))
            .or_insert((0, 0));
        e.1 = e.1.saturating_add(s.size);
    }
    let mut growing: Vec<SymbolDelta> = map
        .into_iter()
        .filter_map(|((name, section, category), (b, c))| {
            let delta = signed_delta(b, c);
            (delta > 0).then_some(SymbolDelta {
                name,
                section,
                category,
                baseline: b,
                current: c,
                delta,
            })
        })
        .collect();
    growing.sort_by(|a, b| {
        b.delta
            .cmp(&a.delta)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.section.cmp(&b.section))
    });
    growing.truncate(MAX_ATTRIBUTED_GROWERS);
    growing
}

fn format_board_attribution(board: &FleetBudgetBoard) -> Option<String> {
    let mut parts = Vec::new();
    if !board.top_growing_crates.is_empty() {
        let crates: Vec<String> = board
            .top_growing_crates
            .iter()
            .take(3)
            .map(|c| {
                format!(
                    "{} ({} B flash, {} B RAM)",
                    c.name,
                    fmt_signed(c.flash.delta),
                    fmt_signed(c.ram.delta)
                )
            })
            .collect();
        parts.push(format!("top crates: {}", crates.join(", ")));
    }
    if !board.top_growing_symbols.is_empty() {
        let syms: Vec<String> = board
            .top_growing_symbols
            .iter()
            .take(3)
            .map(|s| format!("{} ({} B)", s.name, fmt_signed(s.delta)))
            .collect();
        parts.push(format!("top symbols: {}", syms.join(", ")));
    }
    (!parts.is_empty()).then(|| format!(" [{}]", parts.join("; ")))
}

/// Builds a deterministic [`FleetBudgetReport`] from `(name, ElfReport)` pairs
/// and an optional committed baseline [`FleetBudgetReport`].
pub fn build_fleet_budget(
    product: &str,
    entries: &[(String, ElfReport)],
    baseline: Option<(&FleetBudgetReport, &str)>,
) -> FleetBudgetReport {
    let mut sorted: Vec<&(String, ElfReport)> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));

    let base_map: BTreeMap<&str, &FleetBudgetBoard> = baseline
        .map(|(b, _)| b.boards.iter().map(|x| (x.name.as_str(), x)).collect())
        .unwrap_or_default();

    let cur_names: BTreeSet<&str> = sorted.iter().map(|(n, _)| n.as_str()).collect();
    let mut added_boards = Vec::new();
    let mut removed_boards = Vec::new();
    if baseline.is_some() {
        for name in &cur_names {
            if !base_map.contains_key(*name) {
                added_boards.push((*name).to_string());
            }
        }
        for name in base_map.keys() {
            if !cur_names.contains(*name) {
                removed_boards.push((*name).to_string());
            }
        }
    }

    let mut totals = FleetBudgetTotals::default();
    let mut boards = Vec::with_capacity(sorted.len());
    for (name, rep) in sorted {
        totals.board_count += 1;
        totals.text_bytes = totals.text_bytes.saturating_add(rep.text_bytes);
        totals.rodata_bytes = totals.rodata_bytes.saturating_add(rep.rodata_bytes);
        totals.data_bytes = totals.data_bytes.saturating_add(rep.data_bytes);
        totals.bss_bytes = totals.bss_bytes.saturating_add(rep.bss_bytes);
        totals.flash_bytes = totals.flash_bytes.saturating_add(rep.flash_bytes);
        totals.ram_bytes = totals.ram_bytes.saturating_add(rep.ram_bytes);

        let (
            baseline_flash_bytes,
            baseline_ram_bytes,
            flash_delta,
            ram_delta,
            flash_pct_delta,
            ram_pct_delta,
            top_growing_crates,
            top_growing_symbols,
        ) = if let Some(prev) = base_map.get(name.as_str()) {
            let fd = signed_delta(prev.flash_bytes, rep.flash_bytes);
            let rd = signed_delta(prev.ram_bytes, rep.ram_bytes);
            (
                Some(prev.flash_bytes),
                Some(prev.ram_bytes),
                Some(fd),
                Some(rd),
                Some(fmt_pct_delta(prev.flash_bytes, fd)),
                Some(fmt_pct_delta(prev.ram_bytes, rd)),
                compute_growing_crates(&prev.crates, &rep.crates),
                compute_growing_symbols(&prev.top_symbols, &rep.top_symbols),
            )
        } else {
            (None, None, None, None, None, None, Vec::new(), Vec::new())
        };

        boards.push(FleetBudgetBoard {
            name: name.clone(),
            arch: machine_name(rep.machine).to_string(),
            class: rep.class.clone(),
            endian: rep.endian.clone(),
            isa: rep.isa.clone(),
            float_abi: rep.float_abi.clone(),
            elf_sha256: rep.elf_sha256.clone(),
            text_bytes: rep.text_bytes,
            rodata_bytes: rep.rodata_bytes,
            data_bytes: rep.data_bytes,
            bss_bytes: rep.bss_bytes,
            flash_bytes: rep.flash_bytes,
            ram_bytes: rep.ram_bytes,
            baseline_flash_bytes,
            baseline_ram_bytes,
            flash_delta,
            ram_delta,
            flash_pct_delta,
            ram_pct_delta,
            crates: rep.crates.clone(),
            top_symbols: rep.top_symbols.clone(),
            top_growing_crates,
            top_growing_symbols,
        });
    }

    if let Some((base_rep, _)) = baseline {
        let tfd = signed_delta(base_rep.totals.flash_bytes, totals.flash_bytes);
        let trd = signed_delta(base_rep.totals.ram_bytes, totals.ram_bytes);
        totals.baseline_flash_bytes = Some(base_rep.totals.flash_bytes);
        totals.baseline_ram_bytes = Some(base_rep.totals.ram_bytes);
        totals.flash_delta = Some(tfd);
        totals.ram_delta = Some(trd);
        totals.flash_pct_delta = Some(fmt_pct_delta(base_rep.totals.flash_bytes, tfd));
        totals.ram_pct_delta = Some(fmt_pct_delta(base_rep.totals.ram_bytes, trd));
    }

    FleetBudgetReport {
        format: FLEET_BUDGET_FORMAT.into(),
        version: FLEET_BUDGET_VERSION,
        product: product.to_string(),
        baseline_sha256: baseline.map(|(_, sha)| sha.to_string()),
        passed: true,
        added_boards,
        removed_boards,
        boards,
        totals,
    }
}

/// Checks `report` against per-board and fleet-wide byte and percentage growth caps.
pub fn check_budget_caps(report: &FleetBudgetReport, caps: FleetBudgetCaps) -> Result<(), String> {
    if caps.max_pct_growth.is_nan() || caps.max_pct_growth.is_infinite() {
        return Err(format!(
            "`max_pct_growth` must be a finite number, got {}",
            caps.max_pct_growth
        ));
    }
    if report.baseline_sha256.is_none() {
        return Ok(());
    }

    let mut violations = Vec::new();
    let check_pct = |label: &str, base: u64, cur: u64, delta: i64, violations: &mut Vec<String>| {
        if caps.max_pct_growth < 0.0 || delta <= 0 {
            return;
        }
        let exceeds = match pct_growth(base, delta) {
            Some(pct) => pct > caps.max_pct_growth,
            None => true,
        };
        if exceeds {
            violations.push(format!(
                "{label} grew by {} ({} -> {} B, {} B), exceeding max_pct_growth ({:.2}%)",
                fmt_pct_delta(base, delta),
                base,
                cur,
                fmt_signed(delta),
                caps.max_pct_growth
            ));
        }
    };

    for b in &report.boards {
        let attr = format_board_attribution(b).unwrap_or_default();
        if let (Some(base_f), Some(df)) = (b.baseline_flash_bytes, b.flash_delta) {
            if caps.max_flash_growth_bytes >= 0 && df > caps.max_flash_growth_bytes {
                violations.push(format!(
                    "board `{}` flash grew by {} B ({base_f} -> {} B), exceeding max_flash_growth_bytes ({} B){attr}",
                    b.name,
                    fmt_signed(df),
                    b.flash_bytes,
                    caps.max_flash_growth_bytes
                ));
            }
            let before = violations.len();
            check_pct(
                &format!("board `{}` flash", b.name),
                base_f,
                b.flash_bytes,
                df,
                &mut violations,
            );
            if violations.len() > before && !attr.is_empty() {
                violations[before].push_str(&attr);
            }
        }
        if let (Some(base_r), Some(dr)) = (b.baseline_ram_bytes, b.ram_delta) {
            if caps.max_ram_growth_bytes >= 0 && dr > caps.max_ram_growth_bytes {
                violations.push(format!(
                    "board `{}` ram grew by {} B ({base_r} -> {} B), exceeding max_ram_growth_bytes ({} B){attr}",
                    b.name,
                    fmt_signed(dr),
                    b.ram_bytes,
                    caps.max_ram_growth_bytes
                ));
            }
            let before = violations.len();
            check_pct(
                &format!("board `{}` ram", b.name),
                base_r,
                b.ram_bytes,
                dr,
                &mut violations,
            );
            if violations.len() > before && !attr.is_empty() {
                violations[before].push_str(&attr);
            }
        }
    }

    if let (Some(base_f), Some(df)) = (
        report.totals.baseline_flash_bytes,
        report.totals.flash_delta,
    ) {
        if caps.max_total_flash_growth_bytes >= 0 && df > caps.max_total_flash_growth_bytes {
            violations.push(format!(
                "fleet total flash grew by {} B ({base_f} -> {} B), exceeding max_total_flash_growth_bytes ({} B)",
                fmt_signed(df),
                report.totals.flash_bytes,
                caps.max_total_flash_growth_bytes
            ));
        }
        check_pct(
            "fleet total flash",
            base_f,
            report.totals.flash_bytes,
            df,
            &mut violations,
        );
    }
    if let (Some(base_r), Some(dr)) = (report.totals.baseline_ram_bytes, report.totals.ram_delta) {
        if caps.max_total_ram_growth_bytes >= 0 && dr > caps.max_total_ram_growth_bytes {
            violations.push(format!(
                "fleet total ram grew by {} B ({base_r} -> {} B), exceeding max_total_ram_growth_bytes ({} B)",
                fmt_signed(dr),
                report.totals.ram_bytes,
                caps.max_total_ram_growth_bytes
            ));
        }
        check_pct(
            "fleet total ram",
            base_r,
            report.totals.ram_bytes,
            dr,
            &mut violations,
        );
    }

    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join("; "))
    }
}

/// Renders a [`FleetBudgetReport`] as a deterministic CI/PR-ready Markdown table.
pub fn render_fleet_budget_markdown(report: &FleetBudgetReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Firmware Fleet Budget: {}\n", report.product);
    match &report.baseline_sha256 {
        Some(sha) => {
            let _ = writeln!(out, "- Baseline: `{}`", short_sha(sha));
            let _ = writeln!(
                out,
                "- Boards: {} ({} added, {} removed)\n",
                report.totals.board_count,
                report.added_boards.len(),
                report.removed_boards.len()
            );
        }
        None => {
            out.push_str("- Baseline: none (initial baseline)\n");
            let _ = writeln!(out, "- Boards: {}\n", report.totals.board_count);
        }
    }
    out.push_str(
        "| Board | Arch | ISA | Float ABI | Flash (B) | Flash Delta | RAM (B) | RAM Delta |\n",
    );
    out.push_str("|---|---|---|---|---:|---:|---:|---:|\n");

    let fmt_cell = |delta: Option<i64>, pct: Option<&str>| -> String {
        match (delta, pct) {
            (Some(d), Some(p)) => format!("{} ({p})", fmt_signed(d)),
            (Some(d), None) => fmt_signed(d),
            (None, _) => "-".into(),
        }
    };

    for b in &report.boards {
        let isa = b.isa.as_deref().unwrap_or("-");
        let abi = b.float_abi.as_deref().unwrap_or("-");
        let fd = fmt_cell(b.flash_delta, b.flash_pct_delta.as_deref());
        let rd = fmt_cell(b.ram_delta, b.ram_pct_delta.as_deref());
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            b.name, b.arch, isa, abi, b.flash_bytes, fd, b.ram_bytes, rd
        );
    }

    let tfd = fmt_cell(
        report.totals.flash_delta,
        report.totals.flash_pct_delta.as_deref(),
    );
    let trd = fmt_cell(
        report.totals.ram_delta,
        report.totals.ram_pct_delta.as_deref(),
    );
    let _ = writeln!(
        out,
        "| **Total ({})** | - | - | - | **{}** | **{}** | **{}** | **{}** |",
        report.totals.board_count, report.totals.flash_bytes, tfd, report.totals.ram_bytes, trd
    );

    let attributed: Vec<&FleetBudgetBoard> = report
        .boards
        .iter()
        .filter(|b| !b.top_growing_crates.is_empty() || !b.top_growing_symbols.is_empty())
        .collect();
    if !attributed.is_empty() {
        out.push_str("\n## Bloat Attribution\n");
        for b in attributed {
            let _ = writeln!(out, "\n### `{}`\n", b.name);
            if !b.top_growing_crates.is_empty() {
                out.push_str("| Crate | Flash Delta (B) | Flash (B) | RAM Delta (B) | RAM (B) |\n");
                out.push_str("|---|---:|---:|---:|---:|\n");
                for c in &b.top_growing_crates {
                    let _ = writeln!(
                        out,
                        "| `{}` | {} | {} | {} | {} |",
                        c.name,
                        fmt_signed(c.flash.delta),
                        c.flash.current,
                        fmt_signed(c.ram.delta),
                        c.ram.current
                    );
                }
                out.push('\n');
            }
            if !b.top_growing_symbols.is_empty() {
                out.push_str("| Symbol | Section | Delta (B) | Current (B) |\n");
                out.push_str("|---|---|---:|---:|\n");
                for s in &b.top_growing_symbols {
                    let _ = writeln!(
                        out,
                        "| `{}` | `{}` | {} | {} |",
                        s.name,
                        s.section,
                        fmt_signed(s.delta),
                        s.current
                    );
                }
            }
        }
    }
    out
}

/// Evaluates a fleet of `gaia.size.elf` reports against an optional committed
/// `gaia.fleet-budget` v1 baseline JSON, enforcing per-board and fleet-wide
/// byte and percentage growth caps, and emits `fleet-budget.json` and
/// `fleet-summary.md`.
#[node(
    id = "gaia.check.fleet-budget",
    inputs(
        store,
        product,
        names,
        reports,
        baseline,
        max_flash_growth_bytes,
        max_ram_growth_bytes,
        max_total_flash_growth_bytes,
        max_total_ram_growth_bytes,
        max_pct_growth
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_fleet_budget(
    store: &str,
    product: &str,
    names: &str,
    reports: FanIn<'_, Artifact>,
    baseline: Option<&Artifact>,
    max_flash_growth_bytes: i64,
    max_ram_growth_bytes: i64,
    max_total_flash_growth_bytes: i64,
    max_total_ram_growth_bytes: i64,
    max_pct_growth: f64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = reports.iter().map(|a| (*a).clone()).collect();
    evaluate_fleet_budget(
        store,
        product,
        names,
        &list,
        baseline,
        FleetBudgetCaps {
            max_flash_growth_bytes,
            max_ram_growth_bytes,
            max_total_flash_growth_bytes,
            max_total_ram_growth_bytes,
            max_pct_growth,
        },
        cx,
    )
}

/// [`check_fleet_budget`] on a slice of `gaia.size.elf` report artifacts.
pub fn evaluate_fleet_budget(
    store: &str,
    product: &str,
    names: &str,
    reports: &[Artifact],
    baseline: Option<&Artifact>,
    caps: FleetBudgetCaps,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    if reports.is_empty() {
        return Err(fail("no ELF size reports given".into()));
    }
    if caps.max_pct_growth.is_nan() || caps.max_pct_growth.is_infinite() {
        return Err(fail(format!(
            "`max_pct_growth` must be a finite number, got {}",
            caps.max_pct_growth
        )));
    }
    let given_names = parse_names(names);
    if !given_names.is_empty() && given_names.len() != reports.len() {
        return Err(fail(format!(
            "`names` lists {} board name(s), but {} report(s) were given",
            given_names.len(),
            reports.len()
        )));
    }

    let mut pairs: Vec<(String, gaia_store::ObjectRef, ElfReport)> =
        Vec::with_capacity(reports.len());
    for (idx, art) in reports.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("reports[{idx}] is not in the store")))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading reports[{idx}]: {e}")))?;
        let parsed: ElfReport = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing reports[{idx}]: {e}")))?;
        if parsed.format != ELF_FORMAT || parsed.version != ELF_VERSION {
            return Err(fail(format!(
                "reports[{idx}] has format `{}` version {}, expected `{ELF_FORMAT}` version {ELF_VERSION}",
                parsed.format, parsed.version
            )));
        }
        let name = if let Some(n) = given_names.get(idx) {
            n.clone()
        } else {
            Path::new(&parsed.elf)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&parsed.elf)
                .to_string()
        };
        pairs.push((name, obj, parsed));
    }

    let mut seen = BTreeSet::new();
    for (name, _, _) in &pairs {
        if !seen.insert(name.as_str()) {
            return Err(fail(format!(
                "duplicate board name `{name}` in fleet budget (pass distinct `names`)"
            )));
        }
    }
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.digest.cmp(&b.1.digest)));

    let base_parsed: Option<(gaia_store::ObjectRef, FleetBudgetReport)> = if let Some(base_art) =
        baseline
    {
        let obj = base_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`baseline` is not in the store".into()))?;
        let raw =
            std::fs::read(store.path(&obj)).map_err(|e| fail(format!("reading baseline: {e}")))?;
        let parsed: FleetBudgetReport =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing baseline: {e}")))?;
        if parsed.format != FLEET_BUDGET_FORMAT || parsed.version != FLEET_BUDGET_VERSION {
            return Err(fail(format!(
                "baseline has format `{}` version {}, expected `{FLEET_BUDGET_FORMAT}` version {FLEET_BUDGET_VERSION}",
                parsed.format, parsed.version
            )));
        }
        Some((obj, parsed))
    } else {
        None
    };

    // Canonicalize -0.0 to 0.0 for deterministic step keys.
    let pct_key = if caps.max_pct_growth == 0.0 {
        0.0f64
    } else {
        caps.max_pct_growth
    };
    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product)
        .config(
            "max_flash_growth_bytes",
            caps.max_flash_growth_bytes.to_string(),
        )
        .config(
            "max_ram_growth_bytes",
            caps.max_ram_growth_bytes.to_string(),
        )
        .config(
            "max_total_flash_growth_bytes",
            caps.max_total_flash_growth_bytes.to_string(),
        )
        .config(
            "max_total_ram_growth_bytes",
            caps.max_total_ram_growth_bytes.to_string(),
        )
        .config("max_pct_growth", format!("{:016x}", pct_key.to_bits()));
    if let Some((base_obj, _)) = &base_parsed {
        key = key.input("baseline", base_obj.digest);
    }
    for (idx, (name, obj, _)) in pairs.iter().enumerate() {
        key = key
            .config(&format!("board.{idx}.name"), name)
            .input(&format!("board.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let entries: Vec<(String, ElfReport)> = pairs
                .iter()
                .map(|(n, _, r)| (n.clone(), r.clone()))
                .collect();
            let base_sha = base_parsed.as_ref().map(|(o, _)| o.digest.hex());
            let base_arg = base_parsed
                .as_ref()
                .zip(base_sha.as_deref())
                .map(|((_, r), sha)| (r, sha));
            let report = build_fleet_budget(product, &entries, base_arg);
            check_budget_caps(&report, caps).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing fleet budget: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            let md = render_fleet_budget_markdown(&report);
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
    use crate::elf::{EM_ARM, EM_RISCV};
    use gaia_step::{logs_dir, step_records};

    #[allow(clippy::too_many_arguments)]
    fn make_elf_report(
        store: &Store,
        elf: &str,
        machine: u16,
        isa: Option<&str>,
        float_abi: Option<&str>,
        flash: u64,
        ram: u64,
        sha_ch: char,
    ) -> Artifact {
        let rep = ElfReport {
            format: ELF_FORMAT.into(),
            version: ELF_VERSION,
            elf: elf.into(),
            elf_sha256: std::iter::repeat_n(sha_ch, 64).collect(),
            elf_bytes: flash + 512,
            class: "elf32".into(),
            endian: "le".into(),
            machine,
            isa: isa.map(String::from),
            float_abi: float_abi.map(String::from),
            text_bytes: flash,
            rodata_bytes: 0,
            data_bytes: 0,
            bss_bytes: ram,
            flash_bytes: flash,
            ram_bytes: ram,
            ram_excluded: Vec::new(),
            sections: Vec::new(),
            top_symbols: Vec::new(),
            crates: Vec::new(),
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("elf-size.json");
        std::fs::write(&file, serde_json::to_vec_pretty(&rep).expect("json")).expect("write");
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&file).expect("put").into(),
        }
    }

    #[test]
    fn evaluates_fleet_budget_order_independently_reproducibly_and_enforces_byte_and_pct_caps() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let no_caps = FleetBudgetCaps {
            max_flash_growth_bytes: -1,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        };

        let rv_v1_a = make_elf_report(
            &store_a,
            "bin/rv",
            EM_RISCV,
            Some("rv32i2p1_m2p0_a2p1_c2p0"),
            Some("soft"),
            100_000,
            20_000,
            'a',
        );
        let arm_v1_a = make_elf_report(
            &store_a,
            "bin/arm",
            EM_ARM,
            None,
            Some("hard"),
            200_000,
            40_000,
            'b',
        );
        let rv_v1_b = make_elf_report(
            &store_b,
            "bin/rv",
            EM_RISCV,
            Some("rv32i2p1_m2p0_a2p1_c2p0"),
            Some("soft"),
            100_000,
            20_000,
            'a',
        );
        let arm_v1_b = make_elf_report(
            &store_b,
            "bin/arm",
            EM_ARM,
            None,
            Some("hard"),
            200_000,
            40_000,
            'b',
        );

        // Initial baseline generation (order-independent + reproducible across stores).
        let (base_a1, _) = evaluate_fleet_budget(
            &sa,
            "mcu-fleet",
            "rv_node,arm_node",
            &[rv_v1_a.clone(), arm_v1_a.clone()],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("base a1");
        let (base_a2, _) = evaluate_fleet_budget(
            &sa,
            "mcu-fleet",
            "arm_node,rv_node",
            &[arm_v1_a, rv_v1_a],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("base a2");
        assert_eq!(base_a1.object, base_a2.object);
        let (base_b, _) = evaluate_fleet_budget(
            &sb,
            "mcu-fleet",
            "rv_node arm_node",
            &[rv_v1_b, arm_v1_b],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("base b");
        assert_eq!(base_a1.object, base_b.object);

        // v2: rv_node grows +6000 B flash (+6.00%), +1000 B ram (+5.00%);
        //     arm_node shrinks -1000 B flash (-0.50%), +0 B ram.
        //     Fleet total flash: 300_000 -> 305_000 (+5000 B, +1.67%);
        //     Fleet total ram:   60_000 -> 61_000 (+1000 B, +1.67%).
        let rv_v2_a = make_elf_report(
            &store_a,
            "bin/rv",
            EM_RISCV,
            Some("rv32i2p1_m2p0_a2p1_c2p0"),
            Some("soft"),
            106_000,
            21_000,
            'c',
        );
        let arm_v2_a = make_elf_report(
            &store_a,
            "bin/arm",
            EM_ARM,
            None,
            Some("hard"),
            199_000,
            40_000,
            'd',
        );
        let rv_v2_b = make_elf_report(
            &store_b,
            "bin/rv",
            EM_RISCV,
            Some("rv32i2p1_m2p0_a2p1_c2p0"),
            Some("soft"),
            106_000,
            21_000,
            'c',
        );
        let arm_v2_b = make_elf_report(
            &store_b,
            "bin/arm",
            EM_ARM,
            None,
            Some("hard"),
            199_000,
            40_000,
            'd',
        );

        let exact_caps = FleetBudgetCaps {
            max_flash_growth_bytes: 6_000,
            max_ram_growth_bytes: 1_000,
            max_total_flash_growth_bytes: 5_000,
            max_total_ram_growth_bytes: 1_000,
            max_pct_growth: 6.0,
        };
        let (rep_a, md_a) = evaluate_fleet_budget(
            &sa,
            "mcu-fleet",
            "rv_node,arm_node",
            &[rv_v2_a.clone(), arm_v2_a.clone()],
            Some(&base_a1),
            exact_caps,
            &Ctx::new(),
        )
        .expect("exact inclusive caps pass");
        let (rep_b, md_b) = evaluate_fleet_budget(
            &sb,
            "mcu-fleet",
            "arm_node,rv_node",
            &[arm_v2_b, rv_v2_b],
            Some(&base_b),
            exact_caps,
            &Ctx::new(),
        )
        .expect("store b pass");
        assert_eq!(rep_a.object, rep_b.object);
        assert_eq!(md_a.object, md_b.object);

        let parsed: FleetBudgetReport = serde_json::from_slice(
            &std::fs::read(rep_a.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, FLEET_BUDGET_FORMAT);
        assert_eq!(parsed.version, FLEET_BUDGET_VERSION);
        assert!(parsed.passed);
        assert_eq!(parsed.totals.flash_delta, Some(5_000));
        assert_eq!(parsed.totals.ram_delta, Some(1_000));
        assert_eq!(parsed.boards[1].name, "rv_node");
        assert_eq!(
            parsed.boards[1].isa.as_deref(),
            Some("rv32i2p1_m2p0_a2p1_c2p0")
        );
        assert_eq!(parsed.boards[1].float_abi.as_deref(), Some("soft"));
        assert_eq!(parsed.boards[1].flash_pct_delta.as_deref(), Some("+6.00%"));
        assert_eq!(parsed.boards[1].ram_pct_delta.as_deref(), Some("+5.00%"));

        let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Firmware Fleet Budget: mcu-fleet"), "{md}");
        assert!(
            md.contains("| rv_node | RISC-V | rv32i2p1_m2p0_a2p1_c2p0 | soft | 106000 | +6000 (+6.00%) | 21000 | +1000 (+5.00%) |"),
            "{md}"
        );
        assert!(
            md.contains("| **Total (2)** | - | - | - | **305000** | **+5000 (+1.67%)** |"),
            "{md}"
        );
        assert!(!md.contains(&work.path().display().to_string()));

        // Tighter percentage cap (5.0%) catches rv_node's +6.00% flash growth.
        let pct_err = evaluate_fleet_budget(
            &sa,
            "mcu-fleet",
            "rv_node,arm_node",
            &[rv_v2_a.clone(), arm_v2_a.clone()],
            Some(&base_a1),
            FleetBudgetCaps {
                max_pct_growth: 5.0,
                ..no_caps
            },
            &Ctx::new(),
        )
        .expect_err("5% cap must reject 6% flash growth");
        assert!(
            pct_err
                .to_string()
                .contains("board `rv_node` flash grew by +6.00%")
                && pct_err.to_string().contains("max_pct_growth (5.00%)"),
            "{pct_err}"
        );

        // Tighter byte caps catch per-board flash, per-board RAM, total flash, and total RAM.
        let byte_err = evaluate_fleet_budget(
            &sa,
            "mcu-fleet",
            "rv_node,arm_node",
            &[rv_v2_a, arm_v2_a],
            Some(&base_a1),
            FleetBudgetCaps {
                max_flash_growth_bytes: 4_096,
                max_ram_growth_bytes: 512,
                max_total_flash_growth_bytes: 4_096,
                max_total_ram_growth_bytes: 512,
                max_pct_growth: -1.0,
            },
            &Ctx::new(),
        )
        .expect_err("tight byte caps must fail");
        let msg = byte_err.to_string();
        assert!(
            msg.contains("board `rv_node` flash grew by +6000 B"),
            "{msg}"
        );
        assert!(msg.contains("board `rv_node` ram grew by +1000 B"), "{msg}");
        assert!(msg.contains("fleet total flash grew by +5000 B"), "{msg}");
        assert!(msg.contains("fleet total ram grew by +1000 B"), "{msg}");

        let records = step_records(&logs_dir(&store_a));
        let base_hits: Vec<bool> = records.iter().take(2).map(|r| r.made).collect();
        assert_eq!(base_hits, [true, false]);
    }

    #[test]
    fn attributes_growing_crates_and_symbols_in_report_markdown_and_cap_failures() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let sp = store_path.display().to_string();

        let mk = |sha: &str,
                  flash: u64,
                  ram: u64,
                  crates: Vec<CrateSummary>,
                  syms: Vec<SymbolSummary>| {
            ElfReport {
                format: ELF_FORMAT.into(),
                version: ELF_VERSION,
                elf: "bin/app".into(),
                elf_sha256: sha.into(),
                elf_bytes: flash + 4096,
                class: "elf32".into(),
                endian: "le".into(),
                machine: crate::elf::EM_RISCV,
                isa: Some("rv32imac".into()),
                float_abi: Some("soft".into()),
                text_bytes: flash.saturating_sub(2000),
                rodata_bytes: 1000,
                data_bytes: 1000,
                bss_bytes: ram.saturating_sub(1000),
                flash_bytes: flash,
                ram_bytes: ram,
                ram_excluded: Vec::new(),
                sections: Vec::new(),
                top_symbols: syms,
                crates,
            }
        };

        let base_elf = mk(
            "aaaa",
            100_000,
            20_000,
            vec![
                CrateSummary {
                    name: "dsp".into(),
                    flash_bytes: 10_000,
                    ram_bytes: 2_000,
                    symbol_count: 10,
                },
                CrateSummary {
                    name: "hal".into(),
                    flash_bytes: 20_000,
                    ram_bytes: 4_000,
                    symbol_count: 15,
                },
            ],
            vec![SymbolSummary {
                name: "dsp::fft_lut".into(),
                section: ".rodata".into(),
                category: SectionCategory::Rodata,
                size: 4_096,
            }],
        );

        let cur_elf = mk(
            "bbbb",
            106_000,
            21_500,
            vec![
                CrateSummary {
                    name: "dsp".into(),
                    flash_bytes: 15_000,
                    ram_bytes: 3_500,
                    symbol_count: 12,
                },
                CrateSummary {
                    name: "hal".into(),
                    flash_bytes: 20_000,
                    ram_bytes: 4_000,
                    symbol_count: 15,
                },
                CrateSummary {
                    name: "codec".into(),
                    flash_bytes: 1_000,
                    ram_bytes: 0,
                    symbol_count: 2,
                },
            ],
            vec![
                SymbolSummary {
                    name: "dsp::fft_lut".into(),
                    section: ".rodata".into(),
                    category: SectionCategory::Rodata,
                    size: 9_096,
                },
                SymbolSummary {
                    name: "codec::encode_block".into(),
                    section: ".text".into(),
                    category: SectionCategory::Text,
                    size: 1_000,
                },
            ],
        );

        let put_rep = |name: &str, rep: &ElfReport| {
            let p = work.path().join(name);
            std::fs::write(&p, serde_json::to_vec_pretty(rep).expect("json")).expect("write");
            Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&p).expect("put").into(),
            }
        };
        let base_art = put_rep("base.json", &base_elf);
        let cur_art = put_rep("cur.json", &cur_elf);
        let no_caps = FleetBudgetCaps {
            max_flash_growth_bytes: -1,
            max_ram_growth_bytes: -1,
            max_total_flash_growth_bytes: -1,
            max_total_ram_growth_bytes: -1,
            max_pct_growth: -1.0,
        };

        let (baseline_rep, _) = evaluate_fleet_budget(
            &sp,
            "bloat-fleet",
            "rv_node",
            &[base_art],
            None,
            no_caps,
            &Ctx::new(),
        )
        .expect("baseline");

        let (cur_rep, cur_md) = evaluate_fleet_budget(
            &sp,
            "bloat-fleet",
            "rv_node",
            std::slice::from_ref(&cur_art),
            Some(&baseline_rep),
            no_caps,
            &Ctx::new(),
        )
        .expect("cur with attribution");

        let parsed: FleetBudgetReport = serde_json::from_slice(
            &std::fs::read(cur_rep.object.path_in(&store).expect("in store")).expect("read"),
        )
        .expect("json");
        let b = &parsed.boards[0];
        assert_eq!(b.top_growing_crates.len(), 2);
        assert_eq!(b.top_growing_crates[0].name, "dsp");
        assert_eq!(b.top_growing_crates[0].flash.delta, 5_000);
        assert_eq!(b.top_growing_crates[0].ram.delta, 1_500);
        assert_eq!(b.top_growing_crates[1].name, "codec");
        assert_eq!(b.top_growing_crates[1].flash.delta, 1_000);
        assert_eq!(b.top_growing_symbols.len(), 2);
        assert_eq!(b.top_growing_symbols[0].name, "dsp::fft_lut");
        assert_eq!(b.top_growing_symbols[0].delta, 5_000);
        assert_eq!(b.top_growing_symbols[1].name, "codec::encode_block");
        assert_eq!(b.top_growing_symbols[1].delta, 1_000);

        let md = std::fs::read_to_string(cur_md.object.path_in(&store).expect("md in store"))
            .expect("read md");
        assert!(md.contains("## Bloat Attribution"), "{md}");
        assert!(md.contains("### `rv_node`"), "{md}");
        assert!(
            md.contains("| `dsp` | +5000 | 15000 | +1500 | 3500 |"),
            "{md}"
        );
        assert!(
            md.contains("| `dsp::fft_lut` | `.rodata` | +5000 | 9096 |"),
            "{md}"
        );

        // When a budget cap trips, the error message directly names the offending crate and symbol!
        let err = evaluate_fleet_budget(
            &sp,
            "bloat-fleet",
            "rv_node",
            &[cur_art],
            Some(&baseline_rep),
            FleetBudgetCaps {
                max_flash_growth_bytes: 2_048,
                ..no_caps
            },
            &Ctx::new(),
        )
        .expect_err("cap violation must attribute root cause");
        let msg = err.to_string();
        assert!(
            msg.contains("top crates: dsp (+5000 B flash, +1500 B RAM)"),
            "{msg}"
        );
        assert!(msg.contains("top symbols: dsp::fft_lut (+5000 B)"), "{msg}");
    }
}
