//! Tests for `gaia.size.elf` and `gaia_size::elf`: ELF32/ELF64 (LE & BE)
//! section classification, PT_LOAD fallback, top-N symbol sorting, flash/RAM
//! budget enforcement, store caching, and byte-reproducibility across fresh
//! stores.

use gaia_size::{
    C_ASM_CRATE, CrateSummary, EM_386, EM_AARCH64, EM_ARM, EM_RISCV, EM_X86_64, EM_XTENSA,
    ElfReport, ExpectedElfTarget, SectionCap, SectionCategory, SymbolSummary, aggregate_crates,
    check_float_abi, check_forbidden_symbols, check_section_caps, check_target,
    expected_elf_target, extract_crate_name, parse_forbid_patterns, parse_riscv_arch_attr,
    parse_section_caps, size_elf, symbol_matches_pattern,
};
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::Store;
use gaia_types::{ArtifactKind, Tree};
use std::path::Path;

struct SecSpec<'a> {
    name: &'a str,
    kind: u32,
    flags: u64,
    addr: u64,
    size: u64,
    data: Vec<u8>,
    link: u32,
    entsize: u64,
}

fn push_strtab(buf: &mut Vec<u8>, s: &str) -> u32 {
    let off = buf.len() as u32;
    buf.extend_from_slice(s.as_bytes());
    buf.push(0);
    off
}

/// Builds a valid ELF32 (LE) or ELF64 (BE) binary with real `.text`, `.rodata`,
/// `.data`, `.bss`, `.stack`, `.symtab`, `.strtab`, and `.shstrtab` sections.
fn build_synthetic_elf(is64: bool, big: bool) -> Vec<u8> {
    let u16_b = |v: u16| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let u32_b = |v: u32| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    let u64_b = |v: u64| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };

    let mut strtab = vec![0u8];
    let sym_main = push_strtab(&mut strtab, "main");
    let sym_draw = push_strtab(&mut strtab, "render_frame");
    let sym_lut = push_strtab(&mut strtab, "COLOR_LUT");
    let sym_fb = push_strtab(&mut strtab, "FRAMEBUFFER");
    let sym_file = push_strtab(&mut strtab, "main.rs");

    // Section indices:
    // 0: NULL, 1: .text, 2: .rodata, 3: .data, 4: .bss, 5: .stack,
    // 6: .symtab, 7: .strtab, 8: .shstrtab
    let mut symtab = Vec::new();
    let add_sym = |buf: &mut Vec<u8>, name: u32, info: u8, shndx: u16, val: u64, size: u64| {
        if is64 {
            buf.extend_from_slice(&u32_b(name));
            buf.push(info);
            buf.push(0);
            buf.extend_from_slice(&u16_b(shndx));
            buf.extend_from_slice(&u64_b(val));
            buf.extend_from_slice(&u64_b(size));
        } else {
            buf.extend_from_slice(&u32_b(name));
            buf.extend_from_slice(&u32_b(val as u32));
            buf.extend_from_slice(&u32_b(size as u32));
            buf.push(info);
            buf.push(0);
            buf.extend_from_slice(&u16_b(shndx));
        }
    };
    add_sym(&mut symtab, 0, 0, 0, 0, 0); // STN_UNDEF
    add_sym(&mut symtab, sym_file, 4, 1, 0, 9999); // STT_FILE (must be ignored)
    add_sym(&mut symtab, sym_main, 2, 1, 0x1000, 1200); // STT_FUNC in .text
    add_sym(&mut symtab, sym_draw, 2, 1, 0x1500, 3200); // STT_FUNC in .text
    add_sym(&mut symtab, sym_lut, 1, 2, 0x4000, 2048); // STT_OBJECT in .rodata
    add_sym(&mut symtab, sym_fb, 1, 4, 0x2000_0400, 8192); // STT_OBJECT in .bss

    let mut shstrtab = vec![0u8];
    let mut specs = vec![
        SecSpec {
            name: "",
            kind: 0,
            flags: 0,
            addr: 0,
            size: 0,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".text",
            kind: 1,    // SHT_PROGBITS
            flags: 0x6, // SHF_ALLOC | SHF_EXECINSTR
            addr: 0x1000,
            size: 4400,
            data: vec![0x13; 4400],
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".rodata",
            kind: 1,
            flags: 0x2, // SHF_ALLOC
            addr: 0x4000,
            size: 2048,
            data: vec![0xaa; 2048],
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".data",
            kind: 1,
            flags: 0x3, // SHF_ALLOC | SHF_WRITE
            addr: 0x2000_0000,
            size: 512,
            data: vec![0x55; 512],
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".bss",
            kind: 8,    // SHT_NOBITS
            flags: 0x3, // SHF_ALLOC | SHF_WRITE
            addr: 0x2000_0200,
            size: 8192,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".stack",
            kind: 8,    // SHT_NOBITS
            flags: 0x2, // SHF_ALLOC (non-writable reservation -> Other)
            addr: 0x2000_4000,
            size: 16384,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".symtab",
            kind: 2, // SHT_SYMTAB
            flags: 0,
            addr: 0,
            size: symtab.len() as u64,
            data: symtab,
            link: 7,
            entsize: if is64 { 24 } else { 16 },
        },
        SecSpec {
            name: ".strtab",
            kind: 3, // SHT_STRTAB
            flags: 0,
            addr: 0,
            size: strtab.len() as u64,
            data: strtab,
            link: 0,
            entsize: 0,
        },
        SecSpec {
            name: ".shstrtab",
            kind: 3,
            flags: 0,
            addr: 0,
            size: 0,
            data: Vec::new(),
            link: 0,
            entsize: 0,
        },
    ];
    let mut name_offs = Vec::new();
    for s in &specs {
        name_offs.push(if s.name.is_empty() {
            0
        } else {
            push_strtab(&mut shstrtab, s.name)
        });
    }
    let last = specs.len() - 1;
    specs[last].size = shstrtab.len() as u64;
    specs[last].data = shstrtab;

    let ehdr_size: usize = if is64 { 64 } else { 52 };
    let shentsize: u16 = if is64 { 64 } else { 40 };
    let mut out = vec![0u8; ehdr_size];
    let mut offsets = Vec::with_capacity(specs.len());
    for s in &specs {
        if s.data.is_empty() {
            offsets.push(0u64);
        } else {
            offsets.push(out.len() as u64);
            out.extend_from_slice(&s.data);
        }
    }
    let shoff = out.len() as u64;
    for (i, s) in specs.iter().enumerate() {
        if is64 {
            out.extend_from_slice(&u32_b(name_offs[i]));
            out.extend_from_slice(&u32_b(s.kind));
            out.extend_from_slice(&u64_b(s.flags));
            out.extend_from_slice(&u64_b(s.addr));
            out.extend_from_slice(&u64_b(offsets[i]));
            out.extend_from_slice(&u64_b(s.size));
            out.extend_from_slice(&u32_b(s.link));
            out.extend_from_slice(&u32_b(0));
            out.extend_from_slice(&u64_b(4));
            out.extend_from_slice(&u64_b(s.entsize));
        } else {
            out.extend_from_slice(&u32_b(name_offs[i]));
            out.extend_from_slice(&u32_b(s.kind));
            out.extend_from_slice(&u32_b(s.flags as u32));
            out.extend_from_slice(&u32_b(s.addr as u32));
            out.extend_from_slice(&u32_b(offsets[i] as u32));
            out.extend_from_slice(&u32_b(s.size as u32));
            out.extend_from_slice(&u32_b(s.link));
            out.extend_from_slice(&u32_b(0));
            out.extend_from_slice(&u32_b(4));
            out.extend_from_slice(&u32_b(s.entsize as u32));
        }
    }

    // Write ELF header.
    let mut hdr = Vec::with_capacity(ehdr_size);
    hdr.extend_from_slice(&[
        0x7f,
        b'E',
        b'L',
        b'F',
        if is64 { 2 } else { 1 },
        if big { 2 } else { 1 },
        1,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]);
    hdr.extend_from_slice(&u16_b(2)); // ET_EXEC
    hdr.extend_from_slice(&u16_b(243)); // EM_RISCV
    hdr.extend_from_slice(&u32_b(1));
    if is64 {
        hdr.extend_from_slice(&u64_b(0x1000));
        hdr.extend_from_slice(&u64_b(0));
        hdr.extend_from_slice(&u64_b(shoff));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u16_b(ehdr_size as u16));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(shentsize));
        hdr.extend_from_slice(&u16_b(specs.len() as u16));
        hdr.extend_from_slice(&u16_b(last as u16));
    } else {
        hdr.extend_from_slice(&u32_b(0x1000));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u32_b(shoff as u32));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u16_b(ehdr_size as u16));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(shentsize));
        hdr.extend_from_slice(&u16_b(specs.len() as u16));
        hdr.extend_from_slice(&u16_b(last as u16));
    }
    out[..ehdr_size].copy_from_slice(&hdr);
    out
}

