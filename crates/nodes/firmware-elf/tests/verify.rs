//! Tests for `gaia.check.firmware-image` and `gaia_firmware_elf::verify`:
//! Intel HEX checksum/EOF validation, Microsoft UF2 magic/sequence/family-ID
//! validation, Espressif standalone & merged `.bin` XOR + SHA-256 validation,
//! auto-detection, store caching, and cross-store reproducibility.

use gaia_firmware_elf::{
    ElfLoadImage, IMAGE_VERIFY_FORMAT, IMAGE_VERIFY_VERSION, ImageVerifyReport, LoadSegment,
    check_firmware_image, to_intel_hex, to_srec, to_uf2, verify_esp_bin, verify_image_bytes,
    verify_intel_hex, verify_srec, verify_uf2,
};
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::{Digest, Store};
use gaia_types::{Artifact, ArtifactKind};

fn build_esp_image(entry_addr: u32, segments: &[(u32, &[u8])], append_hash: bool) -> Vec<u8> {
    let mut out = vec![0u8; 24];
    out[0] = 0xE9;
    out[1] = segments.len() as u8;
    out[2] = 0x02; // DIO
    out[3] = 0x20;
    out[4..8].copy_from_slice(&entry_addr.to_le_bytes());
    out[23] = u8::from(append_hash);

    let mut xor_sum = 0xEFu8;
    for &(load_addr, data) in segments {
        out.extend_from_slice(&load_addr.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        for &b in data {
            xor_sum ^= b;
        }
    }
    let pad = (15 - (out.len() % 16)) % 16;
    out.resize(out.len() + pad, 0);
    out.push(xor_sum);
    assert_eq!(out.len() % 16, 0);

    if append_hash {
        let digest = Digest::of_bytes(&out);
        out.extend_from_slice(digest.as_bytes());
    }
    out
}

fn build_esp_merged_image(boot_offset: usize, app_offset: usize) -> Vec<u8> {
    let boot = build_esp_image(0x4000_1000, &[(0x4000_1000, &[0x11; 48])], false);
    let app = build_esp_image(
        0x4200_0020,
        &[(0x4200_0020, &[0x33; 128]), (0x3FC8_0000, &[0x77; 40])],
        true,
    );
    let total = app_offset + app.len();
    let mut img = vec![0xFFu8; total];
    img[boot_offset..boot_offset + boot.len()].copy_from_slice(&boot);

    // Partition table at 0x8000: one factory app partition pointing at app_offset.
    let mut entry = [0u8; 32];
    entry[0] = 0xAA;
    entry[1] = 0x50;
    entry[2] = 0x00; // type = app
    entry[3] = 0x00; // subtype = factory
    entry[4..8].copy_from_slice(&(app_offset as u32).to_le_bytes());
    entry[8..12].copy_from_slice(&(0x10_0000u32).to_le_bytes());
    entry[12..19].copy_from_slice(b"factory");
    img[0x8000..0x8020].copy_from_slice(&entry);

    img[app_offset..app_offset + app.len()].copy_from_slice(&app);
    img
}

fn sample_load_image() -> ElfLoadImage {
    ElfLoadImage {
        entry_point: 0x0800_0001,
        segments: vec![
            LoadSegment {
                paddr: 0x0800_0000,
                vaddr: 0x0800_0000,
                data: vec![0x13; 300],
            },
            LoadSegment {
                paddr: 0x0800_0200,
                vaddr: 0x2000_0000,
                data: vec![0x5a; 32],
            },
        ],
    }
}

#[test]
fn verifies_intel_hex_and_catches_corruption() {
    let hex = to_intel_hex(&sample_load_image()).expect("to_intel_hex");
    let sha = Digest::of_bytes(hex.as_bytes()).hex();
    let rep = verify_intel_hex(hex.as_bytes(), &sha).expect("valid hex");
    assert_eq!(rep.image_format, "hex");
    assert!(rep.verified);
    assert_eq!(rep.payload_bytes, Some(332));
    assert_eq!(rep.entry_point.as_deref(), Some("0x08000001"));

    // Flip one hex digit in a data record -> checksum fails.
    let mut bad = hex.clone().into_bytes();
    let flip_pos = hex.find(":10000000").expect("data record") + 10;
    bad[flip_pos] = if bad[flip_pos] == b'0' { b'1' } else { b'0' };
    let err = verify_intel_hex(&bad, &sha).expect_err("bad checksum");
    assert!(err.contains("checksum failed"), "{err}");

    // Missing EOF record -> fails.
    let no_eof = hex.replace(":00000001FF\n", "");
    assert!(verify_intel_hex(no_eof.as_bytes(), &sha).is_err());

    // Extra record after EOF -> fails.
    let extra = format!("{hex}:00000001FF\n");
    assert!(verify_intel_hex(extra.as_bytes(), &sha).is_err());
}

#[test]
fn verifies_uf2_and_catches_magic_sequence_and_family_id_errors() {
    let uf2 = to_uf2(&sample_load_image(), 0xE48B_FF56).expect("to_uf2");
    let sha = Digest::of_bytes(&uf2).hex();
    let rep = verify_uf2(&uf2, &sha, 0xE48B_FF56).expect("valid uf2");
    assert_eq!(rep.image_format, "uf2");
    assert_eq!(rep.block_count, Some(3));
    assert_eq!(rep.payload_bytes, Some(332));
    assert_eq!(rep.uf2_family_id.as_deref(), Some("0xe48bff56"));

    // Wrong expected family ID fails.
    let err_fam = verify_uf2(&uf2, &sha, 0x5775_5A57).expect_err("wrong family");
    assert!(
        err_fam.contains("expected family_id 0x57755a57"),
        "{err_fam}"
    );

    // Corrupted end magic fails.
    let mut bad_magic = uf2.clone();
    bad_magic[511] ^= 0xFF;
    assert!(verify_uf2(&bad_magic, &sha, 0).is_err());

    // Non-sequential blockNo fails.
    let mut bad_seq = uf2.clone();
    bad_seq[512 + 20..512 + 24].copy_from_slice(&99u32.to_le_bytes());
    let err_seq = verify_uf2(&bad_seq, &sha, 0).expect_err("bad blockNo");
    assert!(err_seq.contains("expected blockNo=1, got 99"), "{err_seq}");

    // Truncated non-512-byte UF2 fails.
    assert!(verify_uf2(&uf2[..500], &sha, 0).is_err());
}

#[test]
fn verifies_espressif_standalone_and_merged_images_with_xor_and_sha256() {
    let app = build_esp_image(
        0x4080_0000,
        &[(0x4080_0000, &[0x42; 64]), (0x4080_1000, &[0x99; 20])],
        true,
    );
    let app_sha = Digest::of_bytes(&app).hex();
    let rep = verify_esp_bin(&app, &app_sha).expect("valid esp app");
    assert_eq!(rep.image_format, "esp-app");
    assert_eq!(rep.esp_images_verified, Some(1));
    assert_eq!(rep.esp_hash_verified, Some(true));
    assert_eq!(rep.payload_bytes, Some(84));

    // Flip a payload byte -> XOR checksum fails.
    let mut bad_xor = app.clone();
    bad_xor[36] ^= 0x01;
    let err_xor = verify_esp_bin(&bad_xor, &app_sha).expect_err("bad xor");
    assert!(err_xor.contains("XOR checksum mismatch"), "{err_xor}");

    // Flip a byte in the appended SHA-256 -> SHA-256 verification fails.
    let mut bad_sha = app.clone();
    let last = bad_sha.len() - 1;
    bad_sha[last] ^= 0x80;
    let err_sha = verify_esp_bin(&bad_sha, &app_sha).expect_err("bad sha");
    assert!(err_sha.contains("appended SHA-256 mismatch"), "{err_sha}");

    // Merged flash image (bootloader at 0x2000 + partition table at 0x8000 + app at 0x10000).
    let merged = build_esp_merged_image(0x2000, 0x10000);
    let m_sha = Digest::of_bytes(&merged).hex();
    let m_rep = verify_image_bytes(&merged, &m_sha, "auto", 0).expect("valid merged");
    assert_eq!(m_rep.image_format, "esp-merged");
    assert_eq!(m_rep.esp_images_verified, Some(2));
    assert_eq!(m_rep.esp_hash_verified, Some(true));
    assert_eq!(m_rep.entry_point.as_deref(), Some("0x42000020"));

    // Corrupting the app's appended SHA-256 inside the merged image fails.
    let mut bad_merged = merged.clone();
    let m_last = bad_merged.len() - 1;
    bad_merged[m_last] ^= 0x01;
    let err_m = verify_esp_bin(&bad_merged, &m_sha).expect_err("corrupt merged app");
    assert!(err_m.contains("appended SHA-256 mismatch"), "{err_m}");
}

#[test]
fn check_firmware_image_node_auto_detects_caches_and_reproduces_across_stores() {
    let uf2 = to_uf2(&sample_load_image(), 0x5775_5A57).expect("uf2");
    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let file = work.path().join("firmware.uf2");
    std::fs::write(&file, &uf2).expect("write");
    let art_a = Artifact {
        kind: ArtifactKind::parse("uf2"),
        object: store_a.put_file(&file).expect("put a").into(),
    };
    let art_b = Artifact {
        kind: ArtifactKind::parse("uf2"),
        object: store_b.put_file(&file).expect("put b").into(),
    };

    let rep_a1 =
        check_firmware_image(&sa, art_a.clone(), "auto", 0x5775_5A57, &Ctx::new()).expect("run 1");
    let rep_a2 =
        check_firmware_image(&sa, art_a.clone(), "auto", 0x5775_5A57, &Ctx::new()).expect("run 2");
    assert_eq!(rep_a1.object, rep_a2.object);

    let rep_b =
        check_firmware_image(&sb, art_b, "auto", 0x5775_5A57, &Ctx::new()).expect("fresh store");
    assert_eq!(rep_a1.object, rep_b.object);

    let parsed: ImageVerifyReport = serde_json::from_slice(
        &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.format, IMAGE_VERIFY_FORMAT);
    assert_eq!(parsed.version, IMAGE_VERIFY_VERSION);
    assert_eq!(parsed.image_format, "uf2");
    assert!(parsed.verified);

    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false]);

    // Wrong format override fails cleanly.
    assert!(check_firmware_image(&sa, art_a, "hex", 0, &Ctx::new()).is_err());
}

