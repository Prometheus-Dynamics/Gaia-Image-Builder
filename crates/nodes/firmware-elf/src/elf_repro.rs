//! `gaia.check.elf-repro`: pure-Rust, zero-unsafe deterministic firmware
//! reproducibility verifier comparing two independently built ELF (ELF32/ELF64,
//! LE/BE) or flat image artifacts section-by-section.
//!
//! Verifies byte-identical loadable `SHF_ALLOC` `SHT_PROGBITS` sections
//! (`.text`, `.rodata`, `.data`, etc.), matching `SHT_NOBITS` (`.bss`)
//! addresses/sizes, matching `PT_LOAD` segments, and matching ELF header
//! metadata (`class`, `endian`, `e_machine`, `e_entry`), while optionally
//! listing and ignoring non-deterministic metadata sections (such as
//! `.debug_*`, `.comment`, `.note.gnu.build-id`, or caller-supplied patterns).
//!
//! Emits deterministic `elf-repro.json` (`gaia.elf-repro` v1) and a PR-ready
//! Markdown diff report `elf-repro.md`.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.check.elf-repro";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "elf-repro.json";
const SUMMARY_FILE: &str = "elf-repro.md";

/// Schema identifier of [`ElfReproReport`].
pub const ELF_REPRO_FORMAT: &str = "gaia.elf-repro";
/// Schema version of [`ElfReproReport`].
pub const ELF_REPRO_VERSION: u32 = 1;

const SHT_PROGBITS: u32 = 1;
const SHT_SYMTAB: u32 = 2;
const SHT_STRTAB: u32 = 3;
const SHT_NOTE: u32 = 7;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u64 = 0x2;
const PT_LOAD: u32 = 1;

/// Comparison outcome for one section across the two independently built artifacts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SectionReproStatus {
    Identical,
    Diff,
    IgnoredDiff,
    OnlyInFirst,
    OnlyInSecond,
}

impl SectionReproStatus {
    /// Lowercase label matching JSON serialization.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Identical => "identical",
            Self::Diff => "diff",
            Self::IgnoredDiff => "ignored_diff",
            Self::OnlyInFirst => "only_in_first",
            Self::OnlyInSecond => "only_in_second",
        }
    }
}

/// Section-by-section comparison record inside [`ElfReproReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionReproEntry {
    pub name: String,
    pub status: SectionReproStatus,
    pub alloc: bool,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_size: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub second_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_diff_offset: Option<u64>,
}

/// Deterministic firmware reproducibility report (`elf-repro.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfReproReport {
    pub format: String,
    pub version: u32,
    pub mode: String,
    pub reproducible: bool,
    pub whole_file_identical: bool,
    pub first_size_bytes: u64,
    pub second_size_bytes: u64,
    pub first_sha256: String,
    pub second_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_identical: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_segments_identical: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub header_diffs: Vec<String>,
    pub total_sections: usize,
    pub identical_sections: usize,
    pub diff_sections: usize,
    pub ignored_diff_sections: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<SectionReproEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_first_diff_offset: Option<u64>,
}

/// Options controlling [`compare_elf_repro`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElfReproOptions {
    /// Exact or trailing-`*` prefix patterns of sections whose differences are
    /// recorded as `ignored_diff` instead of failing reproducibility.
    pub ignore_sections: Vec<String>,
    /// When `true`, differences in non-`SHF_ALLOC` metadata sections (`.debug_*`,
    /// `.comment`, `.symtab`, `.strtab`, `.shstrtab`, etc.) and `.note.gnu.build-id`
    /// are recorded as `ignored_diff` while all loadable `SHF_ALLOC` code/data
    /// sections and `PT_LOAD` segments remain strictly byte-identical.
    pub ignore_non_loadable: bool,
}