fn put_tree(store: &Store, files: &[(&str, &[u8])]) -> Tree {
    let dir = tempfile::tempdir().expect("tree dir");
    for (rel, bytes) in files {
        let path = dir.path().join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
    }
    Tree {
        object: store.put_tree(dir.path()).expect("put_tree").into(),
        entries: Vec::new(),
    }
}

#[test]
fn parses_elf32_le_and_elf64_be_sections_and_top_symbols() {
    for (is64, big, class, endian) in [(false, false, "elf32", "le"), (true, true, "elf64", "be")] {
        let bytes = build_synthetic_elf(is64, big);
        let report = gaia_size::elf::analyze("bin/fw", "deadbeef", &bytes, 3).expect("analyze");
        assert_eq!(report.class, class);
        assert_eq!(report.endian, endian);
        assert_eq!(report.machine, 243);
        assert_eq!(report.text_bytes, 4400);
        assert_eq!(report.rodata_bytes, 2048);
        assert_eq!(report.data_bytes, 512);
        assert_eq!(report.bss_bytes, 8192);
        assert_eq!(report.flash_bytes, 4400 + 2048 + 512);
        assert_eq!(report.ram_bytes, 512 + 8192);
        assert!(
            report
                .sections
                .iter()
                .any(|s| s.name == ".stack" && s.category == SectionCategory::Other),
            "non-writable NOBITS .stack is listed as Other"
        );
        // Top 3 symbols sorted by size desc (STT_FILE excluded).
        let names: Vec<(&str, u64)> = report
            .top_symbols
            .iter()
            .map(|s| (s.name.as_str(), s.size))
            .collect();
        assert_eq!(
            names,
            [
                ("FRAMEBUFFER", 8192),
                ("render_frame", 3200),
                ("COLOR_LUT", 2048)
            ]
        );
        let rendered = gaia_size::render_text(&report);
        assert!(rendered.contains("flash:  6960 bytes"), "{rendered}");
        assert!(rendered.contains("ram:    8704 bytes"), "{rendered}");
        assert!(rendered.contains("FRAMEBUFFER"), "{rendered}");
    }
}

