//! Tests for `gaia.firmware.elf-image` and `gaia_firmware_elf::convert`:
//! ELF32 LE and ELF64 BE `PT_LOAD` parsing, LMA vs VMA handling, inter-segment
//! gap padding, Intel HEX I32HEX checksum/bank/64KiB-boundary round-trip,
//! overlap & budget refusals, store caching, and cross-store reproducibility.

use gaia_firmware_elf::{
    UF2_BLOCK_BYTES, UF2_FLAG_FAMILY_ID_PRESENT, UF2_MAGIC_END, UF2_MAGIC_START0, UF2_MAGIC_START1,
    UF2_PAYLOAD_BYTES, firmware_elf_image, parse_load_segments, to_flat_bin, to_intel_hex, to_srec,
    to_uf2, verify_srec,
};
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::Store;
use gaia_types::{ArtifactKind, Tree};
use std::collections::BTreeMap;

struct PhdrSpec {
    p_type: u32,
    paddr: u64,
    vaddr: u64,
    data: Vec<u8>,
    memsz_extra: u64,
    flags: u32,
}

fn build_elf_with_phdrs(is64: bool, big: bool, entry: u64, specs: &[PhdrSpec]) -> Vec<u8> {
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

    let ehdr_size: usize = if is64 { 64 } else { 52 };
    let phentsize: usize = if is64 { 56 } else { 32 };
    let phoff = ehdr_size as u64;
    let payload_start = ehdr_size + specs.len() * phentsize;

    let mut out = vec![0u8; payload_start];
    let mut offsets = Vec::with_capacity(specs.len());
    for s in specs {
        offsets.push(out.len() as u64);
        out.extend_from_slice(&s.data);
    }

    // Write ELF header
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
    hdr.extend_from_slice(&u16_b(40)); // EM_ARM
    hdr.extend_from_slice(&u32_b(1)); // EV_CURRENT
    if is64 {
        hdr.extend_from_slice(&u64_b(entry));
        hdr.extend_from_slice(&u64_b(phoff));
        hdr.extend_from_slice(&u64_b(0));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u16_b(ehdr_size as u16));
        hdr.extend_from_slice(&u16_b(phentsize as u16));
        hdr.extend_from_slice(&u16_b(specs.len() as u16));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
    } else {
        hdr.extend_from_slice(&u32_b(entry as u32));
        hdr.extend_from_slice(&u32_b(phoff as u32));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u32_b(0));
        hdr.extend_from_slice(&u16_b(ehdr_size as u16));
        hdr.extend_from_slice(&u16_b(phentsize as u16));
        hdr.extend_from_slice(&u16_b(specs.len() as u16));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
        hdr.extend_from_slice(&u16_b(0));
    }
    out[..ehdr_size].copy_from_slice(&hdr);

    // Write program headers
    for (i, s) in specs.iter().enumerate() {
        let mut ph = Vec::with_capacity(phentsize);
        let filesz = s.data.len() as u64;
        let memsz = filesz + s.memsz_extra;
        if is64 {
            ph.extend_from_slice(&u32_b(s.p_type));
            ph.extend_from_slice(&u32_b(s.flags));
            ph.extend_from_slice(&u64_b(offsets[i]));
            ph.extend_from_slice(&u64_b(s.vaddr));
            ph.extend_from_slice(&u64_b(s.paddr));
            ph.extend_from_slice(&u64_b(filesz));
            ph.extend_from_slice(&u64_b(memsz));
            ph.extend_from_slice(&u64_b(4));
        } else {
            ph.extend_from_slice(&u32_b(s.p_type));
            ph.extend_from_slice(&u32_b(offsets[i] as u32));
            ph.extend_from_slice(&u32_b(s.vaddr as u32));
            ph.extend_from_slice(&u32_b(s.paddr as u32));
            ph.extend_from_slice(&u32_b(filesz as u32));
            ph.extend_from_slice(&u32_b(memsz as u32));
            ph.extend_from_slice(&u32_b(s.flags));
            ph.extend_from_slice(&u32_b(4));
        }
        let at = ehdr_size + i * phentsize;
        out[at..at + phentsize].copy_from_slice(&ph);
    }
    out
}

