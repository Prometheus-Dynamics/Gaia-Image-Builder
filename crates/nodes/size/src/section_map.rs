//! `gaia.firmware.section-map`: pure-Rust, zero-unsafe ELF per-crate and
//! top-symbol `.text` / `.rodata` / `.data` / `.bss` attribution.
//!
//! Reads an ELF32/ELF64 binary directly (zero external tools), attributes
//! every defined allocated symbol to its owning Rust crate (RFC 2603 v0,
//! legacy `_ZN...`, demangled paths, or `[c/asm]`), breaks each crate down
//! into exact `.text`, `.rodata`, `.data`, `.bss`, flash, and RAM byte totals,
//! and emits deterministic `section-map.json` (`gaia.section-map` v1) and a
//! PR-ready Markdown table `section-map.md`.

use crate::bloat::extract_crate_name;
use crate::elf::{SectionCategory, analyze, machine_name};
use crate::elf_node::resolve_elf;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.firmware.section-map";
const RECIPE_VERSION: u32 = 1;
/// Standard filename inside a release tree.
pub const SECTION_MAP_FILE: &str = "section-map.json";
const SUMMARY_FILE: &str = "section-map.md";
const DEFAULT_TOP_SYMBOLS: usize = 25;

/// Schema identifier of [`SectionMapReport`].
pub const SECTION_MAP_FORMAT: &str = "gaia.section-map";
/// Schema version of [`SectionMapReport`].
pub const SECTION_MAP_VERSION: u32 = 1;

/// Per-crate `.text` / `.rodata` / `.data` / `.bss` byte breakdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateSectionBreakdown {
    pub name: String,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub symbol_count: u64,
}

/// One attributed ELF symbol in [`SectionMapReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttributedSymbol {
    pub name: String,
    pub crate_name: String,
    pub section: String,
    pub category: SectionCategory,
    pub size_bytes: u64,
}

/// Deterministic ELF per-crate & top-symbol section map (`section-map.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionMapReport {
    pub format: String,
    pub version: u32,
    pub elf: String,
    pub elf_sha256: String,
    pub arch: String,
    pub class: String,
    pub endian: String,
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
    pub crate_count: usize,
    pub symbol_count: usize,
    pub crates: Vec<CrateSectionBreakdown>,
    pub top_symbols: Vec<AttributedSymbol>,
}

/// Analyzes `bytes` into a deterministic [`SectionMapReport`] with per-crate
/// `.text` / `.rodata` / `.data` / `.bss` totals and top-N attributed symbols.
pub fn build_section_map(
    elf_rel: &str,
    elf_sha256: &str,
    bytes: &[u8],
    top_symbols: usize,
) -> Result<SectionMapReport, String> {
    let report = analyze(elf_rel, elf_sha256, bytes, usize::MAX)?;
    let all_syms = report.top_symbols;
    let total_symbol_count = all_syms.len();

    let mut by_crate: BTreeMap<String, CrateSectionBreakdown> = BTreeMap::new();
    let mut attributed: Vec<AttributedSymbol> = Vec::with_capacity(all_syms.len());

    for sym in all_syms {
        let crate_name = extract_crate_name(&sym.name);
        let entry = by_crate
            .entry(crate_name.clone())
            .or_insert_with(|| CrateSectionBreakdown {
                name: crate_name.clone(),
                text_bytes: 0,
                rodata_bytes: 0,
                data_bytes: 0,
                bss_bytes: 0,
                flash_bytes: 0,
                ram_bytes: 0,
                symbol_count: 0,
            });
        match sym.category {
            SectionCategory::Text => {
                entry.text_bytes = entry.text_bytes.saturating_add(sym.size);
                entry.flash_bytes = entry.flash_bytes.saturating_add(sym.size);
            }
            SectionCategory::Rodata => {
                entry.rodata_bytes = entry.rodata_bytes.saturating_add(sym.size);
                entry.flash_bytes = entry.flash_bytes.saturating_add(sym.size);
            }
            SectionCategory::Data => {
                entry.data_bytes = entry.data_bytes.saturating_add(sym.size);
                entry.flash_bytes = entry.flash_bytes.saturating_add(sym.size);
                entry.ram_bytes = entry.ram_bytes.saturating_add(sym.size);
            }
            SectionCategory::Bss => {
                entry.bss_bytes = entry.bss_bytes.saturating_add(sym.size);
                entry.ram_bytes = entry.ram_bytes.saturating_add(sym.size);
            }
            SectionCategory::Other => {}
        }
        entry.symbol_count = entry.symbol_count.saturating_add(1);
        attributed.push(AttributedSymbol {
            name: sym.name,
            crate_name,
            section: sym.section,
            category: sym.category,
            size_bytes: sym.size,
        });
    }

    let mut crates: Vec<CrateSectionBreakdown> = by_crate.into_values().collect();
    crates.sort_by(|a, b| {
        b.flash_bytes
            .cmp(&a.flash_bytes)
            .then_with(|| b.ram_bytes.cmp(&a.ram_bytes))
            .then_with(|| a.name.cmp(&b.name))
    });

    attributed.sort_by(|a, b| {
        b.size_bytes
            .cmp(&a.size_bytes)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.section.cmp(&b.section))
    });
    let cap = if top_symbols == 0 {
        DEFAULT_TOP_SYMBOLS
    } else {
        top_symbols
    };
    attributed.truncate(cap);

    Ok(SectionMapReport {
        format: SECTION_MAP_FORMAT.into(),
        version: SECTION_MAP_VERSION,
        elf: report.elf,
        elf_sha256: report.elf_sha256,
        arch: machine_name(report.machine).into(),
        class: report.class,
        endian: report.endian,
        isa: report.isa,
        float_abi: report.float_abi,
        text_bytes: report.text_bytes,
        rodata_bytes: report.rodata_bytes,
        data_bytes: report.data_bytes,
        bss_bytes: report.bss_bytes,
        flash_bytes: report.flash_bytes,
        ram_bytes: report.ram_bytes,
        crate_count: crates.len(),
        symbol_count: total_symbol_count,
        crates,
        top_symbols: attributed,
    })
}