#[test]
fn falls_back_to_pt_load_when_section_headers_are_absent_and_refuses_junk() {
    let mut elf = Vec::new();
    elf.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    elf.extend_from_slice(&2u16.to_le_bytes());
    elf.extend_from_slice(&243u16.to_le_bytes());
    elf.extend_from_slice(&1u32.to_le_bytes());
    elf.extend_from_slice(&0x1000u32.to_le_bytes());
    elf.extend_from_slice(&52u32.to_le_bytes()); // phoff
    elf.extend_from_slice(&0u32.to_le_bytes()); // shoff
    elf.extend_from_slice(&0u32.to_le_bytes());
    elf.extend_from_slice(&52u16.to_le_bytes());
    elf.extend_from_slice(&32u16.to_le_bytes());
    elf.extend_from_slice(&2u16.to_le_bytes()); // 2 program headers
    elf.extend_from_slice(&0u16.to_le_bytes());
    elf.extend_from_slice(&0u16.to_le_bytes());
    elf.extend_from_slice(&0u16.to_le_bytes());
    // PT_LOAD 0: RX text 1024 B
    elf.extend_from_slice(&1u32.to_le_bytes());
    elf.extend_from_slice(&0u32.to_le_bytes());
    elf.extend_from_slice(&0x1000u32.to_le_bytes());
    elf.extend_from_slice(&0x1000u32.to_le_bytes());
    elf.extend_from_slice(&1024u32.to_le_bytes());
    elf.extend_from_slice(&1024u32.to_le_bytes());
    elf.extend_from_slice(&5u32.to_le_bytes());
    elf.extend_from_slice(&4u32.to_le_bytes());
    // PT_LOAD 1: RW data 256 B + bss 768 B (memsz 1024 B)
    elf.extend_from_slice(&1u32.to_le_bytes());
    elf.extend_from_slice(&0u32.to_le_bytes());
    elf.extend_from_slice(&0x2000_0000u32.to_le_bytes());
    elf.extend_from_slice(&0x2000_0000u32.to_le_bytes());
    elf.extend_from_slice(&256u32.to_le_bytes());
    elf.extend_from_slice(&1024u32.to_le_bytes());
    elf.extend_from_slice(&6u32.to_le_bytes());
    elf.extend_from_slice(&4u32.to_le_bytes());

    let report = gaia_size::elf::analyze("app", "00", &elf, 5).expect("PT_LOAD fallback");
    assert_eq!(report.text_bytes, 1024);
    assert_eq!(report.data_bytes, 256);
    assert_eq!(report.bss_bytes, 768);
    assert_eq!(report.flash_bytes, 1280);
    assert_eq!(report.ram_bytes, 1024);
    assert!(report.top_symbols.is_empty());

    assert!(gaia_size::elf::analyze("bad", "00", b"not-an-elf", 5).is_err());
    assert!(gaia_size::elf::analyze("short", "00", b"\x7fELF\x01\x01", 5).is_err());
}

