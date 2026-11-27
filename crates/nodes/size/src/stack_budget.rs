//! `gaia.firmware.stack-budget` & `gaia.check.stack-budget`: pure-Rust,
//! zero-unsafe ELF32/ELF64 LLVM `.stack_sizes` static stack-frame analyzer and
//! CI gate (schema `gaia.stack-budget` v1).
//!
//! Directly parses LLVM `-Z emit-stack-sizes` `.stack_sizes` / `.stack_sizes.*`
//! sections (function VMA + ULEB128 frame size in bytes) from ELF32 and ELF64
//! binaries (little-endian and big-endian, zero external tools), correlates
//! every entry against `.symtab` / `.dynsym` (including ARM Thumb LSB bit-0
//! normalization), attributes functions to owning Rust crates (RFC 2603 v0,
//! legacy `_ZN...`, demangled paths, or `[c/asm]`), ranks top-N heaviest stack
//! frames, and enforces `max_function_stack_bytes` fail-closed at build time.
//!
//! When `.stack_sizes` is absent:
//! - if `require_section == true`, fails closed (`status: "missing_section"`,
//!   `passed: false`),
//! - if `require_section == false`, reports `section_present: false`,
//!   `status: "missing_section"`, `passed: true` explicitly (never silently
//!   pretending zero stack usage).
//!
//! Emits three deterministic, cross-store byte-reproducible artifacts with zero
//! host paths and zero timestamps:
//! - `report`: `stack-budget.json` (`gaia.stack-budget` v1)
//! - `summary`: `stack-budget.md` (PR-ready Markdown ranking)
//! - `svg`: `stack-budget.svg` (dark-mode horizontal bar chart)

use crate::bloat::extract_crate_name;
use crate::elf::{EM_ARM, machine_name};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const GEN_NAME: &str = "gaia.firmware.stack-budget";
const CHECK_NAME: &str = "gaia.check.stack-budget";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "stack-budget.json";
const SUMMARY_FILE: &str = "stack-budget.md";
const SVG_FILE: &str = "stack-budget.svg";
const DEFAULT_TOP_N: usize = 20;

/// Schema identifier of [`StackBudgetReport`].
pub const STACK_BUDGET_FORMAT: &str = "gaia.stack-budget";
/// Schema version of [`StackBudgetReport`].
pub const STACK_BUDGET_VERSION: u32 = 1;

/// Overall status of [`StackBudgetReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StackBudgetStatus {
    Ok,
    MissingSection,
    Exceeded,
}

impl StackBudgetStatus {
    /// Human badge label for Markdown/SVG.
    pub fn badge(self) -> &'static str {
        match self {
            Self::Ok => "PASS",
            Self::MissingSection => "MISSING_SECTION",
            Self::Exceeded => "FAIL",
        }
    }
}

/// One parsed `.stack_sizes` entry correlated with its ELF symbol and crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackFrameEntry {
    pub symbol: String,
    pub crate_name: String,
    pub addr_hex: String,
    pub stack_bytes: u64,
    pub exceeded: bool,
}

/// Per-crate heaviest stack frame rollup inside [`StackBudgetReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackCrateSummary {
    pub crate_name: String,
    pub function_count: usize,
    pub max_stack_bytes: u64,
    pub total_stack_bytes: u64,
    pub heaviest_function: String,
}

/// Configuration knobs for [`analyze_stack_sizes_bytes`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StackBudgetOptions {
    /// Maximum allowed single-function stack frame in bytes (`0` disables cap).
    pub max_function_stack_bytes: u64,
    /// Optional warning threshold in bytes (`0` disables warning highlight).
    pub warn_function_stack_bytes: u64,
    /// When true, an ELF without `.stack_sizes` fails closed.
    pub require_section: bool,
    /// Maximum number of top functions to include (`0` uses default 20).
    pub top_n: usize,
}

/// Deterministic ELF `.stack_sizes` budget report (`stack-budget.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StackBudgetReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub status: StackBudgetStatus,
    pub section_present: bool,
    pub arch: String,
    pub class: String,
    pub endian: String,
    pub elf_sha256: String,
    pub stack_sections_parsed: usize,
    pub total_functions: usize,
    pub max_stack_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heaviest_function: Option<String>,
    pub max_function_stack_bytes: u64,
    pub warn_function_stack_bytes: u64,
    pub exceeded_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top_functions: Vec<StackFrameEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crates: Vec<StackCrateSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    big: bool,
}

