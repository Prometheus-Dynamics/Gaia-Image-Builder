//! `gaia.firmware.symbol-audit` & `gaia.check.symbol-audit`: pure-Rust,
//! zero-unsafe ELF32/ELF64 `.symtab` / `.dynsym` / `.strtab` hot-path symbol
//! auditor (schema `gaia.symbol-audit` v1).
//!
//! Directly parses ELF32 and ELF64 binaries (little-endian and big-endian,
//! zero external `nm`/`llvm-nm` tools) and enforces reusable embedded hot-path
//! invariant profiles:
//! - `no-soft-f64`: software IEEE-754 double-precision helpers (`__adddf3`,
//!   `__muldf3`, `__divdf3`, `__subdf3`, `__extendsfdf2`, `__truncdfsf2`,
//!   `__aeabi_d*`, etc.)
//! - `no-soft-f32`: software IEEE-754 single-precision helpers (`__addsf3`,
//!   `__mulsf3`, `__divsf3`, `__subsf3`, `__aeabi_f*`, etc.)
//! - `no-u64-div`: 64-bit software integer div/mod (`__udivdi3`, `__divdi3`,
//!   `__umoddi3`, `__moddi3`, `__udivmoddi4`, `__aeabi_uldivmod`, etc.)
//! - `no-i128-mul`: 128-bit software mul/div/mod/shift (`__multi3`,
//!   `__udivti3`, `__divti3`, `__umodti3`, `__modti3`, etc.)
//! - `no-core-fmt`: Rust `core::fmt::*` formatting machinery (demangled,
//!   legacy `_ZN4core3fmt...`, and RFC 2603 v0 `_R...4core3fmt...`)
//!
//! Also supports custom `forbidden_prefixes`, `forbidden_exact`, and
//! `allowlist` patterns, emitting deterministic `symbol-audit.json` and
//! `symbol-audit.md` with every offending symbol's size, section, table,
//! demangled crate, and matched rule.

use crate::bloat::extract_crate_name;
use crate::elf::{machine_name, symbol_matches_pattern};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const AUDIT_NAME: &str = "gaia.firmware.symbol-audit";
const CHECK_NAME: &str = "gaia.check.symbol-audit";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "symbol-audit.json";
const SUMMARY_FILE: &str = "symbol-audit.md";

/// Schema identifier of [`SymbolAuditReport`].
pub const SYMBOL_AUDIT_FORMAT: &str = "gaia.symbol-audit";
/// Schema version of [`SymbolAuditReport`].
pub const SYMBOL_AUDIT_VERSION: u32 = 1;

/// Built-in reusable hot-path invariant profiles accepted by `profiles`.
pub const SUPPORTED_SYMBOL_AUDIT_PROFILES: &[&str] = &[
    "no-core-fmt",
    "no-i128-mul",
    "no-soft-f32",
    "no-soft-f64",
    "no-u64-div",
];

const SOFT_F64_EXACT: &[&str] = &[
    "__adddf3",
    "__subdf3",
    "__muldf3",
    "__divdf3",
    "__negdf2",
    "__eqdf2",
    "__nedf2",
    "__ltdf2",
    "__ledf2",
    "__gtdf2",
    "__gedf2",
    "__unorddf2",
    "__cmpdf2",
    "__extendsfdf2",
    "__truncdfsf2",
    "__fixdfsi",
    "__fixdfdi",
    "__fixunsdfsi",
    "__fixunsdfdi",
    "__floatsidf",
    "__floatdidf",
    "__floatunsidf",
    "__floatundidf",
    "__powidf2",
    "__aeabi_dadd",
    "__aeabi_dsub",
    "__aeabi_drsub",
    "__aeabi_dmul",
    "__aeabi_ddiv",
    "__aeabi_dcmpeq",
    "__aeabi_dcmplt",
    "__aeabi_dcmple",
    "__aeabi_dcmpge",
    "__aeabi_dcmpgt",
    "__aeabi_dcmpun",
    "__aeabi_f2d",
    "__aeabi_d2f",
    "__aeabi_d2iz",
    "__aeabi_d2uiz",
    "__aeabi_d2lz",
    "__aeabi_d2ulz",
    "__aeabi_i2d",
    "__aeabi_ui2d",
    "__aeabi_l2d",
    "__aeabi_ul2d",
];

