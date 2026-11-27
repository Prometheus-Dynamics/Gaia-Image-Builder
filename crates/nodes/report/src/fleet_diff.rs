//! `gaia.size.fleet-diff`: compares two `gaia.firmware-bundle` v1 fleet
//! manifests (`baseline` vs `current`), reports added/removed/changed/unchanged
//! boards, per-board and fleet-total flash/RAM/image byte deltas, enforces
//! optional CI regression caps, and emits both `fleet-size-diff.json`
//! (`report`) and a PR-ready Markdown table `fleet-size-diff.md` (`markdown`).
//!
//! Regression cap semantics for `max_total_flash_regression_bytes`,
//! `max_total_ram_regression_bytes`, and `max_image_flash_regression_bytes`:
//! - `< 0` (for example `-1`): cap disabled.
//! - `0`: strict zero-growth gate (`delta <= 0`).
//! - `> 0`: inclusive byte growth allowance (`delta <= cap`).
//!
//! `max_image_flash_regression_bytes` checks every board present in both
//! `baseline` and `current` (so adding a new board to a fleet does not
//! spuriously trip the per-image delta cap, while
//! `max_total_flash_regression_bytes` still bounds fleet-wide flash growth).

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle, FleetImageEntry};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.size.fleet-diff";
const RECIPE_VERSION: u32 = 1;
const DIFF_FILE: &str = "fleet-size-diff.json";
const SUMMARY_FILE: &str = "fleet-size-diff.md";

/// Schema identifier of [`FleetSizeDiff`].
pub const FLEET_DIFF_FORMAT: &str = "gaia.fleet-size-diff";
/// Schema version of [`FleetSizeDiff`].
pub const FLEET_DIFF_VERSION: u32 = 1;

/// Baseline, current, and signed delta (`current - baseline`) in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetMetricDelta {
    pub baseline: u64,
    pub current: u64,
    pub delta: i64,
}

impl FleetMetricDelta {
    /// Builds a [`FleetMetricDelta`] from baseline and current byte totals.
    pub fn new(baseline: u64, current: u64) -> Self {
        Self {
            baseline,
            current,
            delta: signed_delta(baseline, current),
        }
    }
}

/// Classification of one board/image across baseline and current fleet manifests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BoardChangeKind {
    Added,
    Removed,
    Changed,
    Unchanged,
}

impl BoardChangeKind {
    /// Lowercase label matching JSON serialization and Markdown output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Changed => "changed",
            Self::Unchanged => "unchanged",
        }
    }
}

/// Per-board size delta across baseline and current fleet manifests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardSizeDelta {
    pub name: String,
    pub status: BoardChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_chip: Option<String>,
    pub flash: FleetMetricDelta,
    pub ram: FleetMetricDelta,
    pub image_bytes: FleetMetricDelta,
    pub elf_bytes: FleetMetricDelta,
}

/// Deterministic fleet size diff report (`fleet-size-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetSizeDiff {
    pub format: String,
    pub version: u32,
    pub baseline_product: String,
    pub current_product: String,
    pub baseline_sha256: String,
    pub current_sha256: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    pub unchanged: Vec<String>,
    pub total_flash: FleetMetricDelta,
    pub total_ram: FleetMetricDelta,
    pub total_image_bytes: FleetMetricDelta,
    pub total_elf_bytes: FleetMetricDelta,
    pub images: Vec<BoardSizeDelta>,
}

fn signed_delta(baseline: u64, current: u64) -> i64 {
    let change = i128::from(current) - i128::from(baseline);
    i64::try_from(change).unwrap_or(if change < 0 { i64::MIN } else { i64::MAX })
}