impl<'a> Reader<'a> {
    fn slice(&self, off: u64, len: u64) -> Result<&'a [u8], String> {
        let start = usize::try_from(off).map_err(|_| "ELF offset overflow".to_string())?;
        let n = usize::try_from(len).map_err(|_| "ELF length overflow".to_string())?;
        let end = start
            .checked_add(n)
            .ok_or_else(|| "ELF slice range overflow".to_string())?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| format!("ELF truncated at {start:#x}..{end:#x}"))
    }

    fn u16(&self, off: u64) -> Result<u16, String> {
        let b = self.slice(off, 2)?;
        Ok(if self.big {
            u16::from_be_bytes([b[0], b[1]])
        } else {
            u16::from_le_bytes([b[0], b[1]])
        })
    }

    fn u32(&self, off: u64) -> Result<u32, String> {
        let b = self.slice(off, 4)?;
        Ok(if self.big {
            u32::from_be_bytes([b[0], b[1], b[2], b[3]])
        } else {
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        })
    }

    fn u64(&self, off: u64) -> Result<u64, String> {
        let b = self.slice(off, 8)?;
        Ok(if self.big {
            u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        } else {
            u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
        })
    }
}

struct RawSection {
    name_off: u32,
    sh_type: u32,
    sh_offset: u64,
    sh_size: u64,
    sh_link: u32,
    sh_entsize: u64,
}

fn cstr_at(tbl: &[u8], off: u32) -> String {
    let start = off as usize;
    if start >= tbl.len() {
        return String::new();
    }
    let rest = &tbl[start..];
    let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
    String::from_utf8_lossy(&rest[..end]).into_owned()
}

/// Decodes an unsigned LEB128 integer from `data[*pos..]`, advancing `*pos`.
pub fn decode_uleb128(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *data
            .get(*pos)
            .ok_or_else(|| "truncated ULEB128 in .stack_sizes".to_string())?;
        *pos += 1;
        let low = u64::from(byte & 0x7f);
        if shift >= 64 || (shift == 63 && low > 1) {
            return Err("ULEB128 overflow in .stack_sizes".into());
        }
        result |= low << shift;
        if (byte & 0x80) == 0 {
            return Ok(result);
        }
        shift += 7;
    }
}