const SOFT_F32_EXACT: &[&str] = &[
    "__addsf3",
    "__subsf3",
    "__mulsf3",
    "__divsf3",
    "__negsf2",
    "__eqsf2",
    "__nesf2",
    "__ltsf2",
    "__lesf2",
    "__gtsf2",
    "__gesf2",
    "__unordsf2",
    "__cmpsf2",
    "__fixsfsi",
    "__fixsfdi",
    "__fixunssfsi",
    "__fixunssfdi",
    "__floatsisf",
    "__floatdisf",
    "__floatunsisf",
    "__floatundisf",
    "__powisf2",
    "__aeabi_fadd",
    "__aeabi_fsub",
    "__aeabi_frsub",
    "__aeabi_fmul",
    "__aeabi_fdiv",
    "__aeabi_fcmpeq",
    "__aeabi_fcmplt",
    "__aeabi_fcmple",
    "__aeabi_fcmpge",
    "__aeabi_fcmpgt",
    "__aeabi_fcmpun",
    "__aeabi_f2iz",
    "__aeabi_f2uiz",
    "__aeabi_f2lz",
    "__aeabi_f2ulz",
    "__aeabi_i2f",
    "__aeabi_ui2f",
    "__aeabi_l2f",
    "__aeabi_ul2f",
];

const U64_DIV_EXACT: &[&str] = &[
    "__udivdi3",
    "__divdi3",
    "__umoddi3",
    "__moddi3",
    "__udivmoddi4",
    "__divmoddi4",
    "__aeabi_uldivmod",
    "__aeabi_ldivmod",
];

const I128_MUL_EXACT: &[&str] = &[
    "__multi3",
    "__udivti3",
    "__divti3",
    "__umodti3",
    "__modti3",
    "__udivmodti4",
    "__divmodti4",
    "__ashlti3",
    "__ashrti3",
    "__lshrti3",
];

/// Declarative rule set for [`audit_elf_symbols_bytes`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SymbolAuditRules {
    pub profiles: Vec<String>,
    pub forbidden_prefixes: Vec<String>,
    pub forbidden_exact: Vec<String>,
    pub allowlist: Vec<String>,
}

/// One offending symbol matched by an invariant profile or custom rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolAuditFinding {
    pub name: String,
    pub crate_name: String,
    pub table: String,
    pub section: String,
    pub size_bytes: u64,
    pub defined: bool,
    pub rule: String,
}

/// Per-crate offending symbol rollup inside [`SymbolAuditReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolAuditCrateSummary {
    pub crate_name: String,
    pub offending_count: usize,
    pub offending_bytes: u64,
}

/// Deterministic ELF symbol audit report (`symbol-audit.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolAuditReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub arch: String,
    pub class: String,
    pub endian: String,
    pub elf_sha256: String,
    pub profiles: Vec<String>,
    pub total_symbols_scanned: usize,
    pub symtab_symbols: usize,
    pub dynsym_symbols: usize,
    pub offending_count: usize,
    pub offending_bytes: u64,
    pub allowlisted_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offending: Vec<SymbolAuditFinding>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offending_crates: Vec<SymbolAuditCrateSummary>,
}

fn parse_token_list(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = raw
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Parses and validates comma/whitespace-separated profile names against
/// [`SUPPORTED_SYMBOL_AUDIT_PROFILES`].
pub fn parse_symbol_audit_profiles(raw: &str) -> Result<Vec<String>, String> {
    let list = parse_token_list(raw);
    for p in &list {
        if !SUPPORTED_SYMBOL_AUDIT_PROFILES.contains(&p.as_str()) {
            return Err(format!(
                "unknown symbol-audit profile `{p}` (supported: {})",
                SUPPORTED_SYMBOL_AUDIT_PROFILES.join(", ")
            ));
        }
    }
    Ok(list)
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

struct ElfReader<'a> {
    bytes: &'a [u8],
    le: bool,
}

impl<'a> ElfReader<'a> {
    fn u16(&self, off: u64) -> Result<u16, String> {
        let s = self.slice(off, 2)?;
        Ok(if self.le {
            u16::from_le_bytes([s[0], s[1]])
        } else {
            u16::from_be_bytes([s[0], s[1]])
        })
    }

    fn u32(&self, off: u64) -> Result<u32, String> {
        let s = self.slice(off, 4)?;
        Ok(if self.le {
            u32::from_le_bytes([s[0], s[1], s[2], s[3]])
        } else {
            u32::from_be_bytes([s[0], s[1], s[2], s[3]])
        })
    }

    fn u64(&self, off: u64) -> Result<u64, String> {
        let s = self.slice(off, 8)?;
        Ok(if self.le {
            u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
        } else {
            u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
        })
    }

    fn slice(&self, off: u64, len: usize) -> Result<&'a [u8], String> {
        let start = usize::try_from(off).map_err(|_| "ELF offset exceeds usize".to_string())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "ELF slice length overflow".to_string())?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| format!("ELF slice {start:#x}..{end:#x} out of bounds"))
    }
}