/// Renders [`SectionMapReport`] as a deterministic, PR-ready Markdown table
/// showing per-crate `.text` / `.rodata` / `.data` / `.bss` totals and top
/// attributed symbols.
pub fn render_section_map_markdown(report: &SectionMapReport) -> String {
    let mut out = String::new();
    let short_sha = report.elf_sha256.get(..12).unwrap_or(&report.elf_sha256);
    let _ = writeln!(out, "# ELF Section Map: `{}`\n", report.elf);
    let _ = writeln!(
        out,
        "- Arch: {} ({}, {}) | SHA-256: `{short_sha}`",
        report.arch, report.class, report.endian
    );
    let _ = writeln!(
        out,
        "- Totals: `.text` {} B | `.rodata` {} B | `.data` {} B | `.bss` {} B | **Flash** {} B | **RAM** {} B\n",
        report.text_bytes,
        report.rodata_bytes,
        report.data_bytes,
        report.bss_bytes,
        report.flash_bytes,
        report.ram_bytes
    );

    if !report.crates.is_empty() {
        out.push_str("## Per-Crate Breakdown\n\n");
        out.push_str(
            "| Crate | .text (B) | .rodata (B) | .data (B) | .bss (B) | Flash (B) | RAM (B) | Symbols |\n",
        );
        out.push_str("|---|---:|---:|---:|---:|---:|---:|---:|\n");
        for c in &report.crates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} | {} |",
                c.name,
                c.text_bytes,
                c.rodata_bytes,
                c.data_bytes,
                c.bss_bytes,
                c.flash_bytes,
                c.ram_bytes,
                c.symbol_count
            );
        }
        out.push('\n');
    }

    if !report.top_symbols.is_empty() {
        out.push_str("## Top Symbols\n\n");
        out.push_str("| Symbol | Crate | Section | Category | Size (B) |\n");
        out.push_str("|---|---|---|---|---:|\n");
        for s in &report.top_symbols {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | `{}` | {} | {} |",
                s.name,
                s.crate_name,
                s.section,
                s.category.as_str(),
                s.size_bytes
            );
        }
    }
    out
}