/// Independent Intel HEX verifier: validates every line's syntax, checksum,
/// Extended Linear Address (`04`), Start Linear Address (`05`), and EOF (`01`),
/// returning `(byte_map, start_linear_address)`.
fn verify_and_decode_ihex(hex: &str) -> (BTreeMap<u32, u8>, Option<u32>) {
    let mut mem = BTreeMap::new();
    let mut upper: u32 = 0;
    let mut start_addr = None;
    let mut saw_eof = false;

    for (line_no, line) in hex.lines().enumerate() {
        assert!(!saw_eof, "extra records after EOF at line {}", line_no + 1);
        assert!(line.starts_with(':'), "line {} missing ':'", line_no + 1);
        let raw = &line[1..];
        assert!(raw.len() >= 10 && raw.len() % 2 == 0, "bad len: {line}");
        let bytes: Vec<u8> = (0..raw.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&raw[i..i + 2], 16).expect("hex byte"))
            .collect();
        let sum = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
        assert_eq!(sum, 0, "checksum failed at line {}: {line}", line_no + 1);

        let len = usize::from(bytes[0]);
        let addr16 = u16::from_be_bytes([bytes[1], bytes[2]]);
        let rec_type = bytes[3];
        let payload = &bytes[4..bytes.len() - 1];
        assert_eq!(payload.len(), len, "payload length mismatch: {line}");

        match rec_type {
            0x00 => {
                assert!(
                    u32::from(addr16) + payload.len() as u32 <= 0x1_0000,
                    "record crosses 64 KiB boundary: {line}"
                );
                for (i, &b) in payload.iter().enumerate() {
                    let full = upper | (u32::from(addr16) + i as u32);
                    assert!(
                        mem.insert(full, b).is_none(),
                        "duplicate ihex address {full:#x}"
                    );
                }
            }
            0x01 => {
                assert_eq!(len, 0);
                saw_eof = true;
            }
            0x04 => {
                assert_eq!(len, 2);
                upper = u32::from(u16::from_be_bytes([payload[0], payload[1]])) << 16;
            }
            0x05 => {
                assert_eq!(len, 4);
                start_addr = Some(u32::from_be_bytes([
                    payload[0], payload[1], payload[2], payload[3],
                ]));
            }
            other => panic!("unexpected ihex record type {other:#x}"),
        }
    }
    assert!(saw_eof, "missing EOF record");
    (mem, start_addr)
}

/// Independent Microsoft UF2 verifier: checks 512-byte block alignment, start/end
/// magics, flags, family ID, sequential `blockNo`/`numBlocks`, zero padding after
/// `payloadSize`, and returns reconstructed `(address -> byte)` memory map.
fn verify_and_decode_uf2(uf2: &[u8], expect_family_id: u32) -> (BTreeMap<u32, u8>, u32) {
    assert!(!uf2.is_empty(), "uf2 must be non-empty");
    assert_eq!(
        uf2.len() % UF2_BLOCK_BYTES,
        0,
        "uf2 length must be a multiple of 512 bytes"
    );
    let total = (uf2.len() / UF2_BLOCK_BYTES) as u32;
    let expect_flags = if expect_family_id != 0 {
        UF2_FLAG_FAMILY_ID_PRESENT
    } else {
        0
    };
    let mut mem = BTreeMap::new();

    for (idx, blk) in uf2.as_chunks::<UF2_BLOCK_BYTES>().0.iter().enumerate() {
        let u32_at = |off: usize| -> u32 {
            u32::from_le_bytes(blk[off..off + 4].try_into().expect("4 bytes"))
        };
        assert_eq!(u32_at(0), UF2_MAGIC_START0, "block {idx} magic0");
        assert_eq!(u32_at(4), UF2_MAGIC_START1, "block {idx} magic1");
        assert_eq!(u32_at(8), expect_flags, "block {idx} flags");
        let target_addr = u32_at(12);
        let payload_size = u32_at(16) as usize;
        let block_no = u32_at(20);
        let num_blocks = u32_at(24);
        let family_id = u32_at(28);
        assert_eq!(block_no, idx as u32, "block {idx} blockNo");
        assert_eq!(num_blocks, total, "block {idx} numBlocks");
        assert_eq!(family_id, expect_family_id, "block {idx} familyID");
        assert!(
            payload_size > 0 && payload_size <= UF2_PAYLOAD_BYTES,
            "block {idx} payload_size {payload_size}"
        );
        assert!(
            blk[32 + payload_size..508].iter().all(|&b| b == 0),
            "block {idx} trailing payload bytes must be zero-padded"
        );
        assert_eq!(u32_at(508), UF2_MAGIC_END, "block {idx} magicEnd");
        for (i, &b) in blk[32..32 + payload_size].iter().enumerate() {
            let addr = target_addr + i as u32;
            assert!(
                mem.insert(addr, b).is_none(),
                "duplicate uf2 addr {addr:#x}"
            );
        }
    }
    (mem, total)
}