fn cstr_at(tab: &[u8], off: usize) -> String {
    match tab.get(off..) {
        Some(tail) => {
            let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
            String::from_utf8_lossy(&tail[..nul]).into_owned()
        }
        None => String::new(),
    }
}

fn matches_core_fmt(sym: &str) -> bool {
    if sym.contains("core::fmt::") || sym.starts_with("core::fmt::") {
        return true;
    }
    // Legacy Rust mangling: `_ZN4core3fmt...` or `<T as core::fmt::...>` (`4core3fmt`)
    if sym.contains("4core3fmt") {
        return true;
    }
    // RFC 2603 v0 mangling: `_R...4core...3fmt` (e.g. `_RNvNtCs1234_4core3fmt5write`)
    if sym.starts_with("_R")
        && let Some(pos) = sym.find("4core")
        && sym[pos + 5..].starts_with("3fmt")
    {
        return true;
    }
    false
}

fn matches_profile(profile: &str, sym: &str) -> bool {
    let bare = sym.strip_prefix('_').unwrap_or(sym);
    let check_exact = |list: &[&str]| list.contains(&sym) || list.contains(&bare);
    match profile {
        "no-soft-f64" => check_exact(SOFT_F64_EXACT),
        "no-soft-f32" => check_exact(SOFT_F32_EXACT),
        "no-u64-div" => check_exact(U64_DIV_EXACT),
        "no-i128-mul" => check_exact(I128_MUL_EXACT),
        "no-core-fmt" => matches_core_fmt(sym),
        _ => false,
    }
}

fn match_symbol_violation(sym: &str, rules: &SymbolAuditRules) -> Option<String> {
    for p in &rules.profiles {
        if matches_profile(p, sym) {
            return Some(format!("profile:{p}"));
        }
    }
    for exact in &rules.forbidden_exact {
        if sym == exact {
            return Some(format!("exact:{exact}"));
        }
    }
    for pref in &rules.forbidden_prefixes {
        if pref.contains('*') {
            if symbol_matches_pattern(sym, pref) {
                return Some(format!("prefix:{pref}"));
            }
        } else if sym.starts_with(pref.as_str()) {
            return Some(format!("prefix:{pref}"));
        }
    }
    None
}

fn is_allowlisted(sym: &str, allowlist: &[String]) -> bool {
    allowlist.iter().any(|pat| {
        if pat.contains('*') {
            symbol_matches_pattern(sym, pat)
        } else {
            sym == pat
        }
    })
}

