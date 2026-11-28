//! `gaia.firmware.partition-table` & `gaia.check.partition-table`: pure-Rust,
//! zero-external-tool, zero-unsafe MCU flash partition table generator and
//! fail-closed binary verifier (schemas `gaia.partition-table` v1 /
//! `gaia.partition-table-verify` v1).
//!
//! Generates standard 32-byte-record flash partition tables (`partitions.bin`,
//! `0xAA 0x50` per entry + `0xEB 0xEB` MD5 digest footer + `0xFF` padding to
//! exact 3,072 B / `0xC00`) directly from declarative JSON or CSV slot specs
//! (`nvs`, `otadata`, `ota_0`, `ota_1`, `web_ui`, etc.) for any flash size
//! (4 MiB, 16 MiB, 32 MiB, ...), with zero Python or external tooling.
//!
//! Fail-closed invariants enforced at both compile and verify time:
//! - 64 KiB (`0x10000`) alignment for all `app`/OTA partitions
//! - 4 KiB (`0x1000`) alignment for all `data` partitions and sizes
//! - Zero overlaps and exact fit inside `flash_size_bytes`
//! - Mandatory 8 KiB (`0x2000`) `data/ota` (`otadata`) whenever any OTA slot
//!   (`ota_0`..`ota_15`) is present
//! - Exact `0xEB 0xEB` MD5 digest and `0xFF` padding verification on `partitions.bin`
//! - Byte-for-byte canonical match of `partitions.json`, `partitions.csv`, and
//!   `partitions.md`

use crate::ota::crc32c;
use crate::partition_plan::{
    CompiledPartitionEntry, DEFAULT_PARTITION_TABLE_OFFSET, PARTITION_TABLE_BIN_BYTES,
    PartitionSpec, compile_partition_plan, parse_and_verify_partition_bin, parse_partition_specs,
    render_partition_csv,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAKE_NAME: &str = "gaia.firmware.partition-table";
const CHECK_NAME: &str = "gaia.check.partition-table";
const RECIPE_VERSION: u32 = 1;

const TABLE_DIR: &str = "partition-table";
const BIN_FILE: &str = "partitions.bin";
const CSV_FILE: &str = "partitions.csv";
const MANIFEST_FILE: &str = "partitions.json";
const SUMMARY_FILE: &str = "partitions.md";
const VERIFY_FILE: &str = "partition-table-verify.json";

/// Schema identifier of [`PartitionTableManifest`].
pub const PARTITION_TABLE_FORMAT: &str = "gaia.partition-table";
/// Schema version of [`PartitionTableManifest`].
pub const PARTITION_TABLE_VERSION: u32 = 1;

/// Schema identifier of [`PartitionTableVerifyReport`].
pub const PARTITION_TABLE_VERIFY_FORMAT: &str = "gaia.partition-table-verify";
/// Schema version of [`PartitionTableVerifyReport`].
pub const PARTITION_TABLE_VERIFY_VERSION: u32 = 1;

/// Deterministic compiled flash partition table manifest (`partitions.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionTableManifest {
    pub format: String,
    pub version: u32,
    pub profile: String,
    pub flash_size_bytes: u64,
    pub table_offset: u64,
    pub table_offset_hex: String,
    pub partition_count: usize,
    pub ota_slot_count: usize,
    pub has_otadata: bool,
    pub ab_ota_enabled: bool,
    pub used_bytes: u64,
    pub highest_end_offset: u64,
    pub tail_free_bytes: u64,
    pub unallocated_bytes: u64,
    pub used_pct_x10: u32,
    pub free_pct_x10: u32,
    pub bin_file: String,
    pub bin_size_bytes: u64,
    pub bin_sha256: String,
    pub bin_crc32c: String,
    pub table_md5: String,
    pub csv_file: String,
    pub csv_sha256: String,
    pub summary_file: String,
    pub partitions: Vec<CompiledPartitionEntry>,
}