fn put_tree(store: &Store, files: &[(&str, &[u8])]) -> Tree {
    let dir = tempfile::tempdir().expect("tempdir");
    for (rel, data) in files {
        let p = dir.path().join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("mkdir");
        std::fs::write(&p, data).expect("write");
    }
    Tree {
        object: store.put_tree(dir.path()).expect("put_tree").into(),
        entries: Vec::new(),
    }
}

#[test]
fn converts_elf32_le_and_elf64_be_across_64k_boundaries_and_lma_vma() {
    // Out-of-order PT_LOAD segments, LMA != VMA for .data, plus a segment crossing
    // a 64 KiB boundary (0x0800_FFF8..0x0801_0010), plus a zero-filesz .bss PT_LOAD.
    let seg_high = vec![0xaa; 24]; // spans 0x0800_FFF8..0x0801_0010
    let seg_text = vec![0x11, 0x22, 0x33, 0x44, 0x55, 0x66]; // at 0x0800_0000
    let seg_data_lma = vec![0xde, 0xad, 0xbe, 0xef]; // LMA 0x0800_000A, VMA 0x2000_0000

    let specs = [
        PhdrSpec {
            p_type: 1,
            paddr: 0x0800_FFF8,
            vaddr: 0x0800_FFF8,
            data: seg_high.clone(),
            memsz_extra: 0,
            flags: 4,
        },
        PhdrSpec {
            p_type: 1,
            paddr: 0x0800_000A,
            vaddr: 0x2000_0000,
            data: seg_data_lma.clone(),
            memsz_extra: 128,
            flags: 6,
        },
        PhdrSpec {
            p_type: 1,
            paddr: 0x2000_0100,
            vaddr: 0x2000_0100,
            data: Vec::new(), // pure .bss (p_filesz = 0) -> must be ignored
            memsz_extra: 4096,
            flags: 6,
        },
        PhdrSpec {
            p_type: 1,
            paddr: 0x0800_0000,
            vaddr: 0x0800_0000,
            data: seg_text.clone(),
            memsz_extra: 0,
            flags: 5,
        },
    ];

    for (is64, big) in [(false, false), (true, true)] {
        let elf = build_elf_with_phdrs(is64, big, 0x0800_0001, &specs);
        let loaded = parse_load_segments("app.elf", &elf).expect("parse");
        assert_eq!(loaded.entry_point, 0x0800_0001);
        assert_eq!(loaded.segments.len(), 3);
        assert_eq!(loaded.segments[0].paddr, 0x0800_0000);
        assert_eq!(loaded.segments[1].paddr, 0x0800_000A);
        assert_eq!(loaded.segments[2].paddr, 0x0800_FFF8);

        let (base, bin) = to_flat_bin(&loaded, 0xff, 0).expect("flat bin");
        assert_eq!(base, 0x0800_0000);
        assert_eq!(bin.len(), 0x1_0010);
        assert_eq!(&bin[0..6], &seg_text);
        assert_eq!(&bin[6..10], &[0xff, 0xff, 0xff, 0xff]);
        assert_eq!(&bin[10..14], &seg_data_lma);
        assert_eq!(&bin[0xFFF8..0x1_0010], &seg_high);

        let hex = to_intel_hex(&loaded).expect("ihex");
        let (mem, start) = verify_and_decode_ihex(&hex);
        assert_eq!(start, Some(0x0800_0001));
        assert_eq!(
            mem.len(),
            seg_text.len() + seg_data_lma.len() + seg_high.len()
        );
        for (i, &b) in seg_text.iter().enumerate() {
            assert_eq!(mem[&(0x0800_0000 + i as u32)], b);
        }
        for (i, &b) in seg_data_lma.iter().enumerate() {
            assert_eq!(mem[&(0x0800_000A + i as u32)], b);
        }
        for (i, &b) in seg_high.iter().enumerate() {
            assert_eq!(mem[&(0x0800_FFF8 + i as u32)], b);
        }
        assert!(hex.contains(":020000040800F2\n"), "{hex}");
        assert!(hex.contains(":020000040801F1\n"), "{hex}");
        assert!(hex.ends_with(":00000001FF\n"), "{hex}");
    }
}