/// Directly inspects ELF32/ELF64 `.symtab` and `.dynsym` (with `.strtab`/`.dynstr`)
/// in pure Rust against `rules`, returning a deterministic [`SymbolAuditReport`].
pub fn audit_elf_symbols_bytes(
    bytes: &[u8],
    rules: &SymbolAuditRules,
) -> Result<SymbolAuditReport, String> {
    if bytes.len() < 52 || &bytes[0..4] != b"\x7fELF" {
        return Err("input is not a valid ELF32/ELF64 binary".into());
    }
    let is64 = match bytes[4] {
        1 => false,
        2 => true,
        other => return Err(format!("unsupported ELF class {other}")),
    };
    let le = match bytes[5] {
        1 => true,
        2 => false,
        other => return Err(format!("unsupported ELF endianness {other}")),
    };
    if is64 && bytes.len() < 64 {
        return Err("truncated ELF64 header".into());
    }

    for p in &rules.profiles {
        if !SUPPORTED_SYMBOL_AUDIT_PROFILES.contains(&p.as_str()) {
            return Err(format!(
                "unknown symbol-audit profile `{p}` (supported: {})",
                SUPPORTED_SYMBOL_AUDIT_PROFILES.join(", ")
            ));
        }
    }

    let r = ElfReader { bytes, le };
    let machine = r.u16(18)?;
    let (shoff, shentsize, shnum, shstrndx) = if is64 {
        (
            r.u64(40)?,
            u64::from(r.u16(58)?),
            usize::from(r.u16(60)?),
            usize::from(r.u16(62)?),
        )
    } else {
        (
            u64::from(r.u32(32)?),
            u64::from(r.u16(46)?),
            usize::from(r.u16(48)?),
            usize::from(r.u16(50)?),
        )
    };

    struct RawSec {
        name_off: u32,
        sh_type: u32,
        offset: u64,
        size: u64,
        link: u32,
        entsize: u64,
    }
    let min_shent = if is64 { 64u64 } else { 40u64 };
    let mut secs = Vec::with_capacity(shnum);
    if shnum > 0 && shoff > 0 {
        if shentsize < min_shent {
            return Err(format!("invalid ELF section header size {shentsize}"));
        }
        for i in 0..shnum {
            let base = shoff
                .checked_add((i as u64).saturating_mul(shentsize))
                .ok_or_else(|| "ELF section header offset overflow".to_string())?;
            let (name_off, sh_type, offset, size, link, entsize) = if is64 {
                (
                    r.u32(base)?,
                    r.u32(base + 4)?,
                    r.u64(base + 24)?,
                    r.u64(base + 32)?,
                    r.u32(base + 40)?,
                    r.u64(base + 56)?,
                )
            } else {
                (
                    r.u32(base)?,
                    r.u32(base + 4)?,
                    u64::from(r.u32(base + 16)?),
                    u64::from(r.u32(base + 20)?),
                    r.u32(base + 24)?,
                    u64::from(r.u32(base + 36)?),
                )
            };
            secs.push(RawSec {
                name_off,
                sh_type,
                offset,
                size,
                link,
                entsize,
            });
        }
    }

    let shstrtab: &[u8] = if let Some(s) = secs.get(shstrndx) {
        let len = usize::try_from(s.size).map_err(|_| "shstrtab size overflow".to_string())?;
        r.slice(s.offset, len)?
    } else {
        &[]
    };
    let sec_names: Vec<String> = secs
        .iter()
        .map(|s| cstr_at(shstrtab, s.name_off as usize))
        .collect();

    const SHT_SYMTAB: u32 = 2;
    const SHT_DYNSYM: u32 = 11;
    const STT_SECTION: u8 = 3;
    const STT_FILE: u8 = 4;

    let mut symtab_symbols = 0usize;
    let mut dynsym_symbols = 0usize;
    let mut allowlisted_count = 0usize;
    let mut offending: Vec<SymbolAuditFinding> = Vec::new();
    let mut seen_findings: BTreeSet<(String, String, String, u64, String)> = BTreeSet::new();

    for (sec_idx, sec) in secs.iter().enumerate() {
        if sec.sh_type != SHT_SYMTAB && sec.sh_type != SHT_DYNSYM {
            continue;
        }
        let table_name = if sec.sh_type == SHT_DYNSYM {
            ".dynsym"
        } else {
            ".symtab"
        };
        let min_ent = if is64 { 24u64 } else { 16u64 };
        let ent_sz = if sec.entsize == 0 {
            min_ent
        } else {
            sec.entsize
        };
        if ent_sz < min_ent {
            return Err(format!(
                "invalid {table_name} entry size {ent_sz} in section {sec_idx}"
            ));
        }
        let strtab_sec = secs
            .get(sec.link as usize)
            .ok_or_else(|| format!("{table_name} links to out-of-bounds strtab {}", sec.link))?;
        let str_len =
            usize::try_from(strtab_sec.size).map_err(|_| "strtab size overflow".to_string())?;
        let strtab = r.slice(strtab_sec.offset, str_len)?;

        let count = sec.size / ent_sz;
        for idx in 0..count {
            let base = sec
                .offset
                .checked_add(idx.saturating_mul(ent_sz))
                .ok_or_else(|| format!("{table_name} entry offset overflow"))?;
            let (st_name, st_info, st_shndx, st_size) = if is64 {
                (
                    r.u32(base)?,
                    r.slice(base + 4, 1)?[0],
                    r.u16(base + 6)?,
                    r.u64(base + 16)?,
                )
            } else {
                (
                    r.u32(base)?,
                    r.slice(base + 12, 1)?[0],
                    r.u16(base + 14)?,
                    u64::from(r.u32(base + 8)?),
                )
            };
            let sym_type = st_info & 0x0F;
            if sym_type == STT_SECTION || sym_type == STT_FILE {
                continue;
            }
            let name = cstr_at(strtab, st_name as usize);
            if name.is_empty() {
                continue;
            }
            if sec.sh_type == SHT_DYNSYM {
                dynsym_symbols += 1;
            } else {
                symtab_symbols += 1;
            }

            let Some(rule) = match_symbol_violation(&name, rules) else {
                continue;
            };
            if is_allowlisted(&name, &rules.allowlist) {
                allowlisted_count += 1;
                continue;
            }
            let defined = st_shndx != 0;
            let section = if !defined {
                "[undef]".into()
            } else if usize::from(st_shndx) < sec_names.len() {
                sec_names[usize::from(st_shndx)].clone()
            } else {
                format!("[shndx:{st_shndx:#x}]")
            };
            let dedup_key = (
                table_name.to_string(),
                name.clone(),
                section.clone(),
                st_size,
                rule.clone(),
            );
            if seen_findings.insert(dedup_key) {
                let crate_name = extract_crate_name(&name);
                offending.push(SymbolAuditFinding {
                    name,
                    crate_name,
                    table: table_name.into(),
                    section,
                    size_bytes: st_size,
                    defined,
                    rule,
                });
            }
        }
    }

    offending.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.rule.cmp(&b.rule))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.table.cmp(&b.table))
    });

    let mut by_crate: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut offending_bytes = 0u64;
    for f in &offending {
        offending_bytes = offending_bytes.saturating_add(f.size_bytes);
        let e = by_crate.entry(f.crate_name.clone()).or_insert((0, 0));
        e.0 += 1;
        e.1 = e.1.saturating_add(f.size_bytes);
    }
    let mut offending_crates: Vec<SymbolAuditCrateSummary> = by_crate
        .into_iter()
        .map(
            |(crate_name, (offending_count, offending_bytes))| SymbolAuditCrateSummary {
                crate_name,
                offending_count,
                offending_bytes,
            },
        )
        .collect();
    offending_crates.sort_by(|a, b| {
        b.offending_bytes
            .cmp(&a.offending_bytes)
            .then_with(|| b.offending_count.cmp(&a.offending_count))
            .then_with(|| a.crate_name.cmp(&b.crate_name))
    });

    let mut sorted_profiles = rules.profiles.clone();
    sorted_profiles.sort();
    sorted_profiles.dedup();

    Ok(SymbolAuditReport {
        format: SYMBOL_AUDIT_FORMAT.into(),
        version: SYMBOL_AUDIT_VERSION,
        passed: offending.is_empty(),
        arch: machine_name(machine).into(),
        class: if is64 { "ELF64" } else { "ELF32" }.into(),
        endian: if le { "little" } else { "big" }.into(),
        elf_sha256: Digest::of_bytes(bytes).hex(),
        profiles: sorted_profiles,
        total_symbols_scanned: symtab_symbols + dynsym_symbols,
        symtab_symbols,
        dynsym_symbols,
        offending_count: offending.len(),
        offending_bytes,
        allowlisted_count,
        offending,
        offending_crates,
    })
}

