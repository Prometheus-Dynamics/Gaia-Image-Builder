//! Pure-Rust ELF32/ELF64 section and symbol analyzer for bare-metal firmware.
//!
//! Reads bytes only and runs no external tool. Supports ELF32 and ELF64,
//! little- and big-endian. Every read is bounds-checked, so a truncated or
//! malformed file is an error, never a panic.
//!
//! Allocated (`SHF_ALLOC`) sections are classified by standard ELF flags and
//! types:
//! - **`text`**: `SHF_EXECINSTR`, non-`SHT_NOBITS` (contributes to flash).
//! - **`rodata`**: read-only, non-exec, non-`SHT_NOBITS` (contributes to flash).
//! - **`data`**: `SHF_WRITE`, non-`SHT_NOBITS` (contributes to flash and static RAM).
//! - **`bss`**: `SHF_WRITE`, `SHT_NOBITS` (contributes to static RAM).
//! - **`other`**: remaining `SHF_ALLOC` sections (such as non-writable `NOBITS`
//!   stack/gap reservations); listed in `sections` without inflating flash or RAM.
//!
//! The flags do not always say what takes RAM. A linker script may mark as
//! writable a section that reserves addresses and no memory (a placeholder
//! that keeps two views of one flash mapping apart), or the stack, which is
//! the RAM left over and not a static use of it. Such sections are named to
//! [`analyze_excluding`] and left out of static RAM: a writable `NOBITS` one
//! becomes `other`, and a writable one with file bytes becomes `rodata`
//! (it is still in flash). The report lists them as `ram_excluded`.
//!
//! When an ELF has no section header table (`e_shnum == 0`), falls back to
//! `PT_LOAD` program headers.

use crate::bloat::{CrateSummary, aggregate_crates};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Schema name for [`ElfReport`].
pub const FORMAT: &str = "gaia.elf-size";
/// Schema version for [`ElfReport`].
pub const VERSION: u32 = 1;

/// Standard ELF `e_machine` constants for target-architecture validation.
pub const EM_386: u16 = 3;
pub const EM_ARM: u16 = 40;
pub const EM_X86_64: u16 = 62;
pub const EM_XTENSA: u16 = 94;
pub const EM_AARCH64: u16 = 183;
pub const EM_RISCV: u16 = 243;

/// Expected ELF header fields derived from a target triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpectedElfTarget {
    pub machine: u16,
    pub class: &'static str,
    pub endian: &'static str,
}

/// Human-readable name for common ELF `e_machine` values.
pub fn machine_name(machine: u16) -> &'static str {
    match machine {
        EM_386 => "x86",
        EM_ARM => "ARM",
        EM_X86_64 => "x86-64",
        EM_XTENSA => "Xtensa",
        EM_AARCH64 => "AArch64",
        EM_RISCV => "RISC-V",
        _ => "unknown",
    }
}

/// Maps a Rust/LLVM target triple (e.g. `riscv32imac-unknown-none-elf`,
/// `xtensa-unknown-none-elf`, `thumbv7em-none-eabihf`, `aarch64-unknown-linux-musl`,
/// `x86_64-unknown-linux-gnu`) to its expected ELF `e_machine`, `EI_CLASS`, and `EI_DATA`.
pub fn expected_elf_target(target_triple: &str) -> Result<ExpectedElfTarget, String> {
    let triple = target_triple.trim();
    let arch = triple.split('-').next().unwrap_or("").to_ascii_lowercase();
    let expected = if arch.starts_with("riscv32") {
        ExpectedElfTarget {
            machine: EM_RISCV,
            class: "elf32",
            endian: "le",
        }
    } else if arch.starts_with("riscv64") {
        ExpectedElfTarget {
            machine: EM_RISCV,
            class: "elf64",
            endian: "le",
        }
    } else if arch.starts_with("xtensa") {
        ExpectedElfTarget {
            machine: EM_XTENSA,
            class: "elf32",
            endian: "le",
        }
    } else if arch.starts_with("aarch64_be") {
        ExpectedElfTarget {
            machine: EM_AARCH64,
            class: "elf64",
            endian: "be",
        }
    } else if arch.starts_with("aarch64") {
        ExpectedElfTarget {
            machine: EM_AARCH64,
            class: "elf64",
            endian: "le",
        }
    } else if arch.starts_with("armeb") || arch.starts_with("thumbeb") {
        ExpectedElfTarget {
            machine: EM_ARM,
            class: "elf32",
            endian: "be",
        }
    } else if arch.starts_with("arm") || arch.starts_with("thumb") {
        ExpectedElfTarget {
            machine: EM_ARM,
            class: "elf32",
            endian: "le",
        }
    } else if arch == "x86_64" || arch == "amd64" {
        ExpectedElfTarget {
            machine: EM_X86_64,
            class: "elf64",
            endian: "le",
        }
    } else if matches!(arch.as_str(), "i386" | "i586" | "i686") {
        ExpectedElfTarget {
            machine: EM_386,
            class: "elf32",
            endian: "le",
        }
    } else {
        return Err(format!(
            "unsupported target_triple `{triple}` for ELF target validation"
        ));
    };
    Ok(expected)
}