#[test]
fn refuses_invalid_overlapping_over_budget_and_over_32bit_inputs() {
    assert!(parse_load_segments("bad", b"not-elf").is_err());

    // Overlapping PT_LOAD segments refused.
    let overlap = build_elf_with_phdrs(
        false,
        false,
        0x1000,
        &[
            PhdrSpec {
                p_type: 1,
                paddr: 0x1000,
                vaddr: 0x1000,
                data: vec![1; 16],
                memsz_extra: 0,
                flags: 5,
            },
            PhdrSpec {
                p_type: 1,
                paddr: 0x1008,
                vaddr: 0x1008,
                data: vec![2; 16],
                memsz_extra: 0,
                flags: 5,
            },
        ],
    );
    let err = parse_load_segments("overlap.elf", &overlap).expect_err("overlap");
    assert!(err.contains("overlapping"), "{err}");

    // max_bytes cap enforced.
    let valid = build_elf_with_phdrs(
        false,
        false,
        0x1000,
        &[PhdrSpec {
            p_type: 1,
            paddr: 0x1000,
            vaddr: 0x1000,
            data: vec![0xab; 256],
            memsz_extra: 0,
            flags: 5,
        }],
    );
    let loaded = parse_load_segments("ok.elf", &valid).expect("parse");
    let err_cap = to_flat_bin(&loaded, 0xff, 128).expect_err("over max_bytes");
    assert!(err_cap.contains("over max_bytes"), "{err_cap}");

    // 64-bit ELF above 4 GiB rejected cleanly by I32HEX encoder.
    let high64 = build_elf_with_phdrs(
        true,
        false,
        0x1_0000_0000,
        &[PhdrSpec {
            p_type: 1,
            paddr: 0x1_0000_0000,
            vaddr: 0x1_0000_0000,
            data: vec![0x90; 16],
            memsz_extra: 0,
            flags: 5,
        }],
    );
    let loaded64 = parse_load_segments("high64.elf", &high64).expect("parse64");
    let err_hex = to_intel_hex(&loaded64).expect_err("over 32-bit");
    assert!(err_hex.contains("32-bit Intel HEX"), "{err_hex}");
    let err_uf2 = to_uf2(&loaded64, 0xE48B_FF56).expect_err("over 32-bit uf2");
    assert!(err_uf2.contains("32-bit UF2"), "{err_uf2}");
    let err_srec = to_srec(&loaded64).expect_err("over 32-bit srec");
    assert!(err_srec.contains("32-bit S-Record"), "{err_srec}");
}

#[test]
fn uf2_chunks_256b_blocks_handles_family_id_and_round_trips() {
    // 600-byte segment -> 3 blocks (256 + 256 + 88), plus a second 30-byte segment -> 1 block = 4 blocks total.
    let seg1: Vec<u8> = (0..600).map(|i| (i % 251) as u8).collect();
    let seg2: Vec<u8> = (0..30).map(|i| (0xA0u8).wrapping_add(i as u8)).collect();
    let elf = build_elf_with_phdrs(
        false,
        false,
        0x1000_0100,
        &[
            PhdrSpec {
                p_type: 1,
                paddr: 0x1000_0000,
                vaddr: 0x1000_0000,
                data: seg1.clone(),
                memsz_extra: 0,
                flags: 5,
            },
            PhdrSpec {
                p_type: 1,
                paddr: 0x1000_2000,
                vaddr: 0x2000_0000,
                data: seg2.clone(),
                memsz_extra: 64,
                flags: 6,
            },
        ],
    );
    let loaded = parse_load_segments("multi.elf", &elf).expect("parse");

    // With family ID enabled (0xE48BFF56).
    let uf2_fam = to_uf2(&loaded, 0xE48B_FF56).expect("uf2 with family");
    let (mem_fam, blocks_fam) = verify_and_decode_uf2(&uf2_fam, 0xE48B_FF56);
    assert_eq!(blocks_fam, 4);
    assert_eq!(mem_fam.len(), seg1.len() + seg2.len());
    for (i, &b) in seg1.iter().enumerate() {
        assert_eq!(mem_fam[&(0x1000_0000 + i as u32)], b);
    }
    for (i, &b) in seg2.iter().enumerate() {
        assert_eq!(mem_fam[&(0x1000_2000 + i as u32)], b);
    }

    // With family_id == 0 (flag cleared).
    let uf2_nofam = to_uf2(&loaded, 0).expect("uf2 without family");
    let (mem_nofam, blocks_nofam) = verify_and_decode_uf2(&uf2_nofam, 0);
    assert_eq!(blocks_nofam, 4);
    assert_eq!(mem_nofam, mem_fam);
    assert_ne!(uf2_fam, uf2_nofam);
}

