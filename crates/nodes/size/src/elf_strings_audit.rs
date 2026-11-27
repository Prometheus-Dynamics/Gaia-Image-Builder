//! `gaia.firmware.elf-strings-audit` & `gaia.check.elf-strings-audit`:
//! pure-Rust, zero-unsafe ELF32/ELF64 `.rodata`/`.data` string leak & panic
//! bloat auditor (schema `gaia.elf-strings-audit` v1).
//!
//! Directly parses ELF32 and ELF64 binaries (little-endian and big-endian, zero
//! external `strings` binary) and scans `.rodata`, `.rodata.*`, `.srodata`,
//! `.srodata.*`, `.data`, `.data.*`, `.sdata`, and `.sdata.*` sections for:
//! - **Leaked host paths** (`/home/`, `/Users/`, `/mnt/`, `/root/`, `/tmp/`,
//!   `/var/tmp/`, `/private/var/`, `/workspace/`, `/.cargo/registry/src/`,
//!   `/.rustup/toolchains/`, and Windows `<drive>:\Users\` / `<drive>:/Users/`),
//! - **Panic & debug string bloat** (`panicked at`, `index out of bounds`,
//!   `assertion failed`, `core/src/`, `alloc/src/`, `.rs:` source-location
//!   strings, etc.) with optional `max_panic_strings` and `max_panic_bytes`
//!   enforcement caps,
//! - **Custom `forbidden_substrings`** (comma/newline-separated) with
//!   **`allowlist`** exemptions.
//!
//! Emits deterministic, cross-store byte-reproducible `elf-strings-audit.json`
//! (`gaia.elf-strings-audit` v1) and `elf-strings-audit.md` with zero host
//! paths and zero timestamps.

use crate::elf::machine_name;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const GEN_NAME: &str = "gaia.firmware.elf-strings-audit";
const CHECK_NAME: &str = "gaia.check.elf-strings-audit";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "elf-strings-audit.json";
const SUMMARY_FILE: &str = "elf-strings-audit.md";
const DEFAULT_MIN_STRING_LEN: usize = 4;
const MAX_EXCERPT_CHARS: usize = 160;

/// Schema identifier of [`ElfStringsAuditReport`].
pub const ELF_STRINGS_AUDIT_FORMAT: &str = "gaia.elf-strings-audit";
/// Schema version of [`ElfStringsAuditReport`].
pub const ELF_STRINGS_AUDIT_VERSION: u32 = 1;

const HOST_PATH_PATTERNS: &[&str] = &[
    "/home/",
    "/Users/",
    "/mnt/",
    "/root/",
    "/tmp/",
    "/var/tmp/",
    "/private/var/",
    "/workspace/",
    "/.cargo/registry/src/",
    "/.rustup/toolchains/",
];

const PANIC_BLOAT_PATTERNS: &[&str] = &[
    "panicked at",
    "called Option::unwrap()",
    "called Result::unwrap()",
    "index out of bounds",
    "attempt to add with overflow",
    "attempt to subtract with overflow",
    "attempt to multiply with overflow",
    "attempt to divide by zero",
    "assertion failed",
    "not yet implemented",
    "entered unreachable code",
    "capacity overflow",
    "core/src/",
    "alloc/src/",
    "library/core/",
    "library/alloc/",
    ".rs:",
];

/// Category of an offending or panic-bloat string discovered in an ELF section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StringFindingKind {
    HostPathLeak,
    ForbiddenLiteral,
    PanicBloat,
}

impl StringFindingKind {
    /// Human-readable label for Markdown output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HostPathLeak => "host_path_leak",
            Self::ForbiddenLiteral => "forbidden_literal",
            Self::PanicBloat => "panic_bloat",
        }
    }
}

/// One offending string finding inside `.rodata`/`.data`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OffendingStringEntry {
    pub kind: StringFindingKind,
    pub section: String,
    pub offset_hex: String,
    pub byte_len: usize,
    pub matched_rule: String,
    pub excerpt: String,
}

/// Configuration options for [`audit_elf_strings_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfStringsAuditOptions {
    /// Fail closed when host filesystem paths appear in `.rodata`/`.data`.
    pub forbid_host_paths: bool,
    /// Optional cap on panic/debug string count (`0` disables cap, still tracked).
    pub max_panic_strings: usize,
    /// Optional cap on total panic/debug string bytes (`0` disables cap, still tracked).
    pub max_panic_bytes: u64,
    /// Additional literal forbidden substrings (exact substring match).
    pub forbidden_substrings: Vec<String>,
    /// Exemption substrings: matching strings are counted in `allowlisted_count`
    /// and excluded from violations.
    pub allowlist: Vec<String>,
    /// Minimum printable string length to inspect (`0` defaults to 4).
    pub min_string_len: usize,
}