/// Parses an ELF32/ELF64 binary's `.stack_sizes` section(s) and correlates
/// every frame size with `.symtab` / `.dynsym` symbols and Rust crate names.
pub fn analyze_stack_sizes_bytes(
    elf_bytes: &[u8],
    opts: StackBudgetOptions,
) -> Result<StackBudgetReport, String> {
    if elf_bytes.len() < 52 || &elf_bytes[0..4] != b"\x7fELF" {
        return Err("input is not a valid ELF binary".into());
    }
    let is64 = match elf_bytes[4] {
        1 => false,
        2 => true,
        c => return Err(format!("unsupported ELF class {c}")),
    };
    let big = match elf_bytes[5] {
        1 => false,
        2 => true,
        d => return Err(format!("unsupported ELF endian {d}")),
    };
    let r = Reader {
        bytes: elf_bytes,
        big,
    };
    let machine = r.u16(18)?;
    let (shoff, shentsize, shnum, shstrndx) = if is64 {
        if elf_bytes.len() < 64 {
            return Err("truncated ELF64 header".into());
        }
        (r.u64(40)?, r.u16(58)?, r.u16(60)?, r.u16(62)?)
    } else {
        (u64::from(r.u32(32)?), r.u16(46)?, r.u16(48)?, r.u16(50)?)
    };

    let elf_sha256 = Digest::of_bytes(elf_bytes).hex();
    let class = if is64 { "elf64" } else { "elf32" }.to_string();
    let endian = if big { "be" } else { "le" }.to_string();
    let arch = machine_name(machine).to_string();
    let top_n = if opts.top_n == 0 {
        DEFAULT_TOP_N
    } else {
        opts.top_n
    };

    // Parse section headers
    let mut sections = Vec::new();
    let min_sh = if is64 { 64u16 } else { 40u16 };
    if shnum > 0 {
        if shentsize < min_sh {
            return Err(format!("invalid ELF section header size {shentsize}"));
        }
        for i in 0..u64::from(shnum) {
            let off = shoff
                .checked_add(i * u64::from(shentsize))
                .ok_or_else(|| "section header offset overflow".to_string())?;
            let sec = if is64 {
                RawSection {
                    name_off: r.u32(off)?,
                    sh_type: r.u32(off + 4)?,
                    sh_offset: r.u64(off + 24)?,
                    sh_size: r.u64(off + 32)?,
                    sh_link: r.u32(off + 40)?,
                    sh_entsize: r.u64(off + 56)?,
                }
            } else {
                RawSection {
                    name_off: r.u32(off)?,
                    sh_type: r.u32(off + 4)?,
                    sh_offset: u64::from(r.u32(off + 16)?),
                    sh_size: u64::from(r.u32(off + 20)?),
                    sh_link: r.u32(off + 24)?,
                    sh_entsize: u64::from(r.u32(off + 36)?),
                }
            };
            sections.push(sec);
        }
    }

    let shstr_bytes: &[u8] = if (shstrndx as usize) < sections.len() {
        let s = &sections[shstrndx as usize];
        r.slice(s.sh_offset, s.sh_size)?
    } else {
        &[]
    };
    let sec_names: Vec<String> = sections
        .iter()
        .map(|s| cstr_at(shstr_bytes, s.name_off))
        .collect();

    // Collect symbol table address -> best symbol name (prefer STT_FUNC over others, .symtab over .dynsym).
    const SHT_SYMTAB: u32 = 2;
    const SHT_DYNSYM: u32 = 11;
    const STT_FUNC: u8 = 2;
    let is_arm = machine == EM_ARM;
    let normalize_addr = |addr: u64| if is_arm { addr & !1 } else { addr };

    // Map normalized addr -> (priority, name): priority 2 = symtab STT_FUNC, 1 = dynsym STT_FUNC, 0 = other
    let mut addr_to_sym: BTreeMap<u64, (u8, String)> = BTreeMap::new();
    for &want_type in &[SHT_SYMTAB, SHT_DYNSYM] {
        for sec in &sections {
            if sec.sh_type != want_type || sec.sh_size == 0 {
                continue;
            }
            let default_ent = if is64 { 24u64 } else { 16u64 };
            let entsize = if sec.sh_entsize == 0 {
                default_ent
            } else {
                sec.sh_entsize
            };
            if entsize < default_ent {
                continue;
            }
            let str_bytes: &[u8] = if (sec.sh_link as usize) < sections.len() {
                let st = &sections[sec.sh_link as usize];
                r.slice(st.sh_offset, st.sh_size)?
            } else {
                continue;
            };
            let count = sec.sh_size / entsize;
            for idx in 0..count {
                let off = sec.sh_offset + idx * entsize;
                let (name_off, st_info, st_shndx, st_value) = if is64 {
                    (
                        r.u32(off)?,
                        r.slice(off + 4, 1)?[0],
                        r.u16(off + 6)?,
                        r.u64(off + 8)?,
                    )
                } else {
                    (
                        r.u32(off)?,
                        r.slice(off + 12, 1)?[0],
                        r.u16(off + 14)?,
                        u64::from(r.u32(off + 4)?),
                    )
                };
                if st_shndx == 0 || name_off == 0 {
                    continue;
                }
                let sym_name = cstr_at(str_bytes, name_off);
                if sym_name.is_empty() || sym_name.starts_with('$') {
                    continue;
                }
                let sym_type = st_info & 0x0f;
                let prio = match (want_type, sym_type) {
                    (SHT_SYMTAB, STT_FUNC) => 3,
                    (SHT_DYNSYM, STT_FUNC) => 2,
                    (SHT_SYMTAB, _) => 1,
                    _ => 0,
                };
                let key = normalize_addr(st_value);
                match addr_to_sym.get(&key) {
                    Some((prev_prio, prev_name))
                        if *prev_prio > prio || (*prev_prio == prio && prev_name <= &sym_name) => {}
                    _ => {
                        addr_to_sym.insert(key, (prio, sym_name));
                    }
                }
            }
        }
    }

    // Parse all `.stack_sizes` / `.stack_sizes.*` sections
    let mut stack_sections_parsed = 0usize;
    let addr_width: usize = if is64 { 8 } else { 4 };
    let mut frame_by_addr: BTreeMap<u64, u64> = BTreeMap::new();

    for (sec, name) in sections.iter().zip(sec_names.iter()) {
        if name != ".stack_sizes" && !name.starts_with(".stack_sizes.") {
            continue;
        }
        stack_sections_parsed += 1;
        let data = r.slice(sec.sh_offset, sec.sh_size)?;
        let mut pos = 0usize;
        while pos < data.len() {
            if pos + addr_width > data.len() {
                return Err(format!(
                    "truncated function address in `{name}` at offset {pos:#x}"
                ));
            }
            let addr = if is64 {
                let b = &data[pos..pos + 8];
                if big {
                    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
                } else {
                    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
                }
            } else {
                let b = &data[pos..pos + 4];
                u64::from(if big {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                })
            };
            pos += addr_width;
            let frame_bytes = decode_uleb128(data, &mut pos)?;
            let norm = normalize_addr(addr);
            frame_by_addr
                .entry(norm)
                .and_modify(|prev| {
                    if frame_bytes > *prev {
                        *prev = frame_bytes;
                    }
                })
                .or_insert(frame_bytes);
        }
    }

    if stack_sections_parsed == 0 {
        let mut violations = Vec::new();
        let passed = !opts.require_section;
        if opts.require_section {
            violations.push(
                "ELF contains no `.stack_sizes` section (compile with `-Z emit-stack-sizes`)"
                    .into(),
            );
        }
        return Ok(StackBudgetReport {
            format: STACK_BUDGET_FORMAT.into(),
            version: STACK_BUDGET_VERSION,
            passed,
            status: StackBudgetStatus::MissingSection,
            section_present: false,
            arch,
            class,
            endian,
            elf_sha256,
            stack_sections_parsed: 0,
            total_functions: 0,
            max_stack_bytes: 0,
            heaviest_function: None,
            max_function_stack_bytes: opts.max_function_stack_bytes,
            warn_function_stack_bytes: opts.warn_function_stack_bytes,
            exceeded_count: 0,
            top_functions: Vec::new(),
            crates: Vec::new(),
            violations,
        });
    }

    let mut entries = Vec::with_capacity(frame_by_addr.len());
    let mut crate_acc: BTreeMap<String, (usize, u64, u64, String)> = BTreeMap::new();
    let mut exceeded_count = 0usize;
    let mut violations = Vec::new();

    for (addr, stack_bytes) in frame_by_addr {
        let symbol = addr_to_sym
            .get(&addr)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| format!("sub_{addr:#010x}"));
        let crate_name = extract_crate_name(&symbol);
        let exceeded =
            opts.max_function_stack_bytes > 0 && stack_bytes > opts.max_function_stack_bytes;
        if exceeded {
            exceeded_count += 1;
        }
        crate_acc
            .entry(crate_name.clone())
            .and_modify(|(cnt, max_b, tot_b, heaviest)| {
                *cnt += 1;
                *tot_b = tot_b.saturating_add(stack_bytes);
                if stack_bytes > *max_b || (stack_bytes == *max_b && symbol < *heaviest) {
                    *max_b = stack_bytes;
                    *heaviest = symbol.clone();
                }
            })
            .or_insert((1, stack_bytes, stack_bytes, symbol.clone()));

        entries.push(StackFrameEntry {
            symbol,
            crate_name,
            addr_hex: format!("{addr:#010x}"),
            stack_bytes,
            exceeded,
        });
    }

    entries.sort_by(|a, b| {
        b.stack_bytes
            .cmp(&a.stack_bytes)
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.addr_hex.cmp(&b.addr_hex))
    });

    for e in entries.iter().filter(|e| e.exceeded) {
        violations.push(format!(
            "function `{}` (crate `{}`) stack frame {} B exceeds max_function_stack_bytes {} B",
            e.symbol, e.crate_name, e.stack_bytes, opts.max_function_stack_bytes
        ));
    }

    let max_stack_bytes = entries.first().map(|e| e.stack_bytes).unwrap_or(0);
    let heaviest_function = entries.first().map(|e| e.symbol.clone());
    let total_functions = entries.len();
    let top_functions: Vec<StackFrameEntry> = entries.into_iter().take(top_n).collect();

    let mut crates: Vec<StackCrateSummary> = crate_acc
        .into_iter()
        .map(
            |(crate_name, (function_count, max_b, total_stack_bytes, heaviest_function))| {
                StackCrateSummary {
                    crate_name,
                    function_count,
                    max_stack_bytes: max_b,
                    total_stack_bytes,
                    heaviest_function,
                }
            },
        )
        .collect();
    crates.sort_by(|a, b| {
        b.max_stack_bytes
            .cmp(&a.max_stack_bytes)
            .then_with(|| b.total_stack_bytes.cmp(&a.total_stack_bytes))
            .then_with(|| a.crate_name.cmp(&b.crate_name))
    });

    let passed = exceeded_count == 0;
    let status = if passed {
        StackBudgetStatus::Ok
    } else {
        StackBudgetStatus::Exceeded
    };

    Ok(StackBudgetReport {
        format: STACK_BUDGET_FORMAT.into(),
        version: STACK_BUDGET_VERSION,
        passed,
        status,
        section_present: true,
        arch,
        class,
        endian,
        elf_sha256,
        stack_sections_parsed,
        total_functions,
        max_stack_bytes,
        heaviest_function,
        max_function_stack_bytes: opts.max_function_stack_bytes,
        warn_function_stack_bytes: opts.warn_function_stack_bytes,
        exceeded_count,
        top_functions,
        crates,
        violations,
    })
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

