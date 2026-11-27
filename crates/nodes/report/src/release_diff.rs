//! `gaia.report.release-diff`: pure-Rust, zero-unsafe release-to-release diff
//! comparing two produced `gaia.report.firmware-release` trees (`baseline` vs
//! `current`).
//!
//! Compares:
//! - `SHA256SUMS`: added, removed, changed, and unchanged release tree files
//! - `fleet-manifest.json` (`gaia.firmware-bundle` v1): added, removed,
//!   changed, and unchanged boards plus per-board and fleet-total flash, RAM,
//!   image, and ELF byte deltas
//! - optional `sbom.json` (`gaia.cargo-sbom` v1): embedded SemVer 2.0.0
//!   dependency diff (`added`, `removed`, `upgraded`, `downgraded`,
//!   `source_changed`, `unchanged_count`)
//!
//! Emits deterministic, cross-store reproducible `release-diff.json`
//! (`gaia.release-diff` v1) and PR/release-notes Markdown `release-diff.md`
//! with zero host paths and zero timestamps.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::fleet_diff::{FleetSizeDiff, diff_bundles};
use crate::release_verify::parse_sha256sums;
use crate::sbom::{CargoSbom, SBOM_FORMAT, SBOM_VERSION};
use crate::sbom_diff::{CargoSbomDiff, diff_sboms};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.release-diff";
const RECIPE_VERSION: u32 = 2;
const DIFF_FILE: &str = "release-diff.json";
const SUMMARY_FILE: &str = "release-diff.md";

/// Schema identifier of [`ReleaseDiffReport`].
pub const RELEASE_DIFF_FORMAT: &str = "gaia.release-diff";
/// Schema version of [`ReleaseDiffReport`].
pub const RELEASE_DIFF_VERSION: u32 = 1;

/// One file present in both release trees whose SHA-256 digest changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseFileChange {
    pub path: String,
    pub baseline_sha256: String,
    pub current_sha256: String,
}

/// Presence transition of optional `sbom.json` across two release trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SbomPresenceChange {
    Compared,
    Added,
    Removed,
    Absent,
}

impl SbomPresenceChange {
    /// Lowercase label matching JSON serialization and Markdown output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compared => "compared",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Absent => "absent",
        }
    }
}

/// Per-crate `.text`/`.rodata`/`.data`/`.bss`/`flash`/`ram` delta when both
/// release trees carry `section-map.json` (`gaia.section-map` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionMapCrateDelta {
    pub name: String,
    pub text_delta: i64,
    pub rodata_delta: i64,
    pub data_delta: i64,
    pub bss_delta: i64,
    pub flash_delta: i64,
    pub ram_delta: i64,
    pub current_flash_bytes: u64,
    pub current_ram_bytes: u64,
}

/// Deterministic firmware release diff report (`release-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseDiffReport {
    pub format: String,
    pub version: u32,
    pub baseline_sha256sums_sha256: String,
    pub current_sha256sums_sha256: String,
    pub files_added: Vec<String>,
    pub files_removed: Vec<String>,
    pub files_changed: Vec<ReleaseFileChange>,
    pub files_unchanged_count: usize,
    pub fleet: FleetSizeDiff,
    pub sbom_status: SbomPresenceChange,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sbom: Option<CargoSbomDiff>,
    #[serde(default = "default_absent")]
    pub section_map_status: SbomPresenceChange,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub section_map_crates: Vec<SectionMapCrateDelta>,
}

fn default_absent() -> SbomPresenceChange {
    SbomPresenceChange::Absent
}

#[derive(Debug, Deserialize)]
struct RawSectionMapCrate {
    name: String,
    text_bytes: u64,
    rodata_bytes: u64,
    data_bytes: u64,
    bss_bytes: u64,
    flash_bytes: u64,
    ram_bytes: u64,
}

#[derive(Debug, Deserialize)]
struct RawSectionMap {
    format: String,
    version: u32,
    crates: Vec<RawSectionMapCrate>,
}