/// Pure-Rust ELF per-crate & top-symbol `.text` / `.rodata` / `.data` / `.bss`
/// attribution node emitting deterministic `section-map.json` (`report`) and
/// `section-map.md` (`summary`).
#[node(
    id = "gaia.firmware.section-map",
    inputs(store, tree, elf, top_symbols),
    outputs(report, summary)
)]
pub fn firmware_section_map(
    store: &str,
    tree: Tree,
    elf: &str,
    top_symbols: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let tree_dir = tree
        .object
        .path_in(&store)
        .ok_or_else(|| fail("input tree is not in the store".into()))?;
    let (elf_rel, elf_path) = resolve_elf(&tree_dir, elf).map_err(fail)?;
    let digest = file_digest(&elf_path).map_err(|e| fail(format!("elf `{elf_rel}`: {e}")))?;
    let top_n = usize::try_from(top_symbols).unwrap_or(usize::MAX);
    let resolved_top = if top_n == 0 {
        DEFAULT_TOP_SYMBOLS
    } else {
        top_n
    };

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("elf", &elf_rel)
        .config("top_symbols", resolved_top.to_string())
        .input("elf", digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(SECTION_MAP_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let bytes =
                std::fs::read(&elf_path).map_err(|e| fail(format!("reading `{elf_rel}`: {e}")))?;
            let report =
                build_section_map(&elf_rel, &digest.hex(), &bytes, resolved_top).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {SECTION_MAP_FILE}: {e}")))?;
            let md = render_section_map_markdown(&report);
            std::fs::write(work.dir().join(SECTION_MAP_FILE), json)
                .map_err(|e| fail(format!("writing {SECTION_MAP_FILE}: {e}")))?;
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
    use crate::elf::EM_RISCV;
    use gaia_step::{logs_dir, step_records};

    fn push_str(buf: &mut Vec<u8>, s: &str) -> u32 {
        let off = buf.len() as u32;
        buf.extend_from_slice(s.as_bytes());
        buf.push(0);
        off
    }

    fn build_attributed_elf32() -> Vec<u8> {
        let text = vec![0x13u8; 640];
        let rodata = vec![0x55u8; 320];
        let data = vec![0xAAu8; 96];
        let bss_size = 512u32;

        let mut strtab = vec![0u8];
        let s_dsp_fn = push_str(&mut strtab, "_RNvCs1234_3dsp9run_stage");
        let s_dsp_lut = push_str(&mut strtab, "_RNvCs1234_3dsp7SIN_LUT");
        let s_hal_fn = push_str(&mut strtab, "_ZN3hal4gpio5write17h0123456789abcdefE");
        let s_hal_buf = push_str(&mut strtab, "hal::dma::RING_BUF");
        let s_c_init = push_str(&mut strtab, "Reset_Handler");

        let mut symtab = Vec::new();
        let mut add = |name: u32, info: u8, shndx: u16, val: u32, size: u32| {
            symtab.extend_from_slice(&name.to_le_bytes());
            symtab.extend_from_slice(&val.to_le_bytes());
            symtab.extend_from_slice(&size.to_le_bytes());
            symtab.push(info);
            symtab.push(0);
            symtab.extend_from_slice(&shndx.to_le_bytes());
        };
        add(0, 0, 0, 0, 0);
        add(s_dsp_fn, 2, 1, 0x4200_0000, 400); // .text
        add(s_dsp_lut, 1, 2, 0x3C00_0000, 320); // .rodata
        add(s_hal_fn, 2, 1, 0x4200_0200, 140); // .text
        add(s_hal_buf, 1, 4, 0x3FC8_0100, 512); // .bss
        add(s_c_init, 2, 3, 0x3FC8_0000, 96); // .data

        let mut shstrtab = vec![0u8];
        let n_text = push_str(&mut shstrtab, ".text");
        let n_rodata = push_str(&mut shstrtab, ".rodata");
        let n_data = push_str(&mut shstrtab, ".data");
        let n_bss = push_str(&mut shstrtab, ".bss");
        let n_symtab = push_str(&mut shstrtab, ".symtab");
        let n_strtab = push_str(&mut shstrtab, ".strtab");
        let n_shstrtab = push_str(&mut shstrtab, ".shstrtab");

        let mut out = vec![0u8; 52];
        let off_text = out.len() as u32;
        out.extend_from_slice(&text);
        let off_rodata = out.len() as u32;
        out.extend_from_slice(&rodata);
        let off_data = out.len() as u32;
        out.extend_from_slice(&data);
        let off_symtab = out.len() as u32;
        out.extend_from_slice(&symtab);
        let off_strtab = out.len() as u32;
        out.extend_from_slice(&strtab);
        let off_shstrtab = out.len() as u32;
        out.extend_from_slice(&shstrtab);

        let shoff = out.len() as u32;
        let shdrs: [[u32; 8]; 8] = [
            [0, 0, 0, 0, 0, 0, 0, 0],
            [
                n_text,
                1,
                0x6,
                0x4200_0000,
                off_text,
                text.len() as u32,
                0,
                0,
            ],
            [
                n_rodata,
                1,
                0x2,
                0x3C00_0000,
                off_rodata,
                rodata.len() as u32,
                0,
                0,
            ],
            [
                n_data,
                1,
                0x3,
                0x3FC8_0000,
                off_data,
                data.len() as u32,
                0,
                0,
            ],
            [n_bss, 8, 0x3, 0x3FC8_0100, 0, bss_size, 0, 0],
            [n_symtab, 2, 0, 0, off_symtab, symtab.len() as u32, 6, 16],
            [n_strtab, 3, 0, 0, off_strtab, strtab.len() as u32, 0, 0],
            [
                n_shstrtab,
                3,
                0,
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
        hdr.extend_from_slice(&EM_RISCV.to_le_bytes());
        hdr.extend_from_slice(&1u32.to_le_bytes());
        hdr.extend_from_slice(&0x4200_0000u32.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&shoff.to_le_bytes());
        hdr.extend_from_slice(&0u32.to_le_bytes());
        hdr.extend_from_slice(&52u16.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes());
        hdr.extend_from_slice(&0u16.to_le_bytes());
        hdr.extend_from_slice(&40u16.to_le_bytes());
        hdr.extend_from_slice(&(shdrs.len() as u16).to_le_bytes());
        hdr.extend_from_slice(&7u16.to_le_bytes());
        out[..52].copy_from_slice(&hdr);
        out
    }

    #[test]
    fn emits_per_crate_text_rodata_data_bss_section_map_reproducibly_and_caches() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let elf_dir = work.path().join("elf/bin");
        std::fs::create_dir_all(&elf_dir).expect("mkdir");
        std::fs::write(elf_dir.join("app"), build_attributed_elf32()).expect("write elf");
        let tree_a = Tree {
            object: store_a
                .put_tree(&work.path().join("elf"))
                .expect("put a")
                .into(),
            entries: Vec::new(),
        };
        let tree_b = Tree {
            object: store_b
                .put_tree(&work.path().join("elf"))
                .expect("put b")
                .into(),
            entries: Vec::new(),
        };

        let (rep_a1, md_a1) =
            firmware_section_map(&sa, tree_a.clone(), "", 10, &Ctx::new()).expect("run a1");
        let (rep_a2, md_a2) =
            firmware_section_map(&sa, tree_a, "", 10, &Ctx::new()).expect("run a2 cache hit");
        assert_eq!(rep_a1.object, rep_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (rep_b, md_b) = firmware_section_map(&sb, tree_b, "", 10, &Ctx::new()).expect("run b");
        assert_eq!(rep_a1.object, rep_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: SectionMapReport = serde_json::from_slice(
            &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, SECTION_MAP_FORMAT);
        assert_eq!(parsed.version, SECTION_MAP_VERSION);
        assert_eq!(parsed.crate_count, 3);
        assert_eq!(parsed.symbol_count, 5);
        assert_eq!(parsed.crates[0].name, "dsp");
        assert_eq!(parsed.crates[0].text_bytes, 400);
        assert_eq!(parsed.crates[0].rodata_bytes, 320);
        assert_eq!(parsed.crates[0].flash_bytes, 720);
        assert_eq!(parsed.crates[1].name, "hal");
        assert_eq!(parsed.crates[1].text_bytes, 140);
        assert_eq!(parsed.crates[1].bss_bytes, 512);
        assert_eq!(parsed.crates[2].name, "[c/asm]");
        assert_eq!(parsed.crates[2].data_bytes, 96);

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(
            md.contains("| `dsp` | 400 | 320 | 0 | 0 | 720 | 0 | 2 |"),
            "{md}"
        );
        assert!(
            md.contains("| `hal` | 140 | 0 | 0 | 512 | 140 | 512 | 2 |"),
            "{md}"
        );
        assert!(!md.contains(&work.path().display().to_string()));

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }
}
