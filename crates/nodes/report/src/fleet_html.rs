//! `gaia.report.fleet-html`: pure-Rust, zero-unsafe, zero-external-dependency
//! dark-mode multi-board executive dossier generator (`fleet-dossier.html`).
//!
//! Unites a `gaia.fleet-matrix` v1 cross-target comparison with optional:
//! - `gaia.fleet-policy` v1 scorecard,
//! - `gaia.hardware-proof` / `gaia.hardware-proof-verify` v1 hardware proof,
//! - `gaia.bench-compare` v1 JSON + sanitized inline `bench-compare.svg`
//!   (strictly `AVG`/`P50`/`P90`/`P99`/`MAX` and `FPS`, omitting `min`),
//! - `gaia.soak-summary` v1 continuous soak reliability & latency percentiles,
//! - per-target `gaia.release-verify` v1, `gaia.symbol-audit` v1,
//!   `gaia.bloat-diff` v1 (+ sanitized inline Flash waterfall SVGs), and
//!   `gaia.image-inspect` v1 (+ sanitized inline flash-map SVGs),
//! - canonical `SHA256SUMS` provenance plus target ELF/image & input digests.
//!
//! Emits offline-ready, XSS-escaped, zero-`<script>`, zero-external-URL,
//! zero-host-path, zero-timestamp HTML that is fan-in order independent and
//! reproduces byte-for-byte across fresh stores.

use crate::changelog::{CHANGELOG_FORMAT, CHANGELOG_VERSION, ChangelogReport};
use crate::fleet_matrix::{FLEET_MATRIX_FORMAT, FLEET_MATRIX_VERSION, FleetMatrixReport};
use crate::fleet_policy::{FLEET_POLICY_FORMAT, FLEET_POLICY_VERSION, FleetPolicyReport};
use crate::release_html::{escape_html, sanitize_inline_svg};
use crate::release_verify::{
    RELEASE_VERIFY_FORMAT, RELEASE_VERIFY_VERSION, ReleaseVerifyReport, parse_sha256sums,
};
use crate::soak_summary::{SOAK_SUMMARY_FORMAT, SOAK_SUMMARY_VERSION, SoakSummaryReport};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::ObjectRef;
use gaia_types::{Artifact, ArtifactKind};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const NAME: &str = "gaia.report.fleet-html";
const RECIPE_VERSION: u32 = 4;
const HTML_FILE: &str = "fleet-dossier.html";