/// Validates that `report`'s ELF header (`e_machine`, `EI_CLASS`, `EI_DATA`)
/// matches `target_triple`. Empty `target_triple` disables the check.
pub fn check_target(report: &ElfReport, target_triple: &str) -> Result<(), String> {
    let triple = target_triple.trim();
    if triple.is_empty() {
        return Ok(());
    }
    let expected = expected_elf_target(triple)?;
    if report.machine == expected.machine
        && report.class == expected.class
        && report.endian == expected.endian
    {
        return Ok(());
    }
    Err(format!(
        "ELF `{}` target mismatch for `{triple}`: expected e_machine={} ({}), class={}, endian={}; got e_machine={} ({}), class={}, endian={}",
        report.elf,
        expected.machine,
        machine_name(expected.machine),
        expected.class,
        expected.endian,
        report.machine,
        machine_name(report.machine),
        report.class,
        report.endian,
    ))
}

/// Validates that `report`'s ELF `e_flags` float ABI matches
/// `expected_float_abi` (`soft`, `single`, `double`, `quad`, or `hard`).
/// Empty `expected_float_abi` disables the check.
pub fn check_float_abi(report: &ElfReport, expected_float_abi: &str) -> Result<(), String> {
    let want = expected_float_abi.trim().to_ascii_lowercase();
    if want.is_empty() {
        return Ok(());
    }
    if !matches!(
        want.as_str(),
        "soft" | "single" | "double" | "quad" | "hard"
    ) {
        return Err(format!(
            "unsupported expected_float_abi `{want}` (expected soft, single, double, quad, or hard)"
        ));
    }
    match report.float_abi.as_deref() {
        Some(actual) if actual == want => Ok(()),
        Some(actual) => Err(format!(
            "ELF `{}` float ABI mismatch: expected `{want}`, got `{actual}` (e_machine={} ({}))",
            report.elf,
            report.machine,
            machine_name(report.machine),
        )),
        None => Err(format!(
            "ELF `{}` has no float ABI flag in e_flags (e_machine={} ({})), cannot satisfy expected_float_abi `{want}`",
            report.elf,
            report.machine,
            machine_name(report.machine),
        )),
    }
}

/// Parses a comma- or whitespace-separated list of forbidden symbol patterns
/// into a sorted, deduplicated list.
///
/// Pattern matching rules ([`symbol_matches_pattern`]):
/// - Ending with `*` (for example `__aeabi_d*`, `core::fmt::*`): prefix match.
/// - Ending with `::` (for example `core::fmt::`): prefix match.
/// - Otherwise (for example `__adddf3`): exact match.
pub fn parse_forbid_patterns(spec: &str) -> Vec<String> {
    let set: BTreeSet<String> = spec
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    set.into_iter().collect()
}

/// Returns `true` when `symbol` matches one forbidden pattern.
pub fn symbol_matches_pattern(symbol: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        symbol.starts_with(prefix)
    } else if pattern.ends_with("::") {
        symbol.starts_with(pattern)
    } else {
        symbol == pattern
    }
}

/// Checks an ELF's full `SHT_SYMTAB` against `patterns`, failing deterministically
/// if any defined symbol in an allocated section matches (including zero-sized
/// assembly symbols). Empty `patterns` disables the check.
pub fn check_forbidden_symbols(
    elf_rel: &str,
    bytes: &[u8],
    patterns: &[String],
) -> Result<(), String> {
    if patterns.is_empty() {
        return Ok(());
    }
    let hdr = parse_header(elf_rel, bytes)?;
    if hdr.shnum == 0 {
        return Err(format!(
            "cannot check `forbid_symbols` on `{elf_rel}`: ELF has no SHT_SYMTAB symbol table"
        ));
    }
    let r = Reader {
        bytes,
        big: hdr.big,
    };
    let (raw, names, categories, _) = parse_section_table(
        &r,
        hdr.is64,
        hdr.shoff,
        hdr.shentsize,
        hdr.shnum,
        hdr.shstrndx,
    )?;
    let Some(all_symbols) = parse_symtab(&r, hdr.is64, &raw, &names, &categories, true)? else {
        return Err(format!(
            "cannot check `forbid_symbols` on `{elf_rel}`: ELF has no SHT_SYMTAB symbol table"
        ));
    };

    let mut hits: Vec<(String, String, u64, &str)> = Vec::new();
    for sym in all_symbols {
        if let Some(pat) = patterns
            .iter()
            .find(|p| symbol_matches_pattern(&sym.name, p))
        {
            hits.push((sym.name, sym.section, sym.size, pat.as_str()));
        }
    }
    if hits.is_empty() {
        return Ok(());
    }
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    hits.dedup();
    let list: Vec<String> = hits
        .iter()
        .take(10)
        .map(|(name, sec, size, pat)| format!("{name} (matched `{pat}`, {sec}, {size} bytes)"))
        .collect();
    let extra = if hits.len() > 10 {
        format!(" (+{} more)", hits.len() - 10)
    } else {
        String::new()
    };
    Err(format!(
        "ELF `{elf_rel}` contains {} forbidden symbol(s): {}{extra}",
        hits.len(),
        list.join(", ")
    ))
}

/// One per-section (or prefix wildcard `*`) hardware memory-bank size cap.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionCap {
    pub pattern: String,
    pub max_bytes: u64,
}