/// Parses comma- or whitespace-separated section glob patterns into a sorted,
/// deduplicated list.
pub fn parse_ignore_sections(raw: &str) -> Vec<String> {
    let set: BTreeSet<String> = raw
        .split(|c: char| c.is_ascii_whitespace() || c == ',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect();
    set.into_iter().collect()
}

fn pattern_matches(name: &str, pat: &str) -> bool {
    if let Some(prefix) = pat.strip_suffix('*') {
        name.starts_with(prefix)
    } else {
        name == pat
    }
}

fn is_ignored_section(name: &str, alloc: bool, opts: &ElfReproOptions) -> bool {
    if opts
        .ignore_sections
        .iter()
        .any(|p| pattern_matches(name, p))
    {
        return true;
    }
    if opts.ignore_non_loadable && (!alloc || name == ".note.gnu.build-id") {
        return true;
    }
    false
}

fn section_kind_name(sh_type: u32) -> String {
    match sh_type {
        SHT_PROGBITS => "PROGBITS".into(),
        SHT_SYMTAB => "SYMTAB".into(),
        SHT_STRTAB => "STRTAB".into(),
        SHT_NOTE => "NOTE".into(),
        SHT_NOBITS => "NOBITS".into(),
        other => format!("SHT_{other:#x}"),
    }
}

fn first_diff_offset(a: &[u8], b: &[u8]) -> Option<u64> {
    let min = a.len().min(b.len());
    for i in 0..min {
        if a[i] != b[i] {
            return Some(i as u64);
        }
    }
    if a.len() != b.len() {
        Some(min as u64)
    } else {
        None
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    big: bool,
}

impl<'a> Reader<'a> {
    fn slice(&self, off: u64, len: usize) -> Result<&'a [u8], String> {
        let start = usize::try_from(off).map_err(|_| "ELF offset overflow".to_string())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "ELF slice length overflow".to_string())?;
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

struct ParsedSection<'a> {
    name: String,
    sh_type: u32,
    alloc: bool,
    addr: u64,
    size: u64,
    data: Option<&'a [u8]>,
}

struct ParsedLoadSeg<'a> {
    paddr: u64,
    vaddr: u64,
    memsz: u64,
    flags: u32,
    data: &'a [u8],
}

struct ParsedElf<'a> {
    class: &'static str,
    endian: &'static str,
    machine: u16,
    entry: u64,
    sections: Vec<ParsedSection<'a>>,
    load_segments: Vec<ParsedLoadSeg<'a>>,
}

