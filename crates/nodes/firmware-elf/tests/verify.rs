//! Tests for `gaia.check.firmware-image` and `gaia_firmware_elf::verify`:
//! Intel HEX checksum/EOF validation, Microsoft UF2 magic/sequence/family-ID
//! validation, Espressif standalone & merged `.bin` XOR + SHA-256 validation,
//! auto-detection, store caching, and cross-store reproducibility.

use gaia_firmware_elf::{
    ESP_MERGED_VERIFY_FORMAT, ESP_MERGED_VERIFY_VERSION, ElfLoadImage, EspAppDescriptor,
    EspMergedCheckOptions, EspMergedVerifyReport, IMAGE_VERIFY_FORMAT, IMAGE_VERIFY_VERSION,
    ImageVerifyReport, LoadSegment, Ofw1Location, OtaVerifyReport, PartitionVerifyEntry,
    check_esp_merged, check_firmware_image, check_ota_bundle, firmware_ota_bundle,
    firmware_ota_header, md5_digest, to_intel_hex, to_srec, to_uf2, verify_esp_bin,
    verify_esp_merged_bytes, verify_image_bytes, verify_intel_hex, verify_srec, verify_uf2,
};
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::{Digest, Store};
use gaia_types::{Artifact, ArtifactKind};

fn build_esp_image_with_chip(
    chip_id: u16,
    entry_addr: u32,
    segments: &[(u32, &[u8])],
    append_hash: bool,
) -> Vec<u8> {
    let mut out = vec![0u8; 24];
    out[0] = 0xE9;
    out[1] = segments.len() as u8;
    out[2] = 0x02; // DIO
    out[3] = 0x20;
    out[4..8].copy_from_slice(&entry_addr.to_le_bytes());
    out[12..14].copy_from_slice(&chip_id.to_le_bytes());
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

fn build_esp_image(entry_addr: u32, segments: &[(u32, &[u8])], append_hash: bool) -> Vec<u8> {
    build_esp_image_with_chip(0x0000, entry_addr, segments, append_hash)
}

fn build_esp_app_desc(
    secure_version: u32,
    version: &str,
    project_name: &str,
    compile_time: &str,
    compile_date: &str,
    idf_ver: &str,
    elf_sha256: [u8; 32],
) -> [u8; 256] {
    let mut desc = [0u8; 256];
    desc[0..4].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
    desc[4..8].copy_from_slice(&secure_version.to_le_bytes());
    let put = |dst: &mut [u8], s: &str| {
        let b = s.as_bytes();
        let n = b.len().min(dst.len() - 1);
        dst[..n].copy_from_slice(&b[..n]);
    };
    put(&mut desc[16..48], version);
    put(&mut desc[48..80], project_name);
    put(&mut desc[80..96], compile_time);
    put(&mut desc[96..112], compile_date);
    put(&mut desc[112..144], idf_ver);
    desc[144..176].copy_from_slice(&elf_sha256);
    desc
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

fn make_part_entry(kind: u8, subtype: u8, offset: u32, size: u32, label: &str) -> [u8; 32] {
    let mut e = [0u8; 32];
    e[0] = 0xAA;
    e[1] = 0x50;
    e[2] = kind;
    e[3] = subtype;
    e[4..8].copy_from_slice(&offset.to_le_bytes());
    e[8..12].copy_from_slice(&size.to_le_bytes());
    let lb = label.as_bytes();
    e[12..12 + lb.len().min(16)].copy_from_slice(&lb[..lb.len().min(16)]);
    e
}

fn make_md5_record(entries_bytes: &[u8]) -> [u8; 32] {
    let mut rec = [0xFFu8; 32];
    rec[0] = 0xEB;
    rec[1] = 0xEB;
    let sum = md5_digest(entries_bytes);
    rec[16..32].copy_from_slice(&sum);
    rec
}

#[test]
fn md5_matches_rfc1321_vectors() {
    let hex = |b: [u8; 16]| -> String { b.iter().map(|x| format!("{x:02x}")).collect() };
    assert_eq!(hex(md5_digest(b"")), "d41d8cd98f00b204e9800998ecf8427e");
    assert_eq!(hex(md5_digest(b"a")), "0cc175b9c0f1b6a831c399e269772661");
    assert_eq!(hex(md5_digest(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
    assert_eq!(
        hex(md5_digest(b"message digest")),
        "f96b697d7cb7938d525a2f31aaf161d0"
    );
    assert_eq!(
        hex(md5_digest(b"abcdefghijklmnopqrstuvwxyz")),
        "c3fcd3d76192e4007dfb496cca67e13b"
    );
}

#[test]
fn verifies_espressif_partition_table_md5_overlaps_and_app_bounds() {
    let boot = build_esp_image(0x4000_1000, &[(0x4000_1000, &[0x11; 48])], false);
    let app = build_esp_image(
        0x4200_0020,
        &[(0x4200_0020, &[0x33; 256]), (0x3FC8_0000, &[0x77; 64])],
        true,
    );
    let app_offset = 0x10000usize;
    let build_with_table = |entries: &[[u8; 32]], with_md5: bool| -> Vec<u8> {
        let mut img = vec![0xFFu8; app_offset + app.len()];
        img[0x2000..0x2000 + boot.len()].copy_from_slice(&boot);
        let mut table_raw = Vec::with_capacity(entries.len() * 32);
        for e in entries {
            table_raw.extend_from_slice(e);
        }
        img[0x8000..0x8000 + table_raw.len()].copy_from_slice(&table_raw);
        if with_md5 {
            let md5_rec = make_md5_record(&table_raw);
            let at = 0x8000 + table_raw.len();
            img[at..at + 32].copy_from_slice(&md5_rec);
        }
        img[app_offset..app_offset + app.len()].copy_from_slice(&app);
        img
    };

    let valid_entries = [
        make_part_entry(0x01, 0x02, 0x9000, 0x6000, "nvs"),
        make_part_entry(0x01, 0x01, 0xF000, 0x1000, "phy_init"),
        make_part_entry(0x00, 0x00, 0x10000, 0x10_0000, "factory"),
    ];
    let merged = build_with_table(&valid_entries, true);
    let sha = Digest::of_bytes(&merged).hex();
    let rep = verify_esp_bin(&merged, &sha).expect("valid merged with MD5 partition table");
    assert_eq!(rep.image_format, "esp-merged");
    assert_eq!(rep.esp_partition_table_md5_verified, Some(true));
    assert_eq!(rep.esp_images_verified, Some(2));
    assert_eq!(
        rep.partitions,
        vec![
            PartitionVerifyEntry {
                label: "nvs".into(),
                kind: "data".into(),
                subtype: "nvs".into(),
                offset: 0x9000,
                size: 0x6000,
                used_bytes: None,
            },
            PartitionVerifyEntry {
                label: "phy_init".into(),
                kind: "data".into(),
                subtype: "phy".into(),
                offset: 0xF000,
                size: 0x1000,
                used_bytes: None,
            },
            PartitionVerifyEntry {
                label: "factory".into(),
                kind: "app".into(),
                subtype: "factory".into(),
                offset: 0x10000,
                size: 0x10_0000,
                used_bytes: Some(app.len() as u64),
            },
        ]
    );

    // 1) Corrupted partition table MD5 fails deterministically.
    let mut bad_md5 = merged.clone();
    let md5_byte = 0x8000 + valid_entries.len() * 32 + 16;
    bad_md5[md5_byte] ^= 0x01;
    let err_md5 = verify_esp_bin(&bad_md5, &sha).expect_err("bad MD5");
    assert!(
        err_md5.contains("partition table MD5 mismatch"),
        "{err_md5}"
    );

    // 2) Overlapping partitions (nvs extends into phy_init) fail deterministically.
    let overlap_entries = [
        make_part_entry(0x01, 0x02, 0x9000, 0x7000, "nvs"),
        make_part_entry(0x01, 0x01, 0xF000, 0x1000, "phy_init"),
        make_part_entry(0x00, 0x00, 0x10000, 0x10_0000, "factory"),
    ];
    let overlap_img = build_with_table(&overlap_entries, true);
    let err_ov = verify_esp_bin(&overlap_img, &sha).expect_err("overlapping partitions");
    assert!(
        err_ov.contains("partition `nvs`") && err_ov.contains("overlaps `phy_init`"),
        "{err_ov}"
    );

    // 3) App image exceeding its declared partition size fails deterministically.
    let tight_entries = [
        make_part_entry(0x01, 0x02, 0x9000, 0x6000, "nvs"),
        make_part_entry(0x00, 0x00, 0x10000, (app.len() - 16) as u32, "factory"),
    ];
    let tight_img = build_with_table(&tight_entries, true);
    let err_fit = verify_esp_bin(&tight_img, &sha).expect_err("app overflows partition");
    assert!(
        err_fit.contains("app `factory`") && err_fit.contains("exceeding partition size"),
        "{err_fit}"
    );

    // 4) Partition overlapping partition table sector 0x8000..0x9000 fails cleanly.
    let low_entries = [
        make_part_entry(0x01, 0x02, 0x8800, 0x1000, "bad_low"),
        make_part_entry(0x00, 0x00, 0x10000, 0x10_0000, "factory"),
    ];
    let low_img = build_with_table(&low_entries, true);
    let err_low = verify_esp_bin(&low_img, &sha).expect_err("partition overlaps 0x8000..0x9000");
    assert!(
        err_low.contains("overlaps partition table sector"),
        "{err_low}"
    );
}

#[test]
fn verifies_espressif_standalone_ota_app_desc_and_ota_bundle_integration() {
    let elf_sha = [0xABu8; 32];
    let app_desc = build_esp_app_desc(
        3,
        "2.1.0-rc1",
        "sensor-node",
        "12:34:56",
        "Nov 26 2026",
        "v5.3.1",
        elf_sha,
    );
    let mut rodata = Vec::with_capacity(320);
    rodata.extend_from_slice(&app_desc);
    rodata.extend_from_slice(&[0x55; 64]);

    let app = build_esp_image_with_chip(
        0x0017,
        0x4200_0020,
        &[(0x3C00_0020, &rodata), (0x4080_0000, &[0x99; 128])],
        true,
    );
    let sha = Digest::of_bytes(&app).hex();
    let rep = verify_image_bytes(&app, &sha, "auto", 0).expect("valid standalone esp-app");
    assert_eq!(rep.image_format, "esp-app");
    assert_eq!(rep.esp_chip_id, Some(0x0017));
    assert_eq!(rep.esp_segment_count, Some(2));
    assert_eq!(rep.esp_images_verified, Some(1));
    assert_eq!(rep.esp_hash_verified, Some(true));
    assert_eq!(rep.entry_point.as_deref(), Some("0x42000020"));
    assert_eq!(rep.payload_bytes, Some(448));

    let expected_desc = EspAppDescriptor {
        secure_version: 3,
        version: "2.1.0-rc1".into(),
        project_name: "sensor-node".into(),
        compile_time: Some("12:34:56".into()),
        compile_date: Some("Nov 26 2026".into()),
        idf_ver: Some("v5.3.1".into()),
        app_elf_sha256: Some("ab".repeat(32)),
    };
    assert_eq!(rep.esp_app_desc.as_ref(), Some(&expected_desc));

    // Non-0xFF trailing byte after standalone app image fails closed.
    let mut bad_tail = app.clone();
    bad_tail.push(0x00);
    let err_tail = verify_esp_bin(&bad_tail, &sha).expect_err("non-0xFF trailing bytes");
    assert!(err_tail.contains("non-0xFF trailing bytes"), "{err_tail}");

    // 0xFF-padded standalone OTA app image still verifies cleanly.
    let mut padded = app.clone();
    padded.extend_from_slice(&[0xFF; 16]);
    let pad_rep = verify_esp_bin(&padded, &sha).expect("0xFF-padded standalone app");
    assert_eq!(pad_rep.esp_app_desc.as_ref(), Some(&expected_desc));

    // Malformed non-UTF-8 version string in esp_app_desc_t fails closed.
    let mut bad_rodata = rodata.clone();
    bad_rodata[16] = 0xFF;
    let bad_utf8_app =
        build_esp_image_with_chip(0x0017, 0x4200_0020, &[(0x3C00_0020, &bad_rodata)], true);
    let err_utf8 = verify_esp_bin(&bad_utf8_app, &sha).expect_err("invalid utf8 in esp_app_desc");
    assert!(
        err_utf8.contains("esp_app_desc_t `version` is not valid UTF-8"),
        "{err_utf8}"
    );

    // Packaging the standalone Espressif app into an OTA bundle verifies both
    // the OTA CRC-32C/SHA-256 chunks AND the Espressif app header + esp_app_desc_t!
    let work = tempfile::tempdir().expect("tempdir");
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let sp = store_path.display().to_string();

    let app_file = work.path().join("app.bin");
    std::fs::write(&app_file, &app).expect("write app");
    let app_art = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store.put_file(&app_file).expect("put app").into(),
    };
    let (bundle, _manifest) = firmware_ota_bundle(
        &sp,
        app_art,
        "mcu-alpha",
        "riscv32imac-unknown-none-elf",
        "2.1.0-rc1",
        256,
        &Ctx::new(),
    )
    .expect("ota bundle");
    let want_board = "mcu-alpha".to_string();
    let ver = check_ota_bundle(&sp, bundle, Some(&want_board), None, &Ctx::new())
        .expect("check_ota_bundle");
    let ver_report: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(ver.object.path_in(&store).expect("in store")).expect("read"),
    )
    .expect("json");
    assert!(ver_report.verified);
    assert_eq!(ver_report.esp_image_format.as_deref(), Some("esp-app"));
    assert_eq!(ver_report.esp_chip_id, Some(0x0017));
    assert_eq!(ver_report.esp_hash_verified, Some(true));
    assert_eq!(ver_report.esp_app_desc.as_ref(), Some(&expected_desc));

    // Packaging an Espressif app with a broken XOR checksum produces a valid
    // OTA manifest hash, yet `gaia.check.ota-bundle` MUST fail closed on the
    // corrupt Espressif header!
    let mut corrupt_esp = app.clone();
    corrupt_esp[40] ^= 0x01;
    let corrupt_file = work.path().join("corrupt-app.bin");
    std::fs::write(&corrupt_file, &corrupt_esp).expect("write corrupt");
    let corrupt_art = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store.put_file(&corrupt_file).expect("put corrupt").into(),
    };
    let (corrupt_bundle, _) = firmware_ota_bundle(
        &sp,
        corrupt_art,
        "mcu-alpha",
        "riscv32imac-unknown-none-elf",
        "2.1.0-rc1",
        256,
        &Ctx::new(),
    )
    .expect("bundle wraps bytes");
    let err_ota = check_ota_bundle(&sp, corrupt_bundle, Some(&want_board), None, &Ctx::new())
        .expect_err("check_ota_bundle must reject corrupt Espressif app");
    assert!(
        err_ota
            .to_string()
            .contains("OTA Espressif image verification failed")
            && err_ota.to_string().contains("XOR checksum mismatch"),
        "{err_ota}"
    );
}

#[test]
fn ofw1_header_composes_with_standalone_espressif_app_and_ota_bundle_fail_closed() {
    let app_desc = build_esp_app_desc(
        2,
        "4.2.0",
        "guarded-app",
        "10:20:30",
        "Nov 26 2026",
        "v5.3.1",
        [0x77u8; 32],
    );
    let mut rodata = Vec::with_capacity(320);
    rodata.extend_from_slice(&app_desc);
    rodata.extend_from_slice(&[0x22; 64]);
    let esp_app = build_esp_image_with_chip(
        0x0017,
        0x4200_0020,
        &[(0x3C00_0020, &rodata), (0x4080_0000, &[0x88; 96])],
        true,
    );

    let work = tempfile::tempdir().expect("tempdir");
    let store_path = work.path().join("store");
    let store = Store::open(&store_path).expect("store");
    let sp = store_path.display().to_string();

    let raw_path = work.path().join("app.bin");
    std::fs::write(&raw_path, &esp_app).expect("write");
    let raw_art = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store.put_file(&raw_path).expect("put").into(),
    };

    // 1) Trailer placement keeps offset 0 at 0xE9 while stamping 40-byte OFW1 at the end.
    let (stamped, _hdr) = firmware_ota_header(
        &sp,
        raw_art.clone(),
        "mcu-guarded",
        1,
        5,
        104,
        "trailer",
        &Ctx::new(),
    )
    .expect("stamp trailer");
    let (bundle, _) = firmware_ota_bundle(
        &sp,
        stamped.clone(),
        "mcu-guarded",
        "riscv32imac-unknown-none-elf",
        "4.2.0",
        256,
        &Ctx::new(),
    )
    .expect("ota bundle");
    let want_board = "mcu-guarded".to_string();
    let ver = check_ota_bundle(&sp, bundle, Some(&want_board), None, &Ctx::new())
        .expect("check_ota_bundle trailer");
    let rep: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(ver.object.path_in(&store).expect("in store")).expect("read"),
    )
    .expect("json");
    assert!(rep.verified);
    let ofw = rep.ofw1.as_ref().expect("ofw1 metadata present");
    assert_eq!(ofw.location, Ofw1Location::Trailer);
    assert_eq!(ofw.target_id, "mcu-guarded");
    assert_eq!(ofw.hw_rev_min, 1);
    assert_eq!(ofw.hw_rev_max, 5);
    assert_eq!(ofw.firmware_version, 104);
    assert_eq!(ofw.payload_len as usize, esp_app.len() + 40);
    // Inner Espressif app + esp_app_desc_t ALSO verified simultaneously!
    assert_eq!(rep.esp_image_format.as_deref(), Some("esp-app"));
    assert_eq!(rep.esp_chip_id, Some(0x0017));
    assert_eq!(rep.esp_hash_verified, Some(true));
    assert_eq!(
        rep.esp_app_desc.as_ref().map(|d| d.project_name.as_str()),
        Some("guarded-app")
    );

    // 2) Prepend placement also verifies BOTH OFW1 and inner Espressif app!
    let (prep_img, _) = firmware_ota_header(
        &sp,
        raw_art,
        "mcu-guarded",
        2,
        2,
        105,
        "prepend",
        &Ctx::new(),
    )
    .expect("stamp prepend");
    let (prep_bun, _) = firmware_ota_bundle(
        &sp,
        prep_img,
        "mcu-guarded",
        "riscv32imac-unknown-none-elf",
        "4.2.0",
        256,
        &Ctx::new(),
    )
    .expect("prep bundle");
    let prep_ver = check_ota_bundle(&sp, prep_bun, Some(&want_board), None, &Ctx::new())
        .expect("check_ota_bundle prepend");
    let prep_rep: OtaVerifyReport = serde_json::from_slice(
        &std::fs::read(prep_ver.object.path_in(&store).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(
        prep_rep.ofw1.as_ref().map(|o| o.location),
        Some(Ofw1Location::Prepend)
    );
    assert_eq!(prep_rep.esp_image_format.as_deref(), Some("esp-app"));

    // 3) Single-bit flip in the OFW1 CRC-32C fails closed inside check_ota_bundle
    //    even when wrapped inside a freshly generated valid ota-manifest.json!
    let mut bad_ofw =
        std::fs::read(stamped.object.path_in(&store).expect("stamped in store")).expect("read");
    let last = bad_ofw.len() - 1;
    bad_ofw[last] ^= 0x01;
    let bad_path = work.path().join("bad-ofw.bin");
    std::fs::write(&bad_path, &bad_ofw).expect("write bad");
    let bad_art = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store.put_file(&bad_path).expect("put bad").into(),
    };
    let (bad_bun, _) = firmware_ota_bundle(
        &sp,
        bad_art,
        "mcu-guarded",
        "riscv32imac-unknown-none-elf",
        "4.2.0",
        256,
        &Ctx::new(),
    )
    .expect("wrap bad bytes");
    let err = check_ota_bundle(&sp, bad_bun, Some(&want_board), None, &Ctx::new())
        .expect_err("corrupt OFW1 trailer must fail closed");
    assert!(
        err.to_string()
            .contains("OTA OFW1 header verification failed")
            && err.to_string().contains("CRC-32C mismatch"),
        "{err}"
    );
}

#[test]
fn check_esp_merged_verifies_layout_offsets_chip_id_flash_size_md5_and_app_desc_fail_closed() {
    let app_desc = build_esp_app_desc(
        4,
        "5.0.0",
        "merged-demo",
        "08:00:00",
        "Nov 27 2026",
        "v5.3.1",
        [0x5Au8; 32],
    );
    let mut rodata = Vec::with_capacity(320);
    rodata.extend_from_slice(&app_desc);
    rodata.extend_from_slice(&[0x33; 64]);

    let build_merged = |boot_off: usize,
                        boot_chip: u16,
                        app_chip: u16,
                        with_md5: bool,
                        with_desc: bool,
                        with_sha: bool,
                        part_size: u32| {
        let boot =
            build_esp_image_with_chip(boot_chip, 0x4000_1000, &[(0x4000_1000, &[0x11; 64])], false);
        let seg0: &[u8] = if with_desc { &rodata } else { &[0x33; 64] };
        let app = build_esp_image_with_chip(
            app_chip,
            0x4200_0020,
            &[(0x3C00_0020, seg0), (0x4080_0000, &[0x77; 64])],
            with_sha,
        );
        let app_off = 0x10000usize;
        let mut img = vec![0xFFu8; app_off + app.len()];
        img[boot_off..boot_off + boot.len()].copy_from_slice(&boot);
        let entries = [
            make_part_entry(0x01, 0x02, 0x9000, 0x6000, "nvs"),
            make_part_entry(0x00, 0x00, app_off as u32, part_size, "factory"),
        ];
        let mut tbl = Vec::new();
        for e in &entries {
            tbl.extend_from_slice(e);
        }
        img[0x8000..0x8000 + tbl.len()].copy_from_slice(&tbl);
        if with_md5 {
            let md5_rec = make_md5_record(&tbl);
            img[0x8000 + tbl.len()..0x8000 + tbl.len() + 32].copy_from_slice(&md5_rec);
        }
        img[app_off..app_off + app.len()].copy_from_slice(&app);
        img
    };

    let valid = build_merged(0x2000, 0x0017, 0x0017, true, true, true, 0x10_0000);
    let sha = Digest::of_bytes(&valid).hex();

    // Node execution: cross-store reproducibility & caching.
    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let img_path = work.path().join("merged.bin");
    std::fs::write(&img_path, &valid).expect("write");
    let art_a = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store_a.put_file(&img_path).expect("put a").into(),
    };
    let art_b = Artifact {
        kind: ArtifactKind::parse("bin"),
        object: store_b.put_file(&img_path).expect("put b").into(),
    };

    let rep_a1 = check_esp_merged(
        &sa,
        art_a.clone(),
        "0x2000",
        0x0017,
        4 * 1024 * 1024,
        true,
        true,
        true,
        &Ctx::new(),
    )
    .expect("pass a1");
    let rep_a2 = check_esp_merged(
        &sa,
        art_a,
        "0x2000",
        0x0017,
        4 * 1024 * 1024,
        true,
        true,
        true,
        &Ctx::new(),
    )
    .expect("pass a2 cache hit");
    assert_eq!(rep_a1.object, rep_a2.object);

    let rep_b = check_esp_merged(
        &sb,
        art_b,
        "0x2000",
        0x0017,
        4 * 1024 * 1024,
        true,
        true,
        true,
        &Ctx::new(),
    )
    .expect("pass b");
    assert_eq!(rep_a1.object, rep_b.object);

    let parsed: EspMergedVerifyReport = serde_json::from_slice(
        &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.format, ESP_MERGED_VERIFY_FORMAT);
    assert_eq!(parsed.version, ESP_MERGED_VERIFY_VERSION);
    assert!(parsed.verified);
    assert_eq!(parsed.bootloader_offset_hex, "0x2000");
    assert_eq!(parsed.bootloader_chip_id, 0x0017);
    assert!(parsed.partition_table_md5_verified);
    assert_eq!(parsed.app_count, 1);
    assert_eq!(parsed.apps[0].offset_hex, "0x10000");
    assert_eq!(
        parsed.apps[0]
            .app_desc
            .as_ref()
            .map(|d| d.project_name.as_str()),
        Some("merged-demo")
    );

    let strict = EspMergedCheckOptions {
        expected_bootloader_offset: Some(0x2000),
        expected_chip_id: Some(0x0017),
        flash_size_bytes: Some(4 * 1024 * 1024),
        require_partition_table_md5: true,
        require_app_desc: true,
        require_app_sha256: true,
    };

    // 1) Wrong bootloader offset (expects 0x1000, image has 0x2000) -> caught before flashing!
    let err_off = verify_esp_merged_bytes(
        &valid,
        &sha,
        EspMergedCheckOptions {
            expected_bootloader_offset: Some(0x1000),
            ..strict
        },
    )
    .expect_err("wrong bootloader offset");
    assert!(
        err_off.contains("expected bootloader magic 0xE9 at 0x1000")
            && err_off.contains("found 0xE9 at 0x2000"),
        "{err_off}"
    );

    // 2) Bootloader vs app chip_id mismatch fails closed!
    let mismatch_chip = build_merged(0x2000, 0x0017, 0x0009, true, true, true, 0x10_0000);
    let err_chip = verify_esp_merged_bytes(
        &mismatch_chip,
        &sha,
        EspMergedCheckOptions {
            expected_chip_id: None,
            ..strict
        },
    )
    .expect_err("app/bootloader chip mismatch");
    assert!(
        err_chip.contains("does not match bootloader chip_id"),
        "{err_chip}"
    );

    // 3) Partition exceeding declared flash_size_bytes fails closed!
    let too_big_part = build_merged(0x2000, 0x0017, 0x0017, true, true, true, 0x40_0000);
    let err_cap = verify_esp_merged_bytes(&too_big_part, &sha, strict)
        .expect_err("partition overflows declared flash size");
    assert!(
        err_cap.contains("exceeds declared flash_size_bytes"),
        "{err_cap}"
    );

    // 4) Missing partition table MD5 fails when required.
    let no_md5 = build_merged(0x2000, 0x0017, 0x0017, false, true, true, 0x10_0000);
    let err_md5 =
        verify_esp_merged_bytes(&no_md5, &sha, strict).expect_err("missing partition MD5");
    assert!(
        err_md5.contains("missing required 0xEB 0xEB MD5"),
        "{err_md5}"
    );

    // 5) Missing esp_app_desc_t fails when required.
    let no_desc = build_merged(0x2000, 0x0017, 0x0017, true, false, true, 0x10_0000);
    let err_desc = verify_esp_merged_bytes(&no_desc, &sha, strict).expect_err("missing app_desc");
    assert!(err_desc.contains("esp_app_desc_t"), "{err_desc}");

    // 6) Missing appended SHA-256 footer fails when required.
    let no_sha = build_merged(0x2000, 0x0017, 0x0017, true, true, false, 0x10_0000);
    let err_sha = verify_esp_merged_bytes(&no_sha, &sha, strict).expect_err("missing app SHA-256");
    assert!(
        err_sha.contains("missing required appended SHA-256"),
        "{err_sha}"
    );

    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false]);
}
