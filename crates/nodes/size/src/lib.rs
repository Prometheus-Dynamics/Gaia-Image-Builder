//! Size budgets: an image's partitions and the components it holds, against
//! the sizes the product allows. An image over budget fails its step, and the
//! failure names every item over its budget and the largest contributors.
//!
//! - **`gaia.size.budget`**: checks the image's total size, each partition the
//!   budget names, and each component the budget names. A component's size is
//!   the bytes of the regular files it owns in the merged tree (`owners.json`
//!   from `gaia.tree.merge`; a file with several owners counts for the first).
//!   Gives the image unchanged.
//!
//! The budget is JSON text from the product's description. Sizes are bytes or
//! text such as `"64M"`, as the descriptions write them. Budgets are inclusive:
//! a size equal to its budget is within it.

//! - **`gaia.size.elf`**: analyzes a bare-metal ELF's sections (`.text`,
//!   `.rodata`, `.data`, `.bss`) and top-N largest symbols, checks optional
//!   flash and static-RAM budgets, and emits deterministic JSON and text
//!   reports.
//! - **`gaia.size.diff`**: compares two `gaia.elf-size` JSON reports
//!   (`baseline` vs `current`), emits deterministic section and symbol deltas,
//!   and enforces optional flash/RAM regression caps.

pub mod bench_compare;
pub mod bench_trend;
pub mod bloat;
pub mod bloat_diff;
mod budget;
pub mod diff;
pub mod elf;
mod elf_node;
pub mod elf_strings_audit;
pub mod fleet_bench;
pub mod fleet_budget;
pub mod memory_budget;
pub mod section_map;
pub mod stack_budget;
pub mod symbol_audit;