fn parse_elf<'a>(bytes: &'a [u8], label: &str) -> Result<ParsedElf<'a>, String> {
    if bytes.len() < 52 || &bytes[0..4] != b"\x7fELF" {
        return Err(format!("{label} is not a valid ELF binary"));
    }
    let is64 = match bytes[4] {
        1 => false,
        2 => true,
        other => return Err(format!("{label}: invalid EI_CLASS {other}")),
    };
    let big = match bytes[5] {
        1 => false,
        2 => true,
        other => return Err(format!("{label}: invalid EI_DATA {other}")),
    };
    if is64 && bytes.len() < 64 {
        return Err(format!("{label}: truncated ELF64 header"));
    }
    let r = Reader { bytes, big };
    let machine = r.u16(18)?;
    let (entry, phoff, shoff, phentsize, phnum, shentsize, shnum, shstrndx) = if is64 {
        (
            r.u64(24)?,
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
            u64::from(r.u32(24)?),
            u64::from(r.u32(28)?),
            u64::from(r.u32(32)?),
            u64::from(r.u16(42)?),
            usize::from(r.u16(44)?),
            u64::from(r.u16(46)?),
            usize::from(r.u16(48)?),
            usize::from(r.u16(50)?),
        )
    };

    let mut load_segments = Vec::new();
    let min_phent = if is64 { 56u64 } else { 32u64 };
    if phnum > 0 && phentsize >= min_phent {
        for idx in 0..phnum {
            let base = phoff
                .checked_add((idx as u64).saturating_mul(phentsize))
                .ok_or_else(|| format!("{label}: program header offset overflow"))?;
            let p_type = r.u32(base)?;
            if p_type != PT_LOAD {
                continue;
            }
            let (flags, offset, vaddr, paddr, filesz, memsz) = if is64 {
                (
                    r.u32(base + 4)?,
                    r.u64(base + 8)?,
                    r.u64(base + 16)?,
                    r.u64(base + 24)?,
                    r.u64(base + 32)?,
                    r.u64(base + 40)?,
                )
            } else {
                (
                    r.u32(base + 24)?,
                    u64::from(r.u32(base + 4)?),
                    u64::from(r.u32(base + 8)?),
                    u64::from(r.u32(base + 12)?),
                    u64::from(r.u32(base + 16)?),
                    u64::from(r.u32(base + 20)?),
                )
            };
            let len =
                usize::try_from(filesz).map_err(|_| format!("{label}: PT_LOAD filesz overflow"))?;
            let data = r.slice(offset, len)?;
            load_segments.push(ParsedLoadSeg {
                paddr,
                vaddr,
                memsz,
                flags,
                data,
            });
        }
    }

    let mut sections = Vec::new();
    let min_shent = if is64 { 64u64 } else { 40u64 };
    if shnum > 0 {
        if shentsize < min_shent {
            return Err(format!("{label}: invalid shentsize {shentsize}"));
        }
        let mut raw_hdrs = Vec::with_capacity(shnum);
        for idx in 0..shnum {
            let base = shoff
                .checked_add((idx as u64).saturating_mul(shentsize))
                .ok_or_else(|| format!("{label}: section header offset overflow"))?;
            let name_off = r.u32(base)?;
            let sh_type = r.u32(base + 4)?;
            let (flags, addr, offset, size) = if is64 {
                (
                    r.u64(base + 8)?,
                    r.u64(base + 16)?,
                    r.u64(base + 24)?,
                    r.u64(base + 32)?,
                )
            } else {
                (
                    u64::from(r.u32(base + 8)?),
                    u64::from(r.u32(base + 12)?),
                    u64::from(r.u32(base + 16)?),
                    u64::from(r.u32(base + 20)?),
                )
            };
            raw_hdrs.push((name_off, sh_type, flags, addr, offset, size));
        }

        let shstrtab: &[u8] = if let Some(&(_, _, _, _, off, sz)) = raw_hdrs.get(shstrndx) {
            let len =
                usize::try_from(sz).map_err(|_| format!("{label}: shstrtab size overflow"))?;
            r.slice(off, len)?
        } else {
            &[]
        };

        for (idx, (name_off, sh_type, flags, addr, offset, size)) in
            raw_hdrs.into_iter().enumerate()
        {
            if idx == 0 && sh_type == 0 {
                continue; // skip SHT_NULL
            }
            let name = shstrtab
                .get(name_off as usize..)
                .map(|tail| {
                    let nul = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
                    String::from_utf8_lossy(&tail[..nul]).into_owned()
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("<section#{idx}>"));
            let data = if sh_type == SHT_NOBITS {
                None
            } else {
                let len =
                    usize::try_from(size).map_err(|_| format!("{label}: section size overflow"))?;
                Some(r.slice(offset, len)?)
            };
            sections.push(ParsedSection {
                name,
                sh_type,
                alloc: (flags & SHF_ALLOC) != 0,
                addr,
                size,
                data,
            });
        }
    }

    Ok(ParsedElf {
        class: if is64 { "elf64" } else { "elf32" },
        endian: if big { "be" } else { "le" },
        machine,
        entry,
        sections,
        load_segments,
    })
}

fn load_segments_match(a: &[ParsedLoadSeg<'_>], b: &[ParsedLoadSeg<'_>]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| {
        x.paddr == y.paddr
            && x.vaddr == y.vaddr
            && x.memsz == y.memsz
            && x.flags == y.flags
            && x.data == y.data
    })
}