impl Default for ElfStringsAuditOptions {
    fn default() -> Self {
        Self {
            forbid_host_paths: true,
            max_panic_strings: 0,
            max_panic_bytes: 0,
            forbidden_substrings: Vec::new(),
            allowlist: Vec::new(),
            min_string_len: DEFAULT_MIN_STRING_LEN,
        }
    }
}

/// Deterministic ELF string leak & panic bloat report (`elf-strings-audit.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfStringsAuditReport {
    pub format: String,
    pub version: u32,
    pub passed: bool,
    pub arch: String,
    pub class: String,
    pub endian: String,
    pub elf_sha256: String,
    pub scanned_sections: Vec<String>,
    pub min_string_len: usize,
    pub total_strings_scanned: usize,
    pub total_string_bytes: u64,
    pub forbid_host_paths: bool,
    pub host_path_leak_count: usize,
    pub host_path_leak_bytes: u64,
    pub forbidden_match_count: usize,
    pub forbidden_match_bytes: u64,
    pub panic_string_count: usize,
    pub panic_string_bytes: u64,
    pub max_panic_strings: usize,
    pub max_panic_bytes: u64,
    pub allowlisted_count: usize,
    pub offending_count: usize,
    pub offending_bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub offending: Vec<OffendingStringEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panic_samples: Vec<OffendingStringEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub violations: Vec<String>,
}

/// Parses comma- or newline-separated literal patterns into a sorted, deduplicated list.
pub fn parse_string_patterns(raw: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for line in raw.lines() {
        for part in line.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                set.insert(trimmed.to_string());
            }
        }
    }
    set.into_iter().collect()
}

fn is_audited_section(name: &str) -> bool {
    matches!(name, ".rodata" | ".data" | ".srodata" | ".sdata")
        || name.starts_with(".rodata.")
        || name.starts_with(".data.")
        || name.starts_with(".srodata.")
        || name.starts_with(".sdata.")
}

fn read_u16(bytes: &[u8], off: usize, le: bool) -> Result<u16, String> {
    let s = bytes
        .get(off..off + 2)
        .ok_or_else(|| format!("ELF truncated reading u16 at {off:#x}"))?;
    Ok(if le {
        u16::from_le_bytes([s[0], s[1]])
    } else {
        u16::from_be_bytes([s[0], s[1]])
    })
}

fn read_u32(bytes: &[u8], off: usize, le: bool) -> Result<u32, String> {
    let s = bytes
        .get(off..off + 4)
        .ok_or_else(|| format!("ELF truncated reading u32 at {off:#x}"))?;
    Ok(if le {
        u32::from_le_bytes([s[0], s[1], s[2], s[3]])
    } else {
        u32::from_be_bytes([s[0], s[1], s[2], s[3]])
    })
}