pub use bench_compare::{
    BENCH_COMPARE_FORMAT, BENCH_COMPARE_VERSION, BenchComparePoint, BenchCompareReport,
    BenchCompareRow, BenchRankingEntry, BenchResolutionRanking, BoardHardwareSpec,
    evaluate_bench_compare_bytes, parse_board_specs, render_bench_compare_markdown,
    render_bench_compare_svg, report_bench_compare,
};
pub use bench_trend::{
    BENCH_TREND_FORMAT, BENCH_TREND_VERSION, BenchTrendReport, BenchTrendSample, BenchTrendSeries,
    BenchTrendSnapshotMeta, evaluate_bench_trend, evaluate_bench_trend_snapshots,
    render_bench_trend_markdown, report_bench_trend,
};
pub use bloat::{C_ASM_CRATE, CrateSummary, aggregate_crates, extract_crate_name};
pub use bloat_diff::{
    BLOAT_DIFF_FORMAT, BLOAT_DIFF_VERSION, BloatCrateDelta, BloatDiffCaps, BloatDiffReport,
    BloatSymbolDelta, BloatSymbolStatus, diff_elf_bloat_bytes, firmware_bloat_diff,
    render_bloat_diff_markdown, render_bloat_diff_svg,
};
pub use budget::{Budget, size_budget};
pub use diff::{
    CrateDelta, DIFF_FORMAT, DIFF_VERSION, ElfDiffReport, MetricDelta, SectionDelta, SymbolDelta,
    check_regression, diff_reports, render_diff_text, size_diff,
};
pub use elf::{
    EM_386, EM_AARCH64, EM_ARM, EM_RISCV, EM_X86_64, EM_XTENSA, ElfReport, ExpectedElfTarget,
    SectionCap, SectionCategory, SectionSummary, SymbolSummary, check_float_abi,
    check_forbidden_symbols, check_section_caps, check_target, expected_elf_target, machine_name,
    parse_forbid_patterns, parse_riscv_arch_attr, parse_section_caps, render_text,
    section_matches_pattern, symbol_matches_pattern,
};
pub use elf_node::size_elf;
pub use elf_strings_audit::{
    ELF_STRINGS_AUDIT_FORMAT, ELF_STRINGS_AUDIT_VERSION, ElfStringsAuditOptions,
    ElfStringsAuditReport, OffendingStringEntry, StringFindingKind, audit_elf_strings_bytes,
    check_elf_strings_audit, firmware_elf_strings_audit, parse_string_patterns,
    render_elf_strings_audit_markdown,
};
pub use fleet_bench::{
    BenchGateRow, BenchThresholdRule, BenchThresholds, FLEET_BENCH_FORMAT, FLEET_BENCH_VERSION,
    FleetBenchGateReport, check_fleet_bench, evaluate_fleet_bench_json, parse_bench_thresholds,
    render_fleet_bench_markdown,
};
pub use fleet_budget::{
    FLEET_BUDGET_FORMAT, FLEET_BUDGET_VERSION, FleetBudgetBoard, FleetBudgetCaps,
    FleetBudgetReport, FleetBudgetTotals, build_fleet_budget, check_budget_caps,
    check_fleet_budget, evaluate_fleet_budget, render_fleet_budget_markdown,
};
pub use memory_budget::{
    MEMORY_BUDGET_FORMAT, MEMORY_BUDGET_VERSION, MemoryBudgetReport, MemoryBudgetStatus,
    MemoryRegionResult, MemoryRegionSection, MemoryRegionSpec, check_memory_budget,
    evaluate_memory_budget_bytes, firmware_memory_budget, parse_memory_regions_json,
    render_memory_budget_markdown, render_memory_budget_svg,
};
pub use section_map::{
    AttributedSymbol, CrateSectionBreakdown, SECTION_MAP_FILE, SECTION_MAP_FORMAT,
    SECTION_MAP_VERSION, SectionMapReport, build_section_map, firmware_section_map,
    render_section_map_markdown,
};
pub use stack_budget::{
    STACK_BUDGET_FORMAT, STACK_BUDGET_VERSION, StackBudgetOptions, StackBudgetReport,
    StackBudgetStatus, StackCrateSummary, StackFrameEntry, analyze_stack_sizes_bytes,
    check_stack_budget, decode_uleb128, firmware_stack_budget, render_stack_budget_markdown,
    render_stack_budget_svg,
};
pub use symbol_audit::{
    SUPPORTED_SYMBOL_AUDIT_PROFILES, SYMBOL_AUDIT_FORMAT, SYMBOL_AUDIT_VERSION,
    SymbolAuditCrateSummary, SymbolAuditFinding, SymbolAuditReport, SymbolAuditRules,
    audit_elf_symbols_bytes, check_symbol_audit, firmware_symbol_audit,
    parse_symbol_audit_profiles, render_symbol_audit_markdown,
};

use daedalus::prelude::NodeRecord;

/// The nodes, for a registry.
pub const NODES: [&NodeRecord; 17] = [
    &budget::SIZE_BUDGET_NODE,
    &elf_node::SIZE_ELF_NODE,
    &diff::SIZE_DIFF_NODE,
    &fleet_budget::CHECK_FLEET_BUDGET_NODE,
    &fleet_bench::CHECK_FLEET_BENCH_NODE,
    &bench_compare::REPORT_BENCH_COMPARE_NODE,
    &bench_trend::REPORT_BENCH_TREND_NODE,
    &section_map::FIRMWARE_SECTION_MAP_NODE,
    &bloat_diff::FIRMWARE_BLOAT_DIFF_NODE,
    &symbol_audit::FIRMWARE_SYMBOL_AUDIT_NODE,
    &symbol_audit::CHECK_SYMBOL_AUDIT_NODE,
    &memory_budget::FIRMWARE_MEMORY_BUDGET_NODE,
    &memory_budget::CHECK_MEMORY_BUDGET_NODE,
    &stack_budget::FIRMWARE_STACK_BUDGET_NODE,
    &stack_budget::CHECK_STACK_BUDGET_NODE,
    &elf_strings_audit::FIRMWARE_ELF_STRINGS_AUDIT_NODE,
    &elf_strings_audit::CHECK_ELF_STRINGS_AUDIT_NODE,
];