/// Compares two independently built ELF or flat firmware image byte slices
/// according to `opts`, returning a deterministic [`ElfReproReport`].
pub fn compare_elf_repro(
    first: &[u8],
    second: &[u8],
    opts: &ElfReproOptions,
) -> Result<ElfReproReport, String> {
    let first_sha = Digest::of_bytes(first).hex();
    let second_sha = Digest::of_bytes(second).hex();
    let whole_file_identical = first == second;

    let both_elf = first.starts_with(b"\x7fELF") && second.starts_with(b"\x7fELF");
    if !both_elf {
        let raw_diff = first_diff_offset(first, second);
        return Ok(ElfReproReport {
            format: ELF_REPRO_FORMAT.into(),
            version: ELF_REPRO_VERSION,
            mode: "raw-image".into(),
            reproducible: whole_file_identical,
            whole_file_identical,
            first_size_bytes: first.len() as u64,
            second_size_bytes: second.len() as u64,
            first_sha256: first_sha,
            second_sha256: second_sha,
            header_identical: None,
            load_segments_identical: None,
            header_diffs: Vec::new(),
            total_sections: 0,
            identical_sections: 0,
            diff_sections: usize::from(!whole_file_identical),
            ignored_diff_sections: 0,
            sections: Vec::new(),
            raw_first_diff_offset: raw_diff,
        });
    }

    let elf_a = parse_elf(first, "first ELF")?;
    let elf_b = parse_elf(second, "second ELF")?;

    let mut header_diffs = Vec::new();
    if elf_a.class != elf_b.class {
        header_diffs.push(format!("class: {} vs {}", elf_a.class, elf_b.class));
    }
    if elf_a.endian != elf_b.endian {
        header_diffs.push(format!("endian: {} vs {}", elf_a.endian, elf_b.endian));
    }
    if elf_a.machine != elf_b.machine {
        header_diffs.push(format!("e_machine: {} vs {}", elf_a.machine, elf_b.machine));
    }
    if elf_a.entry != elf_b.entry {
        header_diffs.push(format!("e_entry: {:#x} vs {:#x}", elf_a.entry, elf_b.entry));
    }
    let header_identical = header_diffs.is_empty();
    let load_identical = load_segments_match(&elf_a.load_segments, &elf_b.load_segments);

    // Index sections deterministically by (name, occurrence_index) so duplicate
    // section names (rare, e.g. unmerged comdat) still compare cleanly.
    fn index_sections<'s, 'b>(
        secs: &'s [ParsedSection<'b>],
    ) -> BTreeMap<(String, usize), &'s ParsedSection<'b>> {
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut map: BTreeMap<(String, usize), &'s ParsedSection<'b>> = BTreeMap::new();
        for s in secs {
            let c = counts.entry(s.name.as_str()).or_insert(0);
            let occ = *c;
            *c += 1;
            map.insert((s.name.clone(), occ), s);
        }
        map
    }
    let map_a = index_sections(&elf_a.sections);
    let map_b = index_sections(&elf_b.sections);
    let mut keys: BTreeSet<(String, usize)> = BTreeSet::new();
    keys.extend(map_a.keys().cloned());
    keys.extend(map_b.keys().cloned());

    let mut sections = Vec::with_capacity(keys.len());
    let mut identical_sections = 0usize;
    let mut diff_sections = 0usize;
    let mut ignored_diff_sections = 0usize;

    for key in keys {
        match (map_a.get(&key), map_b.get(&key)) {
            (Some(sa), Some(sb)) => {
                let alloc = sa.alloc || sb.alloc;
                let same = match (sa.data, sb.data) {
                    (Some(da), Some(db)) => sa.sh_type == sb.sh_type && da == db,
                    (None, None) => {
                        sa.sh_type == sb.sh_type && sa.addr == sb.addr && sa.size == sb.size
                    }
                    _ => false,
                };
                let status = if same {
                    identical_sections += 1;
                    SectionReproStatus::Identical
                } else if is_ignored_section(&sa.name, alloc, opts) {
                    ignored_diff_sections += 1;
                    SectionReproStatus::IgnoredDiff
                } else {
                    diff_sections += 1;
                    SectionReproStatus::Diff
                };
                let diff_off = match (sa.data, sb.data) {
                    (Some(da), Some(db)) => first_diff_offset(da, db),
                    _ => None,
                };
                sections.push(SectionReproEntry {
                    name: sa.name.clone(),
                    status,
                    alloc,
                    kind: section_kind_name(sa.sh_type),
                    first_size: Some(sa.size),
                    second_size: Some(sb.size),
                    first_sha256: sa.data.map(|d| Digest::of_bytes(d).hex()),
                    second_sha256: sb.data.map(|d| Digest::of_bytes(d).hex()),
                    first_diff_offset: diff_off,
                });
            }
            (Some(sa), None) => {
                let status = if is_ignored_section(&sa.name, sa.alloc, opts) {
                    ignored_diff_sections += 1;
                    SectionReproStatus::IgnoredDiff
                } else {
                    diff_sections += 1;
                    SectionReproStatus::OnlyInFirst
                };
                sections.push(SectionReproEntry {
                    name: sa.name.clone(),
                    status,
                    alloc: sa.alloc,
                    kind: section_kind_name(sa.sh_type),
                    first_size: Some(sa.size),
                    second_size: None,
                    first_sha256: sa.data.map(|d| Digest::of_bytes(d).hex()),
                    second_sha256: None,
                    first_diff_offset: None,
                });
            }
            (None, Some(sb)) => {
                let status = if is_ignored_section(&sb.name, sb.alloc, opts) {
                    ignored_diff_sections += 1;
                    SectionReproStatus::IgnoredDiff
                } else {
                    diff_sections += 1;
                    SectionReproStatus::OnlyInSecond
                };
                sections.push(SectionReproEntry {
                    name: sb.name.clone(),
                    status,
                    alloc: sb.alloc,
                    kind: section_kind_name(sb.sh_type),
                    first_size: None,
                    second_size: Some(sb.size),
                    first_sha256: None,
                    second_sha256: sb.data.map(|d| Digest::of_bytes(d).hex()),
                    first_diff_offset: None,
                });
            }
            (None, None) => {}
        }
    }

    // If section headers are absent (stripped ELF with only PT_LOAD), rely on load_identical.
    let reproducible = if sections.is_empty() {
        header_identical && load_identical
    } else {
        header_identical
            && diff_sections == 0
            && (load_identical || !opts.ignore_sections.is_empty())
    };

    Ok(ElfReproReport {
        format: ELF_REPRO_FORMAT.into(),
        version: ELF_REPRO_VERSION,
        mode: "elf".into(),
        reproducible,
        whole_file_identical,
        first_size_bytes: first.len() as u64,
        second_size_bytes: second.len() as u64,
        first_sha256: first_sha,
        second_sha256: second_sha,
        header_identical: Some(header_identical),
        load_segments_identical: Some(load_identical),
        header_diffs,
        total_sections: sections.len(),
        identical_sections,
        diff_sections,
        ignored_diff_sections,
        sections,
        raw_first_diff_offset: None,
    })
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