#[test]
fn verifies_srec_16_24_and_32_bit_and_catches_corruption() {
    // 16-bit (S1/S9), 24-bit (S2/S8), and 32-bit (S3/S7) address ranges.
    let cases = [
        (0x1000u64, "S1", "S9", "0x00001000"),
        (0x0012_3400u64, "S2", "S8", "0x00123400"),
        (0x0800_0001u64, "S3", "S7", "0x08000001"),
    ];
    for (base, data_prefix, term_prefix, expect_entry) in cases {
        let img = ElfLoadImage {
            entry_point: base,
            segments: vec![LoadSegment {
                paddr: base & !1,
                vaddr: base & !1,
                data: vec![0xab; 40],
            }],
        };
        let srec = to_srec(&img).expect("to_srec");
        let lines: Vec<&str> = srec.lines().collect();
        assert!(lines[0].starts_with("S0"), "{srec}");
        assert!(lines[1].starts_with(data_prefix), "{srec}");
        assert!(
            lines.last().expect("last").starts_with(term_prefix),
            "{srec}"
        );

        let sha = Digest::of_bytes(srec.as_bytes()).hex();
        let rep = verify_image_bytes(srec.as_bytes(), &sha, "auto", 0).expect("auto verify srec");
        assert_eq!(rep.image_format, "srec");
        assert!(rep.verified);
        assert_eq!(rep.payload_bytes, Some(40));
        assert_eq!(rep.entry_point.as_deref(), Some(expect_entry));
    }

    // Flip one hex digit -> checksum mismatch.
    let srec = to_srec(&sample_load_image()).expect("srec");
    let sha = Digest::of_bytes(srec.as_bytes()).hex();
    let mut bad_chk = srec.clone().into_bytes();
    let pos = srec.find("S3").expect("S3") + 12;
    bad_chk[pos] = if bad_chk[pos] == b'0' { b'1' } else { b'0' };
    let err = verify_srec(&bad_chk, &sha).expect_err("bad checksum");
    assert!(err.contains("checksum failed"), "{err}");

    // Missing terminator fails.
    let no_term: String = srec
        .lines()
        .filter(|l| !l.starts_with("S7"))
        .map(|l| format!("{l}\n"))
        .collect();
    assert!(verify_srec(no_term.as_bytes(), &sha).is_err());

    // Extra record after terminator fails.
    let extra = format!("{srec}S70500000000FA\n");
    assert!(verify_srec(extra.as_bytes(), &sha).is_err());
}