#[test]
fn size_elf_node_enforces_budgets_caches_and_reproduces_across_stores() {
    let bytes = build_synthetic_elf(false, false);
    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let tree_a = put_tree(&store_a, &[("bin/app", &bytes)]);
    let tree_b = put_tree(&store_b, &[("bin/app", &bytes)]);

    let run = |store_dir: &Path,
               tree: Tree,
               triple: &str,
               forbid: &str,
               sec_caps: &str,
               max_flash: u64,
               max_ram: u64| {
        size_elf(
            &store_dir.display().to_string(),
            tree,
            "",
            triple,
            "",
            forbid,
            sec_caps,
            max_flash,
            max_ram,
            "",
            10,
            &Ctx::new(),
        )
    };

    let (rep_a1, sum_a1) =
        run(&store_a_path, tree_a.clone(), "", "", "", 8192, 16384).expect("within budget");
    assert_eq!(rep_a1.kind, ArtifactKind::Other("report".into()));
    assert_eq!(sum_a1.kind, ArtifactKind::Other("text".into()));

    let (rep_a2, sum_a2) =
        run(&store_a_path, tree_a.clone(), "", "", "", 8192, 16384).expect("cache hit");
    assert_eq!(rep_a1.object, rep_a2.object);
    assert_eq!(sum_a1.object, sum_a2.object);

    let (rep_b, sum_b) = run(&store_b_path, tree_b, "", "", "", 8192, 16384).expect("fresh store");
    assert_eq!(rep_a1.object, rep_b.object);
    assert_eq!(sum_a1.object, sum_b.object);

    let parsed: ElfReport = serde_json::from_slice(
        &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.flash_bytes, 6960);
    assert_eq!(parsed.ram_bytes, 8704);

    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false]);

    // Matching target_triple, clean forbid_symbols, and within section_caps pass.
    run(
        &store_a_path,
        tree_a.clone(),
        "riscv32imac-unknown-none-elf",
        "__adddf3,__muldf3,core::fmt::*",
        ".text=4400,.bss=8K",
        8192,
        16384,
    )
    .expect("matching riscv32 target, clean symbols, and within section_caps");

    // Exceeding section_caps fails naming each bank, overage, and top symbols in that bank.
    let sec_err = run(
        &store_a_path,
        tree_a.clone(),
        "",
        "",
        ".text=4000,.bss=4096",
        0,
        0,
    )
    .expect_err("over section_caps must fail");
    let sec_msg = sec_err.to_string();
    assert!(
        sec_msg.contains("2 section_caps over budget")
            && sec_msg.contains("section `.text` is 4400 bytes, over cap 4000 bytes by 400 bytes")
            && sec_msg.contains("render_frame (3200 B in .text)")
            && sec_msg.contains("section `.bss` is 8192 bytes, over cap 4096 bytes by 4096 bytes")
            && sec_msg.contains("FRAMEBUFFER (8192 B in .bss)"),
        "{sec_msg}"
    );

    // Forbidden symbol exact and prefix patterns fail deterministically.
    let forbid_err = run(
        &store_a_path,
        tree_a.clone(),
        "riscv32imac-unknown-none-elf",
        "render_*,COLOR_LUT",
        "",
        8192,
        16384,
    )
    .expect_err("forbidden symbols must fail");
    let forbid_msg = forbid_err.to_string();
    assert!(
        forbid_msg.contains("2 forbidden symbol(s)")
            && forbid_msg.contains("COLOR_LUT")
            && forbid_msg.contains("render_frame"),
        "{forbid_msg}"
    );

    // Mismatched target_triple fails deterministically naming expected vs actual.
    let mismatch = run(
        &store_a_path,
        tree_a.clone(),
        "xtensa-unknown-none-elf",
        "",
        "",
        8192,
        16384,
    )
    .expect_err("xtensa mismatch");
    let mismatch_msg = mismatch.to_string();
    assert!(
        mismatch_msg.contains("target mismatch")
            && mismatch_msg.contains("e_machine=94 (Xtensa)")
            && mismatch_msg.contains("e_machine=243 (RISC-V)"),
        "{mismatch_msg}"
    );

    // Over flash budget fails naming the budget and top symbols.
    let err = run(&store_a_path, tree_a.clone(), "", "", "", 4096, 0).expect_err("over flash");
    let msg = err.to_string();
    assert!(
        msg.contains("max_flash_bytes") && msg.contains("FRAMEBUFFER"),
        "{msg}"
    );

    // Over RAM budget fails naming the budget.
    let err = run(&store_a_path, tree_a, "", "", "", 0, 4096).expect_err("over ram");
    let msg = err.to_string();
    assert!(msg.contains("max_ram_bytes"), "{msg}");
}

#[test]
fn forbid_symbols_checks_exact_prefix_and_stripped_elfs() {
    assert_eq!(
        parse_forbid_patterns(" __muldf3, __adddf3  __muldf3, core::fmt::* "),
        vec!["__adddf3", "__muldf3", "core::fmt::*"]
    );
    assert!(symbol_matches_pattern("__adddf3", "__adddf3"));
    assert!(!symbol_matches_pattern("__adddf3_fast", "__adddf3"));
    assert!(symbol_matches_pattern("__adddf3_fast", "__adddf3*"));
    assert!(symbol_matches_pattern("core::fmt::write", "core::fmt::"));
    assert!(symbol_matches_pattern("core::fmt::write", "core::fmt::*"));
    assert!(!symbol_matches_pattern("core::ptr::read", "core::fmt::"));

    let elf = build_synthetic_elf(false, false);
    assert!(check_forbidden_symbols("bin/app", &elf, &[]).is_ok());
    assert!(
        check_forbidden_symbols("bin/app", &elf, &parse_forbid_patterns("__adddf3,__divdf3"))
            .is_ok()
    );
    let err = check_forbidden_symbols("bin/app", &elf, &parse_forbid_patterns("render_*"))
        .expect_err("prefix match");
    assert!(
        err.contains("render_frame") && err.contains("render_*"),
        "{err}"
    );

    // Even with top_symbols = 0, size_elf still catches forbidden symbols.
    let work = tempfile::tempdir().expect("tempdir");
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = put_tree(&store, &[("bin/app", &elf)]);
    let err0 = size_elf(
        &store_path.display().to_string(),
        tree,
        "",
        "",
        "",
        "FRAMEBUFFER",
        "",
        0,
        0,
        "",
        0,
        &Ctx::new(),
    )
    .expect_err("top_symbols=0 must still catch forbidden symbols");
    assert!(err0.to_string().contains("FRAMEBUFFER"), "{err0}");

    // A stripped ELF (no section headers / no SHT_SYMTAB) fails when forbid_symbols is non-empty.
    let mut stripped = vec![0u8; 52];
    stripped[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1]);
    stripped[16..18].copy_from_slice(&2u16.to_le_bytes());
    stripped[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
    stripped[20..24].copy_from_slice(&1u32.to_le_bytes());
    stripped[40..42].copy_from_slice(&52u16.to_le_bytes());
    assert!(check_forbidden_symbols("bin/stripped", &stripped, &[]).is_ok());
    let err_stripped = check_forbidden_symbols(
        "bin/stripped",
        &stripped,
        &parse_forbid_patterns("__adddf3"),
    )
    .expect_err("stripped ELF cannot satisfy forbid_symbols");
    assert!(err_stripped.contains("SHT_SYMTAB"), "{err_stripped}");
}