/// Renders [`ElfReproReport`] as a deterministic, PR-ready Markdown report.
pub fn render_elf_repro_markdown(report: &ElfReproReport) -> String {
    let mut out = String::new();
    let verdict = if report.reproducible {
        "REPRODUCIBLE"
    } else {
        "NON-REPRODUCIBLE"
    };
    let _ = writeln!(out, "# Firmware Reproducibility Check ({verdict})\n");
    let _ = writeln!(out, "- Mode: `{}`", report.mode);
    let _ = writeln!(
        out,
        "- Whole-file identical: {}",
        if report.whole_file_identical {
            "yes"
        } else {
            "no"
        }
    );
    let _ = writeln!(
        out,
        "- First: {} B (`{}`) | Second: {} B (`{}`)",
        report.first_size_bytes,
        short_sha(&report.first_sha256),
        report.second_size_bytes,
        short_sha(&report.second_sha256)
    );
    if report.total_sections > 0 {
        let _ = writeln!(
            out,
            "- Sections: {} total ({} identical, {} differing, {} ignored metadata diffs)\n",
            report.total_sections,
            report.identical_sections,
            report.diff_sections,
            report.ignored_diff_sections
        );
    } else {
        out.push('\n');
    }

    if !report.header_diffs.is_empty() {
        out.push_str("## ELF Header Differences\n\n");
        for d in &report.header_diffs {
            let _ = writeln!(out, "- {d}");
        }
        out.push('\n');
    }

    if !report.sections.is_empty() {
        out.push_str(
            "| Section | Status | Alloc | Kind | First (B) | Second (B) | First Diff Offset | First SHA-256 | Second SHA-256 |\n",
        );
        out.push_str("|---|---|---|---|---:|---:|---:|---|---|\n");
        for s in &report.sections {
            let f_sz = s
                .first_size
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into());
            let s_sz = s
                .second_size
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".into());
            let diff_off = s
                .first_diff_offset
                .map(|v| format!("{v:#x}"))
                .unwrap_or_else(|| "-".into());
            let f_sha = s.first_sha256.as_deref().map(short_sha).unwrap_or("-");
            let s_sha = s.second_sha256.as_deref().map(short_sha).unwrap_or("-");
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} | `{}` | `{}` |",
                s.name,
                s.status.as_str(),
                if s.alloc { "yes" } else { "no" },
                s.kind,
                f_sz,
                s_sz,
                diff_off,
                f_sha,
                s_sha
            );
        }
    } else if let Some(off) = report.raw_first_diff_offset {
        let _ = writeln!(out, "First differing byte offset: `{off:#x}`.");
    }
    out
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