fn parse_byte_limit(raw: &str) -> Result<u64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty byte limit".into());
    }
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '_')
        .unwrap_or(s.len());
    let num_str: String = s[..split].chars().filter(|&c| c != '_').collect();
    if num_str.is_empty() {
        return Err(format!("invalid byte limit `{raw}`"));
    }
    let base: u64 = num_str
        .parse()
        .map_err(|_| format!("invalid byte limit `{raw}`"))?;
    let unit = s[split..].trim().to_ascii_lowercase();
    let mult: u64 = match unit.as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        _ => return Err(format!("unknown size unit `{unit}` in `{raw}`")),
    };
    base.checked_mul(mult)
        .ok_or_else(|| format!("byte limit `{raw}` overflows u64"))
}

/// Parses comma- or whitespace-separated `section=max_bytes` specs (exact name
/// or trailing `*` prefix wildcard, optional `K`/`M`/`G` binary suffixes) into
/// a deterministically sorted list. Refuses malformed or duplicate patterns.
pub fn parse_section_caps(spec: &str) -> Result<Vec<SectionCap>, String> {
    let mut seen = BTreeSet::new();
    let mut caps = Vec::new();
    for token in spec
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
    {
        let Some((pat, val)) = token.split_once('=') else {
            return Err(format!(
                "invalid section_caps entry `{token}`: expected `section=max_bytes`"
            ));
        };
        let pattern = pat.trim();
        if pattern.is_empty() {
            return Err(format!(
                "invalid section_caps entry `{token}`: empty section pattern"
            ));
        }
        if !seen.insert(pattern.to_string()) {
            return Err(format!(
                "duplicate section pattern `{pattern}` in `section_caps`"
            ));
        }
        let max_bytes =
            parse_byte_limit(val).map_err(|e| format!("section_caps `{token}`: {e}"))?;
        caps.push(SectionCap {
            pattern: pattern.to_string(),
            max_bytes,
        });
    }
    caps.sort_by(|a, b| a.pattern.cmp(&b.pattern));
    Ok(caps)
}

/// Returns `true` when `section_name` matches a section cap pattern (exact or
/// trailing `*` prefix wildcard).
pub fn section_matches_pattern(section_name: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        section_name.starts_with(prefix)
    } else {
        section_name == pattern
    }
}

/// Checks per-section (or prefix wildcard) hardware memory-bank size caps on
/// `report`, naming every overflowing bank, its matched sections, and the top
/// symbols inside that bank when `SHT_SYMTAB` is present in `bytes`.
pub fn check_section_caps(
    elf_rel: &str,
    report: &ElfReport,
    bytes: &[u8],
    caps: &[SectionCap],
) -> Result<(), String> {
    if caps.is_empty() {
        return Ok(());
    }
    let mut overflows: Vec<(&SectionCap, u64, Vec<&SectionSummary>)> = Vec::new();
    for cap in caps {
        let matched: Vec<&SectionSummary> = report
            .sections
            .iter()
            .filter(|s| section_matches_pattern(&s.name, &cap.pattern))
            .collect();
        let total: u64 = matched
            .iter()
            .fold(0u64, |acc, s| acc.saturating_add(s.size));
        if total > cap.max_bytes {
            overflows.push((cap, total, matched));
        }
    }
    if overflows.is_empty() {
        return Ok(());
    }

    // Load full SHT_SYMTAB (best-effort) so each overflowing bank names its top symbols.
    let all_syms: Vec<SymbolSummary> = parse_header(elf_rel, bytes)
        .ok()
        .and_then(|hdr| {
            if hdr.shnum == 0 {
                return None;
            }
            let r = Reader {
                bytes,
                big: hdr.big,
            };
            let (raw, names, categories, _) = parse_section_table(
                &r,
                hdr.is64,
                hdr.shoff,
                hdr.shentsize,
                hdr.shnum,
                hdr.shstrndx,
            )
            .ok()?;
            parse_symtab(&r, hdr.is64, &raw, &names, &categories, false)
                .ok()
                .flatten()
        })
        .unwrap_or_default();

    let mut msg = format!(
        "{} section_caps over budget for `{elf_rel}`:",
        overflows.len()
    );
    for (cap, total, matched) in overflows {
        let over = total - cap.max_bytes;
        let _ = write!(
            msg,
            "\n  - section `{}` is {} bytes, over cap {} bytes by {} bytes",
            cap.pattern, total, cap.max_bytes, over
        );
        if matched.len() > 1 {
            let parts: Vec<String> = matched
                .iter()
                .map(|s| format!("{} ({} B)", s.name, s.size))
                .collect();
            let _ = write!(msg, " [{}]", parts.join(", "));
        }
        let mut sec_syms: Vec<&SymbolSummary> = all_syms
            .iter()
            .filter(|sym| section_matches_pattern(&sym.section, &cap.pattern))
            .collect();
        sec_syms.sort_by(|a, b| {
            b.size
                .cmp(&a.size)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.section.cmp(&b.section))
        });
        if !sec_syms.is_empty() {
            let top: Vec<String> = sec_syms
                .into_iter()
                .take(5)
                .map(|s| format!("{} ({} B in {})", s.name, s.size, s.section))
                .collect();
            let _ = write!(msg, "; top symbols: {}", top.join(", "));
        }
    }
    Err(msg)
}

const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;
const SHT_RISCV_ATTRIBUTES: u32 = 0x7000_0003;
const PT_LOAD: u32 = 1;