/// Deterministic fail-closed verification report (`partition-table-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartitionTableVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub profile: String,
    pub md5_verified: bool,
    pub csv_verified: bool,
    pub summary_md_verified: bool,
    pub ab_ota_enabled: bool,
    pub has_otadata: bool,
    pub flash_size_bytes: u64,
    pub table_offset: u64,
    pub partition_count: usize,
    pub ota_slot_count: usize,
    pub used_bytes: u64,
    pub tail_free_bytes: u64,
    pub bin_sha256: String,
    pub bin_crc32c: String,
    pub table_md5: String,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn mkdir_0755(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("mkdir {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn pct_x10(part: u64, whole: u64) -> u32 {
    if whole == 0 {
        return 0;
    }
    u32::try_from((u128::from(part) * 1000 + u128::from(whole) / 2) / u128::from(whole))
        .unwrap_or(u32::MAX)
}

fn enforce_ota_invariants(
    ota_slot_count: usize,
    has_otadata: bool,
    require_ab_ota: bool,
) -> Result<(), String> {
    if ota_slot_count > 0 && !has_otadata {
        return Err(format!(
            "partition table defines {ota_slot_count} OTA app slot(s) without a mandatory 8 KiB `data/ota` (`otadata`) partition"
        ));
    }
    if require_ab_ota && (ota_slot_count < 2 || !has_otadata) {
        return Err(format!(
            "partition table requires A/B OTA (>=2 OTA slots + otadata), found ota_slot_count={ota_slot_count}, has_otadata={has_otadata}"
        ));
    }
    Ok(())
}

/// Renders a deterministic, host-path-free Markdown summary (`partitions.md`)
/// from a [`PartitionTableManifest`].
pub fn render_partition_table_markdown(manifest: &PartitionTableManifest) -> String {
    let mut out = String::with_capacity(1024 + manifest.partitions.len() * 120);
    let _ = writeln!(out, "# Flash Partition Table (`{}`)", manifest.profile);
    let _ = writeln!(
        out,
        "\n- **Flash Size:** {} B ({} KiB) | **Table Offset:** `{}` | **Binary Size:** {} B",
        manifest.flash_size_bytes,
        manifest.flash_size_bytes / 1024,
        manifest.table_offset_hex,
        manifest.bin_size_bytes
    );
    let _ = writeln!(
        out,
        "- **Allocated:** {} B ({}.{}%) | **Tail Free:** {} B | **Unallocated:** {} B ({}.{}%)",
        manifest.used_bytes,
        manifest.used_pct_x10 / 10,
        manifest.used_pct_x10 % 10,
        manifest.tail_free_bytes,
        manifest.unallocated_bytes,
        manifest.free_pct_x10 / 10,
        manifest.free_pct_x10 % 10
    );
    let _ = writeln!(
        out,
        "- **OTA:** {} slot(s) | **otadata:** `{}` | **A/B OTA:** `{}`",
        manifest.ota_slot_count,
        if manifest.has_otadata {
            "present"
        } else {
            "absent"
        },
        if manifest.ab_ota_enabled {
            "enabled"
        } else {
            "disabled"
        }
    );
    let _ = writeln!(
        out,
        "- **Digests (`{}`):** MD5 `{}` | SHA-256 `{}` | CRC-32C `{}`",
        manifest.bin_file, manifest.table_md5, manifest.bin_sha256, manifest.bin_crc32c
    );

    out.push_str("\n## Partition Layout\n\n");
    out.push_str("| Name | Type | SubType | Offset | End | Size (B) | Size (KiB) | Flags |\n");
    out.push_str("| --- | --- | --- | --- | --- | ---: | ---: | --- |\n");
    for p in &manifest.partitions {
        let flags = if p.flag_names.is_empty() {
            "-".to_string()
        } else {
            p.flag_names.join(",")
        };
        let _ = writeln!(
            out,
            "| `{}` | `{}` | `{}` | `{}` | `{:#x}` | {} | {} | `{flags}` |",
            p.name,
            p.kind,
            p.subtype,
            p.offset_hex,
            p.end_offset,
            p.size_bytes,
            p.size_bytes / 1024
        );
    }
    out
}

/// Compiles declarative [`PartitionSpec`] entries into a validated
/// [`PartitionTableManifest`], exact 3,072-byte `partitions.bin` (with
/// `0xAA 0x50` records, `0xEB 0xEB` MD5 digest footer, and `0xFF` padding),
/// canonical `partitions.csv`, and deterministic `partitions.md`.
pub fn compile_partition_table(
    profile: &str,
    specs: &[PartitionSpec],
    flash_size_bytes: u64,
    table_offset: u64,
) -> Result<(PartitionTableManifest, Vec<u8>, String, String), String> {
    let clean_profile = profile.trim();
    if clean_profile.is_empty() {
        return Err("`profile` must not be empty".into());
    }

    let (plan, bin, csv) = compile_partition_plan(specs, flash_size_bytes, table_offset)?;
    enforce_ota_invariants(plan.ota_slot_count, plan.has_otadata, false)?;

    let ab_ota_enabled = plan.ota_slot_count >= 2 && plan.has_otadata;
    let used_pct_x10 = pct_x10(plan.used_bytes, plan.flash_size_bytes);
    let free_pct_x10 = pct_x10(plan.unallocated_bytes, plan.flash_size_bytes);

    let manifest = PartitionTableManifest {
        format: PARTITION_TABLE_FORMAT.into(),
        version: PARTITION_TABLE_VERSION,
        profile: clean_profile.to_string(),
        flash_size_bytes: plan.flash_size_bytes,
        table_offset: plan.table_offset,
        table_offset_hex: plan.table_offset_hex,
        partition_count: plan.partition_count,
        ota_slot_count: plan.ota_slot_count,
        has_otadata: plan.has_otadata,
        ab_ota_enabled,
        used_bytes: plan.used_bytes,
        highest_end_offset: plan.highest_end_offset,
        tail_free_bytes: plan.tail_free_bytes,
        unallocated_bytes: plan.unallocated_bytes,
        used_pct_x10,
        free_pct_x10,
        bin_file: BIN_FILE.into(),
        bin_size_bytes: bin.len() as u64,
        bin_sha256: plan.bin_sha256,
        bin_crc32c: plan.bin_crc32c,
        table_md5: plan.table_md5,
        csv_file: CSV_FILE.into(),
        csv_sha256: plan.csv_sha256,
        summary_file: SUMMARY_FILE.into(),
        partitions: plan.partitions,
    };
    let summary_md = render_partition_table_markdown(&manifest);
    Ok((manifest, bin, csv, summary_md))
}

/// Fail-closed verifier for a raw 3,072-byte `partitions.bin` slice, enforcing
/// alignment, overlap, flash-fit, MD5 digest, `0xFF` padding, and mandatory
/// `otadata` invariants.
pub fn verify_partition_table_bin(
    bin: &[u8],
    flash_size_bytes: u64,
    table_offset: u64,
    require_ab_ota: bool,
) -> Result<(Vec<CompiledPartitionEntry>, String), String> {
    let table_offset = if table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        table_offset
    };
    let (entries, md5_hex) = parse_and_verify_partition_bin(bin, flash_size_bytes, table_offset)?;
    let ota_slot_count = entries
        .iter()
        .filter(|e| e.kind_id == 0x00 && (0x10..=0x1F).contains(&e.subtype_id))
        .count();
    let has_otadata = entries
        .iter()
        .any(|e| e.kind_id == 0x01 && e.subtype_id == 0x00);
    enforce_ota_invariants(ota_slot_count, has_otadata, require_ab_ota)?;
    Ok((entries, md5_hex))
}