/// Deterministic firmware reproducibility verifier node comparing two
/// independently built ELF or flat image artifacts section-by-section, emitting
/// `elf-repro.json` (`report`) and `elf-repro.md` (`summary`).
#[node(
    id = "gaia.check.elf-repro",
    inputs(
        store,
        first,
        second,
        ignore_sections,
        ignore_non_loadable,
        fail_on_diff
    ),
    outputs(report, summary)
)]
pub fn check_elf_repro(
    store: &str,
    first: Artifact,
    second: Artifact,
    ignore_sections: &str,
    ignore_non_loadable: bool,
    fail_on_diff: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let obj_a = first
        .object
        .object_ref()
        .ok_or_else(|| fail("`first` artifact is not in the store".into()))?;
    let obj_b = second
        .object
        .object_ref()
        .ok_or_else(|| fail("`second` artifact is not in the store".into()))?;
    let patterns = parse_ignore_sections(ignore_sections);

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("ignore_sections", patterns.join(","))
        .config("ignore_non_loadable", ignore_non_loadable.to_string())
        .config("fail_on_diff", fail_on_diff.to_string())
        .input("first", obj_a.digest)
        .input("second", obj_b.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let path_a = resolve_artifact_file(&store.path(&obj_a)).map_err(fail)?;
            let path_b = resolve_artifact_file(&store.path(&obj_b)).map_err(fail)?;
            let bytes_a =
                std::fs::read(&path_a).map_err(|e| fail(format!("reading first artifact: {e}")))?;
            let bytes_b = std::fs::read(&path_b)
                .map_err(|e| fail(format!("reading second artifact: {e}")))?;
            let _ = file_digest(&path_a);
            let opts = ElfReproOptions {
                ignore_sections: patterns.clone(),
                ignore_non_loadable,
            };
            let report = compare_elf_repro(&bytes_a, &bytes_b, &opts).map_err(fail)?;
            if fail_on_diff && !report.reproducible {
                let mut reasons = report.header_diffs.clone();
                for s in &report.sections {
                    if matches!(
                        s.status,
                        SectionReproStatus::Diff
                            | SectionReproStatus::OnlyInFirst
                            | SectionReproStatus::OnlyInSecond
                    ) {
                        let off = s
                            .first_diff_offset
                            .map(|o| format!(" @ {o:#x}"))
                            .unwrap_or_default();
                        reasons.push(format!("`{}` [{}]{off}", s.name, s.status.as_str()));
                    }
                }
                if reasons.is_empty()
                    && let Some(off) = report.raw_first_diff_offset
                {
                    reasons.push(format!("raw image differs at offset {off:#x}"));
                }
                return Err(fail(format!(
                    "firmware reproducibility check failed: {}",
                    reasons.join(", ")
                )));
            }
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_elf_repro_markdown(&report);
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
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
    use gaia_step::{logs_dir, step_records};

    fn push_str(buf: &mut Vec<u8>, s: &str) -> u32 {
        let off = buf.len() as u32;
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        off
    }

    fn build_repro_elf32(text: &[u8], rodata: &[u8], comment: &[u8], debug_info: &[u8]) -> Vec<u8> {
        let mut shstrtab = vec![0u8];
        let n_text = push_str(&mut shstrtab, ".text");
        let n_rodata = push_str(&mut shstrtab, ".rodata");
        let n_comment = push_str(&mut shstrtab, ".comment");
        let n_debug = push_str(&mut shstrtab, ".debug_info");
        let n_shstrtab = push_str(&mut shstrtab, ".shstrtab");

        // Header (52) + 1 PT_LOAD (32) = 84
        let mut out = vec![0u8; 84];
        let off_text = out.len() as u32;
        out.extend_from_slice(text);
        let off_rodata = out.len() as u32;
        out.extend_from_slice(rodata);
        let load_end = out.len() as u32;
        let off_comment = out.len() as u32;
        out.extend_from_slice(comment);
        let off_debug = out.len() as u32;
        out.extend_from_slice(debug_info);
        let off_shstrtab = out.len() as u32;
        out.extend_from_slice(&shstrtab);

        let shoff = out.len() as u32;
        let shdrs: [[u32; 8]; 6] = [
            [0, 0, 0, 0, 0, 0, 0, 0],
            [
                n_text,
                SHT_PROGBITS,
                0x6,
                0x4200_0000,
                off_text,
                text.len() as u32,
                0,
                0,
            ],
            [
                n_rodata,
                SHT_PROGBITS,
                0x2,
                0x4200_0100,
                off_rodata,
                rodata.len() as u32,
                0,
                0,
            ],
            [
                n_comment,
                SHT_PROGBITS,
                0x0,
                0,
                off_comment,
                comment.len() as u32,
                0,
                0,
            ],
            [
                n_debug,
                SHT_PROGBITS,
                0x0,
                0,
                off_debug,
                debug_info.len() as u32,
                0,
                0,
            ],
            [
                n_shstrtab,
                SHT_STRTAB,
                0x0,
                0,
                off_shstrtab,
                shstrtab.len() as u32,
                0,
                0,
            ],
        ];
        for [name, kind, flags, addr, off, size, link, entsize] in shdrs {
            out.extend_from_slice(&name.to_le_bytes());
            out.extend_from_slice(&kind.to_le_bytes());
            out.extend_from_slice(&flags.to_le_bytes());
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&link.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
            out.extend_from_slice(&4u32.to_le_bytes());
            out.extend_from_slice(&entsize.to_le_bytes());
        }

        let mut hdr = Vec::with_capacity(52);
        hdr.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        hdr.extend_from_slice(&2u16.to_le_bytes());
        hdr.extend_from_slice(&243u16.to_le_bytes()); // EM_RISCV
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        hdr.extend_from_slice(&52u32.to_le_bytes()); // phoff
        hdr.extend_from_slice(&shoff.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&52u16.to_le_bytes());
        hdr.extend_from_slice(&32u16.to_le_bytes());
        hdr.extend_from_slice(&1u16.to_le_bytes()); // phnum
        hdr.extend_from_slice(&40u16.to_le_bytes());
        hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&5u16.to_le_bytes());
        out[..52].copy_from_slice(&hdr);

        let load_len = load_end - off_text;
        let mut ph = Vec::with_capacity(32);
        ph.extend_from_slice(&PT_LOAD.to_le_bytes());
        ph.extend_from_slice(&off_text.to_le_bytes());
        ph.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        ph.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        ph.extend_from_slice(&load_len.to_le_bytes());
        ph.extend_from_slice(&load_len.to_le_bytes());
        ph.extend_from_slice(&5u32.to_le_bytes());
        ph.extend_from_slice(&4u32.to_le_bytes());
        out[52..84].copy_from_slice(&ph);
        out
    }

    #[test]
    fn verifies_loadable_sections_ignores_debug_metadata_and_catches_text_drift() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let text = vec![0x13u8; 256];
        let rodata = vec![0x5Au8; 64];
        let elf1 = build_repro_elf32(&text, &rodata, b"build-host-A", b"dwarf-path-A");
        let elf2 = build_repro_elf32(&text, &rodata, b"build-host-B", b"dwarf-path-B");

        let p1 = work.path().join("a.elf");
        let p2 = work.path().join("b.elf");
        std::fs::write(&p1, &elf1).expect("write 1");
        std::fs::write(&p2, &elf2).expect("write 2");

        let a1 = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&p1).expect("put 1").into(),
        };
        let a2 = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&p2).expect("put 2").into(),
        };
        let b1 = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_b.put_file(&p1).expect("put b1").into(),
        };
        let b2 = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_b.put_file(&p2).expect("put b2").into(),
        };

        // Ignoring non-loadable metadata (.comment, .debug_*) passes while listing them transparently!
        let (rep_a1, md_a1) = check_elf_repro(
            &sa,
            a1.clone(),
            a2.clone(),
            ".debug_*,.comment",
            false,
            true,
            &Ctx::new(),
        )
        .expect("repro pass");
        let (rep_a2, md_a2) = check_elf_repro(
            &sa,
            a1.clone(),
            a2.clone(),
            ".comment,.debug_*",
            false,
            true,
            &Ctx::new(),
        )
        .expect("repro cache hit regardless of pattern order");
        assert_eq!(rep_a1.object, rep_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (rep_b, md_b) =
            check_elf_repro(&sb, b1, b2, ".debug_*,.comment", false, true, &Ctx::new())
                .expect("repro store b");
        assert_eq!(rep_a1.object, rep_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: ElfReproReport = serde_json::from_slice(
            &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, ELF_REPRO_FORMAT);
        assert_eq!(parsed.version, ELF_REPRO_VERSION);
        assert!(parsed.reproducible);
        assert!(!parsed.whole_file_identical);
        assert_eq!(parsed.load_segments_identical, Some(true));
        assert_eq!(parsed.diff_sections, 0);
        assert_eq!(parsed.ignored_diff_sections, 2);

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("REPRODUCIBLE"), "{md}");
        assert!(md.contains("`.comment` | ignored_diff"), "{md}");
        assert!(md.contains("`.debug_info` | ignored_diff"), "{md}");

        // Strict mode without ignores fails on .comment and .debug_info.
        let strict_err = check_elf_repro(&sa, a1.clone(), a2, "", false, true, &Ctx::new())
            .expect_err("strict must reject .comment/.debug_info diff");
        assert!(
            strict_err.to_string().contains("`.comment` [diff]"),
            "{strict_err}"
        );

        // Single-bit drift in `.text` ALWAYS fails even with ignore_non_loadable = true!
        let mut drifted_text = text;
        drifted_text[42] ^= 0x01;
        let elf_drift = build_repro_elf32(&drifted_text, &rodata, b"build-host-A", b"dwarf-path-A");
        let p3 = work.path().join("drift.elf");
        std::fs::write(&p3, &elf_drift).expect("write drift");
        let a3 = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&p3).expect("put 3").into(),
        };
        let drift_err = check_elf_repro(&sa, a1.clone(), a3.clone(), "", true, true, &Ctx::new())
            .expect_err("text drift must fail");
        let msg = drift_err.to_string();
        assert!(msg.contains("`.text` [diff] @ 0x2a"), "{msg}");

        // Report-only mode (`fail_on_diff = false`) emits full diagnostic report.
        let (diag_rep, _) =
            check_elf_repro(&sa, a1, a3, "", true, false, &Ctx::new()).expect("report-only");
        let diag: ElfReproReport = serde_json::from_slice(
            &std::fs::read(diag_rep.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert!(!diag.reproducible);
        assert_eq!(diag.diff_sections, 1);

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().take(2).map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }
}