fn fmt_signed(delta: i64) -> String {
    if delta > 0 {
        format!("+{delta}")
    } else {
        delta.to_string()
    }
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn board_changed(base: &FleetImageEntry, cur: &FleetImageEntry) -> bool {
    base.elf.flash_bytes != cur.elf.flash_bytes
        || base.elf.ram_bytes != cur.elf.ram_bytes
        || base.elf.size_bytes != cur.elf.size_bytes
        || base.image.size_bytes != cur.image.size_bytes
        || base.elf.sha256 != cur.elf.sha256
        || base.image.sha256 != cur.image.sha256
        || base.chip != cur.chip
        || base.target_triple != cur.target_triple
}

/// Computes a deterministic [`FleetSizeDiff`] comparing `baseline` to `current`.
///
/// Boards are ordered alphabetically by image name.
pub fn diff_bundles(
    baseline: &FirmwareBundle,
    baseline_sha256: &str,
    current: &FirmwareBundle,
    current_sha256: &str,
) -> FleetSizeDiff {
    let base_map: BTreeMap<&str, &FleetImageEntry> = baseline
        .images
        .iter()
        .map(|img| (img.name.as_str(), img))
        .collect();
    let cur_map: BTreeMap<&str, &FleetImageEntry> = current
        .images
        .iter()
        .map(|img| (img.name.as_str(), img))
        .collect();

    let mut all_names: BTreeSet<&str> = BTreeSet::new();
    all_names.extend(base_map.keys().copied());
    all_names.extend(cur_map.keys().copied());

    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    let mut images = Vec::with_capacity(all_names.len());

    for name in all_names {
        match (base_map.get(name), cur_map.get(name)) {
            (None, Some(cur)) => {
                added.push(name.to_string());
                images.push(BoardSizeDelta {
                    name: name.to_string(),
                    status: BoardChangeKind::Added,
                    baseline_chip: None,
                    current_chip: cur.chip.clone(),
                    flash: FleetMetricDelta::new(0, cur.elf.flash_bytes),
                    ram: FleetMetricDelta::new(0, cur.elf.ram_bytes),
                    image_bytes: FleetMetricDelta::new(0, cur.image.size_bytes),
                    elf_bytes: FleetMetricDelta::new(0, cur.elf.size_bytes),
                });
            }
            (Some(base), None) => {
                removed.push(name.to_string());
                images.push(BoardSizeDelta {
                    name: name.to_string(),
                    status: BoardChangeKind::Removed,
                    baseline_chip: base.chip.clone(),
                    current_chip: None,
                    flash: FleetMetricDelta::new(base.elf.flash_bytes, 0),
                    ram: FleetMetricDelta::new(base.elf.ram_bytes, 0),
                    image_bytes: FleetMetricDelta::new(base.image.size_bytes, 0),
                    elf_bytes: FleetMetricDelta::new(base.elf.size_bytes, 0),
                });
            }
            (Some(base), Some(cur)) => {
                let status = if board_changed(base, cur) {
                    changed.push(name.to_string());
                    BoardChangeKind::Changed
                } else {
                    unchanged.push(name.to_string());
                    BoardChangeKind::Unchanged
                };
                images.push(BoardSizeDelta {
                    name: name.to_string(),
                    status,
                    baseline_chip: base.chip.clone(),
                    current_chip: cur.chip.clone(),
                    flash: FleetMetricDelta::new(base.elf.flash_bytes, cur.elf.flash_bytes),
                    ram: FleetMetricDelta::new(base.elf.ram_bytes, cur.elf.ram_bytes),
                    image_bytes: FleetMetricDelta::new(base.image.size_bytes, cur.image.size_bytes),
                    elf_bytes: FleetMetricDelta::new(base.elf.size_bytes, cur.elf.size_bytes),
                });
            }
            (None, None) => {}
        }
    }

    FleetSizeDiff {
        format: FLEET_DIFF_FORMAT.into(),
        version: FLEET_DIFF_VERSION,
        baseline_product: baseline.product.clone(),
        current_product: current.product.clone(),
        baseline_sha256: baseline_sha256.to_string(),
        current_sha256: current_sha256.to_string(),
        added,
        removed,
        changed,
        unchanged,
        total_flash: FleetMetricDelta::new(baseline.totals.flash_bytes, current.totals.flash_bytes),
        total_ram: FleetMetricDelta::new(baseline.totals.ram_bytes, current.totals.ram_bytes),
        total_image_bytes: FleetMetricDelta::new(
            baseline.totals.image_bytes,
            current.totals.image_bytes,
        ),
        total_elf_bytes: FleetMetricDelta::new(baseline.totals.elf_bytes, current.totals.elf_bytes),
        images,
    }
}

/// Checks `diff` against optional fleet and per-image regression caps.
///
/// A negative cap disables that check. Zero enforces zero growth (`delta <= 0`).
/// A positive cap allows growth up to `cap` bytes inclusive (`delta <= cap`).
/// `max_image_flash_regression_bytes` applies to boards present in both
/// `baseline` and `current`.
pub fn check_fleet_regression(
    diff: &FleetSizeDiff,
    max_total_flash_regression_bytes: i64,
    max_total_ram_regression_bytes: i64,
    max_image_flash_regression_bytes: i64,
) -> Result<(), String> {
    let mut violations = Vec::new();
    if max_total_flash_regression_bytes >= 0
        && diff.total_flash.delta > max_total_flash_regression_bytes
    {
        violations.push(format!(
            "fleet total flash grew by {} B ({} -> {} B), exceeding cap of {} B",
            fmt_signed(diff.total_flash.delta),
            diff.total_flash.baseline,
            diff.total_flash.current,
            max_total_flash_regression_bytes
        ));
    }
    if max_total_ram_regression_bytes >= 0 && diff.total_ram.delta > max_total_ram_regression_bytes
    {
        violations.push(format!(
            "fleet total ram grew by {} B ({} -> {} B), exceeding cap of {} B",
            fmt_signed(diff.total_ram.delta),
            diff.total_ram.baseline,
            diff.total_ram.current,
            max_total_ram_regression_bytes
        ));
    }
    if max_image_flash_regression_bytes >= 0 {
        for img in &diff.images {
            if matches!(
                img.status,
                BoardChangeKind::Changed | BoardChangeKind::Unchanged
            ) && img.flash.delta > max_image_flash_regression_bytes
            {
                violations.push(format!(
                    "image `{}` flash grew by {} B ({} -> {} B), exceeding per-image cap of {} B",
                    img.name,
                    fmt_signed(img.flash.delta),
                    img.flash.baseline,
                    img.flash.current,
                    max_image_flash_regression_bytes
                ));
            }
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join("; "))
    }
}

/// Renders a [`FleetSizeDiff`] as a deterministic CI/PR-ready Markdown table.
pub fn render_fleet_diff_markdown(diff: &FleetSizeDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Firmware Fleet Size Diff: {}\n",
        diff.current_product
    );
    let _ = writeln!(
        out,
        "- Baseline: `{}` (`{}`)",
        diff.baseline_product,
        short_sha(&diff.baseline_sha256)
    );
    let _ = writeln!(
        out,
        "- Current: `{}` (`{}`)",
        diff.current_product,
        short_sha(&diff.current_sha256)
    );
    let _ = writeln!(
        out,
        "- Summary: {} added, {} removed, {} changed, {} unchanged\n",
        diff.added.len(),
        diff.removed.len(),
        diff.changed.len(),
        diff.unchanged.len(),
    );
    out.push_str(
        "| Image | Status | Flash (B) | Flash Delta | RAM (B) | RAM Delta | Image (B) | Image Delta |\n",
    );
    out.push_str("|---|---|---:|---:|---:|---:|---:|---:|\n");
    for img in &diff.images {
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
        "| **Total** | - | **{}** | **{}** | **{}** | **{}** | **{}** | **{}** |",
        diff.total_flash.current,
        fmt_signed(diff.total_flash.delta),
        diff.total_ram.current,
        fmt_signed(diff.total_ram.delta),
        diff.total_image_bytes.current,
        fmt_signed(diff.total_image_bytes.delta),
    );
    out
}