fn truncate_label(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max_chars {
        s.to_string()
    } else if max_chars > 3 {
        let mut out: String = chars[..max_chars - 3].iter().collect();
        out.push_str("...");
        out
    } else {
        chars[..max_chars].iter().collect()
    }
}

/// Renders a PR-ready Markdown stack-frame ranking (`stack-budget.md`).
pub fn render_stack_budget_markdown(report: &StackBudgetReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Firmware Stack Frame Budget (`{}` v{}): **{}**\n",
        report.format,
        report.version,
        report.status.badge()
    );
    let _ = writeln!(
        out,
        "- Arch: `{}` ({} / {}) | ELF SHA-256: `{}`",
        report.arch,
        report.class,
        report.endian,
        &report.elf_sha256[..12]
    );
    if !report.section_present {
        out.push_str("- `.stack_sizes` section: **ABSENT** (compile with `-Z emit-stack-sizes` to enable static stack frame analysis)\n");
        if !report.violations.is_empty() {
            out.push_str("\n## Violations\n\n");
            for v in &report.violations {
                let _ = writeln!(out, "- {v}");
            }
        }
        return out;
    }
    let cap_str = if report.max_function_stack_bytes > 0 {
        format!("{} B", report.max_function_stack_bytes)
    } else {
        "unlimited".into()
    };
    let _ = writeln!(
        out,
        "- Functions analyzed: {} | Heaviest frame: **{} B** (`{}`) | Cap: `{cap_str}` | Exceeded: {}\n",
        report.total_functions,
        report.max_stack_bytes,
        report.heaviest_function.as_deref().unwrap_or("-"),
        report.exceeded_count
    );

    if !report.top_functions.is_empty() {
        out.push_str("| Rank | Function | Crate | Address | Stack Frame (B) | Status |\n");
        out.push_str("| ---: | :--- | :--- | :--- | ---: | :--- |\n");
        for (idx, f) in report.top_functions.iter().enumerate() {
            let st = if f.exceeded {
                "FAIL"
            } else if report.warn_function_stack_bytes > 0
                && f.stack_bytes >= report.warn_function_stack_bytes
            {
                "WARN"
            } else {
                "PASS"
            };
            let _ = writeln!(
                out,
                "| {} | `{}` | `{}` | `{}` | {} | {st} |",
                idx + 1,
                f.symbol,
                f.crate_name,
                f.addr_hex,
                f.stack_bytes
            );
        }
    }

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
    out
}