/// Fail-closed offline verifier for a produced `partition-table/` directory.
pub fn verify_partition_table_dir(
    table_dir: &Path,
    expected_flash_size_bytes: u64,
    require_ab_ota: bool,
) -> Result<PartitionTableVerifyReport, String> {
    if !table_dir.is_dir() {
        return Err("partition-table root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(table_dir)
        .map_err(|e| format!("reading partition-table directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating partition-table directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in partition-table tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in partition-table tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in partition-table tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [BIN_FILE, CSV_FILE, MANIFEST_FILE, SUMMARY_FILE]
        .into_iter()
        .map(String::from)
        .collect();
    if found != allowed {
        return Err(format!(
            "partition-table tree must contain exact files {:?}, found {:?}",
            allowed, found
        ));
    }

    let man_bytes = std::fs::read(table_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: PartitionTableManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != PARTITION_TABLE_FORMAT || manifest.version != PARTITION_TABLE_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{PARTITION_TABLE_FORMAT}` version {PARTITION_TABLE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.bin_file != BIN_FILE
        || manifest.csv_file != CSV_FILE
        || manifest.summary_file != SUMMARY_FILE
    {
        return Err(format!(
            "`{MANIFEST_FILE}` references unexpected filenames (`{}`, `{}`, `{}`)",
            manifest.bin_file, manifest.csv_file, manifest.summary_file
        ));
    }
    if expected_flash_size_bytes > 0 && manifest.flash_size_bytes != expected_flash_size_bytes {
        return Err(format!(
            "`{MANIFEST_FILE}` flash_size_bytes={} does not match expected {expected_flash_size_bytes}",
            manifest.flash_size_bytes
        ));
    }

    let bin = std::fs::read(table_dir.join(BIN_FILE))
        .map_err(|e| format!("reading `{BIN_FILE}`: {e}"))?;
    if bin.len() != PARTITION_TABLE_BIN_BYTES || bin.len() as u64 != manifest.bin_size_bytes {
        return Err(format!(
            "`{BIN_FILE}` size {} B does not match expected {PARTITION_TABLE_BIN_BYTES} B",
            bin.len()
        ));
    }

    // Parse & fail-closed verify raw binary + MD5 + 0xFF padding + OTA invariants.
    let (bin_entries, bin_md5) = verify_partition_table_bin(
        &bin,
        manifest.flash_size_bytes,
        manifest.table_offset,
        require_ab_ota,
    )?;

    let got_sha = Digest::of_bytes(&bin).hex();
    if got_sha != manifest.bin_sha256 {
        return Err(format!(
            "`{BIN_FILE}` SHA-256 mismatch (expected {}, got {got_sha})",
            manifest.bin_sha256
        ));
    }
    let got_crc = fmt_crc32c(crc32c(&bin));
    if got_crc != manifest.bin_crc32c {
        return Err(format!(
            "`{BIN_FILE}` CRC-32C mismatch (expected {}, got {got_crc})",
            manifest.bin_crc32c
        ));
    }
    if bin_md5 != manifest.table_md5 {
        return Err(format!(
            "`{BIN_FILE}` MD5 mismatch against `{MANIFEST_FILE}` (manifest {}, binary {bin_md5})",
            manifest.table_md5
        ));
    }
    if bin_entries != manifest.partitions {
        return Err(format!(
            "`{BIN_FILE}` decoded partitions do not match `{MANIFEST_FILE}`"
        ));
    }

    // Recompile from decoded specs and assert exact manifest/CSV/Markdown identity.
    let specs: Vec<PartitionSpec> = bin_entries
        .iter()
        .map(|e| PartitionSpec {
            name: e.name.clone(),
            kind: e.kind_id,
            subtype: e.subtype_id,
            offset: Some(e.offset),
            size: e.size_bytes,
            flags: e.flags,
        })
        .collect();
    let (expected_manifest, expected_bin, expected_csv, expected_md) = compile_partition_table(
        &manifest.profile,
        &specs,
        manifest.flash_size_bytes,
        manifest.table_offset,
    )?;
    if bin != expected_bin {
        return Err(format!(
            "`{BIN_FILE}` does not match canonical re-encoded binary"
        ));
    }
    if manifest != expected_manifest {
        return Err(format!(
            "`{MANIFEST_FILE}` metadata does not match canonical recomputed partition table"
        ));
    }

    let disk_csv = std::fs::read_to_string(table_dir.join(CSV_FILE))
        .map_err(|e| format!("reading `{CSV_FILE}`: {e}"))?;
    if disk_csv != expected_csv {
        return Err(format!(
            "`{CSV_FILE}` does not match canonical CSV for `{BIN_FILE}`"
        ));
    }
    let expected_csv_check = render_partition_csv(&bin_entries);
    if disk_csv != expected_csv_check {
        return Err(format!("`{CSV_FILE}` canonical check failed"));
    }

    let disk_md = std::fs::read_to_string(table_dir.join(SUMMARY_FILE))
        .map_err(|e| format!("reading `{SUMMARY_FILE}`: {e}"))?;
    if disk_md != expected_md {
        return Err(format!(
            "`{SUMMARY_FILE}` does not match canonical Markdown summary for `{MANIFEST_FILE}`"
        ));
    }

    Ok(PartitionTableVerifyReport {
        format: PARTITION_TABLE_VERIFY_FORMAT.into(),
        version: PARTITION_TABLE_VERIFY_VERSION,
        verified: true,
        profile: manifest.profile,
        md5_verified: true,
        csv_verified: true,
        summary_md_verified: true,
        ab_ota_enabled: manifest.ab_ota_enabled,
        has_otadata: manifest.has_otadata,
        flash_size_bytes: manifest.flash_size_bytes,
        table_offset: manifest.table_offset,
        partition_count: manifest.partition_count,
        ota_slot_count: manifest.ota_slot_count,
        used_bytes: manifest.used_bytes,
        tail_free_bytes: manifest.tail_free_bytes,
        bin_sha256: manifest.bin_sha256,
        bin_crc32c: manifest.bin_crc32c,
        table_md5: manifest.table_md5,
    })
}

/// Pure-Rust zero-external-tool MCU flash partition table generator emitting
/// `partition-table/` `Tree` (`partitions.bin`, `partitions.csv`,
/// `partitions.json`, `partitions.md`) plus standalone `bin`, `manifest`, and
/// `summary` `Artifact`s.
#[node(
    id = "gaia.firmware.partition-table",
    inputs(store, profile, spec, flash_size_bytes, table_offset),
    outputs(bundle, bin, manifest, summary)
)]
pub fn firmware_partition_table(
    store: &str,
    profile: &str,
    spec: &str,
    flash_size_bytes: u64,
    table_offset: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let clean_profile = profile.trim();
    if clean_profile.is_empty() {
        return Err(fail("`profile` must not be empty".into()));
    }
    let resolved_offset = if table_offset == 0 {
        DEFAULT_PARTITION_TABLE_OFFSET
    } else {
        table_offset
    };

    let key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("profile", clean_profile)
        .config("spec", spec)
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .config("table_offset", resolved_offset.to_string())
        .finish();

    let made = Step::new(&store, cx, MAKE_NAME, key).look_up_or_make(
        &[
            ("bundle", Path::new(TABLE_DIR)),
            ("bin", Path::new(BIN_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let specs = parse_partition_specs(spec).map_err(fail)?;
            let (manifest, bin, csv, summary_md) =
                compile_partition_table(clean_profile, &specs, flash_size_bytes, resolved_offset)
                    .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(TABLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&root.join(CSV_FILE), csv.as_bytes()).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)?;

            write_file_0644(&work.dir().join(BIN_FILE), &bin).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), summary_md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["bundle"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["bin"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed offline verifier node for a `gaia.firmware.partition-table`
/// `Tree`, verifying exact 3,072-byte `partitions.bin`, `0xAA 0x50` entries,
/// `0xEB 0xEB` MD5 digest, `0xFF` padding, 64 KiB app/OTA & 4 KiB data
/// alignments, zero overlaps, flash-size fit, mandatory `otadata` for OTA
/// slots, and canonical `partitions.json` / `partitions.csv` / `partitions.md`.
#[node(
    id = "gaia.check.partition-table",
    inputs(store, bundle, expected_flash_size_bytes, require_ab_ota),
    outputs(report)
)]
pub fn check_partition_table(
    store: &str,
    bundle: Tree,
    expected_flash_size_bytes: u64,
    require_ab_ota: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config(
            "expected_flash_size_bytes",
            expected_flash_size_bytes.to_string(),
        )
        .config("require_ab_ota", require_ab_ota.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report = verify_partition_table_dir(
                &store.path(&bun_obj),
                expected_flash_size_bytes,
                require_ab_ota,
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            write_file_0644(&work.dir().join(VERIFY_FILE), &json).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("report"),
        object: made.outputs["report"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_and_verifies_4m_16m_32m_profiles_reproduces_and_fails_closed() {
        let work = tempfile::tempdir().expect("tempdir");
        let sa_path = work.path().join("store-a");
        let sb_path = work.path().join("store-b");
        let store_a = Store::open(&sa_path).expect("store a");
        let _store_b = Store::open(&sb_path).expect("store b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let profiles: &[(&str, u64, &str)] = &[
            (
                "flash-4m-core",
                4 * 1024 * 1024,
                r#"[
                  {"name":"nvs",     "type":"data", "subtype":"nvs",    "offset":"0x9000", "size":"24K"},
                  {"name":"otadata", "type":"data", "subtype":"ota",    "size":"8K"},
                  {"name":"ota_0",   "type":"app",  "subtype":"ota_0",  "size":"1536K"},
                  {"name":"ota_1",   "type":"app",  "subtype":"ota_1",  "size":"1536K"},
                  {"name":"web_ui",  "type":"data", "subtype":"0x40",   "size":"768K", "flags":["readonly"]}
                ]"#,
            ),
            (
                "flash-16m-full",
                16 * 1024 * 1024,
                r#"[
                  {"name":"nvs",     "type":"data", "subtype":"nvs",    "offset":"0x9000", "size":"24K"},
                  {"name":"otadata", "type":"data", "subtype":"ota",    "size":"8K"},
                  {"name":"ota_0",   "type":"app",  "subtype":"ota_0",  "size":"4M"},
                  {"name":"ota_1",   "type":"app",  "subtype":"ota_1",  "size":"4M"},
                  {"name":"web_ui",  "type":"data", "subtype":"0x40",   "size":"2M", "flags":["readonly"]}
                ]"#,
            ),
            (
                "flash-32m-full",
                32 * 1024 * 1024,
                r#"[
                  {"name":"nvs",     "type":"data", "subtype":"nvs",    "offset":"0x9000", "size":"64K"},
                  {"name":"otadata", "type":"data", "subtype":"ota",    "size":"8K"},
                  {"name":"ota_0",   "type":"app",  "subtype":"ota_0",  "size":"8M"},
                  {"name":"ota_1",   "type":"app",  "subtype":"ota_1",  "size":"8M"},
                  {"name":"web_ui",  "type":"data", "subtype":"0x40",   "size":"4M", "flags":["readonly"]}
                ]"#,
            ),
        ];

        let mut sample_bundle_dir = None;

        for &(profile, flash_sz, spec) in profiles {
            let (ba, bina, mana, mda) =
                firmware_partition_table(&sa, profile, spec, flash_sz, 0, &Ctx::new())
                    .expect("gen a");
            let (bb, binb, manb, mdb) =
                firmware_partition_table(&sb, profile, spec, flash_sz, 0, &Ctx::new())
                    .expect("gen b");
            assert_eq!(ba.object, bb.object, "{profile} bundle repro");
            assert_eq!(bina.object, binb.object, "{profile} bin repro");
            assert_eq!(mana.object, manb.object, "{profile} manifest repro");
            assert_eq!(mda.object, mdb.object, "{profile} md repro");

            let va = check_partition_table(&sa, ba.clone(), flash_sz, true, &Ctx::new())
                .expect("verify a");
            let vb = check_partition_table(&sb, bb.clone(), flash_sz, true, &Ctx::new())
                .expect("verify b");
            assert_eq!(va.object, vb.object, "{profile} verify repro");

            let raw_bin =
                std::fs::read(bina.object.path_in(&store_a).expect("bin path")).expect("read bin");
            assert_eq!(raw_bin.len(), PARTITION_TABLE_BIN_BYTES);
            assert_eq!(&raw_bin[0..2], &[0xAA, 0x50]);
            // 5 entries -> MD5 record at 5 * 32 = 160
            assert_eq!(&raw_bin[160..162], &[0xEB, 0xEB]);
            assert!(raw_bin[192..].iter().all(|&b| b == 0xFF));

            let man: PartitionTableManifest = serde_json::from_slice(
                &std::fs::read(mana.object.path_in(&store_a).expect("man path")).expect("read man"),
            )
            .expect("parse man");
            assert_eq!(man.format, PARTITION_TABLE_FORMAT);
            assert_eq!(man.profile, profile);
            assert_eq!(man.flash_size_bytes, flash_sz);
            assert_eq!(man.partition_count, 5);
            assert_eq!(man.ota_slot_count, 2);
            assert!(man.has_otadata);
            assert!(man.ab_ota_enabled);
            // Verify app/OTA slots are 64 KiB aligned and data slots are 4 KiB aligned.
            for p in &man.partitions {
                assert_eq!(p.offset % 0x1000, 0);
                if p.kind_id == 0x00 {
                    assert_eq!(
                        p.offset % 0x10000,
                        0,
                        "app `{}` must be 64 KiB aligned",
                        p.name
                    );
                }
            }

            let ver: PartitionTableVerifyReport = serde_json::from_slice(
                &std::fs::read(va.object.path_in(&store_a).expect("ver path")).expect("read ver"),
            )
            .expect("parse ver");
            assert_eq!(ver.format, PARTITION_TABLE_VERIFY_FORMAT);
            assert!(ver.verified);
            assert!(ver.md5_verified);
            assert!(ver.csv_verified);
            assert!(ver.summary_md_verified);
            assert!(ver.ab_ota_enabled);

            if sample_bundle_dir.is_none() {
                sample_bundle_dir = Some(ba.object.path_in(&store_a).expect("bun dir"));
            }
        }

        // Fail-closed 1: A/B OTA slots without mandatory `otadata` MUST fail.
        let missing_otadata = r#"[
          {"name":"nvs",   "type":"data", "subtype":"nvs",   "offset":"0x9000", "size":"24K"},
          {"name":"ota_0", "type":"app",  "subtype":"ota_0", "size":"1536K"},
          {"name":"ota_1", "type":"app",  "subtype":"ota_1", "size":"1536K"}
        ]"#;
        let specs_no_ota = parse_partition_specs(missing_otadata).expect("parse");
        let err_ota = compile_partition_table("no-otadata", &specs_no_ota, 4 * 1024 * 1024, 0)
            .expect_err("missing otadata must fail closed");
        assert!(
            err_ota.contains("mandatory 8 KiB `data/ota` (`otadata`)"),
            "{err_ota}"
        );

        // Fail-closed 2: misaligned app partition (< 64 KiB alignment) MUST fail.
        let bad_align = r#"[
          {"name":"nvs",     "type":"data", "subtype":"nvs",   "offset":"0x9000",  "size":"24K"},
          {"name":"otadata", "type":"data", "subtype":"ota",   "offset":"0xf000",  "size":"8K"},
          {"name":"ota_0",   "type":"app",  "subtype":"ota_0", "offset":"0x11000", "size":"1M"}
        ]"#;
        let specs_align = parse_partition_specs(bad_align).expect("parse");
        let err_align = compile_partition_table("bad-align", &specs_align, 4 * 1024 * 1024, 0)
            .expect_err("misaligned app must fail");
        assert!(err_align.contains("64 KiB"), "{err_align}");

        // Fail-closed 3: overlapping partitions MUST fail.
        let bad_overlap = r#"[
          {"name":"nvs",     "type":"data", "subtype":"nvs",   "offset":"0x9000",  "size":"24K"},
          {"name":"otadata", "type":"data", "subtype":"ota",   "offset":"0xe000",  "size":"8K"}
        ]"#;
        let specs_ov = parse_partition_specs(bad_overlap).expect("parse");
        let err_ov = compile_partition_table("bad-ov", &specs_ov, 4 * 1024 * 1024, 0)
            .expect_err("overlap must fail");
        assert!(err_ov.contains("overlaps"), "{err_ov}");

        // Fail-closed 4: exceeding flash_size_bytes MUST fail.
        let bad_fit = r#"[
          {"name":"nvs",     "type":"data", "subtype":"nvs",   "offset":"0x9000", "size":"24K"},
          {"name":"otadata", "type":"data", "subtype":"ota",   "size":"8K"},
          {"name":"ota_0",   "type":"app",  "subtype":"ota_0", "size":"2M"},
          {"name":"ota_1",   "type":"app",  "subtype":"ota_1", "size":"2M"}
        ]"#;
        let specs_fit = parse_partition_specs(bad_fit).expect("parse");
        let err_fit = compile_partition_table("bad-fit", &specs_fit, 4 * 1024 * 1024, 0)
            .expect_err("overflow must fail");
        assert!(err_fit.contains("exceeds flash_size_bytes"), "{err_fit}");

        // Fail-closed 5: flipping a single bit in `partitions.bin` fails MD5 verification!
        let src_dir = sample_bundle_dir.expect("sample bundle");
        let tam_dir = work.path().join("tampered-bin");
        std::fs::create_dir_all(&tam_dir).expect("mkdir tam");
        for f in [BIN_FILE, CSV_FILE, MANIFEST_FILE, SUMMARY_FILE] {
            gaia_store::copy_file(src_dir.join(f), tam_dir.join(f)).expect("cp");
        }
        let mut raw = std::fs::read(tam_dir.join(BIN_FILE)).expect("read bin");
        raw[12] ^= 0x01; // flip 1 bit inside first partition label
        std::fs::write(tam_dir.join(BIN_FILE), raw).expect("w tampered bin");
        let err_tam = verify_partition_table_dir(&tam_dir, 4 * 1024 * 1024, true)
            .expect_err("flipped bit in partitions.bin must fail");
        assert!(err_tam.contains("MD5 mismatch"), "{err_tam}");
    }
}
