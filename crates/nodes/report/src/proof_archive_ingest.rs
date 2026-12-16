//! `gaia.firmware.proof-archive-ingest`: pure-Rust, zero-unsafe,
//! zero-external-tar fail-closed POSIX ustar `.tar` hardware proof-archive
//! ingestion bridge.
//!
//! Directly parses a deterministic POSIX ustar `.tar` proof archive in memory
//! with ZERO external `tar` binary:
//! - Validates 512-byte alignment and two-block zero EOF trailer (rejecting
//!   truncation or trailing junk).
//! - Validates every 512-byte ustar header's octal checksum and magic
//!   (`ustar\0` / `ustar `).
//! - Refuses symlinks (`2`), hardlinks (`1`), character/block devices (`3`/`4`),
//!   FIFOs (`6`), unknown non-regular entry types, duplicate entries, absolute
//!   paths, and path traversal (`..`, `\`, NUL).
//! - Verifies every embedded file's exact SHA-256 (and `size_bytes` when
//!   declared) against `proof-summary.json`, plus optional
//!   `gaia-hardware-proof.json` cross-digests and optional `proof-report.html`,
//!   rejecting unindexed extra files (`strict_manifest = true`), tamper, or
//!   forged `pass: true` / `passed: true` verdicts.
//! - Emits normalized, cross-store byte-reproducible `hardware-proof.json`
//!   (`gaia.hardware-proof` v1), `soak-summary.json` (`gaia.soak-summary` v1),
//!   and `bench-rows.json` (`gaia.bench-compare` v1 — strictly `AVG`/`P50`/
//!   `P90`/`P99`/`MAX` omitting `min_us` and host paths) ready to feed straight
//!   into `gaia.report.fleet-html` and `gaia.check.fleet-policy`.

use crate::proof_ingest::{IngestedProofBundle, ingest_proof_bundle_files, normalize_rel_path};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const NAME: &str = "gaia.firmware.proof-archive-ingest";
const RECIPE_VERSION: u32 = 1;
const HW_PROOF_OUT: &str = "hardware-proof.json";
const SOAK_OUT: &str = "soak-summary.json";
const BENCH_OUT: &str = "bench-rows.json";
const TAR_BLOCK: usize = 512;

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

fn parse_octal_field(field: &[u8], label: &str) -> Result<u64, String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end])
        .map_err(|_| format!("ustar `{label}` is not valid UTF-8"))?
        .trim_matches(|c: char| c == ' ' || c == '\0');
    if text.is_empty() {
        return Ok(0);
    }
    let mut val = 0u64;
    for b in text.bytes() {
        if !(b'0'..=b'7').contains(&b) {
            return Err(format!("ustar `{label}` contains non-octal digit `{text}`"));
        }
        val = val
            .checked_mul(8)
            .and_then(|v| v.checked_add(u64::from(b - b'0')))
            .ok_or_else(|| format!("ustar `{label}` overflows u64"))?;
    }
    Ok(val)
}

fn read_cstr_field(field: &[u8], label: &str) -> Result<String, String> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    std::str::from_utf8(&field[..end])
        .map(String::from)
        .map_err(|_| format!("ustar `{label}` is not valid UTF-8"))
}

fn compute_ustar_checksum(header: &[u8; TAR_BLOCK]) -> u64 {
    let mut sum = 0u64;
    for (idx, &b) in header.iter().enumerate() {
        if (148..156).contains(&idx) {
            sum += u64::from(b' ');
        } else {
            sum += u64::from(b);
        }
    }
    sum
}