#[test]
fn target_triple_validation_covers_architectures_class_and_endianness() {
    let cases = [
        ("riscv32imac-unknown-none-elf", EM_RISCV, "elf32", "le"),
        ("riscv64gc-unknown-linux-gnu", EM_RISCV, "elf64", "le"),
        ("xtensa-unknown-none-elf", EM_XTENSA, "elf32", "le"),
        ("thumbv7em-none-eabihf", EM_ARM, "elf32", "le"),
        ("armebv7r-none-eabihf", EM_ARM, "elf32", "be"),
        ("aarch64-unknown-linux-musl", EM_AARCH64, "elf64", "le"),
        ("aarch64_be-unknown-linux-gnu", EM_AARCH64, "elf64", "be"),
        ("x86_64-unknown-linux-gnu", EM_X86_64, "elf64", "le"),
        ("i686-unknown-linux-gnu", EM_386, "elf32", "le"),
    ];
    for (triple, machine, class, endian) in cases {
        let got = expected_elf_target(triple).expect(triple);
        assert_eq!(
            got,
            ExpectedElfTarget {
                machine,
                class,
                endian
            },
            "{triple}"
        );
    }
    assert!(expected_elf_target("unknownarch-none-elf").is_err());

    let elf32_le = build_synthetic_elf(false, false);
    let rep32 = gaia_size::elf::analyze("bin/app", "a", &elf32_le, 5).expect("analyze 32");
    assert!(check_target(&rep32, "").is_ok());
    assert!(check_target(&rep32, "riscv32imc-unknown-none-elf").is_ok());
    // Class mismatch: elf32 vs riscv64.
    let err64 = check_target(&rep32, "riscv64gc-unknown-none-elf").expect_err("class mismatch");
    assert!(
        err64.contains("class=elf64") && err64.contains("class=elf32"),
        "{err64}"
    );
    // Machine mismatch: RISC-V ELF checked against Xtensa / ARM / x86_64.
    assert!(check_target(&rep32, "xtensa-unknown-none-elf").is_err());
    assert!(check_target(&rep32, "thumbv7em-none-eabihf").is_err());
    assert!(check_target(&rep32, "x86_64-unknown-linux-gnu").is_err());

    // Endianness mismatch: ELF64 BE RISC-V checked against LE riscv64.
    let mut elf64_be = build_synthetic_elf(true, true);
    let rep64_riscv =
        gaia_size::elf::analyze("bin/app64", "b", &elf64_be, 5).expect("analyze 64 riscv");
    let err_rv_be = check_target(&rep64_riscv, "riscv64gc-unknown-linux-gnu")
        .expect_err("riscv64 endian mismatch");
    assert!(
        err_rv_be.contains("endian=le") && err_rv_be.contains("endian=be"),
        "{err_rv_be}"
    );
    // Patch e_machine to EM_AARCH64 (BE) -> matches aarch64_be, fails LE aarch64.
    elf64_be[18..20].copy_from_slice(&EM_AARCH64.to_be_bytes());
    let rep64_arm =
        gaia_size::elf::analyze("bin/app64", "c", &elf64_be, 5).expect("analyze 64 aarch64");
    assert!(check_target(&rep64_arm, "aarch64_be-unknown-linux-gnu").is_ok());
    let err_le =
        check_target(&rep64_arm, "aarch64-unknown-linux-musl").expect_err("endian mismatch");
    assert!(
        err_le.contains("endian=le") && err_le.contains("endian=be"),
        "{err_le}"
    );
}