const EF_RISCV_FLOAT_ABI_MASK: u32 = 0x0006;
const EF_RISCV_FLOAT_ABI_SOFT: u32 = 0x0000;
const EF_RISCV_FLOAT_ABI_SINGLE: u32 = 0x0002;
const EF_RISCV_FLOAT_ABI_DOUBLE: u32 = 0x0004;
const EF_RISCV_FLOAT_ABI_QUAD: u32 = 0x0006;
const EF_ARM_ABI_FLOAT_SOFT: u32 = 0x0200;
const EF_ARM_ABI_FLOAT_HARD: u32 = 0x0400;

const SHF_WRITE: u64 = 0x1;
const SHF_ALLOC: u64 = 0x2;
const SHF_EXECINSTR: u64 = 0x4;

const PF_X: u32 = 0x1;
const PF_W: u32 = 0x2;

const STT_NOTYPE: u8 = 0;
const STT_OBJECT: u8 = 1;
const STT_FUNC: u8 = 2;
const SHN_LORESERVE: u16 = 0xff00;

/// How an allocated section contributes to flash and static RAM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SectionCategory {
    Text,
    Rodata,
    Data,
    Bss,
    Other,
}

impl SectionCategory {
    /// Lowercase category name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Rodata => "rodata",
            Self::Data => "data",
            Self::Bss => "bss",
            Self::Other => "other",
        }
    }
}

/// One allocated section (or `PT_LOAD` segment when section headers are absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionSummary {
    pub name: String,
    pub category: SectionCategory,
    pub addr: u64,
    pub size: u64,
}

/// One symbol from `SHT_SYMTAB` belonging to an allocated section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSummary {
    pub name: String,
    pub section: String,
    pub category: SectionCategory,
    pub size: u64,
}

/// Deterministic ELF size & symbol report (`elf-size.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfReport {
    pub format: String,
    pub version: u32,
    pub elf: String,
    pub elf_sha256: String,
    pub elf_bytes: u64,
    pub class: String,
    pub endian: String,
    pub machine: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isa: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub float_abi: Option<String>,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    /// The writable sections left out of static RAM by name, in address
    /// order; absent when none was.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ram_excluded: Vec<String>,
    pub sections: Vec<SectionSummary>,
    pub top_symbols: Vec<SymbolSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub crates: Vec<CrateSummary>,
}

struct ElfHeader {
    is64: bool,
    big: bool,
    machine: u16,
    flags: u32,
    phoff: u64,
    shoff: u64,
    phentsize: u64,
    phnum: usize,
    shentsize: u64,
    shnum: usize,
    shstrndx: usize,
}

fn parse_header(elf_rel: &str, bytes: &[u8]) -> Result<ElfHeader, String> {
    if bytes.len() < 52 || !bytes.starts_with(b"\x7fELF") {
        return Err(format!("`{elf_rel}` is not an ELF file"));
    }
    let is64 = match bytes.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("unknown ELF class".into()),
    };
    let big = match bytes.get(5) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err("unknown ELF byte order".into()),
    };
    let r = Reader { bytes, big };
    let machine = r.u16(18)?;
    let (flags, phoff, shoff, phentsize, phnum, shentsize, shnum, shstrndx) = if is64 {
        (
            r.u32(48)?,
            r.u64(32)?,
            r.u64(40)?,
            u64::from(r.u16(54)?),
            usize::from(r.u16(56)?),
            u64::from(r.u16(58)?),
            usize::from(r.u16(60)?),
            usize::from(r.u16(62)?),
        )
    } else {
        (
            r.u32(36)?,
            u64::from(r.u32(28)?),
            u64::from(r.u32(32)?),
            u64::from(r.u16(42)?),
            usize::from(r.u16(44)?),
            u64::from(r.u16(46)?),
            usize::from(r.u16(48)?),
            usize::from(r.u16(50)?),
        )
    };
    Ok(ElfHeader {
        is64,
        big,
        machine,
        flags,
        phoff,
        shoff,
        phentsize,
        phnum,
        shentsize,
        shnum,
        shstrndx,
    })
}

