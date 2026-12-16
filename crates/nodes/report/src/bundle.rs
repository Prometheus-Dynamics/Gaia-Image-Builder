//! `gaia.report.firmware-bundle`: aggregates multiple `gaia.report.firmware`
//! manifests from a multi-board product into one deterministic fleet manifest
//! (`fleet-manifest.json`) and a human-readable Markdown summary table
//! (`fleet-summary.md`).
//!
//! Entries are sorted deterministically by image name (independent of fan-in
//! order), carry no host paths, and sum fleet-wide ELF and packed image totals.

use crate::firmware::{
    ElfManifestEntry, FIRMWARE_FORMAT, FIRMWARE_VERSION, FirmwareManifest, FlashMetadata,
    ImageManifestEntry,
};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.firmware-bundle";
const RECIPE_VERSION: u32 = 1;
const BUNDLE_FILE: &str = "fleet-manifest.json";
const SUMMARY_FILE: &str = "fleet-summary.md";

/// Schema identifier of [`FirmwareBundle`].
pub const BUNDLE_FORMAT: &str = "gaia.firmware-bundle";
/// Schema version of [`FirmwareBundle`].
pub const BUNDLE_VERSION: u32 = 1;

/// One board/image entry in a [`FirmwareBundle`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetImageEntry {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash: Option<FlashMetadata>,
    pub elf: ElfManifestEntry,
    pub image: ImageManifestEntry,
}

/// Aggregated byte totals across all images in a [`FirmwareBundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetTotals {
    pub image_count: usize,
    pub elf_bytes: u64,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub image_bytes: u64,
}

/// Deterministic fleet firmware manifest (`fleet-manifest.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareBundle {
    pub format: String,
    pub version: u32,
    pub product: String,
    pub images: Vec<FleetImageEntry>,
    pub totals: FleetTotals,
}

/// Renders a [`FirmwareBundle`] as a deterministic Markdown summary table.
pub fn render_bundle_markdown(bundle: &FirmwareBundle) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Firmware Fleet Manifest: {}\n", bundle.product);
    out.push_str(
        "| Image | Chip | Target | Flash (B) | RAM (B) | Image (B) | ELF SHA-256 | Image SHA-256 |\n",
    );
    out.push_str("|---|---|---|---:|---:|---:|---|---|\n");
    for entry in &bundle.images {
        let chip = entry.chip.as_deref().unwrap_or("-");
        let target = entry.target_triple.as_deref().unwrap_or("-");
        let elf_short = short_sha(&entry.elf.sha256);
        let img_short = short_sha(&entry.image.sha256);
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} | {} | `{}` | `{}` |",
            entry.name,
            chip,
            target,
            entry.elf.flash_bytes,
            entry.elf.ram_bytes,
            entry.image.size_bytes,
            elf_short,
            img_short,
        );
    }
    let _ = writeln!(
        out,
        "| **Total ({})** | - | - | **{}** | **{}** | **{}** | - | - |",
        bundle.totals.image_count,
        bundle.totals.flash_bytes,
        bundle.totals.ram_bytes,
        bundle.totals.image_bytes,
    );
    out
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// Aggregates multiple `gaia.report.firmware` manifests into one deterministic
/// fleet JSON manifest (`bundle`) and Markdown table (`summary`).
#[node(
    id = "gaia.report.firmware-bundle",
    inputs(store, product, names, manifests),
    outputs(bundle, summary)
)]
pub fn report_firmware_bundle(
    store: &str,
    product: &str,
    names: &str,
    manifests: FanIn<'_, Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let list: Vec<Artifact> = manifests.iter().map(|a| (*a).clone()).collect();
    bundle_manifests(store, product, names, &list, cx)
}