fn read_optional_section_map(root: &Path, label: &str) -> Result<Option<RawSectionMap>, String> {
    let path = root.join("section-map.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        std::fs::read(&path).map_err(|e| format!("reading `{label}` section-map.json: {e}"))?;
    let parsed: RawSectionMap = serde_json::from_slice(&raw)
        .map_err(|e| format!("parsing `{label}` section-map.json: {e}"))?;
    if parsed.format != "gaia.section-map" || parsed.version != 1 {
        return Err(format!(
            "`{label}` section-map.json has format `{}` version {}, expected `gaia.section-map` version 1",
            parsed.format, parsed.version
        ));
    }
    Ok(Some(parsed))
}

fn signed_delta(a: u64, b: u64) -> i64 {
    let d = i128::from(b) - i128::from(a);
    i64::try_from(d).unwrap_or(if d < 0 { i64::MIN } else { i64::MAX })
}

fn diff_section_maps(base: &RawSectionMap, cur: &RawSectionMap) -> Vec<SectionMapCrateDelta> {
    let mut map: std::collections::BTreeMap<String, ([u64; 6], [u64; 6])> =
        std::collections::BTreeMap::new();
    for c in &base.crates {
        let e = map.entry(c.name.clone()).or_insert(([0; 6], [0; 6]));
        e.0[0] = e.0[0].saturating_add(c.text_bytes);
        e.0[1] = e.0[1].saturating_add(c.rodata_bytes);
        e.0[2] = e.0[2].saturating_add(c.data_bytes);
        e.0[3] = e.0[3].saturating_add(c.bss_bytes);
        e.0[4] = e.0[4].saturating_add(c.flash_bytes);
        e.0[5] = e.0[5].saturating_add(c.ram_bytes);
    }
    for c in &cur.crates {
        let e = map.entry(c.name.clone()).or_insert(([0; 6], [0; 6]));
        e.1[0] = e.1[0].saturating_add(c.text_bytes);
        e.1[1] = e.1[1].saturating_add(c.rodata_bytes);
        e.1[2] = e.1[2].saturating_add(c.data_bytes);
        e.1[3] = e.1[3].saturating_add(c.bss_bytes);
        e.1[4] = e.1[4].saturating_add(c.flash_bytes);
        e.1[5] = e.1[5].saturating_add(c.ram_bytes);
    }
    let mut deltas: Vec<SectionMapCrateDelta> = map
        .into_iter()
        .map(|(name, (b, c))| SectionMapCrateDelta {
            name,
            text_delta: signed_delta(b[0], c[0]),
            rodata_delta: signed_delta(b[1], c[1]),
            data_delta: signed_delta(b[2], c[2]),
            bss_delta: signed_delta(b[3], c[3]),
            flash_delta: signed_delta(b[4], c[4]),
            ram_delta: signed_delta(b[5], c[5]),
            current_flash_bytes: c[4],
            current_ram_bytes: c[5],
        })
        .filter(|d| {
            d.text_delta != 0
                || d.rodata_delta != 0
                || d.data_delta != 0
                || d.bss_delta != 0
                || d.flash_delta != 0
                || d.ram_delta != 0
        })
        .collect();
    deltas.sort_by(|a, b| {
        b.flash_delta
            .unsigned_abs()
            .cmp(&a.flash_delta.unsigned_abs())
            .then_with(|| b.ram_delta.unsigned_abs().cmp(&a.ram_delta.unsigned_abs()))
            .then_with(|| a.name.cmp(&b.name))
    });
    deltas
}

fn read_release_bundle(root: &Path, label: &str) -> Result<(FirmwareBundle, String), String> {
    let path = root.join("fleet-manifest.json");
    let raw =
        std::fs::read(&path).map_err(|e| format!("reading `{label}` fleet-manifest.json: {e}"))?;
    let sha = file_digest(&path)
        .map_err(|e| format!("digesting `{label}` fleet-manifest.json: {e}"))?
        .hex();
    let parsed: FirmwareBundle = serde_json::from_slice(&raw)
        .map_err(|e| format!("parsing `{label}` fleet-manifest.json: {e}"))?;
    if parsed.format != BUNDLE_FORMAT || parsed.version != BUNDLE_VERSION {
        return Err(format!(
            "`{label}` fleet-manifest.json has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed.format, parsed.version
        ));
    }
    Ok((parsed, sha))
}

fn read_optional_sbom(root: &Path, label: &str) -> Result<Option<(CargoSbom, String)>, String> {
    let path = root.join("sbom.json");
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read(&path).map_err(|e| format!("reading `{label}` sbom.json: {e}"))?;
    let sha = file_digest(&path)
        .map_err(|e| format!("digesting `{label}` sbom.json: {e}"))?
        .hex();
    let parsed: CargoSbom =
        serde_json::from_slice(&raw).map_err(|e| format!("parsing `{label}` sbom.json: {e}"))?;
    if parsed.format != SBOM_FORMAT || parsed.version != SBOM_VERSION {
        return Err(format!(
            "`{label}` sbom.json has format `{}` version {}, expected `{SBOM_FORMAT}` version {SBOM_VERSION}",
            parsed.format, parsed.version
        ));
    }
    Ok(Some((parsed, sha)))
}

/// Compares two produced `release/` directories on disk (`baseline` vs
/// `current`) into a deterministic [`ReleaseDiffReport`].
pub fn diff_release_dirs(baseline: &Path, current: &Path) -> Result<ReleaseDiffReport, String> {
    if !baseline.is_dir() {
        return Err("`baseline` release root is not a directory".into());
    }
    if !current.is_dir() {
        return Err("`current` release root is not a directory".into());
    }

    let base_sums_path = baseline.join("SHA256SUMS");
    let cur_sums_path = current.join("SHA256SUMS");
    let base_sums_text = std::fs::read_to_string(&base_sums_path)
        .map_err(|e| format!("reading `baseline` SHA256SUMS: {e}"))?;
    let cur_sums_text = std::fs::read_to_string(&cur_sums_path)
        .map_err(|e| format!("reading `current` SHA256SUMS: {e}"))?;
    let base_sums_sha = file_digest(&base_sums_path)
        .map_err(|e| format!("digesting `baseline` SHA256SUMS: {e}"))?
        .hex();
    let cur_sums_sha = file_digest(&cur_sums_path)
        .map_err(|e| format!("digesting `current` SHA256SUMS: {e}"))?
        .hex();

    let base_files = parse_sha256sums(&base_sums_text)?;
    let cur_files = parse_sha256sums(&cur_sums_text)?;

    let mut all_paths: BTreeSet<&str> = BTreeSet::new();
    all_paths.extend(base_files.keys().map(String::as_str));
    all_paths.extend(cur_files.keys().map(String::as_str));

    let mut files_added = Vec::new();
    let mut files_removed = Vec::new();
    let mut files_changed = Vec::new();
    let mut files_unchanged_count = 0usize;

    for path in all_paths {
        match (base_files.get(path), cur_files.get(path)) {
            (None, Some(_)) => files_added.push(path.to_string()),
            (Some(_), None) => files_removed.push(path.to_string()),
            (Some(b_sha), Some(c_sha)) if b_sha == c_sha => files_unchanged_count += 1,
            (Some(b_sha), Some(c_sha)) => files_changed.push(ReleaseFileChange {
                path: path.to_string(),
                baseline_sha256: b_sha.clone(),
                current_sha256: c_sha.clone(),
            }),
            (None, None) => {}
        }
    }

    let (base_bundle, base_bundle_sha) = read_release_bundle(baseline, "baseline")?;
    let (cur_bundle, cur_bundle_sha) = read_release_bundle(current, "current")?;
    let fleet = diff_bundles(&base_bundle, &base_bundle_sha, &cur_bundle, &cur_bundle_sha);

    let base_sbom = read_optional_sbom(baseline, "baseline")?;
    let cur_sbom = read_optional_sbom(current, "current")?;
    let (sbom_status, sbom) = match (base_sbom, cur_sbom) {
        (Some((bs, bsha)), Some((cs, csha))) => (
            SbomPresenceChange::Compared,
            Some(diff_sboms(&bs, &bsha, &cs, &csha)),
        ),
        (None, Some(_)) => (SbomPresenceChange::Added, None),
        (Some(_), None) => (SbomPresenceChange::Removed, None),
        (None, None) => (SbomPresenceChange::Absent, None),
    };

    let base_smap = read_optional_section_map(baseline, "baseline")?;
    let cur_smap = read_optional_section_map(current, "current")?;
    let (section_map_status, section_map_crates) = match (base_smap, cur_smap) {
        (Some(bs), Some(cs)) => (SbomPresenceChange::Compared, diff_section_maps(&bs, &cs)),
        (None, Some(_)) => (SbomPresenceChange::Added, Vec::new()),
        (Some(_), None) => (SbomPresenceChange::Removed, Vec::new()),
        (None, None) => (SbomPresenceChange::Absent, Vec::new()),
    };

    Ok(ReleaseDiffReport {
        format: RELEASE_DIFF_FORMAT.into(),
        version: RELEASE_DIFF_VERSION,
        baseline_sha256sums_sha256: base_sums_sha,
        current_sha256sums_sha256: cur_sums_sha,
        files_added,
        files_removed,
        files_changed,
        files_unchanged_count,
        fleet,
        sbom_status,
        sbom,
        section_map_status,
        section_map_crates,
    })
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn fmt_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

/// Renders a [`ReleaseDiffReport`] as deterministic PR / release-notes Markdown.
pub fn render_release_diff_markdown(diff: &ReleaseDiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Firmware Release Diff: {}\n",
        diff.fleet.current_product
    );
    let _ = writeln!(
        out,
        "- Baseline `SHA256SUMS`: `{}`",
        short_sha(&diff.baseline_sha256sums_sha256)
    );
    let _ = writeln!(
        out,
        "- Current `SHA256SUMS`: `{}`",
        short_sha(&diff.current_sha256sums_sha256)
    );
    let _ = writeln!(
        out,
        "- Boards: {} added, {} removed, {} changed, {} unchanged",
        diff.fleet.added.len(),
        diff.fleet.removed.len(),
        diff.fleet.changed.len(),
        diff.fleet.unchanged.len()
    );
    let _ = writeln!(
        out,
        "- Release files: {} added, {} removed, {} changed, {} unchanged",
        diff.files_added.len(),
        diff.files_removed.len(),
        diff.files_changed.len(),
        diff.files_unchanged_count
    );
    let _ = writeln!(out, "- SBOM: {}\n", diff.sbom_status.as_str());

    out.push_str("## Board & Image Deltas\n\n");
    out.push_str(
        "| Image | Status | Flash (B) | Flash Delta | RAM (B) | RAM Delta | Image (B) | Image Delta |\n",
    );
    out.push_str("|---|---|---:|---:|---:|---:|---:|---:|\n");
    for img in &diff.fleet.images {
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | {} | {} |",
            img.name,
            img.status.as_str(),
            img.flash.current,
            fmt_signed(img.flash.delta),
            img.ram.current,
            fmt_signed(img.ram.delta),
            img.image_bytes.current,
            fmt_signed(img.image_bytes.delta),
        );
    }
    let _ = writeln!(
        out,
        "| **Total** | - | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |\n",
        diff.fleet.total_flash.current,
        fmt_signed(diff.fleet.total_flash.delta),
        diff.fleet.total_ram.current,
        fmt_signed(diff.fleet.total_ram.delta),
        diff.fleet.total_image_bytes.current,
        fmt_signed(diff.fleet.total_image_bytes.delta),
    );

    out.push_str("## Release Tree Files\n\n");
    if diff.files_added.is_empty() && diff.files_removed.is_empty() && diff.files_changed.is_empty()
    {
        out.push_str("_No file changes._\n");
    } else {
        out.push_str("| Status | File | Baseline SHA-256 | Current SHA-256 |\n");
        out.push_str("|---|---|---|---|\n");
        for p in &diff.files_added {
            let _ = writeln!(out, "| added | `{p}` | - | present |");
        }
        for p in &diff.files_removed {
            let _ = writeln!(out, "| removed | `{p}` | present | - |");
        }
        for c in &diff.files_changed {
            let _ = writeln!(
                out,
                "| changed | `{}` | `{}` | `{}` |",
                c.path,
                short_sha(&c.baseline_sha256),
                short_sha(&c.current_sha256)
            );
        }
    }

    if !diff.section_map_crates.is_empty() {
        out.push_str("\n## Section Map Crate Deltas\n\n");
        out.push_str(
            "| Crate | .text Delta | .rodata Delta | .data Delta | .bss Delta | Flash Delta | RAM Delta |\n",
        );
        out.push_str("|---|---:|---:|---:|---:|---:|---:|\n");
        for c in &diff.section_map_crates {
            let _ = writeln!(
                out,
                "| `{}` | {} | {} | {} | {} | {} | {} |",
                c.name,
                fmt_signed(c.text_delta),
                fmt_signed(c.rodata_delta),
                fmt_signed(c.data_delta),
                fmt_signed(c.bss_delta),
                fmt_signed(c.flash_delta),
                fmt_signed(c.ram_delta)
            );
        }
    }

    if let Some(sbom) = &diff.sbom {
        out.push_str("\n## Dependency SBOM Diff\n\n");
        let _ = writeln!(
            out,
            "- Packages: {} -> {} ({} added, {} removed, {} upgraded, {} downgraded, {} source-changed, {} unchanged)\n",
            sbom.baseline_total,
            sbom.current_total,
            sbom.added.len(),
            sbom.removed.len(),
            sbom.upgraded.len(),
            sbom.downgraded.len(),
            sbom.source_changed.len(),
            sbom.unchanged_count
        );
        let any_sbom_changes = !(sbom.added.is_empty()
            && sbom.removed.is_empty()
            && sbom.upgraded.is_empty()
            && sbom.downgraded.is_empty()
            && sbom.source_changed.is_empty());
        if !any_sbom_changes {
            out.push_str("_No dependency changes._\n");
        } else {
            out.push_str("| Status | Package | Baseline | Current | Source |\n");
            out.push_str("|---|---|---|---|---|\n");
            for p in &sbom.added {
                let _ = writeln!(
                    out,
                    "| added | {} | - | {} | {} |",
                    p.name,
                    p.version,
                    p.source_kind.as_str()
                );
            }
            for p in &sbom.removed {
                let _ = writeln!(
                    out,
                    "| removed | {} | {} | - | {} |",
                    p.name,
                    p.version,
                    p.source_kind.as_str()
                );
            }
            for c in &sbom.upgraded {
                let _ = writeln!(
                    out,
                    "| upgraded | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
            for c in &sbom.downgraded {
                let _ = writeln!(
                    out,
                    "| downgraded | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
            for c in &sbom.source_changed {
                let _ = writeln!(
                    out,
                    "| source-changed | {} | {} | {} | {} |",
                    c.name,
                    c.baseline_version,
                    c.current_version,
                    c.current_source_kind.as_str()
                );
            }
        }
    }

    out
}

/// Compares two produced `gaia.report.firmware-release` trees (`baseline` vs
/// `current`) and emits deterministic `diff` (`release-diff.json`) and
/// `summary` (`release-diff.md`).
#[node(
    id = "gaia.report.release-diff",
    inputs(store, baseline, current),
    outputs(diff, summary)
)]
pub fn report_release_diff(
    store: &str,
    baseline: Tree,
    current: Tree,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` release tree is not in the store".into()))?;
    let cur_obj = current
        .object
        .object_ref()
        .ok_or_else(|| fail("`current` release tree is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("baseline", base_obj.digest)
        .input("current", cur_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("diff", Path::new(DIFF_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let diff =
                diff_release_dirs(&store.path(&base_obj), &store.path(&cur_obj)).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing release diff: {e}")))?;
            std::fs::write(work.dir().join(DIFF_FILE), json)
                .map_err(|e| fail(format!("writing {DIFF_FILE}: {e}")))?;
            let md = render_release_diff_markdown(&diff);
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["diff"].into(),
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
    use crate::bundle::bundle_manifests;
    use crate::bundle_check::verify_firmware_bundle;
    use crate::firmware::{
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, ImageManifestEntry,
    };
    use crate::release::build_firmware_release;
    use crate::sbom::report_cargo_sbom;
    use gaia_step::{logs_dir, step_records};

    fn make_img_man(
        store: &Store,
        work: &Path,
        tag: &str,
        flash: u64,
        ram: u64,
        img_bytes: &[u8],
    ) -> (Artifact, Artifact) {
        let img_file = work.join(format!("{tag}.bin"));
        std::fs::write(&img_file, img_bytes).expect("write img");
        let sha = file_digest(&img_file).expect("digest").hex();
        let img_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&img_file).expect("put img").into(),
        };
        let man = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            chip: Some("mcu-a".into()),
            flash: None,
            elf: ElfManifestEntry {
                path: format!("bin/{tag}"),
                size_bytes: flash + 256,
                sha256: sha.clone(),
                text_bytes: flash,
                rodata_bytes: 0,
                data_bytes: 0,
                bss_bytes: ram,
                flash_bytes: flash,
                ram_bytes: ram,
            },
            image: ImageManifestEntry {
                kind: "bin".into(),
                size_bytes: img_bytes.len() as u64,
                sha256: sha,
            },
        };
        let man_file = work.join(format!("{tag}.json"));
        std::fs::write(&man_file, serde_json::to_vec_pretty(&man).expect("json")).expect("write");
        let man_art = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&man_file).expect("put man").into(),
        };
        (img_art, man_art)
    }

    #[test]
    fn diffs_two_firmware_release_trees_with_sbom_reproducibly_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let build_pair = |store: &Store, sp: &str, prefix: &str| {
            let sub = work.path().join(prefix);
            std::fs::create_dir_all(&sub).expect("mkdir");
            let (ia1, ma1) = make_img_man(store, &sub, "a1", 10_000, 2_000, b"ALPHA-V1");
            let (ib1, mb1) = make_img_man(store, &sub, "b1", 15_000, 3_000, b"BETA-V1");

            let (ia2, ma2) = make_img_man(store, &sub, "a2", 11_200, 2_128, b"ALPHA-V2-BIG");
            let (ic2, mc2) = make_img_man(store, &sub, "c2", 8_000, 1_000, b"GAMMA-V2");

            let lock1_dir = sub.join("lock1");
            let lock2_dir = sub.join("lock2");
            std::fs::create_dir_all(&lock1_dir).expect("mkdir l1");
            std::fs::create_dir_all(&lock2_dir).expect("mkdir l2");
            std::fs::write(
                lock1_dir.join("Cargo.lock"),
                "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.9.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"1111111111111111111111111111111111111111111111111111111111111111\"\n",
            )
            .expect("l1");
            std::fs::write(
                lock2_dir.join("Cargo.lock"),
                "version = 4\n[[package]]\nname = \"hal\"\nversion = \"1.10.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"2222222222222222222222222222222222222222222222222222222222222222\"\n[[package]]\nname = \"new-drv\"\nversion = \"0.2.0\"\n",
            )
            .expect("l2");
            let sbom1 = report_cargo_sbom(
                sp,
                Tree {
                    object: store.put_tree(&lock1_dir).expect("t1").into(),
                    entries: Vec::new(),
                },
                "",
                &Ctx::new(),
            )
            .expect("sbom1")
            .0;
            let sbom2 = report_cargo_sbom(
                sp,
                Tree {
                    object: store.put_tree(&lock2_dir).expect("t2").into(),
                    entries: Vec::new(),
                },
                "",
                &Ctx::new(),
            )
            .expect("sbom2")
            .0;

            let (b1, s1) = bundle_manifests(sp, "rel-demo", "alpha,beta", &[ma1, mb1], &Ctx::new())
                .expect("b1");
            let v1 = verify_firmware_bundle(
                sp,
                &b1,
                "alpha,beta",
                &[ia1.clone(), ib1.clone()],
                0,
                0,
                &Ctx::new(),
            )
            .expect("v1");
            let (rel1, _) = build_firmware_release(
                sp,
                &b1,
                &s1,
                &v1,
                "alpha,beta",
                &[ia1, ib1],
                Some(&sbom1),
                &Ctx::new(),
            )
            .expect("rel1");

            let (b2, s2) =
                bundle_manifests(sp, "rel-demo", "alpha,gamma", &[ma2, mc2], &Ctx::new())
                    .expect("b2");
            let v2 = verify_firmware_bundle(
                sp,
                &b2,
                "alpha,gamma",
                &[ia2.clone(), ic2.clone()],
                0,
                0,
                &Ctx::new(),
            )
            .expect("v2");
            let (rel2, _) = build_firmware_release(
                sp,
                &b2,
                &s2,
                &v2,
                "alpha,gamma",
                &[ia2, ic2],
                Some(&sbom2),
                &Ctx::new(),
            )
            .expect("rel2");
            (rel1, rel2)
        };

        let (r1_a, r2_a) = build_pair(&store_a, &sa, "a");
        let (r1_b, r2_b) = build_pair(&store_b, &sb, "b");

        let (diff_a1, md_a1) =
            report_release_diff(&sa, r1_a.clone(), r2_a.clone(), &Ctx::new()).expect("diff a1");
        let (diff_a2, md_a2) = report_release_diff(&sa, r1_a, r2_a, &Ctx::new()).expect("diff a2");
        assert_eq!(diff_a1.object, diff_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (diff_b, md_b) = report_release_diff(&sb, r1_b, r2_b, &Ctx::new()).expect("diff b");
        assert_eq!(diff_a1.object, diff_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: ReleaseDiffReport = serde_json::from_slice(
            &std::fs::read(diff_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, RELEASE_DIFF_FORMAT);
        assert_eq!(parsed.version, RELEASE_DIFF_VERSION);
        assert_eq!(parsed.fleet.added, vec!["gamma"]);
        assert_eq!(parsed.fleet.removed, vec!["beta"]);
        assert_eq!(parsed.fleet.changed, vec!["alpha"]);
        assert_eq!(parsed.files_added, vec!["images/gamma.bin"]);
        assert_eq!(parsed.files_removed, vec!["images/beta.bin"]);
        assert!(
            parsed
                .files_changed
                .iter()
                .any(|c| c.path == "images/alpha.bin")
        );
        assert!(parsed.files_changed.iter().any(|c| c.path == "sbom.json"));
        assert_eq!(parsed.sbom_status, SbomPresenceChange::Compared);
        let sbom = parsed.sbom.as_ref().expect("sbom diff");
        assert_eq!(sbom.upgraded.len(), 1);
        assert_eq!(sbom.upgraded[0].name, "hal");
        assert_eq!(sbom.upgraded[0].current_version, "1.10.0");
        assert_eq!(sbom.added.len(), 1);
        assert_eq!(sbom.added[0].name, "new-drv");

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Firmware Release Diff: rel-demo"), "{md}");
        assert!(md.contains("## Board & Image Deltas"), "{md}");
        assert!(md.contains("## Release Tree Files"), "{md}");
        assert!(md.contains("## Dependency SBOM Diff"), "{md}");
        assert!(
            md.contains("| upgraded | hal | 1.9.0 | 1.10.0 | registry |"),
            "{md}"
        );
        assert!(!md.contains(&work.path().display().to_string()));

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(made, [true, false]);
    }
}
