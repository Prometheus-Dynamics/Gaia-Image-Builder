//! `gaia.check.firmware-bundle`: verifies a `gaia.firmware-bundle` v1 manifest
//! against the actual packed firmware image artifacts in the store.
//!
//! Checks:
//! - Schema identifier (`gaia.firmware-bundle`) and version (`1`), non-empty
//!   `images`, zero duplicate image names, and exact internal `totals` match.
//! - Every bundled image has a matching packed artifact whose on-disk byte
//!   size and SHA-256 digest match `entry.image.size_bytes` and
//!   `entry.image.sha256` (and no extra/unlisted images were passed).
//! - Optional fleet-wide `max_total_flash_bytes` and `max_total_ram_bytes`
//!   caps (`0` disables each cap).
//!
//! Emits a deterministic `bundle-verify.json` (`gaia.firmware-bundle-verify`
//! v1) report artifact on pass; fails naming every problem found on mismatch.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle, FleetTotals};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

const NAME: &str = "gaia.check.firmware-bundle";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "bundle-verify.json";

/// Schema identifier of [`BundleVerifyReport`].
pub const BUNDLE_VERIFY_FORMAT: &str = "gaia.firmware-bundle-verify";
/// Schema version of [`BundleVerifyReport`].
pub const BUNDLE_VERIFY_VERSION: u32 = 1;

/// One verified packed image entry inside [`BundleVerifyReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedFleetImage {
    pub name: String,
    pub image_size_bytes: u64,
    pub image_sha256: String,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
}

/// Deterministic verification report (`bundle-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleVerifyReport {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub bundle_sha256: String,
    pub verified: bool,
    pub image_count: usize,
    pub total_flash_bytes: u64,
    pub total_ram_bytes: u64,
    pub total_image_bytes: u64,
    pub images: Vec<VerifiedFleetImage>,
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn recompute_totals(bundle: &FirmwareBundle) -> FleetTotals {
    let mut totals = FleetTotals::default();
    for img in &bundle.images {
        totals.image_count += 1;
        totals.elf_bytes = totals.elf_bytes.saturating_add(img.elf.size_bytes);
        totals.text_bytes = totals.text_bytes.saturating_add(img.elf.text_bytes);
        totals.rodata_bytes = totals.rodata_bytes.saturating_add(img.elf.rodata_bytes);
        totals.data_bytes = totals.data_bytes.saturating_add(img.elf.data_bytes);
        totals.bss_bytes = totals.bss_bytes.saturating_add(img.elf.bss_bytes);
        totals.flash_bytes = totals.flash_bytes.saturating_add(img.elf.flash_bytes);
        totals.ram_bytes = totals.ram_bytes.saturating_add(img.elf.ram_bytes);
        totals.image_bytes = totals.image_bytes.saturating_add(img.image.size_bytes);
    }
    totals
}

/// Verifies a `gaia.firmware-bundle` v1 manifest against its packed image
/// artifacts and optional fleet-wide flash/RAM caps, emitting
/// `bundle-verify.json`.
#[node(
    id = "gaia.check.firmware-bundle",
    inputs(
        store,
        bundle,
        names,
        images,
        max_total_flash_bytes,
        max_total_ram_bytes
    ),
    outputs(report)
)]
pub fn check_firmware_bundle(
    store: &str,
    bundle: Artifact,
    names: &str,
    images: FanIn<'_, Artifact>,
    max_total_flash_bytes: u64,
    max_total_ram_bytes: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let list: Vec<Artifact> = images.iter().map(|a| (*a).clone()).collect();
    verify_firmware_bundle(
        store,
        &bundle,
        names,
        &list,
        max_total_flash_bytes,
        max_total_ram_bytes,
        cx,
    )
}