/// Renders a standalone, offline, dark-mode horizontal bar chart SVG
/// (`stack-budget.svg`) ranking the heaviest stack frames with zero scripts
/// and zero external URLs.
pub fn render_stack_budget_svg(report: &StackBudgetReport) -> String {
    let width = 940u32;
    let shown: Vec<&StackFrameEntry> = report.top_functions.iter().take(15).collect();
    let row_h = 30u32;
    let top_pad = 64u32;
    let bottom_pad = 38u32;
    let height = top_pad + (shown.len() as u32).max(1) * row_h + bottom_pad;

    let label_x = 18u32;
    let bar_x = 300u32;
    let bar_w = 480u32;
    let bar_h = 18u32;
    let val_x = bar_x + bar_w + 14;

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    );
    let _ = writeln!(
        out,
        "  <rect x=\"0\" y=\"0\" width=\"{width}\" height=\"{height}\" rx=\"8\" fill=\"#0d1117\" stroke=\"#30363d\"/>"
    );
    let badge_color = match report.status {
        StackBudgetStatus::Ok => "#2ea043",
        StackBudgetStatus::MissingSection if report.passed => "#d29922",
        StackBudgetStatus::MissingSection | StackBudgetStatus::Exceeded => "#f85149",
    };
    let _ = writeln!(
        out,
        "  <text x=\"18\" y=\"28\" fill=\"#e6edf3\" font-family=\"ui-sans-serif,sans-serif\" font-size=\"15\" font-weight=\"700\">Gaia ELF Stack Frame Budget ({})</text>",
        escape_xml(&report.arch)
    );
    let _ = writeln!(
        out,
        "  <rect x=\"{}\" y=\"12\" width=\"126\" height=\"22\" rx=\"11\" fill=\"{badge_color}\"/>",
        width - 144
    );
    let _ = writeln!(
        out,
        "  <text x=\"{}\" y=\"27\" fill=\"#ffffff\" text-anchor=\"middle\" font-family=\"ui-sans-serif,sans-serif\" font-size=\"11\" font-weight=\"700\">{}</text>",
        width - 81,
        report.status.badge()
    );

    if !report.section_present || shown.is_empty() {
        let msg = if !report.section_present {
            "No .stack_sizes section found in ELF (compile with -Z emit-stack-sizes)"
        } else {
            "No function stack frame entries recorded in .stack_sizes"
        };
        let _ = writeln!(
            out,
            "  <text x=\"18\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"12\">{msg}</text>",
            top_pad + 16
        );
    } else {
        let max_val = report
            .max_stack_bytes
            .max(report.max_function_stack_bytes)
            .max(1) as f64;
        let max_px = bar_w as f64;

        // Subtitle / cap note
        let cap_note = if report.max_function_stack_bytes > 0 {
            format!(
                "Top {} frames | Max: {} B | Cap: {} B",
                shown.len(),
                report.max_stack_bytes,
                report.max_function_stack_bytes
            )
        } else {
            format!(
                "Top {} frames | Max: {} B | Cap: unlimited",
                shown.len(),
                report.max_stack_bytes
            )
        };
        let _ = writeln!(
            out,
            "  <text x=\"18\" y=\"48\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{}</text>",
            escape_xml(&cap_note)
        );

        for (idx, f) in shown.iter().enumerate() {
            let y = top_pad + (idx as u32) * row_h;
            let bar_y = y + 4;
            let fill = if f.exceeded {
                "#f85149"
            } else if report.warn_function_stack_bytes > 0
                && f.stack_bytes >= report.warn_function_stack_bytes
            {
                "#d29922"
            } else {
                "#58a6ff"
            };
            let lbl = truncate_label(&f.symbol, 36);
            let _ = writeln!(
                out,
                "  <text x=\"{label_x}\" y=\"{}\" fill=\"#e6edf3\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{}</text>",
                bar_y + 13,
                escape_xml(&lbl)
            );
            let _ = writeln!(
                out,
                "  <rect x=\"{bar_x}\" y=\"{bar_y}\" width=\"{bar_w}\" height=\"{bar_h}\" rx=\"3\" fill=\"#161b22\" stroke=\"#30363d\"/>"
            );
            let bw = ((f.stack_bytes as f64 / max_val) * max_px).clamp(2.0, max_px);
            let _ = writeln!(
                out,
                "  <rect x=\"{bar_x}\" y=\"{bar_y}\" width=\"{bw:.1}\" height=\"{bar_h}\" rx=\"3\" fill=\"{fill}\"/>"
            );
            let val_txt = format!(
                "{} B [{}]",
                f.stack_bytes,
                truncate_label(&f.crate_name, 12)
            );
            let _ = writeln!(
                out,
                "  <text x=\"{val_x}\" y=\"{}\" fill=\"#e6edf3\" font-family=\"ui-monospace,monospace\" font-size=\"11\">{}</text>",
                bar_y + 13,
                escape_xml(&val_txt)
            );
        }

        // Dashed vertical cap threshold line across all bars
        if report.max_function_stack_bytes > 0 {
            let cap_x =
                (bar_x as f64) + (report.max_function_stack_bytes as f64 / max_val) * max_px;
            let y1 = top_pad;
            let y2 = top_pad + (shown.len() as u32) * row_h;
            let _ = writeln!(
                out,
                "  <line x1=\"{cap_x:.1}\" y1=\"{y1}\" x2=\"{cap_x:.1}\" y2=\"{y2}\" stroke=\"#f85149\" stroke-width=\"1.5\" stroke-dasharray=\"4,3\"/>"
            );
        }
    }

    let _ = writeln!(
        out,
        "  <text x=\"18\" y=\"{}\" fill=\"#8b949e\" font-family=\"ui-monospace,monospace\" font-size=\"10\">ELF {} | {} functions | {} exceeded</text>",
        height - 12,
        &report.elf_sha256[..12],
        report.total_functions,
        report.exceeded_count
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

#[allow(clippy::too_many_arguments)]
fn run_stack_budget(
    node_name: &'static str,
    store: &str,
    elf: Artifact,
    max_function_stack_bytes: u64,
    warn_function_stack_bytes: u64,
    require_section: bool,
    top_n: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(node_name))?;
    let fail = |msg: String| StepError::body(node_name, msg);

    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;
    let opts = StackBudgetOptions {
        max_function_stack_bytes,
        warn_function_stack_bytes,
        require_section,
        top_n: usize::try_from(top_n).unwrap_or(DEFAULT_TOP_N),
    };

    let key = KeyBuilder::new(node_name, RECIPE_VERSION)
        .config(
            "max_function_stack_bytes",
            max_function_stack_bytes.to_string(),
        )
        .config(
            "warn_function_stack_bytes",
            warn_function_stack_bytes.to_string(),
        )
        .config("require_section", require_section.to_string())
        .config("top_n", opts.top_n.to_string())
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
            let report = analyze_stack_sizes_bytes(&bytes, opts).map_err(fail)?;

            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "stack budget failed ({:?}): {}",
                    report.status,
                    report.violations.join("; ")
                )));
            }

            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push('\n');
            let md = render_stack_budget_markdown(&report);
            let svg = render_stack_budget_svg(&report);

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