#[test]
fn node_caches_reproduces_across_stores_and_validates_pad_byte() {
    let elf = build_elf_with_phdrs(
        false,
        false,
        0x0800_0000,
        &[
            PhdrSpec {
                p_type: 1,
                paddr: 0x0800_0000,
                vaddr: 0x0800_0000,
                data: vec![0x01, 0x02, 0x03, 0x04],
                memsz_extra: 0,
                flags: 5,
            },
            PhdrSpec {
                p_type: 1,
                paddr: 0x0800_0008,
                vaddr: 0x2000_0000,
                data: vec![0x09, 0x0a],
                memsz_extra: 0,
                flags: 6,
            },
        ],
    );

    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let tree_a = put_tree(&store_a, &[("bin/fw", &elf)]);
    let tree_b = put_tree(&store_b, &[("bin/fw", &elf)]);

    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let (bin_a1, hex_a1, uf2_a1, srec_a1) = firmware_elf_image(
        &sa,
        tree_a.clone(),
        "",
        0xff,
        1024,
        0x5775_5A57,
        &Ctx::new(),
    )
    .expect("run 1");
    assert_eq!(bin_a1.kind, ArtifactKind::Other("bin".into()));
    assert_eq!(hex_a1.kind, ArtifactKind::Other("hex".into()));
    assert_eq!(uf2_a1.kind, ArtifactKind::Other("uf2".into()));
    assert_eq!(srec_a1.kind, ArtifactKind::Other("srec".into()));

    let (bin_a2, hex_a2, uf2_a2, srec_a2) = firmware_elf_image(
        &sa,
        tree_a.clone(),
        "",
        0xff,
        1024,
        0x5775_5A57,
        &Ctx::new(),
    )
    .expect("run 2");
    assert_eq!(bin_a1.object, bin_a2.object);
    assert_eq!(hex_a1.object, hex_a2.object);
    assert_eq!(uf2_a1.object, uf2_a2.object);
    assert_eq!(srec_a1.object, srec_a2.object);

    let (bin_b, hex_b, uf2_b, srec_b) =
        firmware_elf_image(&sb, tree_b, "", 0xff, 1024, 0x5775_5A57, &Ctx::new())
            .expect("fresh store");
    assert_eq!(bin_a1.object, bin_b.object);
    assert_eq!(hex_a1.object, hex_b.object);
    assert_eq!(uf2_a1.object, uf2_b.object);
    assert_eq!(srec_a1.object, srec_b.object);

    let srec_str = std::fs::read_to_string(srec_a1.object.path_in(&store_a).expect("in store"))
        .expect("read srec");
    let srec_rep = verify_srec(srec_str.as_bytes(), "00").expect("valid srec");
    assert_eq!(srec_rep.payload_bytes, Some(6));
    assert_eq!(srec_rep.entry_point.as_deref(), Some("0x08000000"));
    assert!(srec_str.starts_with("S007000047414941"), "{srec_str}");

    let bin_bytes =
        std::fs::read(bin_a1.object.path_in(&store_a).expect("in store")).expect("read bin");
    assert_eq!(
        bin_bytes,
        vec![0x01, 0x02, 0x03, 0x04, 0xff, 0xff, 0xff, 0xff, 0x09, 0x0a]
    );

    let hex_str = std::fs::read_to_string(hex_a1.object.path_in(&store_a).expect("in store"))
        .expect("read hex");
    let (mem, start) = verify_and_decode_ihex(&hex_str);
    assert_eq!(start, Some(0x0800_0000));
    assert_eq!(mem.len(), 6);
    assert!(
        !hex_str.contains(&work.path().display().to_string()),
        "no host path in hex"
    );

    let uf2_bytes =
        std::fs::read(uf2_a1.object.path_in(&store_a).expect("in store")).expect("read uf2");
    let (uf2_mem, uf2_blocks) = verify_and_decode_uf2(&uf2_bytes, 0x5775_5A57);
    assert_eq!(uf2_blocks, 2);
    assert_eq!(uf2_mem, mem);

    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false]);

    // Invalid pad_byte (> 255) and out-of-range uf2_family_id (> u32::MAX) refused.
    assert!(firmware_elf_image(&sa, tree_a.clone(), "", 256, 0, 0, &Ctx::new()).is_err());
    assert!(firmware_elf_image(&sa, tree_a, "", 0xff, 0, 0x1_0000_0000, &Ctx::new()).is_err());
}