#[test]
fn crate_attribution_handles_rust_legacy_v0_demangled_and_c_asm() {
    let cases = [
        // Rust legacy mangling
        ("_ZN4core3fmt5write17h1234567890abcdefE", "core"),
        (
            "_ZN7my_drv13spi6master3Spi3new17h0011223344556677E",
            "my_drv1",
        ),
        (
            "_ZN42_$LT$my_hal..spi..Spi$u20$as$u20$core..fmt..Debug$GT$3fmt17h0123456789abcdefE",
            "my_hal",
        ),
        (
            "_ZN38_$LT$$RF$my_net..Buf$u20$as$u20$core..ops..Deref$GT$5deref17h0123456789abcdefE",
            "my_net",
        ),
        (
            "_ZN34_$LT$u32$u20$as$u20$core..fmt..Display$GT$3fmt17h0123456789abcdefE",
            "core",
        ),
        // Rust v0 mangling (RFC 2603)
        ("_RNvNtCs1234_6my_hal3spi4init", "my_hal"),
        ("_RINvMs3_NtCsaBc_4core3fmt5writeNtB4_9FormatterE", "core"),
        (
            "_RNvXs0_Cs9f_17embedded_graphics8drawableNtB5_4RectNtCs2_4core3fmt5Debug3fmt",
            "embedded_graphics",
        ),
        ("_RNvC5alloc3vec", "alloc"),
        ("_RNvCs1_9__my_crate4main", "_my_crate"),
        ("_RNvYNCs2_5tokio4task4poll", "tokio"),
        // Demangled Rust path
        ("core::fmt::write", "core"),
        ("<alloc::vec::Vec as core::clone::Clone>::clone", "alloc"),
        // C / assembly fallback
        ("main", C_ASM_CRATE),
        ("Reset_Handler", C_ASM_CRATE),
        ("__adddf3", C_ASM_CRATE),
    ];
    for (sym, want) in cases {
        assert_eq!(extract_crate_name(sym), want, "symbol `{sym}`");
    }

    let syms = vec![
        SymbolSummary {
            name: "_RNvNtCs1_6my_hal3spi4init".into(),
            section: ".text".into(),
            category: SectionCategory::Text,
            size: 4000,
        },
        SymbolSummary {
            name: "_ZN6my_hal4gpio5STATE17h0000000000000000E".into(),
            section: ".data".into(),
            category: SectionCategory::Data,
            size: 256,
        },
        SymbolSummary {
            name: "_ZN4core3fmt5write17h1234567890abcdefE".into(),
            section: ".text".into(),
            category: SectionCategory::Text,
            size: 1500,
        },
        SymbolSummary {
            name: "FRAMEBUFFER".into(),
            section: ".bss".into(),
            category: SectionCategory::Bss,
            size: 8192,
        },
    ];
    let crates = aggregate_crates(&syms);
    assert_eq!(
        crates,
        vec![
            CrateSummary {
                name: "my_hal".into(),
                flash_bytes: 4256,
                ram_bytes: 256,
                symbol_count: 2,
            },
            CrateSummary {
                name: "core".into(),
                flash_bytes: 1500,
                ram_bytes: 0,
                symbol_count: 1,
            },
            CrateSummary {
                name: C_ASM_CRATE.into(),
                flash_bytes: 0,
                ram_bytes: 8192,
                symbol_count: 1,
            },
        ]
    );

    // Verify ElfReport populates `crates` and render_text emits `top crates:`.
    let elf = build_synthetic_elf(false, false);
    let rep = gaia_size::elf::analyze("bin/app", "a", &elf, 0).expect("analyze");
    assert!(rep.top_symbols.is_empty());
    assert_eq!(rep.crates.len(), 1);
    assert_eq!(rep.crates[0].name, C_ASM_CRATE);
    assert_eq!(rep.crates[0].flash_bytes, 1200 + 3200 + 2048);
    assert_eq!(rep.crates[0].ram_bytes, 8192);
    let txt = gaia_size::render_text(&rep);
    assert!(
        txt.contains("top crates:") && txt.contains("[c/asm]"),
        "{txt}"
    );
}

#[test]
fn section_caps_supports_wildcards_suffixes_and_refuses_bad_specs() {
    assert_eq!(
        parse_section_caps(".dram*=128K, .iram0.text=65536 .dtcm=0").expect("parse"),
        vec![
            SectionCap {
                pattern: ".dram*".into(),
                max_bytes: 131_072,
            },
            SectionCap {
                pattern: ".dtcm".into(),
                max_bytes: 0,
            },
            SectionCap {
                pattern: ".iram0.text".into(),
                max_bytes: 65_536,
            },
        ]
    );
    assert!(parse_section_caps(".text").is_err());
    assert!(parse_section_caps("=1024").is_err());
    assert!(parse_section_caps(".text=abc").is_err());
    assert!(parse_section_caps(".text=1024,.text=2048").is_err());

    // Wildcard prefix sums multiple matching sections (`.text` 4400 + `.rodata` 2048 + `.data` 512 + `.bss` 8192 + `.stack` 16384 = 31536).
    let elf = build_synthetic_elf(false, false);
    let rep = gaia_size::elf::analyze("bin/app", "a", &elf, 5).expect("analyze");
    let wildcard_ok = parse_section_caps(".*=31536").expect("parse");
    assert!(check_section_caps("bin/app", &rep, &elf, &wildcard_ok).is_ok());

    let wildcard_over = parse_section_caps(".*=10000").expect("parse");
    let err = check_section_caps("bin/app", &rep, &elf, &wildcard_over).expect_err("over");
    assert!(
        err.contains("section `.*` is 31536 bytes, over cap 10000 bytes by 21536 bytes")
            && err.contains(".text (4400 B)")
            && err.contains("FRAMEBUFFER (8192 B in .bss)"),
        "{err}"
    );
}