/// Renders [`SymbolAuditReport`] as deterministic PR-ready Markdown.
pub fn render_symbol_audit_markdown(report: &SymbolAuditReport) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(
        out,
        "# Firmware ELF Hot-Path Symbol Audit ({}) — **{}**\n",
        report.arch,
        if report.passed { "PASS" } else { "FAIL" }
    );
    let _ = writeln!(
        out,
        "- ELF: `{}` ({}, {}) | Scanned: {} symbols (`.symtab`: {}, `.dynsym`: {}) | Allowlisted: {}",
        &report.elf_sha256[..12.min(report.elf_sha256.len())],
        report.class,
        report.endian,
        report.total_symbols_scanned,
        report.symtab_symbols,
        report.dynsym_symbols,
        report.allowlisted_count
    );
    let _ = writeln!(
        out,
        "- Profiles: {} | Offending: **{} symbol(s)** (**{} B**)\n",
        if report.profiles.is_empty() {
            "(custom rules only)".into()
        } else {
            report.profiles.join(", ")
        },
        report.offending_count,
        report.offending_bytes
    );

    if report.offending.is_empty() {
        out.push_str("_Zero forbidden symbols detected._\n");
        return out;
    }

    if !report.offending_crates.is_empty() {
        out.push_str("## Offending Crates\n\n");
        out.push_str("| Crate | Offending Symbols | Offending Bytes |\n");
        out.push_str("| --- | ---: | ---: |\n");
        for c in &report.offending_crates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} |",
                c.crate_name, c.offending_count, c.offending_bytes
            );
        }
        out.push('\n');
    }

    out.push_str("## Offending Symbols\n\n");
    out.push_str("| Rule | Symbol | Crate | Table | Section | Size (B) |\n");
    out.push_str("| --- | --- | --- | --- | --- | ---: |\n");
    for f in &report.offending {
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | `{}` | `{}` | {} |",
            f.rule, f.name, f.crate_name, f.table, f.section, f.size_bytes
        );
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn run_symbol_audit_step(
    step_name: &'static str,
    store: &str,
    elf: Artifact,
    profiles: &str,
    forbidden_prefixes: &str,
    forbidden_exact: &str,
    allowlist: &str,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(step_name))?;
    let fail = |msg: String| StepError::body(step_name, msg);
    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;

    let parsed_profiles = parse_symbol_audit_profiles(profiles).map_err(fail)?;
    let rules = SymbolAuditRules {
        profiles: parsed_profiles,
        forbidden_prefixes: parse_token_list(forbidden_prefixes),
        forbidden_exact: parse_token_list(forbidden_exact),
        allowlist: parse_token_list(allowlist),
    };

    let key = KeyBuilder::new(step_name, RECIPE_VERSION)
        .config("profiles", rules.profiles.join(","))
        .config("forbidden_prefixes", rules.forbidden_prefixes.join(","))
        .config("forbidden_exact", rules.forbidden_exact.join(","))
        .config("allowlist", rules.allowlist.join(","))
        .config(
            "fail_on_violation",
            if fail_on_violation { "true" } else { "false" },
        )
        .input("elf", elf_obj.digest)
        .finish();

    let made = Step::new(&store, cx, step_name, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let elf_p = resolve_artifact_file(&store.path(&elf_obj)).map_err(fail)?;
            let bytes = std::fs::read(&elf_p).map_err(|e| fail(format!("reading elf: {e}")))?;
            let report = audit_elf_symbols_bytes(&bytes, &rules).map_err(fail)?;
            if fail_on_violation && !report.passed {
                let preview: Vec<String> = report
                    .offending
                    .iter()
                    .take(8)
                    .map(|f| {
                        format!(
                            "{} [{}] ({} B, crate {})",
                            f.name, f.rule, f.size_bytes, f.crate_name
                        )
                    })
                    .collect();
                return Err(fail(format!(
                    "symbol audit failed ({} offending symbol(s), {} B): {}",
                    report.offending_count,
                    report.offending_bytes,
                    preview.join("; ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_symbol_audit_markdown(&report);
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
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

/// Pure-Rust ELF32/ELF64 `.symtab`/`.dynsym` hot-path symbol auditor node
/// emitting `symbol-audit.json` (`report`) and `symbol-audit.md` (`summary`),
/// with configurable `fail_on_violation`.
#[node(
    id = "gaia.firmware.symbol-audit",
    inputs(
        store,
        elf,
        profiles,
        forbidden_prefixes,
        forbidden_exact,
        allowlist,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_symbol_audit(
    store: &str,
    elf: Artifact,
    profiles: &str,
    forbidden_prefixes: &str,
    forbidden_exact: &str,
    allowlist: &str,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_symbol_audit_step(
        AUDIT_NAME,
        store,
        elf,
        profiles,
        forbidden_prefixes,
        forbidden_exact,
        allowlist,
        fail_on_violation,
        cx,
    )
}

/// Strictly fail-closed ELF32/ELF64 hot-path symbol audit checker node that
/// always fails the build on any forbidden symbol violation, emitting
/// `symbol-audit.json` (`report`) and `symbol-audit.md` (`summary`).
#[node(
    id = "gaia.check.symbol-audit",
    inputs(store, elf, profiles, forbidden_prefixes, forbidden_exact, allowlist),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_symbol_audit(
    store: &str,
    elf: Artifact,
    profiles: &str,
    forbidden_prefixes: &str,
    forbidden_exact: &str,
    allowlist: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_symbol_audit_step(
        CHECK_NAME,
        store,
        elf,
        profiles,
        forbidden_prefixes,
        forbidden_exact,
        allowlist,
        true,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::EM_RISCV;

    fn build_elf32_sym_dynsym(
        symtab_syms: &[(&str, u16, u32)],
        dynsym_syms: &[(&str, u16, u32)],
    ) -> Vec<u8> {
        let mut shstr = vec![0u8];
        let add_str = |tbl: &mut Vec<u8>, s: &str| -> u32 {
            let off = tbl.len() as u32;
            tbl.extend_from_slice(s.as_bytes());
            tbl.push(0);
            off
        };
        let n_text = add_str(&mut shstr, ".text");
        let n_symtab = add_str(&mut shstr, ".symtab");
        let n_strtab = add_str(&mut shstr, ".strtab");
        let n_dynsym = add_str(&mut shstr, ".dynsym");
        let n_dynstr = add_str(&mut shstr, ".dynstr");
        let n_shstrtab = add_str(&mut shstr, ".shstrtab");

        let make_sym_sec = |list: &[(&str, u16, u32)]| -> (Vec<u8>, Vec<u8>) {
            let mut st = vec![0u8];
            let mut syms = vec![0u8; 16];
            for &(name, shndx, sz) in list {
                let noff = add_str(&mut st, name);
                let mut rec = [0u8; 16];
                rec[0..4].copy_from_slice(&noff.to_le_bytes());
                rec[8..12].copy_from_slice(&sz.to_le_bytes());
                rec[12] = (1 << 4) | 2;
                rec[14..16].copy_from_slice(&shndx.to_le_bytes());
                syms.extend_from_slice(&rec);
            }
            (syms, st)
        };
        let (symtab, strtab) = make_sym_sec(symtab_syms);
        let (dynsym, dynstr) = make_sym_sec(dynsym_syms);

        let mut buf = vec![0u8; 52];
        let align4 = |b: &mut Vec<u8>| {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
        };
        let off_text = buf.len() as u32;
        buf.extend(std::iter::repeat_n(0x13u8, 256));
        align4(&mut buf);
        let off_symtab = buf.len() as u32;
        buf.extend_from_slice(&symtab);
        align4(&mut buf);
        let off_strtab = buf.len() as u32;
        buf.extend_from_slice(&strtab);
        align4(&mut buf);
        let off_dynsym = buf.len() as u32;
        buf.extend_from_slice(&dynsym);
        align4(&mut buf);
        let off_dynstr = buf.len() as u32;
        buf.extend_from_slice(&dynstr);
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
        push_shdr(&mut buf, 0, 0, 0, 0, 0, 0, 0); // 0 NULL
        push_shdr(&mut buf, n_text, 1, 6, off_text, 256, 0, 0); // 1 .text
        push_shdr(
            &mut buf,
            n_symtab,
            2,
            0,
            off_symtab,
            symtab.len() as u32,
            3,
            16,
        ); // 2 .symtab
        push_shdr(
            &mut buf,
            n_strtab,
            3,
            0,
            off_strtab,
            strtab.len() as u32,
            0,
            0,
        ); // 3 .strtab
        push_shdr(
            &mut buf,
            n_dynsym,
            11,
            2,
            off_dynsym,
            dynsym.len() as u32,
            5,
            16,
        ); // 4 .dynsym
        push_shdr(
            &mut buf,
            n_dynstr,
            3,
            2,
            off_dynstr,
            dynstr.len() as u32,
            0,
            0,
        ); // 5 .dynstr
        push_shdr(
            &mut buf,
            n_shstrtab,
            3,
            0,
            off_shstrtab,
            shstr.len() as u32,
            0,
            0,
        ); // 6 .shstrtab

        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1;
        buf[5] = 1;
        buf[6] = 1;
        buf[16..18].copy_from_slice(&2u16.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());
        buf[40..42].copy_from_slice(&52u16.to_le_bytes());
        buf[46..48].copy_from_slice(&40u16.to_le_bytes());
        buf[48..50].copy_from_slice(&7u16.to_le_bytes());
        buf[50..52].copy_from_slice(&6u16.to_le_bytes());
        buf
    }

    #[test]
    fn audits_symtab_and_dynsym_enforces_hot_path_profiles_and_allowlist_reproducibly() {
        let clean_elf = build_elf32_sym_dynsym(
            &[
                ("_ZN3dsp10fast_inner17h1111111111111111E", 1, 180),
                ("_ZN3hal4tick17h2222222222222222E", 1, 64),
            ],
            &[],
        );
        let dirty_elf = build_elf32_sym_dynsym(
            &[
                ("_ZN3dsp10fast_inner17h1111111111111111E", 1, 180),
                ("__adddf3", 1, 412),
                ("__mulsf3", 1, 220),
                ("__udivdi3", 1, 310),
                ("__multi3", 1, 140),
                ("_ZN4core3fmt5write17h9999999999999999E", 1, 980),
                ("_RNvNtCs1234_4core3fmt3num", 1, 320),
                ("alloc_panic_debug", 1, 96),
            ],
            &[("__divdf3", 0, 0)],
        );

        let work = tempfile::tempdir().expect("tempdir");
        let clean_p = work.path().join("clean.elf");
        let dirty_p = work.path().join("dirty.elf");
        std::fs::write(&clean_p, &clean_elf).expect("w clean");
        std::fs::write(&dirty_p, &dirty_elf).expect("w dirty");

        let sa_path = work.path().join("a/store");
        let sb_path = work.path().join("b/store");
        let store_a = Store::open(&sa_path).expect("a");
        let store_b = Store::open(&sb_path).expect("b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let all_profiles = "no-soft-f64,no-soft-f32,no-u64-div,no-i128-mul,no-core-fmt";

        let put = |store: &Store, p: &Path| Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store.put_file(p).expect("put").into(),
        };

        // 1) Clean ELF passes strictly fail-closed `gaia.check.symbol-audit` reproducibly across stores!
        let (ra, ma) = check_symbol_audit(
            &sa,
            put(&store_a, &clean_p),
            all_profiles,
            "alloc_panic_*",
            "",
            "",
            &Ctx::new(),
        )
        .expect("clean pass a");
        let (rb, mb) = check_symbol_audit(
            &sb,
            put(&store_b, &clean_p),
            all_profiles,
            "alloc_panic_*",
            "",
            "",
            &Ctx::new(),
        )
        .expect("clean pass b");
        assert_eq!(ra.object, rb.object);
        assert_eq!(ma.object, mb.object);

        let clean_rep: SymbolAuditReport = serde_json::from_slice(
            &std::fs::read(ra.object.path_in(&store_a).expect("ra")).expect("read ra"),
        )
        .expect("parse ra");
        assert_eq!(clean_rep.format, SYMBOL_AUDIT_FORMAT);
        assert_eq!(clean_rep.version, SYMBOL_AUDIT_VERSION);
        assert!(clean_rep.passed);
        assert_eq!(clean_rep.offending_count, 0);
        assert_eq!(clean_rep.total_symbols_scanned, 2);

        // 2) Dirty ELF fails closed under `gaia.check.symbol-audit`.
        let err = check_symbol_audit(
            &sa,
            put(&store_a, &dirty_p),
            all_profiles,
            "alloc_panic_*",
            "",
            "",
            &Ctx::new(),
        )
        .expect_err("dirty ELF must fail closed");
        assert!(err.to_string().contains("symbol audit failed"), "{err}");

        // 3) Report-only `gaia.firmware.symbol-audit` (`fail_on_violation = false`) surfaces all
        //    offending symbols across BOTH `.symtab` and `.dynsym`, while respecting `allowlist`!
        let (dirty_rep_art, dirty_md_art) = firmware_symbol_audit(
            &sa,
            put(&store_a, &dirty_p),
            all_profiles,
            "alloc_panic_*",
            "",
            "__multi3",
            false,
            &Ctx::new(),
        )
        .expect("report-only dirty audit");
        let dirty_rep: SymbolAuditReport = serde_json::from_slice(
            &std::fs::read(dirty_rep_art.object.path_in(&store_a).expect("dr")).expect("read dr"),
        )
        .expect("parse dr");
        assert!(!dirty_rep.passed);
        assert_eq!(dirty_rep.symtab_symbols, 8);
        assert_eq!(dirty_rep.dynsym_symbols, 1);
        assert_eq!(dirty_rep.allowlisted_count, 1);
        // 7 offending: __adddf3, __mulsf3, __udivdi3, legacy core::fmt, v0 core::fmt, alloc_panic_debug, dynsym __divdf3 (__multi3 allowlisted).
        assert_eq!(dirty_rep.offending_count, 7);
        assert!(
            dirty_rep
                .offending
                .iter()
                .any(|f| f.name == "__divdf3" && f.table == ".dynsym" && !f.defined)
        );
        assert!(
            dirty_rep
                .offending
                .iter()
                .any(|f| f.name == "_ZN4core3fmt5write17h9999999999999999E"
                    && f.rule == "profile:no-core-fmt"
                    && f.crate_name == "core")
        );
        assert!(
            dirty_rep
                .offending
                .iter()
                .any(|f| f.name == "_RNvNtCs1234_4core3fmt3num" && f.rule == "profile:no-core-fmt")
        );
        assert!(
            dirty_rep
                .offending
                .iter()
                .any(|f| f.name == "alloc_panic_debug" && f.rule == "prefix:alloc_panic_*")
        );

        let dmd = std::fs::read_to_string(dirty_md_art.object.path_in(&store_a).expect("dmd"))
            .expect("dmd");
        assert!(dmd.contains("Offending Symbols"), "{dmd}");
        assert!(dmd.contains("profile:no-soft-f64"), "{dmd}");
        assert!(dmd.contains("profile:no-core-fmt"), "{dmd}");
        assert!(!dmd.contains(&work.path().display().to_string()));
    }
}