fn read_u64(bytes: &[u8], off: usize, le: bool) -> Result<u64, String> {
    let s = bytes
        .get(off..off + 8)
        .ok_or_else(|| format!("ELF truncated reading u64 at {off:#x}"))?;
    Ok(if le {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    } else {
        u64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

fn cstr_at(tab: &[u8], off: usize) -> String {
    let Some(tail) = tab.get(off..) else {
        return String::new();
    };
    let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
    String::from_utf8_lossy(&tail[..end]).into_owned()
}

fn detect_host_path_rule(text: &str) -> Option<String> {
    for &pat in HOST_PATH_PATTERNS {
        if text.contains(pat) {
            return Some(pat.to_string());
        }
    }
    // Check Windows drive user paths like `C:\Users\` or `D:/Users/` case-insensitively.
    let bytes = text.as_bytes();
    if bytes.len() >= 9 {
        let lower = text.to_ascii_lowercase();
        let lb = lower.as_bytes();
        for i in 0..=lb.len().saturating_sub(9) {
            if lb[i].is_ascii_alphabetic()
                && lb[i + 1] == b':'
                && (lb[i + 2..].starts_with(b"\\users\\") || lb[i + 2..].starts_with(b"/users/"))
            {
                let drive = (bytes[i] as char).to_ascii_uppercase();
                let sep = bytes[i + 2] as char;
                return Some(format!("{drive}:{sep}Users{sep}"));
            }
        }
    }
    None
}

fn detect_panic_rule(text: &str) -> Option<&'static str> {
    PANIC_BLOAT_PATTERNS
        .iter()
        .copied()
        .find(|&pat| text.contains(pat))
}

fn truncate_excerpt(text: &str) -> String {
    let clean: String = text
        .chars()
        .map(|c| if c == '\t' { ' ' } else { c })
        .collect();
    if clean.chars().count() <= MAX_EXCERPT_CHARS {
        clean
    } else {
        let mut s: String = clean.chars().take(MAX_EXCERPT_CHARS - 3).collect();
        s.push_str("...");
        s
    }
}

fn extract_printable_runs(section_bytes: &[u8], min_len: usize) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, &b) in section_bytes.iter().enumerate() {
        let printable = (0x20..=0x7E).contains(&b) || b == b'\t';
        if printable {
            if start.is_none() {
                start = Some(idx);
            }
        } else if let Some(s) = start.take()
            && idx - s >= min_len
            && let Ok(text) = std::str::from_utf8(&section_bytes[s..idx])
        {
            out.push((s, text.to_string()));
        }
    }
    if let Some(s) = start {
        let end = section_bytes.len();
        if end - s >= min_len
            && let Ok(text) = std::str::from_utf8(&section_bytes[s..end])
        {
            out.push((s, text.to_string()));
        }
    }
    out
}