fn extract_float_abi(machine: u16, flags: u32) -> Option<String> {
    match machine {
        EM_RISCV => {
            let abi = match flags & EF_RISCV_FLOAT_ABI_MASK {
                EF_RISCV_FLOAT_ABI_SOFT => "soft",
                EF_RISCV_FLOAT_ABI_SINGLE => "single",
                EF_RISCV_FLOAT_ABI_DOUBLE => "double",
                EF_RISCV_FLOAT_ABI_QUAD => "quad",
                _ => return None,
            };
            Some(abi.to_string())
        }
        EM_ARM => {
            if flags & EF_ARM_ABI_FLOAT_HARD != 0 {
                Some("hard".to_string())
            } else if flags & EF_ARM_ABI_FLOAT_SOFT != 0 {
                Some("soft".to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

fn read_uleb128(bytes: &[u8], cursor: &mut usize) -> Option<u64> {
    let mut result = 0u64;
    let mut shift = 0u32;
    loop {
        let byte = *bytes.get(*cursor)?;
        *cursor += 1;
        if shift < 64 {
            result |= u64::from(byte & 0x7f) << shift;
        }
        if byte & 0x80 == 0 {
            return Some(result);
        }
        shift = shift.saturating_add(7);
        if shift >= 70 {
            return None;
        }
    }
}

fn read_ntbs<'a>(bytes: &'a [u8], cursor: &mut usize) -> Option<&'a str> {
    let tail = bytes.get(*cursor..)?;
    let nul = tail.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&tail[..nul]).ok()?;
    *cursor += nul + 1;
    Some(s)
}

/// Parses `Tag_RISCV_arch` (tag 5) from a RISC-V `.riscv.attributes`
/// (`SHT_RISCV_ATTRIBUTES = 0x70000003`) section payload.
pub fn parse_riscv_arch_attr(section_bytes: &[u8], big: bool) -> Option<String> {
    if section_bytes.first() != Some(&b'A') {
        return None;
    }
    let read_u32 = |slice: &[u8]| -> Option<u32> {
        let arr: [u8; 4] = slice.try_into().ok()?;
        Some(if big {
            u32::from_be_bytes(arr)
        } else {
            u32::from_le_bytes(arr)
        })
    };

    let mut pos = 1usize;
    while pos + 4 <= section_bytes.len() {
        let sub_len = usize::try_from(read_u32(section_bytes.get(pos..pos + 4)?)?).ok()?;
        if sub_len < 5 {
            break;
        }
        let sub_end = pos.checked_add(sub_len)?;
        if sub_end > section_bytes.len() {
            break;
        }
        let sub = &section_bytes[pos..sub_end];
        pos = sub_end;

        let mut c = 4usize;
        let Some(vendor) = read_ntbs(sub, &mut c) else {
            continue;
        };
        if vendor != "riscv" {
            continue;
        }
        while c + 5 <= sub.len() {
            let scope_tag = sub[c];
            let scope_len = usize::try_from(read_u32(sub.get(c + 1..c + 5)?)?).ok()?;
            if scope_len < 5 {
                break;
            }
            let scope_end = c.checked_add(scope_len)?;
            if scope_end > sub.len() {
                break;
            }
            if scope_tag == 1 {
                // Tag_File: whole-file RISC-V attributes.
                let mut ac = c + 5;
                while ac < scope_end {
                    let Some(attr_tag) = read_uleb128(&sub[..scope_end], &mut ac) else {
                        break;
                    };
                    if attr_tag % 2 == 1 {
                        // Odd tags carry NUL-terminated string values (tag 5 = Tag_RISCV_arch).
                        let Some(val) = read_ntbs(&sub[..scope_end], &mut ac) else {
                            break;
                        };
                        if attr_tag == 5 && !val.is_empty() {
                            return Some(val.to_string());
                        }
                    } else if read_uleb128(&sub[..scope_end], &mut ac).is_none() {
                        break;
                    }
                }
            }
            c = scope_end;
        }
    }
    None
}

/// Analyzes an ELF binary's sections and (when present) symbol table.
pub fn analyze(
    elf_rel: &str,
    elf_sha256: &str,
    bytes: &[u8],
    top_symbols: usize,
) -> Result<ElfReport, String> {
    analyze_excluding(elf_rel, elf_sha256, bytes, top_symbols, &[])
}

/// The section name patterns of a `ram_exclude` setting: comma or space
/// separated, each a name or a prefix ending in `*`; sorted, each once.
pub fn parse_ram_exclude(spec: &str) -> Vec<String> {
    let patterns: BTreeSet<String> = spec
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    patterns.into_iter().collect()
}

/// What a section named in `ram_exclude` is counted as, when it was counted
/// as static RAM: nothing for one with no file bytes, flash alone for one
/// with them.
fn out_of_ram(category: SectionCategory) -> Option<SectionCategory> {
    match category {
        SectionCategory::Bss => Some(SectionCategory::Other),
        SectionCategory::Data => Some(SectionCategory::Rodata),
        _ => None,
    }
}

/// [`analyze`], with the writable sections whose names match one of
/// `ram_exclude` (a name, or a prefix ending in `*`) left out of static
/// RAM. A pattern that matches no writable section changes nothing.
pub fn analyze_excluding(
    elf_rel: &str,
    elf_sha256: &str,
    bytes: &[u8],
    top_symbols: usize,
    ram_exclude: &[String],
) -> Result<ElfReport, String> {
    let named = |name: &str| ram_exclude.iter().any(|p| section_matches_pattern(name, p));
    let hdr = parse_header(elf_rel, bytes)?;
    let r = Reader {
        bytes,
        big: hdr.big,
    };

    let (sections, symbols, crates, isa) = if hdr.shnum > 0 {
        let (raw, names, mut categories, summaries) = parse_section_table(
            &r,
            hdr.is64,
            hdr.shoff,
            hdr.shentsize,
            hdr.shnum,
            hdr.shstrndx,
        )?;
        // A symbol follows its section, so the sections' own categories
        // change before the symbols are read.
        for (category, name) in categories.iter_mut().zip(&names) {
            if named(name)
                && let Some(out) = category.and_then(out_of_ram)
            {
                *category = Some(out);
            }
        }
        let isa = if hdr.machine == EM_RISCV {
            raw.iter()
                .enumerate()
                .find(|(idx, sec)| {
                    sec.kind == SHT_RISCV_ATTRIBUTES
                        || names.get(*idx).map(String::as_str) == Some(".riscv.attributes")
                })
                .and_then(|(_, sec)| {
                    let len = usize::try_from(sec.size).ok()?;
                    let slice = r.slice(sec.offset, len).ok()?;
                    parse_riscv_arch_attr(slice, hdr.big)
                })
        } else {
            None
        };
        let mut syms =
            parse_symtab(&r, hdr.is64, &raw, &names, &categories, false)?.unwrap_or_default();
        let crates = aggregate_crates(&syms);
        if top_symbols > 0 {
            syms.sort_by(|a, b| {
                b.size
                    .cmp(&a.size)
                    .then_with(|| a.name.cmp(&b.name))
                    .then_with(|| a.section.cmp(&b.section))
            });
            syms.truncate(top_symbols);
        } else {
            syms.clear();
        }
        (summaries, syms, crates, isa)
    } else {
        (
            parse_program_headers(&r, hdr.is64, hdr.phoff, hdr.phentsize, hdr.phnum)?,
            Vec::new(),
            Vec::new(),
            None,
        )
    };
    let float_abi = extract_float_abi(hdr.machine, hdr.flags);
    let mut sections = sections;
    let mut excluded: Vec<(u64, String)> = Vec::new();
    for section in &mut sections {
        if named(&section.name)
            && let Some(out) = out_of_ram(section.category)
        {
            section.category = out;
            excluded.push((section.addr, section.name.clone()));
        }
    }
    if !excluded.is_empty() {
        sections.sort_by(|a, b| {
            a.category
                .cmp(&b.category)
                .then_with(|| a.addr.cmp(&b.addr))
                .then_with(|| a.name.cmp(&b.name))
        });
        excluded.sort();
    }

    let mut text_bytes = 0u64;
    let mut rodata_bytes = 0u64;
    let mut data_bytes = 0u64;
    let mut bss_bytes = 0u64;
    for s in &sections {
        match s.category {
            SectionCategory::Text => text_bytes = text_bytes.saturating_add(s.size),
            SectionCategory::Rodata => rodata_bytes = rodata_bytes.saturating_add(s.size),
            SectionCategory::Data => data_bytes = data_bytes.saturating_add(s.size),
            SectionCategory::Bss => bss_bytes = bss_bytes.saturating_add(s.size),
            SectionCategory::Other => {}
        }
    }
    let flash_bytes = text_bytes
        .saturating_add(rodata_bytes)
        .saturating_add(data_bytes);
    let ram_bytes = data_bytes.saturating_add(bss_bytes);

    Ok(ElfReport {
        format: FORMAT.into(),
        version: VERSION,
        elf: elf_rel.into(),
        elf_sha256: elf_sha256.into(),
        elf_bytes: bytes.len() as u64,
        class: if hdr.is64 { "elf64" } else { "elf32" }.into(),
        endian: if hdr.big { "be" } else { "le" }.into(),
        machine: hdr.machine,
        isa,
        float_abi,
        text_bytes,
        rodata_bytes,
        data_bytes,
        bss_bytes,
        flash_bytes,
        ram_bytes,
        ram_excluded: excluded.into_iter().map(|(_, name)| name).collect(),
        sections,
        top_symbols: symbols,
        crates,
    })
}

/// Checks `report` against optional flash and static-RAM budgets (`0` = unset).
pub fn check_budget(
    report: &ElfReport,
    max_flash_bytes: u64,
    max_ram_bytes: u64,
) -> Result<(), String> {
    let mut problems = Vec::new();
    if max_flash_bytes > 0 && report.flash_bytes > max_flash_bytes {
        problems.push(format!(
            "flash usage is {} bytes (text {} + rodata {} + data {}), over max_flash_bytes ({max_flash_bytes}) by {} bytes",
            report.flash_bytes,
            report.text_bytes,
            report.rodata_bytes,
            report.data_bytes,
            report.flash_bytes - max_flash_bytes
        ));
    }
    if max_ram_bytes > 0 && report.ram_bytes > max_ram_bytes {
        problems.push(format!(
            "static RAM usage is {} bytes (data {} + bss {}), over max_ram_bytes ({max_ram_bytes}) by {} bytes",
            report.ram_bytes,
            report.data_bytes,
            report.bss_bytes,
            report.ram_bytes - max_ram_bytes
        ));
    }
    if problems.is_empty() {
        return Ok(());
    }
    let mut msg = format!("{} over budget for `{}`:", problems.len(), report.elf);
    for p in &problems {
        let _ = write!(msg, "\n  - {p}");
    }
    if !report.top_symbols.is_empty() {
        msg.push_str("\nlargest symbols:");
        for sym in report.top_symbols.iter().take(5) {
            let _ = write!(
                msg,
                "\n  - {} ({}, {}): {} bytes",
                sym.name,
                sym.section,
                sym.category.as_str(),
                sym.size
            );
        }
    }
    Err(msg)
}

/// Renders an [`ElfReport`] as a deterministic plain-text table.
pub fn render_text(report: &ElfReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "elf:    {}", report.elf);
    let _ = writeln!(out, "sha256: {}", report.elf_sha256);
    let _ = writeln!(
        out,
        "format: {} {} machine={}",
        report.class, report.endian, report.machine
    );
    if let Some(isa) = &report.isa {
        let _ = writeln!(out, "isa:    {isa}");
    }
    if let Some(abi) = &report.float_abi {
        let _ = writeln!(out, "float:  {abi}");
    }
    let _ = writeln!(
        out,
        "flash:  {} bytes (text {} + rodata {} + data {})",
        report.flash_bytes, report.text_bytes, report.rodata_bytes, report.data_bytes
    );
    let _ = writeln!(
        out,
        "ram:    {} bytes (data {} + bss {})",
        report.ram_bytes, report.data_bytes, report.bss_bytes
    );
    if !report.ram_excluded.is_empty() {
        let _ = writeln!(
            out,
            "        left out of ram: {}",
            report.ram_excluded.join(", ")
        );
    }
    if !report.sections.is_empty() {
        out.push_str("\nsections:\n");
        for s in &report.sections {
            let _ = writeln!(
                out,
                "  {:<24} {:<6} {:#010x} {:>10} bytes",
                s.name,
                s.category.as_str(),
                s.addr,
                s.size
            );
        }
    }
    if !report.top_symbols.is_empty() {
        out.push_str("\nlargest symbols:\n");
        for sym in &report.top_symbols {
            let _ = writeln!(
                out,
                "  {:>10} bytes  {:<6} {:<16} {}",
                sym.size,
                sym.category.as_str(),
                sym.section,
                sym.name
            );
        }
    }
    if !report.crates.is_empty() {
        out.push_str("\ntop crates:\n");
        out.push_str("       flash        ram   syms  crate\n");
        for c in report.crates.iter().take(15) {
            let _ = writeln!(
                out,
                "  {:>10} {:>10} {:>6}  {}",
                c.flash_bytes, c.ram_bytes, c.symbol_count, c.name
            );
        }
    }
    out
}

struct RawSection {
    name_off: u32,
    kind: u32,
    flags: u64,
    addr: u64,
    offset: u64,
    size: u64,
    link: u32,
    entsize: u64,
}

fn classify_section(kind: u32, flags: u64) -> Option<SectionCategory> {
    if flags & SHF_ALLOC == 0 {
        return None;
    }
    if kind == SHT_NOBITS {
        if flags & SHF_WRITE != 0 {
            Some(SectionCategory::Bss)
        } else {
            Some(SectionCategory::Other)
        }
    } else if flags & SHF_EXECINSTR != 0 {
        Some(SectionCategory::Text)
    } else if flags & SHF_WRITE != 0 {
        Some(SectionCategory::Data)
    } else {
        Some(SectionCategory::Rodata)
    }
}

#[allow(clippy::type_complexity)]
fn parse_section_table(
    r: &Reader<'_>,
    is64: bool,
    shoff: u64,
    shentsize: u64,
    shnum: usize,
    shstrndx: usize,
) -> Result<
    (
        Vec<RawSection>,
        Vec<String>,
        Vec<Option<SectionCategory>>,
        Vec<SectionSummary>,
    ),
    String,
> {
    let min_size = if is64 { 64 } else { 40 };
    if shentsize < min_size {
        return Err("section header entries are too small".into());
    }
    let mut raw = Vec::with_capacity(shnum);
    for index in 0..shnum {
        let at = shoff
            .checked_add((index as u64).checked_mul(shentsize).ok_or("overflow")?)
            .ok_or("overflow")?;
        raw.push(if is64 {
            RawSection {
                name_off: r.u32(at)?,
                kind: r.u32(at + 4)?,
                flags: r.u64(at + 8)?,
                addr: r.u64(at + 16)?,
                offset: r.u64(at + 24)?,
                size: r.u64(at + 32)?,
                link: r.u32(at + 40)?,
                entsize: r.u64(at + 56)?,
            }
        } else {
            RawSection {
                name_off: r.u32(at)?,
                kind: r.u32(at + 4)?,
                flags: u64::from(r.u32(at + 8)?),
                addr: u64::from(r.u32(at + 12)?),
                offset: u64::from(r.u32(at + 16)?),
                size: u64::from(r.u32(at + 20)?),
                link: r.u32(at + 24)?,
                entsize: u64::from(r.u32(at + 36)?),
            }
        });
    }

    let shstrtab = raw.get(shstrndx);
    let section_name = |sec: &RawSection| -> Result<String, String> {
        let Some(table) = shstrtab else {
            return Ok(String::new());
        };
        let off = u64::from(sec.name_off);
        if off >= table.size {
            return Ok(String::new());
        }
        let pos = table.offset.checked_add(off).ok_or("overflow")?;
        r.cstring(pos, table.size - off)
    };

    let mut names = Vec::with_capacity(raw.len());
    let mut categories: Vec<Option<SectionCategory>> = Vec::with_capacity(raw.len());
    let mut summaries = Vec::new();
    for sec in &raw {
        let name = section_name(sec)?;
        let cat = classify_section(sec.kind, sec.flags);
        if let Some(category) = cat
            && sec.size > 0
        {
            summaries.push(SectionSummary {
                name: name.clone(),
                category,
                addr: sec.addr,
                size: sec.size,
            });
        }
        names.push(name);
        categories.push(cat);
    }
    summaries.sort_by(|a, b| {
        a.category
            .cmp(&b.category)
            .then_with(|| a.addr.cmp(&b.addr))
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok((raw, names, categories, summaries))
}

fn parse_symtab(
    r: &Reader<'_>,
    is64: bool,
    raw: &[RawSection],
    names: &[String],
    categories: &[Option<SectionCategory>],
    include_zero_size: bool,
) -> Result<Option<Vec<SymbolSummary>>, String> {
    let Some(symtab) = raw.iter().find(|s| s.kind == SHT_SYMTAB) else {
        return Ok(None);
    };
    let Some(strtab) = raw.get(symtab.link as usize) else {
        return Ok(None);
    };
    let entry_size = if symtab.entsize > 0 {
        symtab.entsize
    } else if is64 {
        24
    } else {
        16
    };
    let min_sym = if is64 { 24 } else { 16 };
    if entry_size < min_sym {
        return Ok(Some(Vec::new()));
    }
    let mut symbols = Vec::new();
    let count = symtab.size / entry_size;
    for idx in 0..count {
        let at = symtab
            .offset
            .checked_add(idx.checked_mul(entry_size).ok_or("overflow")?)
            .ok_or("overflow")?;
        let (st_name, st_info, st_shndx, st_size) = if is64 {
            (r.u32(at)?, r.u8(at + 4)?, r.u16(at + 6)?, r.u64(at + 16)?)
        } else {
            (
                r.u32(at)?,
                r.u8(at + 12)?,
                r.u16(at + 14)?,
                u64::from(r.u32(at + 8)?),
            )
        };
        if (!include_zero_size && st_size == 0) || st_shndx == 0 || st_shndx >= SHN_LORESERVE {
            continue;
        }
        let sym_type = st_info & 0x0f;
        if !matches!(sym_type, STT_NOTYPE | STT_OBJECT | STT_FUNC) {
            continue;
        }
        let Some(Some(category)) = categories.get(usize::from(st_shndx)).copied() else {
            continue;
        };
        let name_off = u64::from(st_name);
        if name_off >= strtab.size {
            continue;
        }
        let name = r.cstring(
            strtab.offset.checked_add(name_off).ok_or("overflow")?,
            strtab.size - name_off,
        )?;
        if name.is_empty() {
            continue;
        }
        let section = names
            .get(usize::from(st_shndx))
            .cloned()
            .unwrap_or_default();
        symbols.push(SymbolSummary {
            name,
            section,
            category,
            size: st_size,
        });
    }
    Ok(Some(symbols))
}

fn parse_program_headers(
    r: &Reader<'_>,
    is64: bool,
    phoff: u64,
    phentsize: u64,
    phnum: usize,
) -> Result<Vec<SectionSummary>, String> {
    let min_size = if is64 { 56 } else { 32 };
    if phnum > 0 && phentsize < min_size {
        return Err("program header entries are too small".into());
    }
    let mut out = Vec::new();
    for index in 0..phnum {
        let at = phoff
            .checked_add((index as u64).checked_mul(phentsize).ok_or("overflow")?)
            .ok_or("overflow")?;
        let (p_type, p_flags, p_vaddr, p_filesz, p_memsz) = if is64 {
            (
                r.u32(at)?,
                r.u32(at + 4)?,
                r.u64(at + 16)?,
                r.u64(at + 32)?,
                r.u64(at + 40)?,
            )
        } else {
            (
                r.u32(at)?,
                r.u32(at + 24)?,
                u64::from(r.u32(at + 8)?),
                u64::from(r.u32(at + 16)?),
                u64::from(r.u32(at + 20)?),
            )
        };
        if p_type != PT_LOAD {
            continue;
        }
        if p_filesz > 0 {
            let category = if p_flags & PF_X != 0 {
                SectionCategory::Text
            } else if p_flags & PF_W != 0 {
                SectionCategory::Data
            } else {
                SectionCategory::Rodata
            };
            out.push(SectionSummary {
                name: format!("PT_LOAD[{index}]"),
                category,
                addr: p_vaddr,
                size: p_filesz,
            });
        }
        let bss = p_memsz.saturating_sub(p_filesz);
        if bss > 0 && p_flags & PF_W != 0 {
            out.push(SectionSummary {
                name: format!("PT_LOAD[{index}].bss"),
                category: SectionCategory::Bss,
                addr: p_vaddr.saturating_add(p_filesz),
                size: bss,
            });
        }
    }
    Ok(out)
}

struct Reader<'a> {
    bytes: &'a [u8],
    big: bool,
}

impl<'a> Reader<'a> {
    fn slice(&self, offset: u64, len: usize) -> Result<&'a [u8], String> {
        let start = usize::try_from(offset).map_err(|_| "ELF offset overflow".to_string())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "ELF offset overflow".to_string())?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| "truncated ELF file".to_string())
    }

    fn u8(&self, offset: u64) -> Result<u8, String> {
        Ok(self.slice(offset, 1)?[0])
    }

    fn u16(&self, offset: u64) -> Result<u16, String> {
        let b: [u8; 2] = self
            .slice(offset, 2)?
            .try_into()
            .map_err(|_| "truncated ELF u16".to_string())?;
        Ok(if self.big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, offset: u64) -> Result<u32, String> {
        let b: [u8; 4] = self
            .slice(offset, 4)?
            .try_into()
            .map_err(|_| "truncated ELF u32".to_string())?;
        Ok(if self.big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    fn u64(&self, offset: u64) -> Result<u64, String> {
        let b: [u8; 8] = self
            .slice(offset, 8)?
            .try_into()
            .map_err(|_| "truncated ELF u64".to_string())?;
        Ok(if self.big {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    }

    fn cstring(&self, offset: u64, limit: u64) -> Result<String, String> {
        let start =
            usize::try_from(offset).map_err(|_| "ELF string offset overflow".to_string())?;
        let max_len = usize::try_from(limit).unwrap_or(usize::MAX);
        let tail = self
            .bytes
            .get(start..)
            .ok_or_else(|| "truncated ELF string table".to_string())?;
        let window = &tail[..tail.len().min(max_len)];
        let end = window.iter().position(|&b| b == 0).unwrap_or(window.len());
        Ok(String::from_utf8_lossy(&window[..end]).into_owned())
    }
}