fn build_riscv_attributes_section(isa: &str, big: bool) -> Vec<u8> {
    let u32_b = |v: u32| {
        if big {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    };
    // Tag_File (1) containing: tag 4 (stack_align = 16), tag 5 (arch = isa), tag 6 (unaligned = 0)
    let mut file_attrs = Vec::new();
    file_attrs.push(4); // Tag_RISCV_stack_align (even -> ULEB128)
    file_attrs.push(16);
    file_attrs.push(5); // Tag_RISCV_arch (odd -> NTBS)
    file_attrs.extend_from_slice(isa.as_bytes());
    file_attrs.push(0);
    file_attrs.push(6); // Tag_RISCV_unaligned_access
    file_attrs.push(0);

    let mut scope = Vec::new();
    scope.push(1); // Tag_File
    scope.extend_from_slice(&u32_b((5 + file_attrs.len()) as u32));
    scope.extend_from_slice(&file_attrs);

    // Prepend an unrelated vendor subsection ("other") to ensure vendor skipping works.
    let mut other_sub = Vec::new();
    let other_vendor = b"other\0";
    other_sub.extend_from_slice(&u32_b((4 + other_vendor.len()) as u32));
    other_sub.extend_from_slice(other_vendor);

    let mut rv_sub = Vec::new();
    let rv_vendor = b"riscv\0";
    rv_sub.extend_from_slice(&u32_b((4 + rv_vendor.len() + scope.len()) as u32));
    rv_sub.extend_from_slice(rv_vendor);
    rv_sub.extend_from_slice(&scope);

    let mut sec = vec![b'A'];
    sec.extend_from_slice(&other_sub);
    sec.extend_from_slice(&rv_sub);
    sec
}

#[test]
fn extracts_riscv_attributes_isa_and_float_abi() {
    let isa = "rv32i2p1_m2p0_a2p1_f2p2_c2p0";
    for big in [false, true] {
        let sec = build_riscv_attributes_section(isa, big);
        assert_eq!(parse_riscv_arch_attr(&sec, big).as_deref(), Some(isa));
    }
    // Truncated / non-'A' attribute payloads return None without panicking.
    assert_eq!(parse_riscv_arch_attr(b"", false), None);
    assert_eq!(parse_riscv_arch_attr(b"B\x00\x00\x00\x00", false), None);
    assert_eq!(parse_riscv_arch_attr(b"A\xff\xff\xff\xff", false), None);

    // Embed SHT_RISCV_ATTRIBUTES into a real ELF32 LE and test e_flags float ABI decoding.
    let attr_data = build_riscv_attributes_section(isa, false);
    let mut shstrtab = vec![0u8];
    let n_text = push_strtab(&mut shstrtab, ".text");
    let n_attr = push_strtab(&mut shstrtab, ".riscv.attributes");
    let n_shstr = push_strtab(&mut shstrtab, ".shstrtab");

    let mut elf = vec![0u8; 52];
    let off_text = elf.len() as u32;
    elf.extend_from_slice(&[0x13; 64]);
    let off_attr = elf.len() as u32;
    elf.extend_from_slice(&attr_data);
    let off_shstr = elf.len() as u32;
    elf.extend_from_slice(&shstrtab);
    let shoff = elf.len() as u32;

    let shdrs: [[u32; 10]; 4] = [
        [0; 10],
        [n_text, 1, 0x6, 0x1000, off_text, 64, 0, 0, 4, 0],
        [
            n_attr,
            0x7000_0003,
            0,
            0,
            off_attr,
            attr_data.len() as u32,
            0,
            0,
            1,
            0,
        ],
        [
            n_shstr,
            3,
            0,
            0,
            off_shstr,
            shstrtab.len() as u32,
            0,
            0,
            1,
            0,
        ],
    ];
    for sh in shdrs {
        for word in sh {
            elf.extend_from_slice(&word.to_le_bytes());
        }
    }
    elf[..7].copy_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1]);
    elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    elf[18..20].copy_from_slice(&EM_RISCV.to_le_bytes());
    elf[20..24].copy_from_slice(&1u32.to_le_bytes());
    elf[32..36].copy_from_slice(&shoff.to_le_bytes());
    elf[36..40].copy_from_slice(&0x0003u32.to_le_bytes()); // RVC (1) | FLOAT_ABI_SINGLE (2)
    elf[40..42].copy_from_slice(&52u16.to_le_bytes());
    elf[46..48].copy_from_slice(&40u16.to_le_bytes());
    elf[48..50].copy_from_slice(&4u16.to_le_bytes());
    elf[50..52].copy_from_slice(&3u16.to_le_bytes());

    let rep = gaia_size::elf::analyze("bin/rv", "00", &elf, 5).expect("analyze rv");
    assert_eq!(rep.isa.as_deref(), Some(isa));
    assert_eq!(rep.float_abi.as_deref(), Some("single"));
    assert!(check_float_abi(&rep, "").is_ok());
    assert!(check_float_abi(&rep, "single").is_ok());
    let err_soft = check_float_abi(&rep, "soft").expect_err("single != soft");
    assert!(
        err_soft.contains("float ABI mismatch: expected `soft`, got `single`"),
        "{err_soft}"
    );
    assert!(check_float_abi(&rep, "bogus").is_err());
    let txt = gaia_size::render_text(&rep);
    assert!(
        txt.contains("isa:    rv32i2p1_m2p0_a2p1_f2p2_c2p0"),
        "{txt}"
    );
    assert!(txt.contains("float:  single"), "{txt}");

    // Switch e_flags to double-float (4), soft-float (0), and ARM hard-float (0x0400).
    elf[36..40].copy_from_slice(&0x0005u32.to_le_bytes());
    assert_eq!(
        gaia_size::elf::analyze("bin/rv", "00", &elf, 5)
            .expect("double")
            .float_abi
            .as_deref(),
        Some("double")
    );
    elf[36..40].copy_from_slice(&0x0001u32.to_le_bytes());
    assert_eq!(
        gaia_size::elf::analyze("bin/rv", "00", &elf, 5)
            .expect("soft")
            .float_abi
            .as_deref(),
        Some("soft")
    );
    elf[18..20].copy_from_slice(&EM_ARM.to_le_bytes());
    elf[36..40].copy_from_slice(&0x0400u32.to_le_bytes());
    let rep_arm = gaia_size::elf::analyze("bin/arm", "00", &elf, 5).expect("arm");
    assert_eq!(rep_arm.isa, None);
    assert_eq!(rep_arm.float_abi.as_deref(), Some("hard"));
    assert!(check_float_abi(&rep_arm, "hard").is_ok());
    assert!(check_float_abi(&rep_arm, "soft").is_err());

    // Machine with no e_flags float ABI (e.g. Xtensa) fails when expected_float_abi is non-empty.
    elf[18..20].copy_from_slice(&EM_XTENSA.to_le_bytes());
    let rep_xt = gaia_size::elf::analyze("bin/xt", "00", &elf, 5).expect("xt");
    assert!(check_float_abi(&rep_xt, "single").is_err());
}