/// Directly parses an ELF32/ELF64 binary in pure Rust and audits `.rodata` /
/// `.data` sections for leaked host paths, custom forbidden substrings, and
/// panic/debug string bloat.
pub fn audit_elf_strings_bytes(
    elf_bytes: &[u8],
    opts: &ElfStringsAuditOptions,
) -> Result<ElfStringsAuditReport, String> {
    if elf_bytes.len() < 52 || &elf_bytes[0..4] != b"\x7fELF" {
        return Err("input is not a valid ELF binary (missing 0x7F 'ELF' magic)".into());
    }
    let class_byte = elf_bytes[4];
    let is_64 = match class_byte {
        1 => false,
        2 => true,
        other => return Err(format!("unsupported ELF class {other} (expected 1 or 2)")),
    };
    let le = match elf_bytes[5] {
        1 => true,
        2 => false,
        other => {
            return Err(format!(
                "unsupported ELF endianness {other} (expected 1 or 2)"
            ));
        }
    };
    if is_64 && elf_bytes.len() < 64 {
        return Err("ELF64 header truncated (< 64 bytes)".into());
    }

    let e_machine = read_u16(elf_bytes, 18, le)?;
    let arch = machine_name(e_machine).to_string();
    let class = if is_64 { "ELF64" } else { "ELF32" }.to_string();
    let endian = if le { "little" } else { "big" }.to_string();
    let elf_sha256 = Digest::of_bytes(elf_bytes).hex();

    let (e_shoff, e_shentsize, e_shnum, e_shstrndx) = if is_64 {
        (
            read_u64(elf_bytes, 40, le)? as usize,
            read_u16(elf_bytes, 58, le)? as usize,
            read_u16(elf_bytes, 60, le)? as usize,
            read_u16(elf_bytes, 62, le)? as usize,
        )
    } else {
        (
            read_u32(elf_bytes, 32, le)? as usize,
            read_u16(elf_bytes, 46, le)? as usize,
            read_u16(elf_bytes, 48, le)? as usize,
            read_u16(elf_bytes, 50, le)? as usize,
        )
    };

    if e_shoff == 0 || e_shnum == 0 || e_shentsize == 0 {
        return Err("ELF binary contains no section headers (cannot locate .rodata/.data)".into());
    }
    let min_sh = if is_64 { 64 } else { 40 };
    if e_shentsize < min_sh {
        return Err(format!(
            "ELF e_shentsize ({e_shentsize}) smaller than minimum ({min_sh})"
        ));
    }
    let sh_table_end = e_shoff
        .checked_add(
            e_shnum
                .checked_mul(e_shentsize)
                .ok_or_else(|| "ELF section header table size overflow".to_string())?,
        )
        .ok_or_else(|| "ELF section header table end overflow".to_string())?;
    if sh_table_end > elf_bytes.len() {
        return Err("ELF section header table extends past end of file".into());
    }

    struct RawSec {
        name_off: usize,
        sh_type: u32,
        sh_offset: usize,
        sh_size: usize,
    }
    let mut raw_secs = Vec::with_capacity(e_shnum);
    for i in 0..e_shnum {
        let base = e_shoff + i * e_shentsize;
        let name_off = read_u32(elf_bytes, base, le)? as usize;
        let sh_type = read_u32(elf_bytes, base + 4, le)?;
        let (sh_offset, sh_size) = if is_64 {
            (
                read_u64(elf_bytes, base + 24, le)? as usize,
                read_u64(elf_bytes, base + 32, le)? as usize,
            )
        } else {
            (
                read_u32(elf_bytes, base + 16, le)? as usize,
                read_u32(elf_bytes, base + 20, le)? as usize,
            )
        };
        raw_secs.push(RawSec {
            name_off,
            sh_type,
            sh_offset,
            sh_size,
        });
    }

    let shstrtab: &[u8] = if e_shstrndx < raw_secs.len() {
        let s = &raw_secs[e_shstrndx];
        let end = s.sh_offset.saturating_add(s.sh_size);
        if end <= elf_bytes.len() {
            &elf_bytes[s.sh_offset..end]
        } else {
            &[]
        }
    } else {
        &[]
    };

    let min_len = if opts.min_string_len == 0 {
        DEFAULT_MIN_STRING_LEN
    } else {
        opts.min_string_len
    };

    let mut scanned_sections = Vec::new();
    let mut total_strings_scanned = 0usize;
    let mut total_string_bytes = 0u64;
    let mut host_path_leak_count = 0usize;
    let mut host_path_leak_bytes = 0u64;
    let mut forbidden_match_count = 0usize;
    let mut forbidden_match_bytes = 0u64;
    let mut panic_string_count = 0usize;
    let mut panic_string_bytes = 0u64;
    let mut allowlisted_count = 0usize;
    let mut offending = Vec::new();
    let mut panic_samples = Vec::new();

    // SHT_NOBITS = 8 has no file bytes.
    const SHT_NOBITS: u32 = 8;

    let mut sec_list: Vec<(String, usize, usize)> = Vec::new();
    for s in &raw_secs {
        if s.sh_type == SHT_NOBITS || s.sh_size == 0 {
            continue;
        }
        let name = cstr_at(shstrtab, s.name_off);
        if !is_audited_section(&name) {
            continue;
        }
        let end = s
            .sh_offset
            .checked_add(s.sh_size)
            .ok_or_else(|| format!("section `{name}` offset+size overflow"))?;
        if end > elf_bytes.len() {
            return Err(format!("section `{name}` extends past end of ELF"));
        }
        sec_list.push((name, s.sh_offset, end));
    }
    sec_list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    for (sec_name, start, end) in sec_list {
        scanned_sections.push(sec_name.clone());
        let runs = extract_printable_runs(&elf_bytes[start..end], min_len);
        for (rel_off, text) in runs {
            let blen = text.len();
            total_strings_scanned += 1;
            total_string_bytes = total_string_bytes.saturating_add(blen as u64);

            let is_allowlisted = opts.allowlist.iter().any(|a| text.contains(a.as_str()));

            if let Some(prule) = detect_panic_rule(&text) {
                panic_string_count += 1;
                panic_string_bytes = panic_string_bytes.saturating_add(blen as u64);
                if panic_samples.len() < 20 {
                    panic_samples.push(OffendingStringEntry {
                        kind: StringFindingKind::PanicBloat,
                        section: sec_name.clone(),
                        offset_hex: format!("{rel_off:#x}"),
                        byte_len: blen,
                        matched_rule: prule.to_string(),
                        excerpt: truncate_excerpt(&text),
                    });
                }
            }

            let mut matched_offense: Option<(StringFindingKind, String)> = None;
            if opts.forbid_host_paths
                && let Some(rule) = detect_host_path_rule(&text)
            {
                matched_offense = Some((StringFindingKind::HostPathLeak, rule));
            }
            if matched_offense.is_none() {
                for pat in &opts.forbidden_substrings {
                    if text.contains(pat.as_str()) {
                        matched_offense = Some((StringFindingKind::ForbiddenLiteral, pat.clone()));
                        break;
                    }
                }
            }

            if let Some((kind, rule)) = matched_offense {
                if is_allowlisted {
                    allowlisted_count += 1;
                } else {
                    match kind {
                        StringFindingKind::HostPathLeak => {
                            host_path_leak_count += 1;
                            host_path_leak_bytes = host_path_leak_bytes.saturating_add(blen as u64);
                        }
                        StringFindingKind::ForbiddenLiteral => {
                            forbidden_match_count += 1;
                            forbidden_match_bytes =
                                forbidden_match_bytes.saturating_add(blen as u64);
                        }
                        StringFindingKind::PanicBloat => {}
                    }
                    offending.push(OffendingStringEntry {
                        kind,
                        section: sec_name.clone(),
                        offset_hex: format!("{rel_off:#x}"),
                        byte_len: blen,
                        matched_rule: rule,
                        excerpt: truncate_excerpt(&text),
                    });
                }
            }
        }
    }

    offending.sort_by(|a, b| {
        a.kind
            .cmp(&b.kind)
            .then_with(|| a.section.cmp(&b.section))
            .then_with(|| a.offset_hex.cmp(&b.offset_hex))
            .then_with(|| a.excerpt.cmp(&b.excerpt))
    });
    panic_samples.sort_by(|a, b| {
        b.byte_len
            .cmp(&a.byte_len)
            .then_with(|| a.section.cmp(&b.section))
            .then_with(|| a.offset_hex.cmp(&b.offset_hex))
    });

    let offending_count = offending.len();
    let offending_bytes: u64 = offending.iter().map(|e| e.byte_len as u64).sum();

    let mut violations = Vec::new();
    if host_path_leak_count > 0 {
        violations.push(format!(
            "found {host_path_leak_count} leaked host path string(s) ({host_path_leak_bytes} B) in .rodata/.data"
        ));
    }
    if forbidden_match_count > 0 {
        violations.push(format!(
            "found {forbidden_match_count} forbidden literal string(s) ({forbidden_match_bytes} B) in .rodata/.data"
        ));
    }
    if opts.max_panic_strings > 0 && panic_string_count > opts.max_panic_strings {
        violations.push(format!(
            "panic/debug string count ({panic_string_count}) exceeds max_panic_strings ({})",
            opts.max_panic_strings
        ));
    }
    if opts.max_panic_bytes > 0 && panic_string_bytes > opts.max_panic_bytes {
        violations.push(format!(
            "panic/debug string bytes ({panic_string_bytes} B) exceeds max_panic_bytes ({} B)",
            opts.max_panic_bytes
        ));
    }

    let passed = violations.is_empty();

    Ok(ElfStringsAuditReport {
        format: ELF_STRINGS_AUDIT_FORMAT.into(),
        version: ELF_STRINGS_AUDIT_VERSION,
        passed,
        arch,
        class,
        endian,
        elf_sha256,
        scanned_sections,
        min_string_len: min_len,
        total_strings_scanned,
        total_string_bytes,
        forbid_host_paths: opts.forbid_host_paths,
        host_path_leak_count,
        host_path_leak_bytes,
        forbidden_match_count,
        forbidden_match_bytes,
        panic_string_count,
        panic_string_bytes,
        max_panic_strings: opts.max_panic_strings,
        max_panic_bytes: opts.max_panic_bytes,
        allowlisted_count,
        offending_count,
        offending_bytes,
        offending,
        panic_samples,
        violations,
    })
}