const DARK_CSS: &str = r#":root{--bg:#0d1117;--card:#161b22;--border:#30363d;--text:#e6edf3;--muted:#8b949e;--pass:#2ea043;--fail:#f85149;--warn:#d29922;--accent:#58a6ff;--text-seg:#58a6ff;--rodata-seg:#a371f7;--data-seg:#f0883e;--bss-seg:#3fb950}
*{box-sizing:border-box}
body{margin:0;padding:24px;background:var(--bg);color:var(--text);font-family:ui-sans-serif,-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif;line-height:1.5}
.wrap{max-width:1280px;margin:0 auto}
header{display:flex;flex-wrap:wrap;align-items:center;justify-content:space-between;gap:12px;border-bottom:1px solid var(--border);padding-bottom:16px;margin-bottom:20px}
h1{margin:0;font-size:1.65rem}
h2{margin:0 0 12px 0;font-size:1.15rem;color:var(--accent)}
h3{margin:14px 0 8px 0;font-size:.96rem;color:var(--text)}
.pills{display:flex;flex-wrap:wrap;gap:6px;align-items:center}
.kpis{display:grid;grid-template-columns:repeat(auto-fit,minmax(165px,1fr));gap:12px;margin-bottom:20px}
.kpi,.card{background:var(--card);border:1px solid var(--border);border-radius:8px;padding:14px 16px}
.card{margin-bottom:18px;overflow-x:auto}
.kpi .lbl{font-size:.78rem;color:var(--muted);text-transform:uppercase;letter-spacing:.04em}
.kpi .val{font-size:1.3rem;font-weight:700;margin-top:4px}
.pill{display:inline-block;padding:2px 9px;border-radius:999px;font-size:.76rem;font-weight:700;letter-spacing:.03em;white-space:nowrap}
.pill.pass{background:rgba(46,160,67,.18);color:#56d364;border:1px solid var(--pass)}
.pill.fail{background:rgba(248,81,73,.18);color:#ff7b72;border:1px solid var(--fail)}
.pill.warn{background:rgba(210,153,34,.18);color:#e3b341;border:1px solid var(--warn)}
.pill.info{background:rgba(88,166,255,.15);color:#79c0ff;border:1px solid var(--accent)}
table{width:100%;border-collapse:collapse;font-size:.86rem}
th,td{padding:8px 10px;border-bottom:1px solid var(--border);text-align:left;vertical-align:middle}
th{color:var(--muted);font-weight:600;white-space:nowrap}
td.num,th.num{text-align:right;font-variant-numeric:tabular-nums}
code{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;font-size:.84em;background:#0b0f14;padding:1px 5px;border-radius:4px;border:1px solid #21262d}
.bar{display:flex;height:12px;min-width:110px;background:#0b0f14;border:1px solid var(--border);border-radius:4px;overflow:hidden}
.bar .s-text{background:var(--text-seg)}
.bar .s-rodata{background:var(--rodata-seg)}
.bar .s-data{background:var(--data-seg)}
.bar .s-bss{background:var(--bss-seg)}
.legend{display:flex;flex-wrap:wrap;gap:14px;font-size:.8rem;color:var(--muted);margin-bottom:10px}
.swatch{display:inline-block;width:10px;height:10px;border-radius:2px;margin-right:5px;vertical-align:middle}
.note{color:var(--muted);font-size:.84rem;margin:4px 0 10px 0}
.svg-grid{display:grid;grid-template-columns:1fr;gap:14px;margin-top:10px}
.svg-wrap{overflow-x:auto}
.svg-wrap svg{max-width:100%;height:auto;display:block;border-radius:8px}
footer{margin-top:24px;color:var(--muted);font-size:.78rem;border-top:1px solid var(--border);padding-top:12px}
"#;

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_bytes(b: u64) -> String {
    if b >= 1024 * 1024 {
        format!("{b} ({:.2} MiB)", (b as f64) / (1024.0 * 1024.0))
    } else if b >= 1024 {
        format!("{b} ({:.1} KiB)", (b as f64) / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn fmt_fps_x10(x10: u64) -> String {
    format!("{}.{}", x10 / 10, x10 % 10)
}

fn pct_width(part: u64, max: u64) -> f64 {
    if max == 0 || part == 0 {
        0.0
    } else {
        ((part as f64) * 100.0 / (max as f64)).clamp(0.5, 100.0)
    }
}

fn opt_u64(v: Option<u64>) -> String {
    v.map(|x| x.to_string()).unwrap_or_else(|| "-".into())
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
        return Err(format!(
            "artifact path `{}` is not a file or directory",
            path.display()
        ));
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

/// One SHA-256 provenance row rendered in the executive dossier provenance table.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct FleetProvenanceEntry {
    pub entry: String,
    pub role: String,
    pub sha256: String,
}

/// One digested `gaia.release-verify` entry for the multi-board executive dossier.
#[derive(Debug, Clone)]
pub struct DigestedReleaseVerify {
    pub artifact_sha256: String,
    pub report: ReleaseVerifyReport,
}

/// One digested JSON summary (`symbol-audit`, `bloat-diff`, `image-inspect`).
#[derive(Debug, Clone)]
pub struct DigestedJsonSummary {
    pub artifact_sha256: String,
    pub value: Value,
}

/// Parsed inputs for [`render_fleet_html`].
#[derive(Debug)]
pub struct FleetHtmlInputs<'a> {
    pub matrix: &'a FleetMatrixReport,
    pub policy: Option<&'a FleetPolicyReport>,
    pub hardware_proof: Option<&'a Value>,
    pub bench_compare: Option<&'a Value>,
    pub bench_compare_svg: Option<&'a str>,
    pub soak_summary: Option<&'a SoakSummaryReport>,
    pub release_verifies: &'a [DigestedReleaseVerify],
    pub symbol_audits: &'a [DigestedJsonSummary],
    pub bloat_diffs: &'a [DigestedJsonSummary],
    pub bloat_diff_svgs: &'a [String],
    pub image_inspects: &'a [DigestedJsonSummary],
    pub image_inspect_svgs: &'a [String],
    pub memory_budgets: &'a [DigestedJsonSummary],
    pub memory_budget_svgs: &'a [String],
    pub stack_budgets: &'a [DigestedJsonSummary],
    pub stack_budget_svgs: &'a [String],
    pub changelog: Option<&'a ChangelogReport>,
    pub sha256sums: Option<&'a BTreeMap<String, String>>,
    pub provenance: &'a [FleetProvenanceEntry],
}

/// Optional artifact inputs for [`build_fleet_html`].
#[derive(Debug, Default)]
pub struct FleetHtmlArtifacts<'a> {
    pub policy_report: Option<&'a Artifact>,
    pub hardware_proof: Option<&'a Artifact>,
    pub bench_compare: Option<&'a Artifact>,
    pub bench_compare_svg: Option<&'a Artifact>,
    pub soak_summary: Option<&'a Artifact>,
    pub changelog: Option<&'a Artifact>,
    pub release_verifies: &'a [Artifact],
    pub symbol_audits: &'a [Artifact],
    pub bloat_diffs: &'a [Artifact],
    pub bloat_diff_svgs: &'a [Artifact],
    pub image_inspects: &'a [Artifact],
    pub image_inspect_svgs: &'a [Artifact],
    pub memory_budgets: &'a [Artifact],
    pub memory_budget_svgs: &'a [Artifact],
    pub stack_budgets: &'a [Artifact],
    pub stack_budget_svgs: &'a [Artifact],
    /// Unified fan-in of mixed per-target JSON (`gaia.release-verify`,
    /// `gaia.symbol-audit`, `gaia.bloat-diff`, `gaia.image-inspect`,
    /// `gaia.memory-budget`, `gaia.stack-budget`, `gaia.changelog`) and inline
    /// SVG artifacts (dispatched automatically and sorted canonically).
    pub target_reports: &'a [Artifact],
    pub sha256sums: Option<&'a Artifact>,
}

fn hw_proof_passed(hw: &Value) -> bool {
    hw.get("verified")
        .or_else(|| hw.get("passed"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn compute_overall_verdict(inputs: &FleetHtmlInputs<'_>) -> (bool, usize, usize) {
    let mut passed = 0usize;
    let mut total = 0usize;

    if let Some(pol) = inputs.policy {
        total += 1;
        if pol.passed {
            passed += 1;
        }
    }
    if let Some(hw) = inputs.hardware_proof {
        total += 1;
        if hw_proof_passed(hw) {
            passed += 1;
        }
    }
    if let Some(soak) = inputs.soak_summary {
        total += 1;
        if soak.passed {
            passed += 1;
        }
    }
    if let Some(bc) = inputs.bench_compare {
        total += 1;
        if bc.get("passed").and_then(Value::as_bool).unwrap_or(true) {
            passed += 1;
        }
    }
    if let Some(ok) = inputs.matrix.fleet_budget_passed {
        total += 1;
        if ok {
            passed += 1;
        }
    }
    if let Some(ok) = inputs.matrix.bench_passed {
        total += 1;
        if ok {
            passed += 1;
        }
    }
    if let Some(ok) = inputs.matrix.elf_repro_reproducible {
        total += 1;
        if ok {
            passed += 1;
        }
    }
    for rv in inputs.release_verifies {
        total += 1;
        if rv.report.verified {
            passed += 1;
        }
    }
    for sa in inputs.symbol_audits {
        total += 1;
        if sa
            .value
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            passed += 1;
        }
    }
    for bd in inputs.bloat_diffs {
        total += 1;
        if bd
            .value
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            passed += 1;
        }
    }
    for mb in inputs.memory_budgets {
        total += 1;
        if mb
            .value
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            passed += 1;
        }
    }
    for sb in inputs.stack_budgets {
        total += 1;
        if sb
            .value
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            passed += 1;
        }
    }

    (passed == total, passed, total)
}

/// Renders a zero-dependency, self-contained dark-mode multi-board executive
/// dossier (`fleet-dossier.html`).
pub fn render_fleet_html(inputs: &FleetHtmlInputs<'_>) -> String {
    let mut out = String::with_capacity(12288);
    let prod = escape_html(&inputs.matrix.product);
    let (all_ok, gates_ok, gates_total) = compute_overall_verdict(inputs);

    let _ = writeln!(out, "<!DOCTYPE html>");
    let _ = writeln!(out, "<html lang=\"en\">");
    let _ = writeln!(out, "<head>");
    let _ = writeln!(out, "<meta charset=\"utf-8\">");
    let _ = writeln!(
        out,
        "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">"
    );
    let _ = writeln!(out, "<title>Gaia Fleet Executive Dossier: {prod}</title>");
    let _ = writeln!(out, "<style>\n{DARK_CSS}</style>");
    let _ = writeln!(out, "</head>");
    let _ = writeln!(out, "<body>\n<div class=\"wrap\">");

    // Header + executive gate pills
    let _ = write!(
        out,
        "<header><div><h1>Gaia Fleet Executive Dossier: <code>{prod}</code></h1>"
    );
    let _ = write!(
        out,
        "<p class=\"note\">Self-contained offline multi-board verification &amp; provenance dashboard ({} targets)</p></div><div class=\"pills\">",
        inputs.matrix.target_count
    );

    if gates_total > 0 {
        let (cls, txt) = if all_ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">FLEET: {txt} ({gates_ok}/{gates_total})</span>"
        );
    } else {
        out.push_str("<span class=\"pill info\">FLEET MATRIX</span>");
    }

    if let Some(pol) = inputs.policy {
        let (cls, txt) = if pol.passed {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">POLICY: {txt} ({}/{})</span>",
            pol.passed_gates, pol.total_gates
        );
    }
    if let Some(hw) = inputs.hardware_proof {
        let ok = hw_proof_passed(hw);
        let sha = hw
            .get("dossier_sha256")
            .and_then(Value::as_str)
            .map(short_sha)
            .unwrap_or("-");
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">HW-PROOF: {txt} ({})</span>",
            escape_html(sha)
        );
        if hw
            .get("signature_verified")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            out.push_str("<span class=\"pill pass\">DOSSIER SIGNED</span>");
        }
    }
    if let Some(soak) = inputs.soak_summary {
        if soak.passed {
            let _ = write!(
                out,
                "<span class=\"pill pass\">SOAK: PASS ({} ms, 0 faults)</span>",
                soak.shortest_soak_duration_ms
            );
        } else {
            let _ = write!(
                out,
                "<span class=\"pill fail\">SOAK: FAIL ({} faults)</span>",
                soak.total_faults
            );
        }
    }
    if let Some(ok) = inputs.matrix.elf_repro_reproducible {
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(out, "<span class=\"pill {cls}\">REPRO: {txt}</span>");
    }
    if let Some(ok) = inputs.matrix.fleet_budget_passed {
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(out, "<span class=\"pill {cls}\">BUDGET: {txt}</span>");
    }
    if let Some(ok) = inputs.matrix.bench_passed {
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(out, "<span class=\"pill {cls}\">BENCH: {txt}</span>");
    }
    if !inputs.release_verifies.is_empty() {
        let ok_cnt = inputs
            .release_verifies
            .iter()
            .filter(|r| r.report.verified)
            .count();
        let (cls, txt) = if ok_cnt == inputs.release_verifies.len() {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">RELEASE-VERIFY: {txt} ({ok_cnt}/{})</span>",
            inputs.release_verifies.len()
        );
    }
    if !inputs.symbol_audits.is_empty() {
        let ok_cnt = inputs
            .symbol_audits
            .iter()
            .filter(|s| {
                s.value
                    .get("passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .count();
        let (cls, txt) = if ok_cnt == inputs.symbol_audits.len() {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">SYM-AUDIT: {txt} ({ok_cnt}/{})</span>",
            inputs.symbol_audits.len()
        );
    }
    if !inputs.bloat_diffs.is_empty() {
        let ok_cnt = inputs
            .bloat_diffs
            .iter()
            .filter(|b| {
                b.value
                    .get("passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .count();
        let (cls, txt) = if ok_cnt == inputs.bloat_diffs.len() {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">BLOAT: {txt} ({ok_cnt}/{})</span>",
            inputs.bloat_diffs.len()
        );
    }
    if !inputs.image_inspects.is_empty() {
        let _ = write!(
            out,
            "<span class=\"pill info\">FLASH-MAP: {}</span>",
            inputs.image_inspects.len()
        );
    }
    if !inputs.memory_budgets.is_empty() {
        let ok_cnt = inputs
            .memory_budgets
            .iter()
            .filter(|m| {
                m.value
                    .get("passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .count();
        let (cls, txt) = if ok_cnt == inputs.memory_budgets.len() {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">MEM-BUDGET: {txt} ({ok_cnt}/{})</span>",
            inputs.memory_budgets.len()
        );
    }
    if !inputs.stack_budgets.is_empty() {
        let ok_cnt = inputs
            .stack_budgets
            .iter()
            .filter(|s| {
                s.value
                    .get("passed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
            })
            .count();
        let (cls, txt) = if ok_cnt == inputs.stack_budgets.len() {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = write!(
            out,
            "<span class=\"pill {cls}\">STACK: {txt} ({ok_cnt}/{})</span>",
            inputs.stack_budgets.len()
        );
    }
    if let Some(cl) = inputs.changelog {
        let tag = cl.release_tag.as_deref().unwrap_or("delta");
        let _ = write!(
            out,
            "<span class=\"pill info\">CHANGELOG: {} (flash {:+} B, RAM {:+} B)</span>",
            escape_html(tag),
            cl.total_flash_delta,
            cl.total_ram_delta
        );
    }
    out.push_str("</div></header>\n");

    // Combined deterministic provenance count
    let mut prov_rows: Vec<FleetProvenanceEntry> = inputs.provenance.to_vec();
    if let Some(sums) = inputs.sha256sums {
        for (rel, sha) in sums {
            prov_rows.push(FleetProvenanceEntry {
                entry: rel.clone(),
                role: "SHA256SUMS".into(),
                sha256: sha.clone(),
            });
        }
    }
    for t in &inputs.matrix.targets {
        prov_rows.push(FleetProvenanceEntry {
            entry: format!("target/{}/elf", t.name),
            role: "target-elf".into(),
            sha256: t.elf_sha256.clone(),
        });
        prov_rows.push(FleetProvenanceEntry {
            entry: format!("target/{}/image.{}", t.name, t.image_kind),
            role: "target-image".into(),
            sha256: t.image_sha256.clone(),
        });
    }
    prov_rows.sort();
    prov_rows.dedup();

    // Executive KPI Strip
    out.push_str("<section class=\"kpis\">\n");
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Fleet Targets</div><div class=\"val\">{}</div></div>",
        inputs.matrix.target_count
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Total Flash</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.matrix.total_flash_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Total RAM</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.matrix.total_ram_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Packed Images</div><div class=\"val\">{}</div></div>",
        escape_html(&fmt_bytes(inputs.matrix.total_image_bytes))
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Gates Passing</div><div class=\"val\">{gates_ok}/{gates_total}</div></div>"
    );
    let _ = writeln!(
        out,
        "<div class=\"kpi\"><div class=\"lbl\">Provenance Digests</div><div class=\"val\">{}</div></div>",
        prov_rows.len()
    );
    out.push_str("</section>\n");

    // 1) Side-by-Side Fleet Comparison Matrix (`gaia.fleet-matrix` v1)
    out.push_str("<section class=\"card\">\n<h2>Side-by-Side Multi-Board Fleet Matrix (<code>gaia.fleet-matrix</code> v1)</h2>\n");
    out.push_str("<div class=\"legend\"><span><i class=\"swatch\" style=\"background:var(--text-seg)\"></i>.text</span><span><i class=\"swatch\" style=\"background:var(--rodata-seg)\"></i>.rodata</span><span><i class=\"swatch\" style=\"background:var(--data-seg)\"></i>.data</span><span><i class=\"swatch\" style=\"background:var(--bss-seg)\"></i>.bss</span></div>\n");
    let max_footprint = inputs
        .matrix
        .targets
        .iter()
        .map(|t| t.text_bytes + t.rodata_bytes + t.data_bytes + t.bss_bytes)
        .max()
        .unwrap_or(1)
        .max(1);
    out.push_str("<table><thead><tr><th>Target</th><th>Chip</th><th>Arch / ISA</th><th>ABI</th><th>Sections</th><th class=\"num\">Flash (B)</th><th class=\"num\">Flash Headroom</th><th class=\"num\">RAM (B)</th><th class=\"num\">RAM Headroom</th><th class=\"num\">Flash Delta</th><th class=\"num\">RAM Delta</th><th>OTA / Flash</th><th>Top Crate</th><th>Image SHA-256</th></tr></thead><tbody>\n");
    for t in &inputs.matrix.targets {
        let arch_col = match (&t.arch, &t.isa) {
            (Some(a), Some(i)) => format!("{a} ({i})"),
            (Some(a), None) => a.clone(),
            (None, Some(i)) => i.clone(),
            (None, None) => "-".into(),
        };
        let wt = pct_width(t.text_bytes, max_footprint);
        let wro = pct_width(t.rodata_bytes, max_footprint);
        let wda = pct_width(t.data_bytes, max_footprint);
        let wbs = pct_width(t.bss_bytes, max_footprint);
        let fl_head = match (t.flash_headroom_bytes, t.flash_used_pct_x10) {
            (Some(h), Some(p)) => format!("{h:+} B ({}.{}% used)", p / 10, p % 10),
            (Some(h), None) => format!("{h:+} B"),
            _ => "-".into(),
        };
        let rm_head = match (t.ram_headroom_bytes, t.ram_used_pct_x10) {
            (Some(h), Some(p)) => format!("{h:+} B ({}.{}% used)", p / 10, p % 10),
            (Some(h), None) => format!("{h:+} B"),
            _ => "-".into(),
        };
        let fl_delta = t
            .flash_delta
            .map(|d| format!("{d:+} B"))
            .unwrap_or_else(|| "-".into());
        let rm_delta = t
            .ram_delta
            .map(|d| format!("{d:+} B"))
            .unwrap_or_else(|| "-".into());
        let mut badges = Vec::new();
        if t.flash_manifest_present {
            let fmt = t.flash_format.as_deref().unwrap_or("flash");
            badges.push(format!(
                "<span class=\"pill info\">{}</span>",
                escape_html(fmt)
            ));
        }
        if t.ota_manifest_present {
            let label = if t.ota_ofw1_present {
                format!("OTA {} OFW1", t.ota_version.as_deref().unwrap_or(""))
            } else {
                format!("OTA {}", t.ota_version.as_deref().unwrap_or(""))
            };
            badges.push(format!(
                "<span class=\"pill pass\">{}</span>",
                escape_html(label.trim())
            ));
        }
        let ota_flash_html = if badges.is_empty() {
            "-".into()
        } else {
            badges.join(" ")
        };
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td><div class=\"bar\"><div class=\"s-text\" style=\"width:{wt:.1}%\"></div><div class=\"s-rodata\" style=\"width:{wro:.1}%\"></div><div class=\"s-data\" style=\"width:{wda:.1}%\"></div><div class=\"s-bss\" style=\"width:{wbs:.1}%\"></div></div></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td>{ota_flash_html}</td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(&t.name),
            escape_html(t.chip.as_deref().unwrap_or("-")),
            escape_html(&arch_col),
            escape_html(t.float_abi.as_deref().unwrap_or("-")),
            t.flash_bytes,
            escape_html(&fl_head),
            t.ram_bytes,
            escape_html(&rm_head),
            escape_html(&fl_delta),
            escape_html(&rm_delta),
            escape_html(t.top_crate.as_deref().unwrap_or("-")),
            escape_html(short_sha(&t.image_sha256))
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    // 2) Side-by-Side Multi-MCU Benchmarks & Comparison Chart (strictly AVG/P50/P90/P99/MAX, omitting `min`)
    let has_matrix_bench = inputs
        .matrix
        .targets
        .iter()
        .any(|t| !t.benchmarks.is_empty());
    if has_matrix_bench || inputs.bench_compare.is_some() || inputs.bench_compare_svg.is_some() {
        out.push_str("<section class=\"card\">\n<h2>Multi-MCU Benchmark Comparison (AVG / P50 / P90 / P99 / MAX)</h2>\n");
        if has_matrix_bench {
            out.push_str("<h3>Per-Target Fleet Matrix Benchmarks</h3>\n");
            out.push_str("<table><thead><tr><th>Target</th><th>Resolution</th><th class=\"num\">FPS</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">SRAM Free (KiB)</th><th class=\"num\">Temp (C)</th><th>Status</th></tr></thead><tbody>\n");
            for t in &inputs.matrix.targets {
                for b in &t.benchmarks {
                    let res = match &b.fourcc {
                        Some(f) => format!("{}x{} {f}", b.width, b.height),
                        None => format!("{}x{}", b.width, b.height),
                    };
                    let sram = b
                        .sram_headroom_kb
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "-".into());
                    let temp = b
                        .peak_chip_temp_c_x10
                        .map(|c| format!("{}.{}", c / 10, (c % 10).abs()))
                        .unwrap_or_else(|| "-".into());
                    let (cls, txt) = if b.passed {
                        ("pass", "PASS")
                    } else {
                        ("fail", "FAIL")
                    };
                    let _ = writeln!(
                        out,
                        "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{sram}</td><td class=\"num\">{temp}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                        escape_html(&t.name),
                        escape_html(&res),
                        fmt_fps_x10(u64::from(b.fps_x10)),
                        b.avg_us,
                        b.p50_us,
                        b.p90_us,
                        b.p99_us,
                        b.max_us
                    );
                }
            }
            out.push_str("</tbody></table>\n");
        }
        if let Some(bc) = inputs.bench_compare
            && let Some(rows) = bc.get("rows").and_then(Value::as_array)
            && !rows.is_empty()
        {
            out.push_str("<h3>Baseline vs Candidate Benchmark Comparison (<code>gaia.bench-compare</code> v1)</h3>\n");
            out.push_str("<table><thead><tr><th>Board</th><th>Resolution</th><th class=\"num\">Base FPS</th><th class=\"num\">Cand FPS</th><th>FPS Speedup</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th>Status</th></tr></thead><tbody>\n");
            for r in rows {
                let board = r.get("board").and_then(Value::as_str).unwrap_or("-");
                let w = r.get("width").and_then(Value::as_u64).unwrap_or(0);
                let h = r.get("height").and_then(Value::as_u64).unwrap_or(0);
                let fourcc = r.get("fourcc").and_then(Value::as_str);
                let res = match fourcc {
                    Some(f) => format!("{w}x{h} {f}"),
                    None => format!("{w}x{h}"),
                };
                let base_fps = r
                    .pointer("/baseline/fps_x10")
                    .and_then(Value::as_u64)
                    .map(fmt_fps_x10)
                    .unwrap_or_else(|| "-".into());
                let cand = r.get("candidate").or_else(|| r.get("baseline"));
                let cand_fps = cand
                    .and_then(|c| c.get("fps_x10"))
                    .and_then(Value::as_u64)
                    .map(fmt_fps_x10)
                    .unwrap_or_else(|| "-".into());
                let ratio = r.get("fps_ratio").and_then(Value::as_str).unwrap_or("-");
                let avg = opt_u64(cand.and_then(|c| c.get("avg_us")).and_then(Value::as_u64));
                let p50 = opt_u64(cand.and_then(|c| c.get("p50_us")).and_then(Value::as_u64));
                let p90 = opt_u64(cand.and_then(|c| c.get("p90_us")).and_then(Value::as_u64));
                let p99 = opt_u64(cand.and_then(|c| c.get("p99_us")).and_then(Value::as_u64));
                let max = opt_u64(cand.and_then(|c| c.get("max_us")).and_then(Value::as_u64));
                let ok = r.get("passed").and_then(Value::as_bool).unwrap_or(true);
                let (cls, txt) = if ok {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{base_fps}</td><td class=\"num\">{cand_fps}</td><td><code>{}</code></td><td class=\"num\">{avg}</td><td class=\"num\">{p50}</td><td class=\"num\">{p90}</td><td class=\"num\">{p99}</td><td class=\"num\">{max}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                    escape_html(board),
                    escape_html(&res),
                    escape_html(ratio)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if let Some(svg_raw) = inputs.bench_compare_svg
            && let Ok(clean_svg) = sanitize_inline_svg(svg_raw)
        {
            out.push_str("<div class=\"svg-wrap\">\n");
            out.push_str(&clean_svg);
            out.push_str("\n</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 3) Hardware Verification Proof
    if let Some(hw) = inputs.hardware_proof {
        let fmt = hw
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("gaia.hardware-proof");
        let ok = hw_proof_passed(hw);
        let (cls, txt) = if ok {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let dossier_sha = hw
            .get("dossier_sha256")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let zero_anom = hw
            .get("zero_anomalies")
            .or_else(|| hw.pointer("/anomalies/zero_anomalies"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let imgs = hw
            .get("flashed_image_count")
            .and_then(Value::as_u64)
            .or_else(|| {
                hw.get("flashed_images")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            })
            .unwrap_or(0);
        let rows = hw
            .get("bench_row_count")
            .and_then(Value::as_u64)
            .or_else(|| {
                hw.get("bench_rows")
                    .and_then(Value::as_array)
                    .map(|a| a.len() as u64)
            })
            .unwrap_or(0);
        let sig_ok = hw
            .get("signature_verified")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let key_id = hw.get("signing_key_id").and_then(Value::as_str);
        let sig_note = match (sig_ok, key_id) {
            (true, Some(k)) => format!("verified (key <code>{}</code>)", escape_html(k)),
            (true, None) => "verified".into(),
            (false, _) => "unsigned".into(),
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Hardware Verification Proof (<code>{}</code> v1) <span class=\"pill {cls}\">{txt}</span></h2>",
            escape_html(fmt)
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Dossier SHA-256: <code>{}</code> | Flashed Images: {imgs} | Bench Observations: {rows} | Zero Drops/Underruns/Anomalies: <code>{}</code> | Signature: {sig_note}</p>\n</section>",
            escape_html(dossier_sha),
            if zero_anom { "yes" } else { "no" }
        );
    }

    // 4) Continuous Soak Verification (strictly omitting `min`)
    if let Some(soak) = inputs.soak_summary {
        let (scls, stxt) = if soak.passed {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Continuous Soak Verification (<code>gaia.soak-summary</code> v1) <span class=\"pill {scls}\">{stxt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Boards: {} | Lines: {} | Frames: {} | Shortest Soak: {} ms | Max Heartbeat Gap: {} ms | Faults: {} (panics={}, backtraces={}, underruns={}, drops={}, csi={}, seq_gaps={})</p>",
            soak.board_count,
            soak.total_lines,
            soak.total_frames,
            soak.shortest_soak_duration_ms,
            soak.max_heartbeat_gap_ms,
            soak.total_faults,
            soak.faults.panics,
            soak.faults.backtraces,
            soak.faults.underruns,
            soak.faults.drops,
            soak.faults.csi_errors,
            soak.faults.seq_gaps
        );
        out.push_str("<table><thead><tr><th>Board</th><th>Port</th><th>Serial</th><th class=\"num\">Lines</th><th class=\"num\">Soak (ms)</th><th class=\"num\">Max Gap (ms)</th><th class=\"num\">Frames</th><th class=\"num\">FPS</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th class=\"num\">Faults</th><th>Status</th></tr></thead><tbody>\n");
        for b in &soak.boards {
            let (bcls, bst) = if b.passed {
                ("pass", "PASS")
            } else {
                ("fail", "FAIL")
            };
            let fps = b
                .fps_x10
                .map(|x| fmt_fps_x10(u64::from(x)))
                .unwrap_or_else(|| "-".into());
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{fps}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><span class=\"pill {bcls}\">{bst}</span></td></tr>",
                escape_html(&b.board),
                escape_html(b.port.as_deref().unwrap_or("-")),
                escape_html(b.serial.as_deref().unwrap_or("-")),
                b.line_count,
                b.soak_duration_ms,
                b.max_heartbeat_gap_ms,
                b.frame_count,
                opt_u64(b.avg_us),
                opt_u64(b.p50_us),
                opt_u64(b.p90_us),
                opt_u64(b.p99_us),
                opt_u64(b.max_us),
                b.faults.total()
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 5) Per-Target Release Verification Rollup (`gaia.release-verify` v1)
    if !inputs.release_verifies.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>Release Verification Rollup (<code>gaia.release-verify</code> v1)</h2>\n");
        out.push_str("<table><thead><tr><th>Report SHA-256</th><th>Status</th><th class=\"num\">Files</th><th>Signed</th><th>Verified Artifacts</th></tr></thead><tbody>\n");
        for rv in inputs.release_verifies {
            let r = &rv.report;
            let (cls, txt) = if r.verified {
                ("pass", "PASS")
            } else {
                ("fail", "FAIL")
            };
            let mut flags = Vec::new();
            if r.flash_manifest_verified {
                flags.push("flash-manifest");
            }
            if r.ota_manifest_verified {
                flags.push("ota-manifest");
            }
            if r.sbom_verified {
                flags.push("sbom");
            }
            if r.section_map_verified {
                flags.push("section-map");
            }
            if r.clip_manifest_verified {
                flags.push("clip");
            }
            if r.elf_repro_verified {
                flags.push("elf-repro");
            }
            if r.web_bundle_manifest_verified {
                flags.push("web-ui");
            }
            if r.image_inspect_verified {
                flags.push("image-inspect");
            }
            if r.bloat_diff_verified {
                flags.push("bloat-diff");
            }
            if r.symbol_audit_verified {
                flags.push("symbol-audit");
            }
            if r.firmware_sbom_verified {
                flags.push("cdx-sbom");
            }
            if r.memory_budget_verified {
                flags.push("mem-budget");
            }
            if r.stack_budget_verified {
                flags.push("stack-budget");
            }
            if r.elf_strings_audit_verified {
                flags.push("strings-audit");
            }
            let flags_txt = if flags.is_empty() {
                "core release".into()
            } else {
                flags.join(", ")
            };
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><span class=\"pill {cls}\">{txt}</span></td><td class=\"num\">{}</td><td>{}</td><td><code>{}</code></td></tr>",
                escape_html(short_sha(&rv.artifact_sha256)),
                r.file_count,
                if r.signature_verified { "yes" } else { "no" },
                escape_html(&flags_txt)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 6) Per-Target Hot-Path Symbol Audit Rollup (`gaia.symbol-audit` v1)
    if !inputs.symbol_audits.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>Hot-Path Symbol Audit Rollup (<code>gaia.symbol-audit</code> v1)</h2>\n");
        out.push_str("<table><thead><tr><th>ELF SHA-256</th><th>Arch</th><th>Profiles</th><th class=\"num\">Scanned</th><th class=\"num\">Offending</th><th class=\"num\">Offending (B)</th><th class=\"num\">Allowlisted</th><th>Status</th></tr></thead><tbody>\n");
        for sa in inputs.symbol_audits {
            let v = &sa.value;
            let elf_sha = v
                .get("elf_sha256")
                .and_then(Value::as_str)
                .map(short_sha)
                .unwrap_or("-");
            let arch = v.get("arch").and_then(Value::as_str).unwrap_or("-");
            let profiles = v
                .get("profiles")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "custom".into());
            let scanned = v
                .get("total_symbols_scanned")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let off = v
                .get("offending_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let off_b = v
                .get("offending_bytes")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let allow = v
                .get("allowlisted_count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let ok = v.get("passed").and_then(Value::as_bool).unwrap_or(false);
            let (cls, txt) = if ok {
                ("pass", "PASS")
            } else {
                ("fail", "FAIL")
            };
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code></td><td class=\"num\">{scanned}</td><td class=\"num\">{off}</td><td class=\"num\">{off_b}</td><td class=\"num\">{allow}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                escape_html(elf_sha),
                escape_html(arch),
                escape_html(&profiles)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 7) Per-Target ELF Symbol Bloat Diff & Inline Waterfall SVGs (`gaia.bloat-diff` v1)
    if !inputs.bloat_diffs.is_empty() || !inputs.bloat_diff_svgs.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>ELF Symbol Bloat Diff &amp; Waterfalls (<code>gaia.bloat-diff</code> v1)</h2>\n");
        if !inputs.bloat_diffs.is_empty() {
            out.push_str("<table><thead><tr><th>Arch</th><th>Base -&gt; Cand SHA-256</th><th class=\"num\">Flash Delta (B)</th><th class=\"num\">RAM Delta (B)</th><th class=\"num\">.text</th><th class=\"num\">.rodata</th><th class=\"num\">.data</th><th class=\"num\">.bss</th><th>Symbols (+/~/v/-)</th><th>Status</th></tr></thead><tbody>\n");
            for bd in inputs.bloat_diffs {
                let v = &bd.value;
                let arch = v.get("arch").and_then(Value::as_str).unwrap_or("-");
                let bsha = v
                    .get("baseline_sha256")
                    .and_then(Value::as_str)
                    .map(short_sha)
                    .unwrap_or("-");
                let csha = v
                    .get("candidate_sha256")
                    .and_then(Value::as_str)
                    .map(short_sha)
                    .unwrap_or("-");
                let fd = v.get("flash_delta").and_then(Value::as_i64).unwrap_or(0);
                let rd = v.get("ram_delta").and_then(Value::as_i64).unwrap_or(0);
                let td = v.get("text_delta").and_then(Value::as_i64).unwrap_or(0);
                let rod = v.get("rodata_delta").and_then(Value::as_i64).unwrap_or(0);
                let dad = v.get("data_delta").and_then(Value::as_i64).unwrap_or(0);
                let bsd = v.get("bss_delta").and_then(Value::as_i64).unwrap_or(0);
                let added = v.get("added_count").and_then(Value::as_u64).unwrap_or(0);
                let grown = v.get("grown_count").and_then(Value::as_u64).unwrap_or(0);
                let shrunk = v.get("shrunk_count").and_then(Value::as_u64).unwrap_or(0);
                let removed = v.get("removed_count").and_then(Value::as_u64).unwrap_or(0);
                let ok = v.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (cls, txt) = if ok {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td>{}</td><td><code>{}</code> -&gt; <code>{}</code></td><td class=\"num\">{fd:+}</td><td class=\"num\">{rd:+}</td><td class=\"num\">{td:+}</td><td class=\"num\">{rod:+}</td><td class=\"num\">{dad:+}</td><td class=\"num\">{bsd:+}</td><td>+{added} / {grown} / {shrunk} / -{removed}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                    escape_html(arch),
                    escape_html(bsha),
                    escape_html(csha)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if !inputs.bloat_diff_svgs.is_empty() {
            out.push_str("<div class=\"svg-grid\">\n");
            for svg in inputs.bloat_diff_svgs {
                if let Ok(clean) = sanitize_inline_svg(svg) {
                    out.push_str("<div class=\"svg-wrap\">\n");
                    out.push_str(&clean);
                    out.push_str("\n</div>\n");
                }
            }
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 8) Per-Target Flash Partition Utilization & Visual Maps (`gaia.image-inspect` v1)
    if !inputs.image_inspects.is_empty() || !inputs.image_inspect_svgs.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>Flash Partition Utilization &amp; Visual Maps (<code>gaia.image-inspect</code> v1)</h2>\n");
        if !inputs.image_inspects.is_empty() {
            out.push_str("<table><thead><tr><th>Report SHA-256</th><th class=\"num\">Chip ID</th><th>Bootloader</th><th>PT MD5</th><th class=\"num\">Populated</th><th class=\"num\">Used (B)</th><th class=\"num\">Allocated (B)</th><th class=\"num\">Free (B)</th></tr></thead><tbody>\n");
            for insp in inputs.image_inspects {
                let v = &insp.value;
                let chip = v
                    .get("bootloader_chip_id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let boot_off = v
                    .get("bootloader_offset_hex")
                    .and_then(Value::as_str)
                    .unwrap_or("0x0");
                let boot_sz = v
                    .get("bootloader_size_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let md5_ok = v
                    .get("partition_table_md5_verified")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let pop = v
                    .get("populated_partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let total = v
                    .get("partition_count")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let used = v
                    .get("total_used_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let alloc = v
                    .get("total_partition_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let free = v
                    .get("total_free_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td class=\"num\">{chip}</td><td><code>{}</code> ({boot_sz} B)</td><td><code>{}</code></td><td class=\"num\">{pop}/{total}</td><td class=\"num\">{used}</td><td class=\"num\">{alloc}</td><td class=\"num\">{free}</td></tr>",
                    escape_html(short_sha(&insp.artifact_sha256)),
                    escape_html(boot_off),
                    if md5_ok { "verified" } else { "absent" }
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if !inputs.image_inspect_svgs.is_empty() {
            out.push_str("<div class=\"svg-grid\">\n");
            for svg in inputs.image_inspect_svgs {
                if let Ok(clean) = sanitize_inline_svg(svg) {
                    out.push_str("<div class=\"svg-wrap\">\n");
                    out.push_str(&clean);
                    out.push_str("\n</div>\n");
                }
            }
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 8b) Per-Target ELF Memory Region Headroom (`gaia.memory-budget` v1 + `memory-budget.svg`)
    if !inputs.memory_budgets.is_empty() || !inputs.memory_budget_svgs.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>ELF Memory Region Headroom Rollup (<code>gaia.memory-budget</code> v1)</h2>\n");
        if !inputs.memory_budgets.is_empty() {
            out.push_str("<table><thead><tr><th>ELF SHA-256</th><th>Arch</th><th class=\"num\">Regions</th><th class=\"num\">Pass / Warn / Fail</th><th class=\"num\">Total Used (B)</th><th class=\"num\">Total Limit (B)</th><th class=\"num\">Total Headroom (B)</th><th>Status</th></tr></thead><tbody>\n");
            for mb in inputs.memory_budgets {
                let v = &mb.value;
                let elf_sha = v
                    .get("elf_sha256")
                    .and_then(Value::as_str)
                    .map(short_sha)
                    .unwrap_or("-");
                let arch = v.get("arch").and_then(Value::as_str).unwrap_or("-");
                let regs = v.get("region_count").and_then(Value::as_u64).unwrap_or(0);
                let pc = v.get("pass_count").and_then(Value::as_u64).unwrap_or(0);
                let wc = v.get("warn_count").and_then(Value::as_u64).unwrap_or(0);
                let fc = v.get("fail_count").and_then(Value::as_u64).unwrap_or(0);
                let used = v
                    .get("total_used_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let lim = v
                    .get("total_limit_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let head = v
                    .get("total_headroom_bytes")
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let ok = v.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let (cls, txt) = if ok {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td>{}</td><td class=\"num\">{regs}</td><td class=\"num\">{pc} / {wc} / {fc}</td><td class=\"num\">{used}</td><td class=\"num\">{lim}</td><td class=\"num\">{head:+}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                    escape_html(elf_sha),
                    escape_html(arch)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if !inputs.memory_budget_svgs.is_empty() {
            out.push_str("<div class=\"svg-grid\">\n");
            for svg in inputs.memory_budget_svgs {
                if let Ok(clean) = sanitize_inline_svg(svg) {
                    out.push_str("<div class=\"svg-wrap\">\n");
                    out.push_str(&clean);
                    out.push_str("\n</div>\n");
                }
            }
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 8b2) Per-Target ELF Stack Frame Budget Rollup (`gaia.stack-budget` v1 + `stack-budget.svg`)
    if !inputs.stack_budgets.is_empty() || !inputs.stack_budget_svgs.is_empty() {
        out.push_str("<section class=\"card\">\n<h2>ELF Stack Frame Budget Rollup (<code>gaia.stack-budget</code> v1)</h2>\n");
        if !inputs.stack_budgets.is_empty() {
            out.push_str("<table><thead><tr><th>ELF SHA-256</th><th>Arch</th><th class=\"num\">Functions</th><th>Heaviest Function</th><th class=\"num\">Max Frame (B)</th><th class=\"num\">Cap (B)</th><th class=\"num\">Exceeded</th><th>Status</th></tr></thead><tbody>\n");
            for sb in inputs.stack_budgets {
                let v = &sb.value;
                let elf_sha = v
                    .get("elf_sha256")
                    .and_then(Value::as_str)
                    .map(short_sha)
                    .unwrap_or("-");
                let arch = v.get("arch").and_then(Value::as_str).unwrap_or("-");
                let funcs = v
                    .get("total_functions")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let heaviest = v
                    .get("heaviest_function")
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                let max_b = v
                    .get("max_stack_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cap_b = v
                    .get("max_function_stack_bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let cap_txt = if cap_b > 0 {
                    cap_b.to_string()
                } else {
                    "-".into()
                };
                let exc = v.get("exceeded_count").and_then(Value::as_u64).unwrap_or(0);
                let ok = v.get("passed").and_then(Value::as_bool).unwrap_or(false);
                let present = v
                    .get("section_present")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let (cls, txt) = if !present {
                    (if ok { "warn" } else { "fail" }, "MISSING")
                } else if ok {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td>{}</td><td class=\"num\">{funcs}</td><td><code>{}</code></td><td class=\"num\">{max_b}</td><td class=\"num\">{cap_txt}</td><td class=\"num\">{exc}</td><td><span class=\"pill {cls}\">{txt}</span></td></tr>",
                    escape_html(elf_sha),
                    escape_html(arch),
                    escape_html(heaviest)
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if !inputs.stack_budget_svgs.is_empty() {
            out.push_str("<div class=\"svg-grid\">\n");
            for svg in inputs.stack_budget_svgs {
                if let Ok(clean) = sanitize_inline_svg(svg) {
                    out.push_str("<div class=\"svg-wrap\">\n");
                    out.push_str(&clean);
                    out.push_str("\n</div>\n");
                }
            }
            out.push_str("</div>\n");
        }
        out.push_str("</section>\n");
    }

    // 8c) Release Changelog (`gaia.changelog` v1)
    if let Some(cl) = inputs.changelog {
        let (cls, txt) = if cl.gates.overall_passed {
            ("pass", "PASS")
        } else {
            ("fail", "FAIL")
        };
        let tag = cl
            .release_tag
            .as_deref()
            .map(|t| format!(" <code>{}</code>", escape_html(t)))
            .unwrap_or_default();
        let _ = writeln!(
            out,
            "<section class=\"card\">\n<h2>Release Changelog (<code>gaia.changelog</code> v1){tag} <span class=\"pill {cls}\">{txt}</span></h2>"
        );
        let _ = writeln!(
            out,
            "<p class=\"note\">Targets: {} -&gt; {} | Total Flash Delta: <code>{:+} B</code> | Total RAM Delta: <code>{:+} B</code> | Packed Image Delta: <code>{:+} B</code></p>",
            cl.baseline_target_count,
            cl.candidate_target_count,
            cl.total_flash_delta,
            cl.total_ram_delta,
            cl.total_image_delta
        );
        if !cl.targets.is_empty() {
            out.push_str("<table><thead><tr><th>Target</th><th>Status</th><th>Chip</th><th class=\"num\">Flash (B)</th><th class=\"num\">Flash Delta</th><th class=\"num\">RAM (B)</th><th class=\"num\">RAM Delta</th><th class=\"num\">Image Delta</th></tr></thead><tbody>\n");
            for t in &cl.targets {
                let tcls = match t.kind {
                    crate::changelog::ChangelogTargetChangeKind::Added => "info",
                    crate::changelog::ChangelogTargetChangeKind::Removed => "warn",
                    crate::changelog::ChangelogTargetChangeKind::Changed => "info",
                    crate::changelog::ChangelogTargetChangeKind::Unchanged => "pass",
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><span class=\"pill {tcls}\">{}</span></td><td>{}</td><td class=\"num\">{}</td><td class=\"num\">{:+}</td><td class=\"num\">{}</td><td class=\"num\">{:+}</td><td class=\"num\">{:+}</td></tr>",
                    escape_html(&t.name),
                    t.kind.badge(),
                    escape_html(t.chip.as_deref().unwrap_or("-")),
                    t.candidate_flash_bytes,
                    t.flash_delta,
                    t.candidate_ram_bytes,
                    t.ram_delta,
                    t.image_delta
                );
            }
            out.push_str("</tbody></table>\n");
        }
        if let Some(sb) = &cl.sbom {
            let _ = writeln!(
                out,
                "<h3>Dependency Changes (CycloneDX SBOM: {} -&gt; {} components)</h3>",
                sb.baseline_component_count, sb.candidate_component_count
            );
            if !sb.changes.is_empty() {
                out.push_str("<table><thead><tr><th>Change</th><th>Crate</th><th>Origin</th><th>Baseline</th><th>Candidate</th></tr></thead><tbody>\n");
                for c in &sb.changes {
                    let ccls = match c.change.as_str() {
                        "added" => "info",
                        "upgraded" => "pass",
                        "downgraded" | "removed" => "warn",
                        _ => "info",
                    };
                    let _ = writeln!(
                        out,
                        "<tr><td><span class=\"pill {ccls}\">{}</span></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
                        escape_html(&c.change.to_ascii_uppercase()),
                        escape_html(&c.name),
                        escape_html(&c.origin),
                        escape_html(c.baseline_version.as_deref().unwrap_or("-")),
                        escape_html(c.candidate_version.as_deref().unwrap_or("-"))
                    );
                }
                out.push_str("</tbody></table>\n");
            }
        }
        if !cl.benchmarks.is_empty() {
            out.push_str("<h3>Benchmark Deltas (AVG / P50 / P90 / P99 / MAX)</h3>\n");
            out.push_str("<table><thead><tr><th>Board</th><th>Resolution</th><th>FPS (Base -&gt; Cand)</th><th>Speedup</th><th class=\"num\">AVG (us)</th><th class=\"num\">P50 (us)</th><th class=\"num\">P90 (us)</th><th class=\"num\">P99 (us)</th><th class=\"num\">MAX (us)</th><th>Status</th></tr></thead><tbody>\n");
            for b in &cl.benchmarks {
                let res = match &b.fourcc {
                    Some(f) => format!("{}x{} {f}", b.width, b.height),
                    None => format!("{}x{}", b.width, b.height),
                };
                let fps_txt = match b.baseline_fps_x10 {
                    Some(bf) => format!(
                        "{} -&gt; {}",
                        fmt_fps_x10(u64::from(bf)),
                        fmt_fps_x10(u64::from(b.candidate_fps_x10))
                    ),
                    None => fmt_fps_x10(u64::from(b.candidate_fps_x10)),
                };
                let (bcls, btxt) = if b.passed {
                    ("pass", "PASS")
                } else {
                    ("fail", "FAIL")
                };
                let _ = writeln!(
                    out,
                    "<tr><td><code>{}</code></td><td><code>{}</code></td><td>{fps_txt}</td><td><code>{}</code></td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td class=\"num\">{}</td><td><span class=\"pill {bcls}\">{btxt}</span></td></tr>",
                    escape_html(&b.board),
                    escape_html(&res),
                    escape_html(b.fps_ratio.as_deref().unwrap_or("-")),
                    b.avg_us,
                    b.p50_us,
                    b.p90_us,
                    b.p99_us,
                    b.max_us
                );
            }
            out.push_str("</tbody></table>\n");
        }
        out.push_str("</section>\n");
    }

    // 9) Fleet Policy Scorecard (`gaia.fleet-policy` v1)
    if let Some(pol) = inputs.policy {
        out.push_str("<section class=\"card\">\n<h2>Fleet Policy Scorecard (<code>gaia.fleet-policy</code> v1)</h2>\n");
        out.push_str("<table><thead><tr><th>Gate Format</th><th>Status</th><th>Artifact SHA-256</th><th>Detail</th></tr></thead><tbody>\n");
        for g in &pol.gates {
            let (cls, txt) = match g.status {
                crate::fleet_policy::PolicyGateStatus::Pass => ("pass", "PASS"),
                crate::fleet_policy::PolicyGateStatus::Fail => ("fail", "FAIL"),
                crate::fleet_policy::PolicyGateStatus::Missing => ("warn", "MISSING"),
            };
            let sha = g.artifact_sha256.as_deref().map(short_sha).unwrap_or("-");
            let _ = writeln!(
                out,
                "<tr><td><code>{}</code></td><td><span class=\"pill {cls}\">{txt}</span></td><td><code>{}</code></td><td>{}</td></tr>",
                escape_html(&g.format),
                escape_html(sha),
                escape_html(&g.detail)
            );
        }
        out.push_str("</tbody></table>\n</section>\n");
    }

    // 10) Canonical SHA-256 Provenance Table (`SHA256SUMS` + Target & Dossier Inputs)
    out.push_str(
        "<section class=\"card\">\n<h2>SHA-256 Provenance (<code>SHA256SUMS</code> &amp; Target Digests)</h2>\n",
    );
    out.push_str(
        "<table><thead><tr><th>Entry</th><th>Role</th><th>SHA-256</th></tr></thead><tbody>\n",
    );
    for p in &prov_rows {
        let _ = writeln!(
            out,
            "<tr><td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            escape_html(&p.entry),
            escape_html(&p.role),
            escape_html(&p.sha256)
        );
    }
    out.push_str("</tbody></table>\n</section>\n");

    out.push_str("<footer>Generated deterministically by <code>gaia.report.fleet-html</code> — zero external assets, zero scripts, zero timestamps, zero host paths.</footer>\n");
    out.push_str("</div>\n</body>\n</html>\n");
    out
}

fn collect_sorted_refs(
    label: &str,
    items: &[Artifact],
    fail: &impl Fn(String) -> StepError,
) -> Result<Vec<ObjectRef>, StepError> {
    let mut out = Vec::with_capacity(items.len());
    for (idx, art) in items.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("`{label}[{idx}]` artifact is not in the store")))?;
        out.push(obj);
    }
    out.sort_by_key(|o| o.digest);
    out.dedup_by_key(|o| o.digest);
    Ok(out)
}

fn read_json_with_schema(
    store: &Store,
    obj: &ObjectRef,
    label: &str,
    expected_formats: &[&str],
    expected_version: u64,
    fail: &impl Fn(String) -> StepError,
) -> Result<Value, StepError> {
    let raw = std::fs::read(store.path(obj)).map_err(|e| fail(format!("reading {label}: {e}")))?;
    let parsed: Value =
        serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing {label}: {e}")))?;
    let fmt = parsed.get("format").and_then(Value::as_str);
    let ver = parsed.get("version").and_then(Value::as_u64);
    if !fmt.is_some_and(|f| expected_formats.contains(&f)) || ver != Some(expected_version) {
        return Err(fail(format!(
            "{label} has format {:?} version {:?}, expected one of {:?} v{expected_version}",
            fmt, ver, expected_formats
        )));
    }
    Ok(parsed)
}

/// Rust helper for [`report_fleet_html`] taking slices instead of `FanIn`.
pub fn build_fleet_html(
    store: &str,
    fleet_matrix: &Artifact,
    extras: &FleetHtmlArtifacts<'_>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let mat_obj = fleet_matrix
        .object
        .object_ref()
        .ok_or_else(|| fail("`fleet_matrix` artifact is not in the store".into()))?;
    let opt_obj = |label: &str, art: Option<&Artifact>| -> Result<Option<ObjectRef>, StepError> {
        match art {
            Some(a) => Ok(Some(a.object.object_ref().ok_or_else(|| {
                fail(format!("`{label}` artifact is not in the store"))
            })?)),
            None => Ok(None),
        }
    };

    let pol_obj = opt_obj("policy_report", extras.policy_report)?;
    let hw_obj = opt_obj("hardware_proof", extras.hardware_proof)?;
    let bc_obj = opt_obj("bench_compare", extras.bench_compare)?;
    let bc_svg_obj = opt_obj("bench_compare_svg", extras.bench_compare_svg)?;
    let soak_obj = opt_obj("soak_summary", extras.soak_summary)?;
    let cl_obj = opt_obj("changelog", extras.changelog)?;
    let sums_obj = opt_obj("sha256sums", extras.sha256sums)?;

    let rv_objs = collect_sorted_refs("release_verifies", extras.release_verifies, &fail)?;
    let sa_objs = collect_sorted_refs("symbol_audits", extras.symbol_audits, &fail)?;
    let bd_objs = collect_sorted_refs("bloat_diffs", extras.bloat_diffs, &fail)?;
    let bd_svg_objs = collect_sorted_refs("bloat_diff_svgs", extras.bloat_diff_svgs, &fail)?;
    let insp_objs = collect_sorted_refs("image_inspects", extras.image_inspects, &fail)?;
    let insp_svg_objs =
        collect_sorted_refs("image_inspect_svgs", extras.image_inspect_svgs, &fail)?;
    let mb_objs = collect_sorted_refs("memory_budgets", extras.memory_budgets, &fail)?;
    let mb_svg_objs = collect_sorted_refs("memory_budget_svgs", extras.memory_budget_svgs, &fail)?;
    let sb_objs = collect_sorted_refs("stack_budgets", extras.stack_budgets, &fail)?;
    let sb_svg_objs = collect_sorted_refs("stack_budget_svgs", extras.stack_budget_svgs, &fail)?;
    let target_objs = collect_sorted_refs("target_reports", extras.target_reports, &fail)?;

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION).input("fleet_matrix", mat_obj.digest);
    if let Some(o) = pol_obj {
        key = key.input("policy_report", o.digest);
    }
    if let Some(o) = hw_obj {
        key = key.input("hardware_proof", o.digest);
    }
    if let Some(o) = bc_obj {
        key = key.input("bench_compare", o.digest);
    }
    if let Some(o) = bc_svg_obj {
        key = key.input("bench_compare_svg", o.digest);
    }
    if let Some(o) = soak_obj {
        key = key.input("soak_summary", o.digest);
    }
    if let Some(o) = cl_obj {
        key = key.input("changelog", o.digest);
    }
    if let Some(o) = sums_obj {
        key = key.input("sha256sums", o.digest);
    }
    for (i, o) in rv_objs.iter().enumerate() {
        key = key.input(&format!("release_verify:{i}"), o.digest);
    }
    for (i, o) in sa_objs.iter().enumerate() {
        key = key.input(&format!("symbol_audit:{i}"), o.digest);
    }
    for (i, o) in bd_objs.iter().enumerate() {
        key = key.input(&format!("bloat_diff:{i}"), o.digest);
    }
    for (i, o) in bd_svg_objs.iter().enumerate() {
        key = key.input(&format!("bloat_diff_svg:{i}"), o.digest);
    }
    for (i, o) in insp_objs.iter().enumerate() {
        key = key.input(&format!("image_inspect:{i}"), o.digest);
    }
    for (i, o) in insp_svg_objs.iter().enumerate() {
        key = key.input(&format!("image_inspect_svg:{i}"), o.digest);
    }
    for (i, o) in mb_objs.iter().enumerate() {
        key = key.input(&format!("memory_budget:{i}"), o.digest);
    }
    for (i, o) in mb_svg_objs.iter().enumerate() {
        key = key.input(&format!("memory_budget_svg:{i}"), o.digest);
    }
    for (i, o) in sb_objs.iter().enumerate() {
        key = key.input(&format!("stack_budget:{i}"), o.digest);
    }
    for (i, o) in sb_svg_objs.iter().enumerate() {
        key = key.input(&format!("stack_budget_svg:{i}"), o.digest);
    }
    for (i, o) in target_objs.iter().enumerate() {
        key = key.input(&format!("target_report:{i}"), o.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("html", Path::new(HTML_FILE))],
        |work| {
            let mut provenance = Vec::new();
            provenance.push(FleetProvenanceEntry {
                entry: "fleet-matrix.json".into(),
                role: "input:fleet-matrix".into(),
                sha256: mat_obj.digest.hex(),
            });

            let mat_file = resolve_artifact_file(&store.path(&mat_obj)).map_err(fail)?;
            let mat_raw = std::fs::read(&mat_file)
                .map_err(|e| fail(format!("reading fleet_matrix: {e}")))?;
            let matrix: FleetMatrixReport = serde_json::from_slice(&mat_raw)
                .map_err(|e| fail(format!("parsing fleet_matrix: {e}")))?;
            if matrix.format != FLEET_MATRIX_FORMAT || matrix.version != FLEET_MATRIX_VERSION {
                return Err(fail(format!(
                    "fleet_matrix has format `{}` version {}, expected `{FLEET_MATRIX_FORMAT}` version {FLEET_MATRIX_VERSION}",
                    matrix.format, matrix.version
                )));
            }

            let policy: Option<FleetPolicyReport> = match pol_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "policy-report.json".into(),
                        role: "input:fleet-policy".into(),
                        sha256: o.digest.hex(),
                    });
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading policy_report: {e}")))?;
                    let parsed: FleetPolicyReport = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing policy_report: {e}")))?;
                    if parsed.format != FLEET_POLICY_FORMAT
                        || parsed.version != FLEET_POLICY_VERSION
                    {
                        return Err(fail(format!(
                            "policy_report has format `{}` version {}, expected `{FLEET_POLICY_FORMAT}` version {FLEET_POLICY_VERSION}",
                            parsed.format, parsed.version
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let hardware_proof: Option<Value> = match hw_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "hardware-proof.json".into(),
                        role: "input:hardware-proof".into(),
                        sha256: o.digest.hex(),
                    });
                    Some(read_json_with_schema(
                        &store,
                        &o,
                        "hardware_proof",
                        &["gaia.hardware-proof", "gaia.hardware-proof-verify"],
                        1,
                        &fail,
                    )?)
                }
                None => None,
            };

            let bench_compare: Option<Value> = match bc_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "bench-compare.json".into(),
                        role: "input:bench-compare".into(),
                        sha256: o.digest.hex(),
                    });
                    Some(read_json_with_schema(
                        &store,
                        &o,
                        "bench_compare",
                        &["gaia.bench-compare"],
                        1,
                        &fail,
                    )?)
                }
                None => None,
            };

            let bench_compare_svg: Option<String> = match bc_svg_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "bench-compare.svg".into(),
                        role: "input:bench-compare-svg".into(),
                        sha256: o.digest.hex(),
                    });
                    let raw = std::fs::read_to_string(store.path(&o))
                        .map_err(|e| fail(format!("reading bench_compare_svg: {e}")))?;
                    Some(sanitize_inline_svg(&raw).map_err(fail)?)
                }
                None => None,
            };

            let soak_summary: Option<SoakSummaryReport> = match soak_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "soak-summary.json".into(),
                        role: "input:soak-summary".into(),
                        sha256: o.digest.hex(),
                    });
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading soak_summary: {e}")))?;
                    let parsed: SoakSummaryReport = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing soak_summary: {e}")))?;
                    if parsed.format != SOAK_SUMMARY_FORMAT
                        || parsed.version != SOAK_SUMMARY_VERSION
                    {
                        return Err(fail(format!(
                            "soak_summary has format `{}` version {}, expected `{SOAK_SUMMARY_FORMAT}` version {SOAK_SUMMARY_VERSION}",
                            parsed.format, parsed.version
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let mut changelog: Option<ChangelogReport> = match cl_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "release-notes.json".into(),
                        role: "input:changelog".into(),
                        sha256: o.digest.hex(),
                    });
                    let raw = std::fs::read(store.path(&o))
                        .map_err(|e| fail(format!("reading changelog: {e}")))?;
                    let parsed: ChangelogReport = serde_json::from_slice(&raw)
                        .map_err(|e| fail(format!("parsing changelog: {e}")))?;
                    if parsed.format != CHANGELOG_FORMAT || parsed.version != CHANGELOG_VERSION {
                        return Err(fail(format!(
                            "changelog has format `{}` version {}, expected `{CHANGELOG_FORMAT}` version {CHANGELOG_VERSION}",
                            parsed.format, parsed.version
                        )));
                    }
                    Some(parsed)
                }
                None => None,
            };

            let sha256sums: Option<BTreeMap<String, String>> = match sums_obj {
                Some(o) => {
                    provenance.push(FleetProvenanceEntry {
                        entry: "SHA256SUMS".into(),
                        role: "input:sha256sums".into(),
                        sha256: o.digest.hex(),
                    });
                    let raw = std::fs::read_to_string(store.path(&o))
                        .map_err(|e| fail(format!("reading sha256sums: {e}")))?;
                    Some(parse_sha256sums(&raw).map_err(fail)?)
                }
                None => None,
            };

            let mut release_verifies = Vec::with_capacity(rv_objs.len());
            for (idx, o) in rv_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("release-verify[{idx}].json"),
                    role: "input:release-verify".into(),
                    sha256: hex.clone(),
                });
                let raw = std::fs::read(store.path(o))
                    .map_err(|e| fail(format!("reading release_verifies[{idx}]: {e}")))?;
                let parsed: ReleaseVerifyReport = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing release_verifies[{idx}]: {e}")))?;
                if parsed.format != RELEASE_VERIFY_FORMAT
                    || parsed.version != RELEASE_VERIFY_VERSION
                {
                    return Err(fail(format!(
                        "release_verifies[{idx}] has format `{}` version {}, expected `{RELEASE_VERIFY_FORMAT}` version {RELEASE_VERIFY_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                release_verifies.push(DigestedReleaseVerify {
                    artifact_sha256: hex,
                    report: parsed,
                });
            }

            let mut symbol_audits = Vec::with_capacity(sa_objs.len());
            for (idx, o) in sa_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("symbol-audit[{idx}].json"),
                    role: "input:symbol-audit".into(),
                    sha256: hex.clone(),
                });
                let value = read_json_with_schema(
                    &store,
                    o,
                    &format!("symbol_audits[{idx}]"),
                    &["gaia.symbol-audit"],
                    1,
                    &fail,
                )?;
                symbol_audits.push(DigestedJsonSummary {
                    artifact_sha256: hex,
                    value,
                });
            }

            let mut bloat_diffs = Vec::with_capacity(bd_objs.len());
            for (idx, o) in bd_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("bloat-diff[{idx}].json"),
                    role: "input:bloat-diff".into(),
                    sha256: hex.clone(),
                });
                let value = read_json_with_schema(
                    &store,
                    o,
                    &format!("bloat_diffs[{idx}]"),
                    &["gaia.bloat-diff"],
                    1,
                    &fail,
                )?;
                bloat_diffs.push(DigestedJsonSummary {
                    artifact_sha256: hex,
                    value,
                });
            }

            let mut bloat_diff_svgs = Vec::with_capacity(bd_svg_objs.len());
            for (idx, o) in bd_svg_objs.iter().enumerate() {
                provenance.push(FleetProvenanceEntry {
                    entry: format!("bloat-diff[{idx}].svg"),
                    role: "input:bloat-diff-svg".into(),
                    sha256: o.digest.hex(),
                });
                let raw = std::fs::read_to_string(store.path(o))
                    .map_err(|e| fail(format!("reading bloat_diff_svgs[{idx}]: {e}")))?;
                bloat_diff_svgs.push(sanitize_inline_svg(&raw).map_err(fail)?);
            }

            let mut image_inspects = Vec::with_capacity(insp_objs.len());
            for (idx, o) in insp_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("image-inspect[{idx}].json"),
                    role: "input:image-inspect".into(),
                    sha256: hex.clone(),
                });
                let value = read_json_with_schema(
                    &store,
                    o,
                    &format!("image_inspects[{idx}]"),
                    &["gaia.image-inspect"],
                    1,
                    &fail,
                )?;
                image_inspects.push(DigestedJsonSummary {
                    artifact_sha256: hex,
                    value,
                });
            }

            let mut image_inspect_svgs = Vec::with_capacity(insp_svg_objs.len());
            for (idx, o) in insp_svg_objs.iter().enumerate() {
                provenance.push(FleetProvenanceEntry {
                    entry: format!("image-inspect[{idx}].svg"),
                    role: "input:image-inspect-svg".into(),
                    sha256: o.digest.hex(),
                });
                let raw = std::fs::read_to_string(store.path(o))
                    .map_err(|e| fail(format!("reading image_inspect_svgs[{idx}]: {e}")))?;
                image_inspect_svgs.push(sanitize_inline_svg(&raw).map_err(fail)?);
            }

            let mut memory_budgets = Vec::with_capacity(mb_objs.len());
            for (idx, o) in mb_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("memory-budget[{idx}].json"),
                    role: "input:memory-budget".into(),
                    sha256: hex.clone(),
                });
                let value = read_json_with_schema(
                    &store,
                    o,
                    &format!("memory_budgets[{idx}]"),
                    &["gaia.memory-budget"],
                    1,
                    &fail,
                )?;
                memory_budgets.push(DigestedJsonSummary {
                    artifact_sha256: hex,
                    value,
                });
            }

            let mut memory_budget_svgs = Vec::with_capacity(mb_svg_objs.len());
            for (idx, o) in mb_svg_objs.iter().enumerate() {
                provenance.push(FleetProvenanceEntry {
                    entry: format!("memory-budget[{idx}].svg"),
                    role: "input:memory-budget-svg".into(),
                    sha256: o.digest.hex(),
                });
                let raw = std::fs::read_to_string(store.path(o))
                    .map_err(|e| fail(format!("reading memory_budget_svgs[{idx}]: {e}")))?;
                memory_budget_svgs.push(sanitize_inline_svg(&raw).map_err(fail)?);
            }

            let mut stack_budgets = Vec::with_capacity(sb_objs.len());
            for (idx, o) in sb_objs.iter().enumerate() {
                let hex = o.digest.hex();
                provenance.push(FleetProvenanceEntry {
                    entry: format!("stack-budget[{idx}].json"),
                    role: "input:stack-budget".into(),
                    sha256: hex.clone(),
                });
                let value = read_json_with_schema(
                    &store,
                    o,
                    &format!("stack_budgets[{idx}]"),
                    &["gaia.stack-budget"],
                    1,
                    &fail,
                )?;
                stack_budgets.push(DigestedJsonSummary {
                    artifact_sha256: hex,
                    value,
                });
            }

            let mut stack_budget_svgs = Vec::with_capacity(sb_svg_objs.len());
            for (idx, o) in sb_svg_objs.iter().enumerate() {
                provenance.push(FleetProvenanceEntry {
                    entry: format!("stack-budget[{idx}].svg"),
                    role: "input:stack-budget-svg".into(),
                    sha256: o.digest.hex(),
                });
                let raw = std::fs::read_to_string(store.path(o))
                    .map_err(|e| fail(format!("reading stack_budget_svgs[{idx}]: {e}")))?;
                stack_budget_svgs.push(sanitize_inline_svg(&raw).map_err(fail)?);
            }

            // Auto-dispatch unified per-target fan-in artifacts (already sorted by digest).
            for (idx, o) in target_objs.iter().enumerate() {
                let hex = o.digest.hex();
                let raw = std::fs::read(store.path(o))
                    .map_err(|e| fail(format!("reading target_reports[{idx}]: {e}")))?;
                if let Ok(text) = std::str::from_utf8(&raw)
                    && text.trim_start().starts_with("<svg")
                {
                    let clean = sanitize_inline_svg(text).map_err(fail)?;
                    let lower = clean.to_ascii_lowercase();
                    if lower.contains("waterfall") || lower.contains("bloat") {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].bloat-diff.svg"),
                            role: "input:bloat-diff-svg".into(),
                            sha256: hex,
                        });
                        bloat_diff_svgs.push(clean);
                    } else if lower.contains("memory region headroom")
                        || lower.contains("memory-budget")
                    {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].memory-budget.svg"),
                            role: "input:memory-budget-svg".into(),
                            sha256: hex,
                        });
                        memory_budget_svgs.push(clean);
                    } else if lower.contains("stack frame budget")
                        || lower.contains("stack-budget")
                    {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].stack-budget.svg"),
                            role: "input:stack-budget-svg".into(),
                            sha256: hex,
                        });
                        stack_budget_svgs.push(clean);
                    } else {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].image-inspect.svg"),
                            role: "input:image-inspect-svg".into(),
                            sha256: hex,
                        });
                        image_inspect_svgs.push(clean);
                    }
                    continue;
                }
                let val: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing target_reports[{idx}]: {e}")))?;
                let fmt = val.get("format").and_then(Value::as_str).unwrap_or("");
                let ver = val.get("version").and_then(Value::as_u64);
                match (fmt, ver) {
                    (RELEASE_VERIFY_FORMAT, Some(v)) if v == u64::from(RELEASE_VERIFY_VERSION) => {
                        let parsed: ReleaseVerifyReport = serde_json::from_value(val).map_err(
                            |e| fail(format!("parsing target_reports[{idx}] release-verify: {e}")),
                        )?;
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].release-verify.json"),
                            role: "input:release-verify".into(),
                            sha256: hex.clone(),
                        });
                        release_verifies.push(DigestedReleaseVerify {
                            artifact_sha256: hex,
                            report: parsed,
                        });
                    }
                    ("gaia.symbol-audit", Some(1)) => {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].symbol-audit.json"),
                            role: "input:symbol-audit".into(),
                            sha256: hex.clone(),
                        });
                        symbol_audits.push(DigestedJsonSummary {
                            artifact_sha256: hex,
                            value: val,
                        });
                    }
                    ("gaia.bloat-diff", Some(1)) => {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].bloat-diff.json"),
                            role: "input:bloat-diff".into(),
                            sha256: hex.clone(),
                        });
                        bloat_diffs.push(DigestedJsonSummary {
                            artifact_sha256: hex,
                            value: val,
                        });
                    }
                    ("gaia.image-inspect", Some(1)) => {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].image-inspect.json"),
                            role: "input:image-inspect".into(),
                            sha256: hex.clone(),
                        });
                        image_inspects.push(DigestedJsonSummary {
                            artifact_sha256: hex,
                            value: val,
                        });
                    }
                    ("gaia.memory-budget", Some(1)) => {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].memory-budget.json"),
                            role: "input:memory-budget".into(),
                            sha256: hex.clone(),
                        });
                        memory_budgets.push(DigestedJsonSummary {
                            artifact_sha256: hex,
                            value: val,
                        });
                    }
                    ("gaia.stack-budget", Some(1)) => {
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].stack-budget.json"),
                            role: "input:stack-budget".into(),
                            sha256: hex.clone(),
                        });
                        stack_budgets.push(DigestedJsonSummary {
                            artifact_sha256: hex,
                            value: val,
                        });
                    }
                    (CHANGELOG_FORMAT, Some(v)) if v == u64::from(CHANGELOG_VERSION) => {
                        let parsed: ChangelogReport = serde_json::from_value(val).map_err(|e| {
                            fail(format!("parsing target_reports[{idx}] changelog: {e}"))
                        })?;
                        provenance.push(FleetProvenanceEntry {
                            entry: format!("target-report[{idx}].release-notes.json"),
                            role: "input:changelog".into(),
                            sha256: hex,
                        });
                        changelog = Some(parsed);
                    }
                    _ => {
                        return Err(fail(format!(
                            "target_reports[{idx}] has unsupported format `{fmt}` version {ver:?} (expected gaia.release-verify, gaia.symbol-audit, gaia.bloat-diff, gaia.image-inspect, gaia.memory-budget, gaia.stack-budget, gaia.changelog v1, or sanitized SVG)"
                        )));
                    }
                }
            }

            let html = render_fleet_html(&FleetHtmlInputs {
                matrix: &matrix,
                policy: policy.as_ref(),
                hardware_proof: hardware_proof.as_ref(),
                bench_compare: bench_compare.as_ref(),
                bench_compare_svg: bench_compare_svg.as_deref(),
                soak_summary: soak_summary.as_ref(),
                release_verifies: &release_verifies,
                symbol_audits: &symbol_audits,
                bloat_diffs: &bloat_diffs,
                bloat_diff_svgs: &bloat_diff_svgs,
                image_inspects: &image_inspects,
                image_inspect_svgs: &image_inspect_svgs,
                memory_budgets: &memory_budgets,
                memory_budget_svgs: &memory_budget_svgs,
                stack_budgets: &stack_budgets,
                stack_budget_svgs: &stack_budget_svgs,
                changelog: changelog.as_ref(),
                sha256sums: sha256sums.as_ref(),
                provenance: &provenance,
            });
            write_file_0644(&work.dir().join(HTML_FILE), html.as_bytes()).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("html"),
        object: made.outputs["html"].into(),
    })
}