/// Strictly parses a POSIX ustar `.tar` archive in memory with zero external
/// tools, validating every 512-byte header checksum and rejecting symlinks,
/// hardlinks, special device/FIFO nodes, traversal, duplicates, and truncation.
pub fn parse_ustar_archive(tar_bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, String> {
    if tar_bytes.is_empty() {
        return Err("proof archive is empty".into());
    }
    if tar_bytes.len() < 2 * TAR_BLOCK || !tar_bytes.len().is_multiple_of(TAR_BLOCK) {
        return Err(format!(
            "proof archive size ({} B) must be a multiple of 512 B (>= 1024 B)",
            tar_bytes.len()
        ));
    }

    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut offset = 0usize;
    let mut saw_eof = false;

    while offset < tar_bytes.len() {
        let block = &tar_bytes[offset..offset + TAR_BLOCK];
        if block.iter().all(|&b| b == 0) {
            // Standard ustar EOF requires at least two consecutive zero blocks;
            // all remaining trailing blocks must also be zero.
            let rem = &tar_bytes[offset..];
            if rem.len() < 2 * TAR_BLOCK {
                return Err("proof archive has truncated EOF marker (< 1024 zero bytes)".into());
            }
            if !rem.iter().all(|&b| b == 0) {
                return Err(
                    "proof archive contains non-zero trailing data after EOF zero block".into(),
                );
            }
            saw_eof = true;
            break;
        }

        let header: &[u8; TAR_BLOCK] = block
            .try_into()
            .map_err(|_| "internal 512-byte tar block slice error".to_string())?;

        // 1) Verify POSIX ustar header checksum.
        let stored_chk = parse_octal_field(&header[148..156], "chksum")?;
        let computed_chk = compute_ustar_checksum(header);
        if stored_chk != computed_chk {
            return Err(format!(
                "ustar header checksum mismatch at offset {offset:#x} (stored {stored_chk:06o}, computed {computed_chk:06o})"
            ));
        }

        // 2) Verify ustar magic (`ustar\0` or `ustar `).
        let magic = &header[257..263];
        if magic != b"ustar\0" && magic != b"ustar " {
            return Err(format!(
                "invalid ustar magic at offset {offset:#x} (expected `ustar\\0` or `ustar `)"
            ));
        }

        // 3) Reconstruct and validate relative path (`prefix/name`).
        let name = read_cstr_field(&header[0..100], "name")?;
        let prefix = read_cstr_field(&header[345..500], "prefix")?;
        let combined = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let typeflag = header[156];
        let size_u64 = parse_octal_field(&header[124..136], "size")?;
        let size = usize::try_from(size_u64)
            .map_err(|_| format!("ustar entry `{combined}` size overflows usize"))?;

        // 4) Reject forbidden non-regular entry types fail-closed.
        match typeflag {
            b'0' | 0 => {
                // Regular file.
                let stripped = combined.strip_prefix("./").unwrap_or(&combined);
                let rel = normalize_rel_path(stripped, "ustar entry path")?;
                let data_start = offset + TAR_BLOCK;
                let data_end = data_start
                    .checked_add(size)
                    .ok_or_else(|| format!("ustar entry `{rel}` size overflow"))?;
                let padded_size = size.div_ceil(TAR_BLOCK) * TAR_BLOCK;
                let next_offset = data_start
                    .checked_add(padded_size)
                    .ok_or_else(|| format!("ustar entry `{rel}` padded size overflow"))?;
                if next_offset > tar_bytes.len() {
                    return Err(format!(
                        "ustar entry `{rel}` ({size} B) extends past end of archive"
                    ));
                }
                if files.contains_key(&rel) {
                    return Err(format!("duplicate entry `{rel}` in proof archive"));
                }
                files.insert(rel, tar_bytes[data_start..data_end].to_vec());
                offset = next_offset;
            }
            b'5' => {
                // Directory container entry: validate path (stripping trailing `/`) and require size == 0.
                if size != 0 {
                    return Err(format!(
                        "ustar directory entry `{combined}` has non-zero size {size}"
                    ));
                }
                let trimmed = combined
                    .strip_prefix("./")
                    .unwrap_or(&combined)
                    .trim_end_matches('/');
                if !trimmed.is_empty() {
                    normalize_rel_path(trimmed, "ustar directory path")?;
                }
                offset += TAR_BLOCK;
            }
            b'1' => {
                return Err(format!(
                    "hardlink `{combined}` is forbidden in proof archive"
                ));
            }
            b'2' => {
                return Err(format!(
                    "symlink `{combined}` is forbidden in proof archive"
                ));
            }
            b'3' | b'4' | b'6' => {
                return Err(format!(
                    "special device/FIFO `{combined}` (typeflag {:?}) is forbidden in proof archive",
                    typeflag as char
                ));
            }
            other => {
                return Err(format!(
                    "unsupported ustar entry type `{:?}` (`{other:#04x}`) for `{combined}`",
                    other as char
                ));
            }
        }
    }

    if !saw_eof {
        return Err("proof archive is missing standard 1024-byte zero EOF trailer".into());
    }
    if files.is_empty() {
        return Err("proof archive contains zero regular files".into());
    }
    Ok(files)
}

/// Builds a deterministic POSIX ustar `.tar` archive in memory (`uid=0`,
/// `gid=0`, `mtime=0`, `mode=0644`, sorted entry order, exact 1024-byte zero
/// EOF trailer) with zero external tools.
pub fn build_ustar_archive(entries: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    for (rel, data) in entries {
        let clean = normalize_rel_path(rel, "ustar build path")?;
        let mut header = [0u8; TAR_BLOCK];
        let (prefix, name) = if clean.len() <= 100 {
            ("", clean.as_str())
        } else if let Some(pos) = clean.rfind('/') {
            let (p, n) = clean.split_at(pos);
            let n = &n[1..];
            if p.len() <= 155 && n.len() <= 100 {
                (p, n)
            } else {
                return Err(format!(
                    "ustar path `{clean}` exceeds ustar prefix+name limit"
                ));
            }
        } else {
            return Err(format!("ustar path `{clean}` exceeds 100-byte name limit"));
        };
        header[0..name.len()].copy_from_slice(name.as_bytes());
        header[100..108].copy_from_slice(b"0000644\0");
        header[108..116].copy_from_slice(b"0000000\0");
        header[116..124].copy_from_slice(b"0000000\0");
        let size_oct = format!("{:011o}\0", data.len());
        if size_oct.len() != 12 {
            return Err(format!("entry `{clean}` size exceeds ustar octal limit"));
        }
        header[124..136].copy_from_slice(size_oct.as_bytes());
        header[136..148].copy_from_slice(b"00000000000\0");
        header[156] = b'0';
        header[257..263].copy_from_slice(b"ustar\0");
        header[263..265].copy_from_slice(b"00");
        if !prefix.is_empty() {
            header[345..345 + prefix.len()].copy_from_slice(prefix.as_bytes());
        }
        let chk = compute_ustar_checksum(&header);
        let chk_oct = format!("{chk:06o}\0 ");
        header[148..156].copy_from_slice(chk_oct.as_bytes());

        out.extend_from_slice(&header);
        out.extend_from_slice(data);
        let rem = data.len() % TAR_BLOCK;
        if rem != 0 {
            out.resize(out.len() + (TAR_BLOCK - rem), 0);
        }
    }
    out.resize(out.len() + 2 * TAR_BLOCK, 0);
    Ok(out)
}

/// Fail-closed in-memory ingestion and verification of a POSIX ustar `.tar`
/// hardware proof archive (zero external `tar` binary).
pub fn ingest_proof_archive_bytes(
    tar_bytes: &[u8],
    product_override: &str,
    strict_manifest: bool,
) -> Result<IngestedProofBundle, String> {
    let files = parse_ustar_archive(tar_bytes)?;
    ingest_proof_bundle_files(&files, product_override, strict_manifest)
}

/// Pure-Rust, zero-external-tar fail-closed POSIX ustar `.tar` hardware proof
/// archive ingestion node. Validates every 512-byte ustar header checksum,
/// refuses symlinks/hardlinks/devices/traversal/extra files/tamper/forged
/// passes, verifies every embedded SHA-256, and emits normalized
/// `hardware_proof` (`gaia.hardware-proof` v1), `soak_summary`
/// (`gaia.soak-summary` v1), and `bench_rows` (`gaia.bench-compare` v1,
/// strictly omitting `min_us`) ready to wire straight into
/// `gaia.report.fleet-html` and `gaia.check.fleet-policy`.
#[node(
    id = "gaia.firmware.proof-archive-ingest",
    inputs(store, archive, product, strict_manifest),
    outputs(hardware_proof, soak_summary, bench_rows)
)]
pub fn firmware_proof_archive_ingest(
    store: &str,
    archive: Artifact,
    product: &str,
    strict_manifest: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let arc_obj = archive
        .object
        .object_ref()
        .ok_or_else(|| fail("`archive` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("strict_manifest", strict_manifest.to_string())
        .input("archive", arc_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("hardware_proof", Path::new(HW_PROOF_OUT)),
            ("soak_summary", Path::new(SOAK_OUT)),
            ("bench_rows", Path::new(BENCH_OUT)),
        ],
        |work| {
            let tar_file = resolve_artifact_file(&store.path(&arc_obj)).map_err(fail)?;
            let tar_bytes = std::fs::read(&tar_file)
                .map_err(|e| fail(format!("reading proof archive: {e}")))?;
            let ingested =
                ingest_proof_archive_bytes(&tar_bytes, product, strict_manifest).map_err(fail)?;

            let mut hw_json = serde_json::to_string_pretty(&ingested.hardware_proof)
                .map_err(|e| fail(format!("serializing {HW_PROOF_OUT}: {e}")))?;
            hw_json.push('\n');
            let mut soak_json = serde_json::to_string_pretty(&ingested.soak_summary)
                .map_err(|e| fail(format!("serializing {SOAK_OUT}: {e}")))?;
            soak_json.push('\n');
            let mut bench_json = serde_json::to_string_pretty(&ingested.bench_compare)
                .map_err(|e| fail(format!("serializing {BENCH_OUT}: {e}")))?;
            bench_json.push('\n');

            write_file_0644(&work.dir().join(HW_PROOF_OUT), hw_json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SOAK_OUT), soak_json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(BENCH_OUT), bench_json.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["hardware_proof"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["soak_summary"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["bench_rows"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_store::Digest;
    use serde_json::json;

    fn sample_archive_entries() -> BTreeMap<String, Vec<u8>> {
        let cap_bytes = b"seq=1 ts=1000 fps=48.0\nseq=2 ts=2000 fps=48.5\n".to_vec();
        let soak_bytes = serde_json::to_vec_pretty(&json!({
            "capture_dir": "/var/synthetic-capture-must-not-leak",
            "board_count": 2,
            "total_lines": 40,
            "pass": true,
            "boards": [
                {
                    "serial": "AA:BB:CC:DD:EE:01",
                    "port": "/dev/ttyACM0",
                    "path": "aa-01.jsonl",
                    "lines": 20,
                    "reconnects": 0,
                    "duration_ms": 30010,
                    "max_gap_ms": 500,
                    "pass": true,
                    "telemetry": {
                        "samples": 20,
                        "fps_avg": 48.2,
                        "fps_latest": 48.0,
                        "avg_ms": 20.5,
                        "p50_ms": 19.0,
                        "p90_ms": 22.0,
                        "p99_ms": 24.0,
                        "max_ms": 25.0
                    }
                },
                {
                    "serial": "AA:BB:CC:DD:EE:02",
                    "port": "/dev/ttyACM1",
                    "path": "aa-02.jsonl",
                    "lines": 20,
                    "reconnects": 0,
                    "duration_ms": 30020,
                    "max_gap_ms": 620,
                    "pass": true,
                    "telemetry": {
                        "samples": 20,
                        "fps_avg": 31.4,
                        "fps_latest": 31.0,
                        "avg_ms": 31.2,
                        "p50_ms": 30.0,
                        "p90_ms": 33.5,
                        "p99_ms": 35.0,
                        "max_ms": 36.0
                    }
                }
            ]
        }))
        .expect("soak json");
        let bench_bytes = serde_json::to_vec_pretty(&json!({
            "format": "esp-bench-table",
            "version": 1,
            "capture_dir": "/var/synthetic-capture-must-not-leak",
            "board_count": 2,
            "total_lines": 40,
            "rows": [
                {
                    "serial": "AA:BB:CC:DD:EE:01",
                    "port": "/dev/ttyACM0",
                    "source": "heartbeat",
                    "lines": 20,
                    "fps_avg": 48.2,
                    "fps_latest": 48.0,
                    "avg_ms": 20.5,
                    "p50_ms": 19.0,
                    "p90_ms": 22.0,
                    "p99_ms": 24.0,
                    "max_ms": 25.0,
                    "heap_bytes": 65536
                },
                {
                    "serial": "AA:BB:CC:DD:EE:02",
                    "port": "/dev/ttyACM1",
                    "source": "heartbeat",
                    "lines": 20,
                    "fps_avg": 31.4,
                    "fps_latest": 31.0,
                    "avg_ms": 31.2,
                    "p50_ms": 30.0,
                    "p90_ms": 33.5,
                    "p99_ms": 35.0,
                    "max_ms": 36.0
                }
            ]
        }))
        .expect("bench json");

        let h_cap = Digest::of_bytes(&cap_bytes).hex();
        let h_soak = Digest::of_bytes(&soak_bytes).hex();
        let h_bench = Digest::of_bytes(&bench_bytes).hex();
        let summary_bytes = serde_json::to_vec_pretty(&json!({
            "format": "esp-proof-bundle",
            "version": 1,
            "pass": true,
            "board_count": 2,
            "total_lines": 40,
            "total_resets": 0,
            "max_resets_limit": 0,
            "files": [
                {"path": "bench-table.json", "size_bytes": bench_bytes.len(), "sha256": h_bench},
                {"path": "captures/aa-01.jsonl", "size_bytes": cap_bytes.len(), "sha256": h_cap},
                {"path": "soak-gate.json", "size_bytes": soak_bytes.len(), "sha256": h_soak}
            ]
        }))
        .expect("summary json");
        let h_sum = Digest::of_bytes(&summary_bytes).hex();
        let companion_hw = serde_json::to_vec_pretty(&json!({
            "format": "gaia.hardware-proof",
            "version": 1,
            "pass": true,
            "verified": true,
            "bundle_dir": "/var/synthetic-capture-must-not-leak",
            "proof_summary_sha256": h_sum,
            "total_resets": 0,
            "sha256_checksums": {
                "bench-table.json": h_bench,
                "captures/aa-01.jsonl": h_cap,
                "soak-gate.json": h_soak
            }
        }))
        .expect("companion hw json");
        let html_report = b"<!DOCTYPE html><html><body>Proof Report</body></html>".to_vec();

        let mut map = BTreeMap::new();
        map.insert("bench-table.json".into(), bench_bytes);
        map.insert("captures/aa-01.jsonl".into(), cap_bytes);
        map.insert("gaia-hardware-proof.json".into(), companion_hw);
        map.insert("proof-report.html".into(), html_report);
        map.insert("proof-summary.json".into(), summary_bytes);
        map.insert("soak-gate.json".into(), soak_bytes);
        map
    }

    fn build_raw_ustar_header(name: &str, typeflag: u8, size: usize) -> [u8; TAR_BLOCK] {
        let mut h = [0u8; TAR_BLOCK];
        h[0..name.len()].copy_from_slice(name.as_bytes());
        h[100..108].copy_from_slice(b"0000644\0");
        h[108..116].copy_from_slice(b"0000000\0");
        h[116..124].copy_from_slice(b"0000000\0");
        let sz = format!("{size:011o}\0");
        h[124..136].copy_from_slice(sz.as_bytes());
        h[136..148].copy_from_slice(b"00000000000\0");
        h[156] = typeflag;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        let chk = compute_ustar_checksum(&h);
        let chk_oct = format!("{chk:06o}\0 ");
        h[148..156].copy_from_slice(chk_oct.as_bytes());
        h
    }

    #[test]
    fn ingests_ustar_proof_archive_in_memory_reproducibly_omits_min_and_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let entries = sample_archive_entries();
        let tar_bytes = build_ustar_archive(&entries).expect("build ustar");
        let tar_path = root.join("proof.tar");
        std::fs::write(&tar_path, &tar_bytes).expect("write tar");

        let run_in = |store: &Store, sp: &str| {
            let art = Artifact {
                kind: ArtifactKind::parse("archive"),
                object: store.put_file(&tar_path).expect("put tar").into(),
            };
            firmware_proof_archive_ingest(sp, art, "demo-fleet", true, &Ctx::new())
                .expect("ingest archive")
        };

        let (hw_a, soak_a, bench_a) = run_in(&store_a, &sa);
        let (hw_b, soak_b, bench_b) = run_in(&store_b, &sb);
        assert_eq!(hw_a.object, hw_b.object, "hardware_proof must reproduce");
        assert_eq!(soak_a.object, soak_b.object, "soak_summary must reproduce");
        assert_eq!(bench_a.object, bench_b.object, "bench_rows must reproduce");

        let hw_raw =
            std::fs::read_to_string(hw_a.object.path_in(&store_a).expect("hw")).expect("read hw");
        let soak_raw = std::fs::read_to_string(soak_a.object.path_in(&store_a).expect("soak"))
            .expect("read soak");
        let bench_raw = std::fs::read_to_string(bench_a.object.path_in(&store_a).expect("bench"))
            .expect("read bench");
        for txt in [&hw_raw, &soak_raw, &bench_raw] {
            assert!(!txt.contains("min_us"), "must strictly omit min_us: {txt}");
            assert!(!txt.contains("min_ms"), "must strictly omit min_ms: {txt}");
            assert!(
                !txt.contains("/var/synthetic-capture-must-not-leak"),
                "must never leak capture_dir/bundle_dir host paths: {txt}"
            );
            assert!(!txt.contains(&root.display().to_string()));
        }

        let hw_val: serde_json::Value = serde_json::from_str(&hw_raw).expect("parse hw");
        assert_eq!(hw_val["passed"], true);
        assert_eq!(hw_val["soak"]["board_count"], 2);
        assert_eq!(hw_val["bench_rows"].as_array().expect("rows").len(), 2);
        assert_eq!(hw_val["bench_rows"][0]["avg_us"], 20500);
        assert_eq!(hw_val["bench_rows"][0]["sram_headroom_kb"], 64);

        // 1) Corrupted ustar header checksum must fail closed.
        let mut bad_chk = tar_bytes.clone();
        bad_chk[10] ^= 0x01;
        let err = ingest_proof_archive_bytes(&bad_chk, "demo", true)
            .expect_err("bad ustar checksum must fail closed");
        assert!(err.contains("checksum mismatch"), "{err}");

        // 2) Symlink entry (`typeflag = b'2'`) must fail closed.
        let mut sym_tar = Vec::new();
        sym_tar.extend_from_slice(&build_raw_ustar_header("captures/evil.log", b'2', 0));
        sym_tar.resize(sym_tar.len() + 2 * TAR_BLOCK, 0);
        let err = ingest_proof_archive_bytes(&sym_tar, "demo", true)
            .expect_err("symlink in tar must fail closed");
        assert!(err.contains("symlink"), "{err}");

        // 3) Hardlink entry (`typeflag = b'1'`) must fail closed.
        let mut hl_tar = Vec::new();
        hl_tar.extend_from_slice(&build_raw_ustar_header("captures/hard.log", b'1', 0));
        hl_tar.resize(hl_tar.len() + 2 * TAR_BLOCK, 0);
        let err = ingest_proof_archive_bytes(&hl_tar, "demo", true)
            .expect_err("hardlink in tar must fail closed");
        assert!(err.contains("hardlink"), "{err}");

        // 4) Device node (`typeflag = b'3'`) must fail closed.
        let mut dev_tar = Vec::new();
        dev_tar.extend_from_slice(&build_raw_ustar_header("captures/dev0", b'3', 0));
        dev_tar.resize(dev_tar.len() + 2 * TAR_BLOCK, 0);
        let err = ingest_proof_archive_bytes(&dev_tar, "demo", true)
            .expect_err("char device in tar must fail closed");
        assert!(err.contains("special device/FIFO"), "{err}");

        // 5) Path traversal (`../escape.json`) must fail closed.
        let mut trav_tar = Vec::new();
        trav_tar.extend_from_slice(&build_raw_ustar_header("../escape.json", b'0', 4));
        let mut blk = [0u8; TAR_BLOCK];
        blk[..4].copy_from_slice(b"evil");
        trav_tar.extend_from_slice(&blk);
        trav_tar.resize(trav_tar.len() + 2 * TAR_BLOCK, 0);
        let err = ingest_proof_archive_bytes(&trav_tar, "demo", true)
            .expect_err("path traversal must fail closed");
        assert!(err.contains("traversal"), "{err}");

        // 6) Unindexed extra file must fail closed when strict_manifest=true.
        let mut extra = entries.clone();
        extra.insert("rogue.txt".into(), b"unexpected".to_vec());
        let extra_tar = build_ustar_archive(&extra).expect("extra tar");
        let err = ingest_proof_archive_bytes(&extra_tar, "demo", true)
            .expect_err("unindexed extra file must fail closed");
        assert!(err.contains("unindexed extra file"), "{err}");

        // 7) Single-bit tamper in embedded capture file must fail closed.
        let mut tampered = entries.clone();
        tampered.get_mut("captures/aa-01.jsonl").expect("cap")[0] ^= 0x01;
        let tam_tar = build_ustar_archive(&tampered).expect("tam tar");
        let err = ingest_proof_archive_bytes(&tam_tar, "demo", true)
            .expect_err("tampered capture must fail closed");
        assert!(err.contains("SHA-256 mismatch"), "{err}");

        // 8) Forged `pass: true` with non-zero total_resets must fail closed.
        let mut forged = entries;
        let mut sum_val: serde_json::Value =
            serde_json::from_slice(&forged["proof-summary.json"]).expect("sum");
        sum_val["total_resets"] = json!(1);
        forged.insert(
            "proof-summary.json".into(),
            serde_json::to_vec_pretty(&sum_val).expect("w sum"),
        );
        let forged_tar = build_ustar_archive(&forged).expect("forged tar");
        let err = ingest_proof_archive_bytes(&forged_tar, "demo", true)
            .expect_err("forged pass with non-zero resets must fail closed");
        assert!(err.contains("total_resets=1"), "{err}");
    }
}