/// Parses LLVM `.stack_sizes` ELF32/ELF64 sections, correlates functions and
/// crates, ranks top-N heaviest stack frames, and emits `stack-budget.json`
/// (`gaia.stack-budget` v1), `stack-budget.md`, and dark-mode `stack-budget.svg`.
#[node(
    id = "gaia.firmware.stack-budget",
    inputs(
        store,
        elf,
        max_function_stack_bytes,
        warn_function_stack_bytes,
        require_section,
        top_n,
        fail_on_violation
    ),
    outputs(report, summary, svg)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_stack_budget(
    store: &str,
    elf: Artifact,
    max_function_stack_bytes: u64,
    warn_function_stack_bytes: u64,
    require_section: bool,
    top_n: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    run_stack_budget(
        GEN_NAME,
        store,
        elf,
        max_function_stack_bytes,
        warn_function_stack_bytes,
        require_section,
        top_n,
        fail_on_violation,
        cx,
    )
}

/// Fail-closed CI gate parsing LLVM `.stack_sizes` ELF32/ELF64 sections and
/// failing whenever any function exceeds `max_function_stack_bytes` (or when
/// `.stack_sizes` is absent and `require_section == true`).
#[node(
    id = "gaia.check.stack-budget",
    inputs(
        store,
        elf,
        max_function_stack_bytes,
        warn_function_stack_bytes,
        require_section,
        top_n
    ),
    outputs(report, summary, svg)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_stack_budget(
    store: &str,
    elf: Artifact,
    max_function_stack_bytes: u64,
    warn_function_stack_bytes: u64,
    require_section: bool,
    top_n: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    run_stack_budget(
        CHECK_NAME,
        store,
        elf,
        max_function_stack_bytes,
        warn_function_stack_bytes,
        require_section,
        top_n,
        true,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::EM_RISCV;

    fn encode_uleb128(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let mut b = (v & 0x7f) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn build_elf32_with_stack_sizes(
        machine: u16,
        funcs: &[(&str, u32, u64)],
        include_section: bool,
    ) -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let mut strtab = vec![0u8];
        let add = |tbl: &mut Vec<u8>, s: &str| -> u32 {
            let off = tbl.len() as u32;
            tbl.extend_from_slice(s.as_bytes());
            tbl.push(0);
            off
        };
        let n_text = add(&mut shstrtab, ".text");
        let n_symtab = add(&mut shstrtab, ".symtab");
        let n_strtab = add(&mut shstrtab, ".strtab");
        let n_stack = add(&mut shstrtab, ".stack_sizes");
        let n_shstr = add(&mut shstrtab, ".shstrtab");

        let mut symtab = vec![0u8; 16]; // STN_UNDEF
        let mut stack_data = Vec::new();
        for &(name, addr, stack_sz) in funcs {
            let noff = add(&mut strtab, name);
            let mut sym = [0u8; 16];
            sym[0..4].copy_from_slice(&noff.to_le_bytes());
            sym[4..8].copy_from_slice(&addr.to_le_bytes());
            sym[8..12].copy_from_slice(&64u32.to_le_bytes());
            sym[12] = (1 << 4) | 2; // STB_GLOBAL | STT_FUNC
            sym[14..16].copy_from_slice(&1u16.to_le_bytes()); // shndx = .text
            symtab.extend_from_slice(&sym);

            stack_data.extend_from_slice(&addr.to_le_bytes());
            encode_uleb128(stack_sz, &mut stack_data);
        }

        let mut buf = vec![0u8; 52];
        let off_text = buf.len() as u32;
        buf.resize(buf.len() + 256, 0x90);
        let off_sym = buf.len() as u32;
        buf.extend_from_slice(&symtab);
        let off_str = buf.len() as u32;
        buf.extend_from_slice(&strtab);
        let off_stack = buf.len() as u32;
        if include_section {
            buf.extend_from_slice(&stack_data);
        }
        let off_shstr = buf.len() as u32;
        buf.extend_from_slice(&shstrtab);
        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        let shoff = buf.len() as u32;
        let shnum: u16 = if include_section { 6 } else { 5 };
        let shstrndx: u16 = if include_section { 5 } else { 4 };

        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1;
        buf[5] = 1;
        buf[6] = 1;
        buf[16..18].copy_from_slice(&2u16.to_le_bytes());
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());
        buf[40..42].copy_from_slice(&52u16.to_le_bytes());
        buf[46..48].copy_from_slice(&40u16.to_le_bytes());
        buf[48..50].copy_from_slice(&shnum.to_le_bytes());
        buf[50..52].copy_from_slice(&shstrndx.to_le_bytes());

        let mut push_sh = |name: u32,
                           kind: u32,
                           flags: u32,
                           addr: u32,
                           off: u32,
                           size: u32,
                           link: u32,
                           ent: u32| {
            let mut sh = [0u8; 40];
            sh[0..4].copy_from_slice(&name.to_le_bytes());
            sh[4..8].copy_from_slice(&kind.to_le_bytes());
            sh[8..12].copy_from_slice(&flags.to_le_bytes());
            sh[12..16].copy_from_slice(&addr.to_le_bytes());
            sh[16..20].copy_from_slice(&off.to_le_bytes());
            sh[20..24].copy_from_slice(&size.to_le_bytes());
            sh[24..28].copy_from_slice(&link.to_le_bytes());
            sh[36..40].copy_from_slice(&ent.to_le_bytes());
            buf.extend_from_slice(&sh);
        };
        push_sh(0, 0, 0, 0, 0, 0, 0, 0);
        push_sh(n_text, 1, 6, 0x4200_0000, off_text, 256, 0, 0);
        push_sh(n_symtab, 2, 0, 0, off_sym, symtab.len() as u32, 3, 16);
        push_sh(n_strtab, 3, 0, 0, off_str, strtab.len() as u32, 0, 0);
        if include_section {
            push_sh(n_stack, 1, 0, 0, off_stack, stack_data.len() as u32, 0, 0);
        }
        push_sh(n_shstr, 3, 0, 0, off_shstr, shstrtab.len() as u32, 0, 0);
        buf
    }

    #[test]
    fn parses_stack_sizes_uleb128_correlates_crates_renders_dark_svg_and_enforces_caps() {
        let elf = build_elf32_with_stack_sizes(
            EM_RISCV,
            &[
                (
                    "_ZN6vision11detect_tags17h1234567890abcdefE",
                    0x4200_0000,
                    3072,
                ),
                ("_RNvCs1234_3dsp10filter_row", 0x4200_0040, 1536),
                ("irq_handler", 0x4200_0080, 128),
            ],
            true,
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let elf_path = root.join("fw.elf");
        std::fs::write(&elf_path, &elf).expect("w elf");

        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let run = |store: &Store, sp: &str| {
            let art = Artifact {
                kind: ArtifactKind::parse("elf"),
                object: store.put_file(&elf_path).expect("put elf").into(),
            };
            check_stack_budget(sp, art, 4096, 2048, true, 20, &Ctx::new()).expect("check pass")
        };

        let (rep_a, md_a, svg_a) = run(&store_a, &sa);
        let (rep_b, md_b, svg_b) = run(&store_b, &sb);
        assert_eq!(rep_a.object, rep_b.object, "JSON must reproduce");
        assert_eq!(md_a.object, md_b.object, "MD must reproduce");
        assert_eq!(svg_a.object, svg_b.object, "SVG must reproduce");

        let rep: StackBudgetReport = serde_json::from_slice(
            &std::fs::read(rep_a.object.path_in(&store_a).expect("rep")).expect("read rep"),
        )
        .expect("parse rep");
        assert_eq!(rep.format, STACK_BUDGET_FORMAT);
        assert_eq!(rep.version, STACK_BUDGET_VERSION);
        assert!(rep.passed);
        assert_eq!(rep.status, StackBudgetStatus::Ok);
        assert!(rep.section_present);
        assert_eq!(rep.total_functions, 3);
        assert_eq!(rep.max_stack_bytes, 3072);
        assert_eq!(rep.top_functions[0].crate_name, "vision");
        assert_eq!(rep.top_functions[1].crate_name, "dsp");
        assert_eq!(rep.top_functions[2].crate_name, "[c/asm]");

        let svg = std::fs::read_to_string(svg_a.object.path_in(&store_a).expect("svg"))
            .expect("read svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("#0d1117"));
        assert!(svg.contains("Gaia ELF Stack Frame Budget"));
        assert!(svg.contains("3072 B"));
        assert!(!svg.contains("<script"));
        assert!(!svg.contains(&root.display().to_string()));

        // Fail closed when a function exceeds max_function_stack_bytes (2048 B < 3072 B)!
        let art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&elf_path).expect("put").into(),
        };
        let err = check_stack_budget(&sa, art.clone(), 2048, 1024, true, 20, &Ctx::new())
            .expect_err("overrun must fail closed");
        assert!(err.to_string().contains("3072 B"), "{err}");

        // Explicit missing_section handling when .stack_sizes is absent
        let no_sec_elf = build_elf32_with_stack_sizes(EM_ARM, &[("foo", 0x0800_0001, 256)], false);
        let no_sec_p = root.join("no-sec.elf");
        std::fs::write(&no_sec_p, &no_sec_elf).expect("w no-sec");
        let no_sec_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&no_sec_p).expect("put no-sec").into(),
        };
        let err_req = check_stack_budget(&sa, no_sec_art.clone(), 4096, 0, true, 20, &Ctx::new())
            .expect_err("require_section=true must fail when absent");
        assert!(err_req.to_string().contains(".stack_sizes"), "{err_req}");

        let (miss_rep, _, _) = check_stack_budget(&sa, no_sec_art, 4096, 0, false, 20, &Ctx::new())
            .expect("require_section=false reports missing_section cleanly");
        let mr: StackBudgetReport = serde_json::from_slice(
            &std::fs::read(miss_rep.object.path_in(&store_a).expect("mr")).expect("read mr"),
        )
        .expect("parse mr");
        assert!(mr.passed);
        assert!(!mr.section_present);
        assert_eq!(mr.status, StackBudgetStatus::MissingSection);
    }
}