/// Writable sections named in `ram_exclude` are left out of static RAM: one
/// with no file bytes is counted as nothing, one with file bytes as flash
/// alone. A name that is no writable section changes nothing, and the node
/// checks its RAM budget against the count that is left.
#[test]
fn sections_named_in_ram_exclude_are_left_out_of_static_ram() {
    use gaia_size::elf::{analyze, analyze_excluding, parse_ram_exclude};
    let bytes = build_synthetic_elf(false, false);
    let plain = analyze("bin/fw", "deadbeef", &bytes, 3).expect("analyze");
    assert_eq!((plain.data_bytes, plain.bss_bytes), (512, 8192));
    assert!(plain.ram_excluded.is_empty());
    assert!(
        !serde_json::to_string(&plain)
            .expect("json")
            .contains("ram_excluded"),
        "a report with nothing left out is as it was"
    );

    let patterns = parse_ram_exclude(".bss, .nothing*  .bss");
    assert_eq!(patterns, [".bss", ".nothing*"]);
    let report = analyze_excluding("bin/fw", "deadbeef", &bytes, 3, &patterns).expect("analyze");
    assert_eq!((report.data_bytes, report.bss_bytes), (512, 0));
    assert_eq!(report.ram_bytes, 512);
    assert_eq!(report.flash_bytes, plain.flash_bytes);
    assert_eq!(report.ram_excluded, [".bss"]);
    assert!(
        report
            .sections
            .iter()
            .any(|s| s.name == ".bss" && s.category == SectionCategory::Other)
    );
    let rendered = gaia_size::render_text(&report);
    assert!(rendered.contains("ram:    512 bytes"), "{rendered}");
    assert!(rendered.contains("left out of ram: .bss"), "{rendered}");

    // With file bytes: still in flash, by a prefix.
    let report =
        analyze_excluding("bin/fw", "deadbeef", &bytes, 3, &[".da*".into()]).expect("analyze");
    assert_eq!((report.data_bytes, report.bss_bytes), (0, 8192));
    assert_eq!(report.rodata_bytes, plain.rodata_bytes + 512);
    assert_eq!(report.flash_bytes, plain.flash_bytes);
    assert_eq!(report.ram_bytes, 8192);
    assert_eq!(report.ram_excluded, [".data"]);

    // Sections that were never static RAM: nothing changes.
    let same = analyze_excluding(
        "bin/fw",
        "deadbeef",
        &bytes,
        3,
        &[".text".into(), ".stack".into(), ".rodata".into()],
    )
    .expect("analyze");
    assert_eq!(same, plain);

    // The node: a RAM budget the whole count is over, and the count
    // without .bss is under; the setting is in the key.
    let work = tempfile::tempdir().expect("tempdir");
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let tree = put_tree(&store, &[("bin/app", &bytes)]);
    let run = |ram_exclude: &str, max_ram: u64| {
        size_elf(
            &store_path.display().to_string(),
            tree.clone(),
            "",
            "",
            "",
            "",
            "",
            0,
            max_ram,
            ram_exclude,
            0,
            &Ctx::new(),
        )
    };
    let over = run("", 4096).expect_err("8704 bytes of static RAM");
    assert!(
        over.to_string().contains("static RAM usage is 8704 bytes"),
        "{over}"
    );
    let (report, _) = run(".bss", 4096).expect("512 bytes of static RAM");
    let parsed: ElfReport = serde_json::from_slice(
        &std::fs::read(report.object.path_in(&store).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.ram_bytes, 512);
    assert_eq!(parsed.ram_excluded, [".bss"]);
    let (whole, _) = run("", 0).expect("no budget");
    let (less, _) = run(".bss", 0).expect("no budget");
    assert_ne!(whole.object, less.object);
}