/// Generates a zero-dependency, self-contained dark-mode multi-board executive
/// dossier (`fleet-dossier.html`) combining `gaia.fleet-matrix` v1 with
/// optional hardware proof, bench-compare JSON + SVG, soak summary, fleet
/// policy, per-target release-verify / symbol-audit / bloat-diff /
/// image-inspect artifacts, and canonical `SHA256SUMS` provenance.
#[node(
    id = "gaia.report.fleet-html",
    inputs(
        store,
        fleet_matrix,
        policy_report,
        hardware_proof,
        bench_compare,
        bench_compare_svg,
        soak_summary,
        target_reports,
        sha256sums
    ),
    outputs(html)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_fleet_html(
    store: &str,
    fleet_matrix: Artifact,
    policy_report: Option<&Artifact>,
    hardware_proof: Option<&Artifact>,
    bench_compare: Option<&Artifact>,
    bench_compare_svg: Option<&Artifact>,
    soak_summary: Option<&Artifact>,
    target_reports: FanIn<'_, Artifact>,
    sha256sums: Option<&Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let targets: Vec<Artifact> = target_reports.iter().map(|a| (*a).clone()).collect();
    build_fleet_html(
        store,
        &fleet_matrix,
        &FleetHtmlArtifacts {
            policy_report,
            hardware_proof,
            bench_compare,
            bench_compare_svg,
            soak_summary,
            target_reports: &targets,
            sha256sums,
            ..Default::default()
        },
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet_matrix::{FleetMatrixBench, FleetMatrixTarget};
    use crate::fleet_policy::{PolicyGateResult, PolicyGateStatus};
    use crate::soak_summary::{SoakBoardSummary, SoakFaultCounts};
    use serde_json::json;

    fn sample_matrix() -> FleetMatrixReport {
        FleetMatrixReport {
            format: FLEET_MATRIX_FORMAT.into(),
            version: FLEET_MATRIX_VERSION,
            product: "fleet-<script>alert(1)</script>".into(),
            target_count: 2,
            total_text_bytes: 1600,
            total_rodata_bytes: 400,
            total_data_bytes: 128,
            total_bss_bytes: 256,
            total_flash_bytes: 2128,
            total_ram_bytes: 384,
            total_image_bytes: 4096,
            flash_manifest_present: true,
            ota_manifest_present: true,
            sbom_present: true,
            clip_manifest_present: true,
            elf_repro_reproducible: Some(true),
            fleet_budget_passed: Some(true),
            bench_passed: Some(true),
            targets: vec![
                FleetMatrixTarget {
                    name: "mcu_arm".into(),
                    chip: Some("cortex-m4".into()),
                    target_triple: Some("thumbv7em-none-eabihf".into()),
                    arch: Some("arm".into()),
                    isa: Some("thumbv7em".into()),
                    float_abi: Some("hard".into()),
                    elf_sha256: "11".repeat(32),
                    image_kind: "bin".into(),
                    image_size_bytes: 2048,
                    image_sha256: "22".repeat(32),
                    text_bytes: 600,
                    rodata_bytes: 200,
                    data_bytes: 64,
                    bss_bytes: 128,
                    flash_bytes: 864,
                    ram_bytes: 192,
                    section_map_crate_count: Some(3),
                    top_crate: Some("dsp".into()),
                    flash_cap_bytes: Some(65536),
                    flash_headroom_bytes: Some(64672),
                    flash_used_pct_x10: Some(13),
                    ram_cap_bytes: Some(16384),
                    ram_headroom_bytes: Some(16192),
                    ram_used_pct_x10: Some(12),
                    flash_delta: Some(-64),
                    ram_delta: Some(0),
                    flash_manifest_present: true,
                    flash_offset_hex: Some("0x08000000".into()),
                    flash_format: Some("raw-bin".into()),
                    ota_manifest_present: true,
                    ota_version: Some("1.2.0".into()),
                    ota_ofw1_present: true,
                    benchmarks: vec![FleetMatrixBench {
                        width: 160,
                        height: 120,
                        fourcc: Some("R8".into()),
                        fps_x10: 325,
                        avg_us: 29800,
                        p50_us: 29500,
                        p90_us: 30800,
                        p99_us: 31500,
                        max_us: 32900,
                        sram_headroom_kb: Some(140),
                        psram_headroom_kb: None,
                        peak_chip_temp_c_x10: Some(425),
                        passed: true,
                    }],
                },
                FleetMatrixTarget {
                    name: "mcu_rv".into(),
                    chip: Some("rv32-soc".into()),
                    target_triple: Some("riscv32imac-unknown-none-elf".into()),
                    arch: Some("riscv32".into()),
                    isa: Some("rv32imac".into()),
                    float_abi: Some("soft".into()),
                    elf_sha256: "33".repeat(32),
                    image_kind: "bin".into(),
                    image_size_bytes: 2048,
                    image_sha256: "44".repeat(32),
                    text_bytes: 1000,
                    rodata_bytes: 200,
                    data_bytes: 64,
                    bss_bytes: 128,
                    flash_bytes: 1264,
                    ram_bytes: 192,
                    section_map_crate_count: Some(4),
                    top_crate: Some("vision".into()),
                    flash_cap_bytes: Some(1_048_576),
                    flash_headroom_bytes: Some(1_047_312),
                    flash_used_pct_x10: Some(1),
                    ram_cap_bytes: Some(262_144),
                    ram_headroom_bytes: Some(261_952),
                    ram_used_pct_x10: Some(1),
                    flash_delta: Some(128),
                    ram_delta: Some(-16),
                    flash_manifest_present: true,
                    flash_offset_hex: Some("0x0".into()),
                    flash_format: Some("esp-merged".into()),
                    ota_manifest_present: true,
                    ota_version: Some("1.2.0".into()),
                    ota_ofw1_present: true,
                    benchmarks: vec![FleetMatrixBench {
                        width: 160,
                        height: 120,
                        fourcc: Some("R8".into()),
                        fps_x10: 410,
                        avg_us: 23800,
                        p50_us: 23500,
                        p90_us: 24500,
                        p99_us: 25100,
                        max_us: 26200,
                        sram_headroom_kb: Some(210),
                        psram_headroom_kb: Some(4096),
                        peak_chip_temp_c_x10: Some(398),
                        passed: true,
                    }],
                },
            ],
        }
    }

    #[test]
    fn renders_executive_dossier_with_all_sections_sanitizes_svg_and_reproduces_order_independently()
     {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let mat = sample_matrix();
        let pol = FleetPolicyReport {
            format: FLEET_POLICY_FORMAT.into(),
            version: FLEET_POLICY_VERSION,
            product: mat.product.clone(),
            passed: true,
            total_gates: 2,
            passed_gates: 2,
            failed_gates: 0,
            missing_formats: Vec::new(),
            gates: vec![
                PolicyGateResult {
                    format: "gaia.release-verify".into(),
                    version: Some(1),
                    artifact_sha256: Some("aa".repeat(32)),
                    status: PolicyGateStatus::Pass,
                    detail: "verified".into(),
                },
                PolicyGateResult {
                    format: "gaia.symbol-audit".into(),
                    version: Some(1),
                    artifact_sha256: Some("bb".repeat(32)),
                    status: PolicyGateStatus::Pass,
                    detail: "0 offending".into(),
                },
            ],
        };
        let hw = json!({
            "format": "gaia.hardware-proof-verify",
            "version": 1,
            "verified": true,
            "dossier_sha256": "cd".repeat(32),
            "flashed_image_count": 2,
            "bench_row_count": 2,
            "zero_anomalies": true,
            "signature_verified": true,
            "signing_key_id": "0102030405060708"
        });
        let bench_cmp = json!({
            "format": "gaia.bench-compare",
            "version": 1,
            "passed": true,
            "rows": [{
                "board": "mcu_rv",
                "width": 160,
                "height": 120,
                "fourcc": "R8",
                "baseline": {"fps_x10": 300, "avg_us": 33000, "p50_us": 32500, "p90_us": 34000, "p99_us": 35000, "max_us": 36000},
                "candidate": {"fps_x10": 410, "avg_us": 23800, "p50_us": 23500, "p90_us": 24500, "p99_us": 25100, "max_us": 26200},
                "fps_ratio": "1.37x",
                "passed": true
            }]
        });
        let bench_svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"640\" height=\"120\"><text>Bench Compare</text></svg>";
        let soak = SoakSummaryReport {
            format: SOAK_SUMMARY_FORMAT.into(),
            version: SOAK_SUMMARY_VERSION,
            passed: true,
            capture_summary_sha256: "ef".repeat(32),
            board_count: 1,
            total_lines: 120,
            total_frames: 60,
            shortest_soak_duration_ms: 5000,
            max_heartbeat_gap_ms: 250,
            total_faults: 0,
            faults: SoakFaultCounts::default(),
            boards: vec![SoakBoardSummary {
                file: "mcu_rv.jsonl".into(),
                board: "mcu_rv".into(),
                port: Some("/dev/ttyACM0".into()),
                serial: Some("SER001".into()),
                line_count: 120,
                expected_line_count: Some(120),
                first_seq: 1,
                last_seq: 120,
                first_ts_ms: 1000,
                last_ts_ms: 6000,
                soak_duration_ms: 5000,
                max_heartbeat_gap_ms: 250,
                frame_count: 60,
                fps_x10: Some(410),
                avg_us: Some(23800),
                p50_us: Some(23500),
                p90_us: Some(24500),
                p99_us: Some(25100),
                max_us: Some(26200),
                faults: SoakFaultCounts::default(),
                passed: true,
                fault_samples: Vec::new(),
            }],
            violations: Vec::new(),
        };
        let rv1 = ReleaseVerifyReport {
            format: RELEASE_VERIFY_FORMAT.into(),
            version: RELEASE_VERIFY_VERSION,
            verified: true,
            sha256sums_sha256: "ee".repeat(32),
            file_count: 5,
            total_bytes: 4096,
            signature_verified: true,
            signing_key_id: Some("0102030405060708".into()),
            flash_manifest_verified: true,
            flash_manifest_image_count: Some(2),
            ota_manifest_verified: true,
            ota_manifest_entry_count: Some(2),
            sbom_verified: true,
            sbom_package_count: Some(12),
            section_map_verified: true,
            clip_manifest_verified: true,
            clip_manifest_frame_count: Some(2),
            elf_repro_verified: true,
            elf_repro_reproducible: Some(true),
            web_bundle_manifest_verified: false,
            web_bundle_asset_count: None,
            web_bundle_total_bytes: None,
            image_inspect_verified: true,
            image_inspect_svg_verified: true,
            bloat_diff_verified: true,
            bloat_diff_svg_verified: true,
            symbol_audit_verified: true,
            symbol_audit_offending_count: Some(0),
            firmware_sbom_verified: true,
            firmware_sbom_component_count: Some(12),
            memory_budget_verified: true,
            memory_budget_svg_verified: true,
            stack_budget_verified: true,
            stack_budget_svg_verified: true,
            elf_strings_audit_verified: true,
            elf_strings_audit_offending_count: Some(0),
            files: Vec::new(),
        };
        let sa1 = json!({
            "format": "gaia.symbol-audit",
            "version": 1,
            "passed": true,
            "arch": "ARM",
            "elf_sha256": "11".repeat(32),
            "profiles": ["no-soft-f64", "no-core-fmt"],
            "total_symbols_scanned": 24,
            "offending_count": 0,
            "offending_bytes": 0,
            "allowlisted_count": 0
        });
        let sa2 = json!({
            "format": "gaia.symbol-audit",
            "version": 1,
            "passed": true,
            "arch": "RISC-V",
            "elf_sha256": "33".repeat(32),
            "profiles": ["no-soft-f64", "no-u64-div"],
            "total_symbols_scanned": 38,
            "offending_count": 0,
            "offending_bytes": 0,
            "allowlisted_count": 1
        });
        let bd1 = json!({
            "format": "gaia.bloat-diff",
            "version": 1,
            "passed": true,
            "arch": "RISC-V",
            "baseline_sha256": "11".repeat(32),
            "candidate_sha256": "33".repeat(32),
            "flash_delta": 128,
            "ram_delta": -16,
            "text_delta": 128,
            "rodata_delta": 0,
            "data_delta": 0,
            "bss_delta": -16,
            "added_count": 1,
            "grown_count": 0,
            "shrunk_count": 1,
            "removed_count": 0
        });
        let bd_svg1 = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"300\" height=\"80\"><text>Flash Waterfall</text></svg>";
        let insp1 = json!({
            "format": "gaia.image-inspect",
            "version": 1,
            "bootloader_chip_id": 18,
            "bootloader_offset_hex": "0x2000",
            "bootloader_size_bytes": 24576,
            "partition_table_md5_verified": true,
            "populated_partition_count": 3,
            "partition_count": 5,
            "total_used_bytes": 524288,
            "total_partition_bytes": 4194304,
            "total_free_bytes": 3670016
        });
        let insp_svg1 = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"300\" height=\"80\"><text>Flash Partition Map</text></svg>";
        let sums_txt = format!("{}  fleet-manifest.json\n", "ee".repeat(32));

        let put_bytes = |store: &Store, name: &str, data: &[u8], kind: &str| {
            let p = root.join(name);
            std::fs::write(&p, data).expect("write");
            Artifact {
                kind: ArtifactKind::parse(kind),
                object: store.put_file(&p).expect("put").into(),
            }
        };

        let run = |store: &Store, sp: &str, reverse: bool| {
            let m_art = put_bytes(
                store,
                "mat.json",
                &serde_json::to_vec(&mat).expect("json"),
                "report",
            );
            let p_art = put_bytes(
                store,
                "pol.json",
                &serde_json::to_vec(&pol).expect("json"),
                "report",
            );
            let h_art = put_bytes(
                store,
                "hw.json",
                &serde_json::to_vec(&hw).expect("json"),
                "report",
            );
            let bc_art = put_bytes(
                store,
                "bc.json",
                &serde_json::to_vec(&bench_cmp).expect("json"),
                "report",
            );
            let bsvg_art = put_bytes(store, "bc.svg", bench_svg.as_bytes(), "svg");
            let sk_art = put_bytes(
                store,
                "soak.json",
                &serde_json::to_vec(&soak).expect("json"),
                "report",
            );
            let rv_art = put_bytes(
                store,
                "rv1.json",
                &serde_json::to_vec(&rv1).expect("json"),
                "report",
            );
            let sa1_art = put_bytes(
                store,
                "sa1.json",
                &serde_json::to_vec(&sa1).expect("json"),
                "report",
            );
            let sa2_art = put_bytes(
                store,
                "sa2.json",
                &serde_json::to_vec(&sa2).expect("json"),
                "report",
            );
            let bd_art = put_bytes(
                store,
                "bd1.json",
                &serde_json::to_vec(&bd1).expect("json"),
                "report",
            );
            let bdsvg_art = put_bytes(store, "bd1.svg", bd_svg1.as_bytes(), "svg");
            let in_art = put_bytes(
                store,
                "in1.json",
                &serde_json::to_vec(&insp1).expect("json"),
                "report",
            );
            let insvg_art = put_bytes(store, "in1.svg", insp_svg1.as_bytes(), "svg");
            let sum_art = put_bytes(store, "SHA256SUMS", sums_txt.as_bytes(), "checksums");

            let sas = if reverse {
                vec![sa2_art, sa1_art]
            } else {
                vec![sa1_art, sa2_art]
            };

            build_fleet_html(
                sp,
                &m_art,
                &FleetHtmlArtifacts {
                    policy_report: Some(&p_art),
                    hardware_proof: Some(&h_art),
                    bench_compare: Some(&bc_art),
                    bench_compare_svg: Some(&bsvg_art),
                    soak_summary: Some(&sk_art),
                    changelog: None,
                    release_verifies: &[rv_art],
                    symbol_audits: &sas,
                    bloat_diffs: &[bd_art],
                    bloat_diff_svgs: &[bdsvg_art],
                    image_inspects: &[in_art],
                    image_inspect_svgs: &[insvg_art],
                    memory_budgets: &[],
                    memory_budget_svgs: &[],
                    stack_budgets: &[],
                    stack_budget_svgs: &[],
                    target_reports: &[],
                    sha256sums: Some(&sum_art),
                },
                &Ctx::new(),
            )
            .expect("build fleet html")
        };

        let out_a = run(&store_a, &sa, false);
        let out_b = run(&store_b, &sb, true);
        assert_eq!(
            out_a.object, out_b.object,
            "must reproduce across stores and fan-in order"
        );

        // Also test unified `target_reports` fan-in auto-dispatch (order-independent)
        let run_unified = |store: &Store, sp: &str, reverse: bool| {
            let m_art = put_bytes(
                store,
                "mu.json",
                &serde_json::to_vec(&mat).expect("json"),
                "report",
            );
            let mut mixed = vec![
                put_bytes(
                    store,
                    "rvu.json",
                    &serde_json::to_vec(&rv1).expect("json"),
                    "report",
                ),
                put_bytes(
                    store,
                    "sau1.json",
                    &serde_json::to_vec(&sa1).expect("json"),
                    "report",
                ),
                put_bytes(
                    store,
                    "sau2.json",
                    &serde_json::to_vec(&sa2).expect("json"),
                    "report",
                ),
                put_bytes(
                    store,
                    "bdu.json",
                    &serde_json::to_vec(&bd1).expect("json"),
                    "report",
                ),
                put_bytes(store, "bdsvgu.svg", bd_svg1.as_bytes(), "svg"),
                put_bytes(
                    store,
                    "inu.json",
                    &serde_json::to_vec(&insp1).expect("json"),
                    "report",
                ),
                put_bytes(store, "insvgu.svg", insp_svg1.as_bytes(), "svg"),
            ];
            if reverse {
                mixed.reverse();
            }
            build_fleet_html(
                sp,
                &m_art,
                &FleetHtmlArtifacts {
                    target_reports: &mixed,
                    ..Default::default()
                },
                &Ctx::new(),
            )
            .expect("build unified fleet html")
        };
        let u_a = run_unified(&store_a, &sa, false);
        let u_b = run_unified(&store_b, &sb, true);
        assert_eq!(
            u_a.object, u_b.object,
            "unified fan-in must reproduce order-independently"
        );
        let u_html = std::fs::read_to_string(u_a.object.path_in(&store_a).expect("u path"))
            .expect("read u html");
        assert!(u_html.contains("RELEASE-VERIFY: PASS (1/1)"));
        assert!(u_html.contains("SYM-AUDIT: PASS (2/2)"));
        assert!(u_html.contains("BLOAT: PASS (1/1)"));
        assert!(u_html.contains("FLASH-MAP: 1"));
        assert!(u_html.contains("Flash Waterfall"));
        assert!(u_html.contains("Flash Partition Map"));

        let html = std::fs::read_to_string(out_a.object.path_in(&store_a).expect("path"))
            .expect("read html");
        assert!(html.contains("<!DOCTYPE html>"));
        assert!(html.contains("#0d1117"));
        assert!(!html.contains("<script"));
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!html.contains("http://"));
        assert!(!html.contains("https://"));
        assert!(!html.contains("MIN (us)"));
        assert!(!html.contains("min (us)"));
        assert!(!html.contains(&root.display().to_string()));
        assert!(html.contains("FLEET: PASS (11/11)"));
        assert!(html.contains("POLICY: PASS (2/2)"));
        assert!(html.contains("HW-PROOF: PASS (cdcdcdcdcdcd)"));
        assert!(html.contains("DOSSIER SIGNED"));
        assert!(html.contains("SOAK: PASS (5000 ms, 0 faults)"));
        assert!(html.contains("RELEASE-VERIFY: PASS (1/1)"));
        assert!(html.contains("SYM-AUDIT: PASS (2/2)"));
        assert!(html.contains("BLOAT: PASS (1/1)"));
        assert!(html.contains("FLASH-MAP: 1"));
        assert!(html.contains("mcu_arm"));
        assert!(html.contains("mcu_rv"));
        assert!(html.contains("1.37x"));
        assert!(html.contains("Bench Compare"));
        assert!(html.contains("Flash Waterfall"));
        assert!(html.contains("Flash Partition Map"));
        assert!(html.contains("fleet-manifest.json"));
        assert!(html.contains(&"ee".repeat(32)));

        // Fail-closed on malicious SVG with <script>
        let m_art = put_bytes(
            &store_a,
            "m2.json",
            &serde_json::to_vec(&mat).expect("json"),
            "report",
        );
        let bad_svg = put_bytes(
            &store_a,
            "bad.svg",
            b"<svg><script>alert(1)</script></svg>",
            "svg",
        );
        let err = build_fleet_html(
            &sa,
            &m_art,
            &FleetHtmlArtifacts {
                bench_compare_svg: Some(&bad_svg),
                ..Default::default()
            },
            &Ctx::new(),
        )
        .expect_err("scripted SVG must fail closed");
        assert!(err.to_string().contains("<script"), "{err}");
    }
}