fn read_bundle(
    store: &Store,
    artifact: &Artifact,
    label: &str,
) -> Result<(FirmwareBundle, gaia_store::ObjectRef), String> {
    let obj = artifact
        .object
        .object_ref()
        .ok_or_else(|| format!("`{label}` bundle is not in the store"))?;
    let raw =
        std::fs::read(store.path(&obj)).map_err(|e| format!("reading `{label}` bundle: {e}"))?;
    let parsed: FirmwareBundle =
        serde_json::from_slice(&raw).map_err(|e| format!("parsing `{label}` bundle: {e}"))?;
    if parsed.format != BUNDLE_FORMAT || parsed.version != BUNDLE_VERSION {
        return Err(format!(
            "`{label}` has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed.format, parsed.version
        ));
    }
    let mut seen = BTreeSet::new();
    for img in &parsed.images {
        if !seen.insert(img.name.as_str()) {
            return Err(format!(
                "`{label}` bundle contains duplicate image name `{}`",
                img.name
            ));
        }
    }
    Ok((parsed, obj))
}

/// Compares `baseline` and `current` `gaia.firmware-bundle` v1 fleet manifests,
/// enforces optional total and per-image regression caps, and emits `diff`
/// (`fleet-size-diff.json`) and `summary` (`fleet-size-diff.md`).
#[node(
    id = "gaia.size.fleet-diff",
    inputs(
        store,
        baseline,
        current,
        max_total_flash_regression_bytes,
        max_total_ram_regression_bytes,
        max_image_flash_regression_bytes
    ),
    outputs(diff, summary)
)]
pub fn size_fleet_diff(
    store: &str,
    baseline: Artifact,
    current: Artifact,
    max_total_flash_regression_bytes: i64,
    max_total_ram_regression_bytes: i64,
    max_image_flash_regression_bytes: i64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` bundle is not in the store".into()))?;
    let cur_obj = current
        .object
        .object_ref()
        .ok_or_else(|| fail("`current` bundle is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config(
            "max_total_flash_regression_bytes",
            max_total_flash_regression_bytes.to_string(),
        )
        .config(
            "max_total_ram_regression_bytes",
            max_total_ram_regression_bytes.to_string(),
        )
        .config(
            "max_image_flash_regression_bytes",
            max_image_flash_regression_bytes.to_string(),
        )
        .input("baseline", base_obj.digest)
        .input("current", cur_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("diff", Path::new(DIFF_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let (base_bundle, base_ref) =
                read_bundle(&store, &baseline, "baseline").map_err(fail)?;
            let (cur_bundle, cur_ref) = read_bundle(&store, &current, "current").map_err(fail)?;
            let diff = diff_bundles(
                &base_bundle,
                &base_ref.digest.hex(),
                &cur_bundle,
                &cur_ref.digest.hex(),
            );
            check_fleet_regression(
                &diff,
                max_total_flash_regression_bytes,
                max_total_ram_regression_bytes,
                max_image_flash_regression_bytes,
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing fleet diff: {e}")))?;
            std::fs::write(work.dir().join(DIFF_FILE), json)
                .map_err(|e| fail(format!("writing {DIFF_FILE}: {e}")))?;
            let md = render_fleet_diff_markdown(&diff);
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
    use crate::firmware::{
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, ImageManifestEntry,
    };
    use gaia_step::{logs_dir, step_records};

    #[allow(clippy::too_many_arguments)]
    fn make_manifest(
        store: &Store,
        elf_path: &str,
        chip: &str,
        flash: u64,
        ram: u64,
        img_bytes: u64,
        sha_ch: char,
    ) -> Artifact {
        let sha: String = std::iter::repeat_n(sha_ch, 64).collect();
        let manifest = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            chip: Some(chip.into()),
            flash: None,
            elf: ElfManifestEntry {
                path: elf_path.into(),
                size_bytes: flash + 512,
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
                size_bytes: img_bytes,
                sha256: sha,
            },
        };
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("manifest.json");
        std::fs::write(&file, serde_json::to_vec_pretty(&manifest).expect("json")).expect("write");
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&file).expect("put").into(),
        }
    }

    #[test]
    fn diffs_fleet_bundles_reproducibly_and_caches_in_store() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let make_pair = |store: &Store, sp: &str| {
            let a_v1 = make_manifest(store, "bin/a", "mcu-a", 10_000, 2_000, 12_000, 'a');
            let b_v1 = make_manifest(store, "bin/b", "mcu-b", 20_000, 4_000, 22_000, 'b');
            let c_v1 = make_manifest(store, "bin/c", "mcu-c", 15_000, 3_000, 16_000, 'c');

            let a_v2 = make_manifest(store, "bin/a", "mcu-a", 10_000, 2_000, 12_000, 'a'); // unchanged
            let b_v2 = make_manifest(store, "bin/b", "mcu-b", 21_500, 4_256, 23_500, 'e'); // changed (+1500 flash, +256 ram)
            // c removed, d added
            let d_v2 = make_manifest(store, "bin/d", "mcu-d", 12_000, 1_000, 13_000, 'd');

            let (base, _) = bundle_manifests(
                sp,
                "fleet-demo",
                "alpha,beta,gamma",
                &[a_v1, b_v1, c_v1],
                &Ctx::new(),
            )
            .expect("base bundle");
            let (cur, _) = bundle_manifests(
                sp,
                "fleet-demo",
                "alpha,beta,delta",
                &[a_v2, b_v2, d_v2],
                &Ctx::new(),
            )
            .expect("cur bundle");
            (base, cur)
        };

        let (base_a, cur_a) = make_pair(&store_a, &sa);
        let (base_b, cur_b) = make_pair(&store_b, &sb);

        let (diff_a1, md_a1) =
            size_fleet_diff(&sa, base_a.clone(), cur_a.clone(), -1, -1, -1, &Ctx::new())
                .expect("diff a1");
        let (diff_a2, md_a2) =
            size_fleet_diff(&sa, base_a, cur_a, -1, -1, -1, &Ctx::new()).expect("diff a2");
        assert_eq!(diff_a1.object, diff_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (diff_b, md_b) =
            size_fleet_diff(&sb, base_b, cur_b, -1, -1, -1, &Ctx::new()).expect("diff b");
        assert_eq!(diff_a1.object, diff_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: FleetSizeDiff = serde_json::from_slice(
            &std::fs::read(diff_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, FLEET_DIFF_FORMAT);
        assert_eq!(parsed.version, FLEET_DIFF_VERSION);
        assert_eq!(parsed.added, vec!["delta"]);
        assert_eq!(parsed.removed, vec!["gamma"]);
        assert_eq!(parsed.changed, vec!["beta"]);
        assert_eq!(parsed.unchanged, vec!["alpha"]);
        // Baseline total flash: 10000 + 20000 + 15000 = 45000
        // Current total flash:  10000 + 21500 + 12000 = 43500 => delta -1500
        assert_eq!(parsed.total_flash.baseline, 45_000);
        assert_eq!(parsed.total_flash.current, 43_500);
        assert_eq!(parsed.total_flash.delta, -1_500);
        // Baseline total ram: 2000 + 4000 + 3000 = 9000
        // Current total ram:  2000 + 4256 + 1000 = 7256 => delta -1744
        assert_eq!(parsed.total_ram.delta, -1_744);
        // Images are sorted alphabetically: alpha, beta, delta, gamma
        let names: Vec<&str> = parsed.images.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "beta", "delta", "gamma"]);
        assert_eq!(parsed.images[1].status, BoardChangeKind::Changed);
        assert_eq!(parsed.images[1].flash.delta, 1_500);
        assert_eq!(parsed.images[1].ram.delta, 256);

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(
            md.contains("# Firmware Fleet Size Diff: fleet-demo"),
            "{md}"
        );
        assert!(
            md.contains("1 added, 1 removed, 1 changed, 1 unchanged"),
            "{md}"
        );
        assert!(
            md.contains("| beta | changed | 21500 | +1500 | 4256 | +256 |"),
            "{md}"
        );
        assert!(md.contains("| delta | added | 12000 | +12000 |"), "{md}");
        assert!(md.contains("| gamma | removed | 0 | -15000 |"), "{md}");
        assert!(
            md.contains("| **Total** | - | **43500** | **-1500** |"),
            "{md}"
        );
        assert!(
            !md.contains(&work.path().display().to_string()),
            "no host paths in markdown"
        );

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(made, [true, false]);
    }

    #[test]
    fn enforces_total_and_per_image_regression_caps_and_refuses_bad_inputs() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let s = store_path.display().to_string();

        let a_v1 = make_manifest(&store, "bin/a", "mcu-a", 10_000, 2_000, 12_000, 'a');
        let b_v1 = make_manifest(&store, "bin/b", "mcu-b", 20_000, 4_000, 22_000, 'b');

        // alpha grows +1000 flash, +128 ram; beta shrinks -200 flash, +0 ram; gamma added (+5000 flash, +500 ram)
        // Net total flash delta: +5800; net total ram delta: +628; max existing-board flash delta: +1000 (alpha).
        let a_v2 = make_manifest(&store, "bin/a", "mcu-a", 11_000, 2_128, 13_000, 'e');
        let b_v2 = make_manifest(&store, "bin/b", "mcu-b", 19_800, 4_000, 21_800, 'f');
        let c_v2 = make_manifest(&store, "bin/c", "mcu-c", 5_000, 500, 6_000, 'c');

        let (base, _) = bundle_manifests(&s, "fleet-cap", "alpha,beta", &[a_v1, b_v1], &Ctx::new())
            .expect("base");
        let (cur, _) = bundle_manifests(
            &s,
            "fleet-cap",
            "alpha,beta,gamma",
            &[a_v2, b_v2, c_v2],
            &Ctx::new(),
        )
        .expect("cur");

        // Exact inclusive caps pass (added board `gamma` does not trip per-image cap of 1000).
        size_fleet_diff(
            &s,
            base.clone(),
            cur.clone(),
            5_800,
            628,
            1_000,
            &Ctx::new(),
        )
        .expect("exact inclusive caps must pass");

        // Strict zero-growth passes when baseline == current.
        size_fleet_diff(&s, base.clone(), base.clone(), 0, 0, 0, &Ctx::new())
            .expect("identical bundles pass zero-growth");

        // Over all three caps reports all three violations at once.
        let err = size_fleet_diff(&s, base.clone(), cur.clone(), 5_000, 500, 512, &Ctx::new())
            .expect_err("over caps must fail");
        let msg = err.to_string();
        assert!(msg.contains("fleet total flash grew by +5800 B"), "{msg}");
        assert!(msg.contains("fleet total ram grew by +628 B"), "{msg}");
        assert!(msg.contains("image `alpha` flash grew by +1000 B"), "{msg}");
        assert!(
            !msg.contains("gamma"),
            "added board should not be flagged as per-image regression: {msg}"
        );

        // Strict zero-growth on per-image flash catches `alpha` even when total caps are disabled.
        let err2 = size_fleet_diff(&s, base.clone(), cur, -1, -1, 0, &Ctx::new())
            .expect_err("zero per-image flash cap must fail");
        assert!(
            err2.to_string()
                .contains("image `alpha` flash grew by +1000 B"),
            "{err2}"
        );

        // Non-bundle JSON artifact is refused.
        let bad_file = work.path().join("bad.json");
        std::fs::write(&bad_file, r#"{"format":"other","version":1}"#).expect("write");
        let bad = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store.put_file(&bad_file).expect("put").into(),
        };
        assert!(size_fleet_diff(&s, bad, base, -1, -1, -1, &Ctx::new()).is_err());
    }
}