/// [`report_firmware_bundle`] on a slice of manifest artifacts.
pub fn bundle_manifests(
    store: &str,
    product: &str,
    names: &str,
    manifests: &[Artifact],
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let product = product.trim();
    if product.is_empty() {
        return Err(fail("`product` must be non-empty".into()));
    }
    if manifests.is_empty() {
        return Err(fail("no firmware manifests given".into()));
    }
    let given_names = parse_names(names);
    if !given_names.is_empty() && given_names.len() != manifests.len() {
        return Err(fail(format!(
            "`names` lists {} image name(s), but {} manifest(s) were given",
            given_names.len(),
            manifests.len()
        )));
    }

    let mut pairs: Vec<(String, gaia_store::ObjectRef, FirmwareManifest)> =
        Vec::with_capacity(manifests.len());
    for (idx, artifact) in manifests.iter().enumerate() {
        let obj = artifact
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("manifest[{idx}] is not in the store")))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading manifest[{idx}]: {e}")))?;
        let parsed: FirmwareManifest = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing manifest[{idx}]: {e}")))?;
        if parsed.format != FIRMWARE_FORMAT || parsed.version != FIRMWARE_VERSION {
            return Err(fail(format!(
                "manifest[{idx}] has format `{}` version {}, expected `{FIRMWARE_FORMAT}` version {FIRMWARE_VERSION}",
                parsed.format, parsed.version
            )));
        }
        let name = if let Some(n) = given_names.get(idx) {
            n.clone()
        } else {
            let derived = Path::new(&parsed.elf.path)
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(&parsed.elf.path);
            derived.to_string()
        };
        pairs.push((name, obj, parsed));
    }

    let mut seen = BTreeSet::new();
    for (name, _, _) in &pairs {
        if !seen.insert(name.as_str()) {
            return Err(fail(format!(
                "duplicate image name `{name}` in firmware bundle (pass distinct `names`)"
            )));
        }
    }

    // Sort deterministically by name so fan-in order never affects keys or bytes.
    pairs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.digest.cmp(&b.1.digest)));

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION).config("product", product);
    for (idx, (name, obj, _)) in pairs.iter().enumerate() {
        key = key
            .config(&format!("image.{idx}.name"), name)
            .input(&format!("image.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let mut totals = FleetTotals::default();
            let mut images = Vec::with_capacity(pairs.len());
            for (name, _, m) in &pairs {
                totals.image_count += 1;
                totals.elf_bytes = totals.elf_bytes.saturating_add(m.elf.size_bytes);
                totals.text_bytes = totals.text_bytes.saturating_add(m.elf.text_bytes);
                totals.rodata_bytes = totals.rodata_bytes.saturating_add(m.elf.rodata_bytes);
                totals.data_bytes = totals.data_bytes.saturating_add(m.elf.data_bytes);
                totals.bss_bytes = totals.bss_bytes.saturating_add(m.elf.bss_bytes);
                totals.flash_bytes = totals.flash_bytes.saturating_add(m.elf.flash_bytes);
                totals.ram_bytes = totals.ram_bytes.saturating_add(m.elf.ram_bytes);
                totals.image_bytes = totals.image_bytes.saturating_add(m.image.size_bytes);
                images.push(FleetImageEntry {
                    name: name.clone(),
                    target_triple: m.target_triple.clone(),
                    chip: m.chip.clone(),
                    flash: m.flash.clone(),
                    elf: m.elf.clone(),
                    image: m.image.clone(),
                });
            }
            let bundle = FirmwareBundle {
                format: BUNDLE_FORMAT.into(),
                version: BUNDLE_VERSION,
                product: product.to_string(),
                images,
                totals,
            };
            let json = serde_json::to_vec_pretty(&bundle)
                .map_err(|e| fail(format!("serializing bundle: {e}")))?;
            std::fs::write(work.dir().join(BUNDLE_FILE), json)
                .map_err(|e| fail(format!("writing {BUNDLE_FILE}: {e}")))?;
            let md = render_bundle_markdown(&bundle);
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["bundle"].into(),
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
    use gaia_step::{logs_dir, step_records};

    #[allow(clippy::too_many_arguments)]
    fn make_manifest(
        store: &Store,
        elf_path: &str,
        triple: &str,
        chip: &str,
        flash_size: &str,
        text: u64,
        rodata: u64,
        data: u64,
        bss: u64,
        img_bytes: u64,
        sha_digit: char,
    ) -> Artifact {
        let sha: String = std::iter::repeat_n(sha_digit, 64).collect();
        let manifest = FirmwareManifest {
            format: FIRMWARE_FORMAT.into(),
            version: FIRMWARE_VERSION,
            target_triple: Some(triple.into()),
            chip: Some(chip.into()),
            flash: Some(FlashMetadata {
                size: Some(flash_size.into()),
                mode: Some("dio".into()),
                freq: Some("40mhz".into()),
                xtal_freq: None,
            }),
            elf: ElfManifestEntry {
                path: elf_path.into(),
                size_bytes: text + rodata + data + 1000,
                sha256: sha.clone(),
                text_bytes: text,
                rodata_bytes: rodata,
                data_bytes: data,
                bss_bytes: bss,
                flash_bytes: text + rodata + data,
                ram_bytes: data + bss,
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
            object: store.put_file(&file).expect("put_file").into(),
        }
    }

    #[test]
    fn bundles_manifests_deterministically_order_independently_and_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");

        let m1_a = make_manifest(
            &store_a,
            "bin/node-a",
            "riscv32imac-unknown-none-elf",
            "mcu-a",
            "4mb",
            100_000,
            20_000,
            2_000,
            40_000,
            180_000,
            'a',
        );
        let m2_a = make_manifest(
            &store_a,
            "bin/node-b",
            "riscv32imc-unknown-none-elf",
            "mcu-b",
            "16mb",
            150_000,
            30_000,
            4_000,
            60_000,
            240_000,
            'b',
        );
        let m1_b = make_manifest(
            &store_b,
            "bin/node-a",
            "riscv32imac-unknown-none-elf",
            "mcu-a",
            "4mb",
            100_000,
            20_000,
            2_000,
            40_000,
            180_000,
            'a',
        );
        let m2_b = make_manifest(
            &store_b,
            "bin/node-b",
            "riscv32imc-unknown-none-elf",
            "mcu-b",
            "16mb",
            150_000,
            30_000,
            4_000,
            60_000,
            240_000,
            'b',
        );

        let (bun_a1, sum_a1) = bundle_manifests(
            &store_a_path.display().to_string(),
            "fleet-demo",
            "alpha,beta",
            &[m1_a.clone(), m2_a.clone()],
            &Ctx::new(),
        )
        .expect("bundle a1");

        // Reversed input order hits the exact same step key & cache!
        let (bun_a2, sum_a2) = bundle_manifests(
            &store_a_path.display().to_string(),
            "fleet-demo",
            "beta,alpha",
            &[m2_a, m1_a],
            &Ctx::new(),
        )
        .expect("bundle a2 reversed");
        assert_eq!(bun_a1.object, bun_a2.object);
        assert_eq!(sum_a1.object, sum_a2.object);

        // Fresh store produces byte-identical bundle & summary.
        let (bun_b, sum_b) = bundle_manifests(
            &store_b_path.display().to_string(),
            "fleet-demo",
            "alpha beta",
            &[m1_b, m2_b],
            &Ctx::new(),
        )
        .expect("bundle b");
        assert_eq!(bun_a1.object, bun_b.object);
        assert_eq!(sum_a1.object, sum_b.object);

        let parsed: FirmwareBundle = serde_json::from_slice(
            &std::fs::read(bun_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, BUNDLE_FORMAT);
        assert_eq!(parsed.version, BUNDLE_VERSION);
        assert_eq!(parsed.product, "fleet-demo");
        assert_eq!(parsed.totals.image_count, 2);
        assert_eq!(parsed.totals.flash_bytes, 122_000 + 184_000);
        assert_eq!(parsed.totals.ram_bytes, 42_000 + 64_000);
        assert_eq!(parsed.totals.image_bytes, 420_000);
        assert_eq!(parsed.images[0].name, "alpha");
        assert_eq!(parsed.images[1].name, "beta");

        let md = std::fs::read_to_string(sum_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Firmware Fleet Manifest: fleet-demo"), "{md}");
        assert!(md.contains("| alpha | mcu-a |"), "{md}");
        assert!(md.contains("| **Total (2)** |"), "{md}");
        assert!(
            !md.contains(&work.path().display().to_string()),
            "no host paths in markdown"
        );

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }

    #[test]
    fn refuses_empty_mismatched_duplicate_or_bad_manifests() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let s = store_path.display().to_string();

        assert!(bundle_manifests(&s, "p", "", &[], &Ctx::new()).is_err());

        let m = make_manifest(
            &store,
            "bin/fw",
            "riscv32imac-unknown-none-elf",
            "mcu-a",
            "4mb",
            100,
            20,
            4,
            8,
            256,
            'c',
        );
        assert!(bundle_manifests(&s, "", "", std::slice::from_ref(&m), &Ctx::new()).is_err());
        assert!(bundle_manifests(&s, "p", "a,b", std::slice::from_ref(&m), &Ctx::new()).is_err());
        assert!(
            bundle_manifests(&s, "p", "dup,dup", &[m.clone(), m.clone()], &Ctx::new()).is_err()
        );
        // Empty `names` derives `fw` from both -> duplicate refused.
        assert!(bundle_manifests(&s, "p", "", &[m.clone(), m], &Ctx::new()).is_err());
        // Non-manifest JSON artifact is refused.
        let bad_file = work.path().join("bad.json");
        std::fs::write(&bad_file, r#"{"format":"other","version":1}"#).expect("write");
        let bad = Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: store.put_file(&bad_file).expect("put").into(),
        };
        assert!(bundle_manifests(&s, "p", "bad", &[bad], &Ctx::new()).is_err());
    }
}