/// Renders a deterministic, PR-ready Markdown audit report (`elf-strings-audit.md`)
/// with zero host build paths and zero timestamps.
pub fn render_elf_strings_audit_markdown(report: &ElfStringsAuditReport) -> String {
    let mut out = String::with_capacity(1024);
    let badge = if report.passed { "PASS" } else { "FAIL" };
    let _ = writeln!(out, "# Gaia ELF Strings & Leak Audit — **{badge}**\n");
    let _ = writeln!(
        out,
        "- Architecture: `{} ({} {}-endian)` | ELF SHA-256: `{}`",
        report.arch, report.class, report.endian, report.elf_sha256
    );
    let _ = writeln!(
        out,
        "- Scanned sections ({}): `{}`",
        report.scanned_sections.len(),
        if report.scanned_sections.is_empty() {
            "-".to_string()
        } else {
            report.scanned_sections.join(", ")
        }
    );
    let _ = writeln!(
        out,
        "- Strings scanned: {} ({} B) | Host-path leaks: {} ({} B) | Forbidden literals: {} ({} B) | Allowlisted: {}",
        report.total_strings_scanned,
        report.total_string_bytes,
        report.host_path_leak_count,
        report.host_path_leak_bytes,
        report.forbidden_match_count,
        report.forbidden_match_bytes,
        report.allowlisted_count
    );
    let _ = writeln!(
        out,
        "- Panic/debug string bloat: {} string(s) ({} B) | Caps: count={}, bytes={}\n",
        report.panic_string_count,
        report.panic_string_bytes,
        if report.max_panic_strings > 0 {
            report.max_panic_strings.to_string()
        } else {
            "unlimited".into()
        },
        if report.max_panic_bytes > 0 {
            format!("{} B", report.max_panic_bytes)
        } else {
            "unlimited".into()
        }
    );

    if !report.offending.is_empty() {
        out.push_str("## Offending Strings\n\n");
        out.push_str("| Kind | Section | Offset | Bytes | Matched Rule | Excerpt |\n");
        out.push_str("| :--- | :--- | :--- | ---: | :--- | :--- |\n");
        for f in &report.offending {
            let safe_exc = f.excerpt.replace('|', "\\|").replace('`', "'");
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | {} | `{}` | `{safe_exc}` |",
                f.kind.as_str(),
                f.section,
                f.offset_hex,
                f.byte_len,
                f.matched_rule
            );
        }
    } else {
        out.push_str("Zero host-path leaks or forbidden literal strings detected.\n");
    }

    if !report.violations.is_empty() {
        out.push_str("\n## Violations\n\n");
        for v in &report.violations {
            let _ = writeln!(out, "- {v}");
        }
    }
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