/// [`check_firmware_bundle`] on a slice of image artifacts.
pub fn verify_firmware_bundle(
    store: &str,
    bundle: &Artifact,
    names: &str,
    images: &[Artifact],
    max_total_flash_bytes: u64,
    max_total_ram_bytes: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let bundle_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` artifact is not in the store".into()))?;
    let raw_bundle =
        std::fs::read(store.path(&bundle_obj)).map_err(|e| fail(format!("reading bundle: {e}")))?;
    let parsed: FirmwareBundle =
        serde_json::from_slice(&raw_bundle).map_err(|e| fail(format!("parsing bundle: {e}")))?;
    if parsed.format != BUNDLE_FORMAT || parsed.version != BUNDLE_VERSION {
        return Err(fail(format!(
            "bundle has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed.format, parsed.version
        )));
    }
    if parsed.images.is_empty() {
        return Err(fail("bundle contains no images".into()));
    }

    let given_names = parse_names(names);
    if !given_names.is_empty() && given_names.len() != images.len() {
        return Err(fail(format!(
            "`names` lists {} image name(s), but {} image artifact(s) were given",
            given_names.len(),
            images.len()
        )));
    }
    if given_names.is_empty() && images.len() != parsed.images.len() {
        return Err(fail(format!(
            "bundle lists {} image(s), but {} image artifact(s) were given (pass `names` to map explicitly)",
            parsed.images.len(),
            images.len()
        )));
    }

    let mut image_map: BTreeMap<String, gaia_store::ObjectRef> = BTreeMap::new();
    for (idx, art) in images.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("images[{idx}] is not in the store")))?;
        let name = if let Some(n) = given_names.get(idx) {
            n.clone()
        } else {
            parsed.images[idx].name.clone()
        };
        if image_map.insert(name.clone(), obj).is_some() {
            return Err(fail(format!(
                "duplicate image name `{name}` in `names` input"
            )));
        }
    }

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("max_total_flash_bytes", max_total_flash_bytes.to_string())
        .config("max_total_ram_bytes", max_total_ram_bytes.to_string())
        .input("bundle", bundle_obj.digest);
    for (idx, (name, obj)) in image_map.iter().enumerate() {
        key = key
            .config(&format!("image.{idx}.name"), name)
            .input(&format!("image.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(REPORT_FILE))],
        |work| {
            let mut problems = Vec::new();

            // Check duplicate image names inside the bundle itself.
            let mut seen_bundle_names = BTreeSet::new();
            for entry in &parsed.images {
                if !seen_bundle_names.insert(entry.name.as_str()) {
                    problems.push(format!("duplicate image name `{}` in bundle", entry.name));
                }
            }

            // Check internal fleet totals integrity.
            let expected_totals = recompute_totals(&parsed);
            if parsed.totals != expected_totals {
                problems.push(format!(
                    "bundle totals do not match sum of images (declared flash={} ram={} image={}, summed flash={} ram={} image={})",
                    parsed.totals.flash_bytes,
                    parsed.totals.ram_bytes,
                    parsed.totals.image_bytes,
                    expected_totals.flash_bytes,
                    expected_totals.ram_bytes,
                    expected_totals.image_bytes,
                ));
            }

            // Check for unexpected extra image artifacts not listed in bundle.
            for name in image_map.keys() {
                if !seen_bundle_names.contains(name.as_str()) {
                    problems.push(format!("unexpected image `{name}` not present in bundle"));
                }
            }

            // Verify every bundled image's on-disk size and SHA-256.
            let mut sorted_entries: Vec<&_> = parsed.images.iter().collect();
            sorted_entries.sort_by(|a, b| a.name.cmp(&b.name));
            let mut verified_images = Vec::with_capacity(sorted_entries.len());

            for entry in sorted_entries {
                let Some(obj) = image_map.get(&entry.name) else {
                    problems.push(format!(
                        "missing image artifact for `{}` listed in bundle",
                        entry.name
                    ));
                    continue;
                };
                let path = store.path(obj);
                let actual_size = std::fs::metadata(&path)
                    .map_err(|e| fail(format!("stat `{}`: {e}", entry.name)))?
                    .len();
                let actual_sha = file_digest(&path)
                    .map_err(|e| fail(format!("digest `{}`: {e}", entry.name)))?
                    .hex();
                if actual_size != entry.image.size_bytes {
                    problems.push(format!(
                        "`{}` size mismatch: bundle declares {} bytes, artifact has {} bytes",
                        entry.name, entry.image.size_bytes, actual_size
                    ));
                }
                if actual_sha != entry.image.sha256 {
                    problems.push(format!(
                        "`{}` sha256 mismatch: bundle declares {}, artifact has {}",
                        entry.name, entry.image.sha256, actual_sha
                    ));
                }
                verified_images.push(VerifiedFleetImage {
                    name: entry.name.clone(),
                    image_size_bytes: actual_size,
                    image_sha256: actual_sha,
                    flash_bytes: entry.elf.flash_bytes,
                    ram_bytes: entry.elf.ram_bytes,
                });
            }

            // Optional fleet-wide flash/RAM caps.
            if max_total_flash_bytes > 0 && expected_totals.flash_bytes > max_total_flash_bytes {
                problems.push(format!(
                    "fleet total flash is {} bytes, over max_total_flash_bytes ({max_total_flash_bytes}) by {} bytes",
                    expected_totals.flash_bytes,
                    expected_totals.flash_bytes - max_total_flash_bytes
                ));
            }
            if max_total_ram_bytes > 0 && expected_totals.ram_bytes > max_total_ram_bytes {
                problems.push(format!(
                    "fleet total RAM is {} bytes, over max_total_ram_bytes ({max_total_ram_bytes}) by {} bytes",
                    expected_totals.ram_bytes,
                    expected_totals.ram_bytes - max_total_ram_bytes
                ));
            }

            if !problems.is_empty() {
                return Err(fail(format!(
                    "firmware bundle verification failed ({} problem(s)):\n  - {}",
                    problems.len(),
                    problems.join("\n  - ")
                )));
            }

            let report = BundleVerifyReport {
                format: BUNDLE_VERIFY_FORMAT.into(),
                version: BUNDLE_VERIFY_VERSION,
                product: parsed.product.clone(),
                bundle_sha256: bundle_obj.digest.hex(),
                verified: true,
                image_count: expected_totals.image_count,
                total_flash_bytes: expected_totals.flash_bytes,
                total_ram_bytes: expected_totals.ram_bytes,
                total_image_bytes: expected_totals.image_bytes,
                images: verified_images,
            };
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing verification report: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))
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
    use crate::bundle::bundle_manifests;
    use crate::firmware::{
        ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, ImageManifestEntry,
    };
    use gaia_step::{logs_dir, step_records};

    fn make_image_and_manifest(
        store: &Store,
        elf_path: &str,
        flash: u64,
        ram: u64,
        img_bytes: &[u8],
    ) -> (Artifact, Artifact) {
        let dir = tempfile::tempdir().expect("tempdir");
        let img_file = dir.path().join("firmware.bin");
        std::fs::write(&img_file, img_bytes).expect("write img");
        let img_sha = file_digest(&img_file).expect("digest").hex();
        let img_art = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store.put_file(&img_file).expect("put img").into(),
        };

        let manifest = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some("riscv32imac-unknown-none-elf".into()),
            chip: Some("mcu-a".into()),
            flash: None,
            elf: ElfManifestEntry {
                path: elf_path.into(),
                size_bytes: flash + 512,
                sha256: "a".repeat(64),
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
                sha256: img_sha,
            },
        };
        let man_file = dir.path().join("manifest.json");
        std::fs::write(
            &man_file,
            serde_json::to_vec_pretty(&manifest).expect("json"),
        )
        .expect("write man");
        let man_art = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&man_file).expect("put man").into(),
        };
        (img_art, man_art)
    }

    #[test]
    fn verifies_bundle_caches_reproduces_and_catches_tampering_and_caps() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let (img1_a, man1_a) =
            make_image_and_manifest(&store_a, "bin/a", 10_000, 4_000, b"IMAGE-ALPHA-001");
        let (img2_a, man2_a) =
            make_image_and_manifest(&store_a, "bin/b", 20_000, 8_000, b"IMAGE-BETA-0002");
        let (img1_b, man1_b) =
            make_image_and_manifest(&store_b, "bin/a", 10_000, 4_000, b"IMAGE-ALPHA-001");
        let (img2_b, man2_b) =
            make_image_and_manifest(&store_b, "bin/b", 20_000, 8_000, b"IMAGE-BETA-0002");

        let (bun_a, _) =
            bundle_manifests(&sa, "fleet", "alpha,beta", &[man1_a, man2_a], &Ctx::new())
                .expect("bundle a");
        let (bun_b, _) =
            bundle_manifests(&sb, "fleet", "alpha,beta", &[man1_b, man2_b], &Ctx::new())
                .expect("bundle b");

        // Order-independent verification & store cache hit.
        let rep_a1 = verify_firmware_bundle(
            &sa,
            &bun_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            30_000,
            12_000,
            &Ctx::new(),
        )
        .expect("verify a1");
        let rep_a2 = verify_firmware_bundle(
            &sa,
            &bun_a,
            "beta,alpha",
            &[img2_a.clone(), img1_a.clone()],
            30_000,
            12_000,
            &Ctx::new(),
        )
        .expect("verify a2 reversed");
        assert_eq!(rep_a1.object, rep_a2.object);

        // Fresh store reproduces byte-identical verification report.
        let rep_b = verify_firmware_bundle(
            &sb,
            &bun_b,
            "alpha beta",
            &[img1_b, img2_b],
            30_000,
            12_000,
            &Ctx::new(),
        )
        .expect("verify b");
        assert_eq!(rep_a1.object, rep_b.object);

        let parsed: BundleVerifyReport = serde_json::from_slice(
            &std::fs::read(rep_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, BUNDLE_VERIFY_FORMAT);
        assert_eq!(parsed.version, BUNDLE_VERIFY_VERSION);
        assert!(parsed.verified);
        assert_eq!(parsed.image_count, 2);
        assert_eq!(parsed.total_flash_bytes, 30_000);
        assert_eq!(parsed.total_ram_bytes, 12_000);
        assert_eq!(parsed.total_image_bytes, 30);

        let records = step_records(&logs_dir(&store_a));
        let check_made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(check_made, [true, false]);

        // Swapped/tampered image fails naming sha256 mismatch.
        let err_swap = verify_firmware_bundle(
            &sa,
            &bun_a,
            "alpha,beta",
            &[img2_a.clone(), img1_a.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect_err("swapped images must fail");
        assert!(
            err_swap.to_string().contains("sha256 mismatch"),
            "{err_swap}"
        );

        // Over fleet flash cap and RAM cap both fail naming the caps.
        let err_cap = verify_firmware_bundle(
            &sa,
            &bun_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            29_999,
            11_999,
            &Ctx::new(),
        )
        .expect_err("over caps");
        let cap_msg = err_cap.to_string();
        assert!(
            cap_msg.contains("max_total_flash_bytes") && cap_msg.contains("max_total_ram_bytes"),
            "{cap_msg}"
        );

        // Tampered bundle with duplicate image name + wrong totals is caught.
        let mut tampered: FirmwareBundle = serde_json::from_slice(
            &std::fs::read(bun_a.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        tampered.images[1].name = "alpha".into();
        tampered.totals.flash_bytes = 1;
        let bad_path = work.path().join("tampered.json");
        std::fs::write(
            &bad_path,
            serde_json::to_vec_pretty(&tampered).expect("json"),
        )
        .expect("write");
        let bad_bun = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store_a.put_file(&bad_path).expect("put").into(),
        };
        let err_dup = verify_firmware_bundle(
            &sa,
            &bad_bun,
            "alpha,beta",
            &[img1_a, img2_a],
            0,
            0,
            &Ctx::new(),
        )
        .expect_err("tampered bundle must fail");
        let dup_msg = err_dup.to_string();
        assert!(
            dup_msg.contains("duplicate image name `alpha`")
                && dup_msg.contains("bundle totals do not match"),
            "{dup_msg}"
        );
    }
}