#[allow(clippy::too_many_arguments)]
fn run_elf_strings_audit(
    step_name: &'static str,
    store: &str,
    elf: Artifact,
    forbid_host_paths: bool,
    max_panic_strings: u64,
    max_panic_bytes: u64,
    forbidden_substrings: &str,
    allowlist: &str,
    min_string_len: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(step_name))?;
    let fail = |msg: String| StepError::body(step_name, msg);
    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;

    let forbidden_vec = parse_string_patterns(forbidden_substrings);
    let allow_vec = parse_string_patterns(allowlist);
    let min_len = if min_string_len == 0 {
        DEFAULT_MIN_STRING_LEN
    } else {
        usize::try_from(min_string_len).unwrap_or(DEFAULT_MIN_STRING_LEN)
    };
    let max_panic_cnt = usize::try_from(max_panic_strings).unwrap_or(usize::MAX);

    let key = KeyBuilder::new(step_name, RECIPE_VERSION)
        .config("forbid_host_paths", forbid_host_paths.to_string())
        .config("max_panic_strings", max_panic_cnt.to_string())
        .config("max_panic_bytes", max_panic_bytes.to_string())
        .config("forbidden_substrings", forbidden_vec.join(","))
        .config("allowlist", allow_vec.join(","))
        .config("min_string_len", min_len.to_string())
        .config("fail_on_violation", fail_on_violation.to_string())
        .input("elf", elf_obj.digest)
        .finish();

    let made = Step::new(&store, cx, step_name, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let elf_file = resolve_artifact_file(&store.path(&elf_obj)).map_err(fail)?;
            let elf_bytes =
                std::fs::read(&elf_file).map_err(|e| fail(format!("reading ELF binary: {e}")))?;

            let opts = ElfStringsAuditOptions {
                forbid_host_paths,
                max_panic_strings: max_panic_cnt,
                max_panic_bytes,
                forbidden_substrings: forbidden_vec.clone(),
                allowlist: allow_vec.clone(),
                min_string_len: min_len,
            };
            let report = audit_elf_strings_bytes(&elf_bytes, &opts).map_err(fail)?;

            if fail_on_violation && !report.passed {
                return Err(fail(format!(
                    "ELF strings audit failed ({} violation(s)):\n  - {}",
                    report.violations.len(),
                    report.violations.join("\n  - ")
                )));
            }

            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            json.push('\n');
            let md = render_elf_strings_audit_markdown(&report);

            write_file_0644(&work.dir().join(REPORT_FILE), json.as_bytes()).map_err(fail)?;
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

/// Scans `.rodata`/`.data` sections of an ELF32/ELF64 binary in pure Rust for
/// leaked host paths, panic/debug string bloat, and custom forbidden literals,
/// emitting `elf-strings-audit.json` (`gaia.elf-strings-audit` v1) and
/// `elf-strings-audit.md`.
#[node(
    id = "gaia.firmware.elf-strings-audit",
    inputs(
        store,
        elf,
        forbid_host_paths,
        max_panic_strings,
        max_panic_bytes,
        forbidden_substrings,
        allowlist,
        min_string_len,
        fail_on_violation
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_elf_strings_audit(
    store: &str,
    elf: Artifact,
    forbid_host_paths: bool,
    max_panic_strings: u64,
    max_panic_bytes: u64,
    forbidden_substrings: &str,
    allowlist: &str,
    min_string_len: u64,
    fail_on_violation: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_elf_strings_audit(
        GEN_NAME,
        store,
        elf,
        forbid_host_paths,
        max_panic_strings,
        max_panic_bytes,
        forbidden_substrings,
        allowlist,
        min_string_len,
        fail_on_violation,
        cx,
    )
}

/// Fail-closed CI gate scanning `.rodata`/`.data` sections of an ELF32/ELF64
/// binary for leaked host paths, panic/debug string bloat over budget, and
/// custom forbidden literals.
#[node(
    id = "gaia.check.elf-strings-audit",
    inputs(
        store,
        elf,
        forbid_host_paths,
        max_panic_strings,
        max_panic_bytes,
        forbidden_substrings,
        allowlist,
        min_string_len
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_elf_strings_audit(
    store: &str,
    elf: Artifact,
    forbid_host_paths: bool,
    max_panic_strings: u64,
    max_panic_bytes: u64,
    forbidden_substrings: &str,
    allowlist: &str,
    min_string_len: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    run_elf_strings_audit(
        CHECK_NAME,
        store,
        elf,
        forbid_host_paths,
        max_panic_strings,
        max_panic_bytes,
        forbidden_substrings,
        allowlist,
        min_string_len,
        true,
        cx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_elf32_with_rodata_and_data(rodata: &[u8], data: &[u8]) -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let add_str = |buf: &mut Vec<u8>, s: &str| -> u32 {
            let off = buf.len() as u32;
            buf.extend_from_slice(s.as_bytes());
            buf.push(0);
            off
        };
        let n_text = add_str(&mut shstrtab, ".text");
        let n_rodata = add_str(&mut shstrtab, ".rodata");
        let n_data = add_str(&mut shstrtab, ".data");
        let n_shstr = add_str(&mut shstrtab, ".shstrtab");

        let text = vec![0x13u8; 64];
        let mut buf = vec![0u8; 52];
        buf[0..4].copy_from_slice(b"\x7fELF");
        buf[4] = 1; // ELF32
        buf[5] = 1; // LE
        buf[6] = 1;
        buf[16..18].copy_from_slice(&2u16.to_le_bytes());
        buf[18..20].copy_from_slice(&243u16.to_le_bytes()); // EM_RISCV
        buf[20..24].copy_from_slice(&1u32.to_le_bytes());
        buf[40..42].copy_from_slice(&52u16.to_le_bytes());
        buf[46..48].copy_from_slice(&40u16.to_le_bytes());
        buf[48..50].copy_from_slice(&5u16.to_le_bytes());
        buf[50..52].copy_from_slice(&4u16.to_le_bytes());

        let append = |b: &mut Vec<u8>, d: &[u8]| -> (u32, u32) {
            while !b.len().is_multiple_of(4) {
                b.push(0);
            }
            let off = b.len() as u32;
            b.extend_from_slice(d);
            (off, d.len() as u32)
        };
        let (o_text, l_text) = append(&mut buf, &text);
        let (o_ro, l_ro) = append(&mut buf, rodata);
        let (o_da, l_da) = append(&mut buf, data);
        let (o_shstr, l_shstr) = append(&mut buf, &shstrtab);

        while !buf.len().is_multiple_of(4) {
            buf.push(0);
        }
        let shoff = buf.len() as u32;
        buf[32..36].copy_from_slice(&shoff.to_le_bytes());

        let push_sh = |b: &mut Vec<u8>, name: u32, ty: u32, flags: u32, off: u32, size: u32| {
            b.extend_from_slice(&name.to_le_bytes());
            b.extend_from_slice(&ty.to_le_bytes());
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&off.to_le_bytes());
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(&4u32.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
        };
        push_sh(&mut buf, 0, 0, 0, 0, 0);
        push_sh(&mut buf, n_text, 1, 0x6, o_text, l_text);
        push_sh(&mut buf, n_rodata, 1, 0x2, o_ro, l_ro);
        push_sh(&mut buf, n_data, 1, 0x3, o_da, l_da);
        push_sh(&mut buf, n_shstr, 3, 0, o_shstr, l_shstr);
        buf
    }

    #[test]
    fn audits_rodata_and_data_detects_host_path_leaks_panic_bloat_and_reproduces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        // 1) Clean shipping ELF passes and reproduces byte-for-byte across stores.
        let clean_elf = build_elf32_with_rodata_and_data(
            b"fw-v1.0.0\0sensor_ready\0allow_test_token\0",
            b"ok_state\0",
        );
        let clean_path = root.join("clean.elf");
        std::fs::write(&clean_path, &clean_elf).expect("write clean");

        let run_clean = |store: &Store, sp: &str| {
            let art = Artifact {
                kind: ArtifactKind::parse("elf"),
                object: store.put_file(&clean_path).expect("put clean").into(),
            };
            check_elf_strings_audit(
                sp,
                art,
                true,
                0,
                0,
                "SECRET_KEY,allow_test_token",
                "allow_test_token",
                4,
                &Ctx::new(),
            )
            .expect("clean passes")
        };
        let (ra, ma) = run_clean(&store_a, &sa);
        let (rb, mb) = run_clean(&store_b, &sb);
        assert_eq!(ra.object, rb.object, "JSON must reproduce across stores");
        assert_eq!(ma.object, mb.object, "MD must reproduce across stores");

        let parsed: ElfStringsAuditReport = serde_json::from_slice(
            &std::fs::read(ra.object.path_in(&store_a).expect("ra")).expect("read ra"),
        )
        .expect("parse ra");
        assert_eq!(parsed.format, ELF_STRINGS_AUDIT_FORMAT);
        assert_eq!(parsed.version, ELF_STRINGS_AUDIT_VERSION);
        assert!(parsed.passed);
        assert_eq!(parsed.host_path_leak_count, 0);
        assert_eq!(parsed.forbidden_match_count, 0);
        assert_eq!(parsed.allowlisted_count, 1);
        assert_eq!(parsed.offending_count, 0);
        assert_eq!(parsed.scanned_sections, vec![".data", ".rodata"]);

        let md = std::fs::read_to_string(ma.object.path_in(&store_a).expect("ma")).expect("md");
        assert!(md.contains("PASS"));
        assert!(!md.contains(&root.display().to_string()));

        // 2) Host path leaks (Unix + Windows) and panic bloat fail closed.
        let leaky_elf = build_elf32_with_rodata_and_data(
            b"/home/dev/project/src/main.rs:42\0C:\\Users\\builder\\repo\\lib.rs\0panicked at index out of bounds\0",
            b"SECRET_KEY=12345\0",
        );
        let leaky_path = root.join("leaky.elf");
        std::fs::write(&leaky_path, &leaky_elf).expect("write leaky");
        let leaky_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&leaky_path).expect("put leaky").into(),
        };

        let err = check_elf_strings_audit(
            &sa,
            leaky_art.clone(),
            true,
            1,
            0,
            "SECRET_KEY",
            "",
            4,
            &Ctx::new(),
        )
        .expect_err("leaky ELF must fail closed");
        let msg = err.to_string();
        assert!(msg.contains("leaked host path"), "{msg}");
        assert!(msg.contains("forbidden literal"), "{msg}");
        assert!(msg.contains("max_panic_strings"), "{msg}");

        // 3) Report-only mode (`fail_on_violation = false`) emits full failing JSON report.
        let (rep_only, _) = firmware_elf_strings_audit(
            &sa,
            leaky_art,
            true,
            1,
            0,
            "SECRET_KEY",
            "",
            4,
            false,
            &Ctx::new(),
        )
        .expect("report-only emits JSON");
        let failed: ElfStringsAuditReport = serde_json::from_slice(
            &std::fs::read(rep_only.object.path_in(&store_a).expect("ro")).expect("read ro"),
        )
        .expect("parse ro");
        assert!(!failed.passed);
        assert_eq!(failed.host_path_leak_count, 2);
        assert_eq!(failed.forbidden_match_count, 1);
        assert_eq!(failed.panic_string_count, 2); // `.rs:` + `panicked at`
        assert_eq!(failed.offending_count, 3);
        assert_eq!(failed.violations.len(), 3);
    }
}
