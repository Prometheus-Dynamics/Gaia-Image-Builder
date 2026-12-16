//! `gaia.report.firmware`: deterministic OTA / flashing manifest for a
//! bare-metal firmware image.
//!
//! Combines the ELF size report from `gaia.size.elf` (sections, flash/RAM
//! bytes, ELF SHA-256) with the packed firmware image artifact (kind, byte
//! size, SHA-256) and declared target/chip/flash metadata into a sorted,
//! host-path-free JSON manifest (`manifest.json`).

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "gaia.report.firmware";
const RECIPE_VERSION: u32 = 1;
const MANIFEST_FILE: &str = "manifest.json";

/// Schema identifier of [`FirmwareManifest`].
pub const FIRMWARE_FORMAT: &str = "gaia.firmware-manifest";
/// Schema version of [`FirmwareManifest`].
pub const FIRMWARE_VERSION: u32 = 1;

/// Subset of `gaia.elf-size` JSON consumed from `gaia.size.elf`.
#[derive(Debug, Deserialize)]
struct ElfSizeInput {
    format: String,
    version: u32,
    elf: String,
    elf_sha256: String,
    elf_bytes: u64,
    text_bytes: u64,
    rodata_bytes: u64,
    data_bytes: u64,
    bss_bytes: u64,
    flash_bytes: u64,
    ram_bytes: u64,
}

/// Optional flash geometry recorded in the firmware manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freq: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xtal_freq: Option<String>,
}

/// ELF provenance and static flash/RAM footprint recorded in the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElfManifestEntry {
    pub path: String,
    pub size_bytes: u64,
    pub sha256: String,
    pub text_bytes: u64,
    pub rodata_bytes: u64,
    pub data_bytes: u64,
    pub bss_bytes: u64,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
}

/// Packed flashable image provenance recorded in the manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageManifestEntry {
    pub kind: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Deterministic firmware manifest (`manifest.json`), suitable for flashing
/// scripts and OTA metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareManifest {
    pub format: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash: Option<FlashMetadata>,
    pub elf: ElfManifestEntry,
    pub image: ImageManifestEntry,
}

fn non_empty(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Emits a deterministic `manifest.json` artifact for one bare-metal firmware
/// image from its `gaia.size.elf` report and packed image artifact.
#[node(
    id = "gaia.report.firmware",
    inputs(
        store,
        elf_report,
        image,
        target_triple,
        chip,
        flash_size,
        flash_mode,
        flash_freq,
        xtal_freq
    ),
    outputs(manifest)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_firmware(
    store: &str,
    elf_report: Artifact,
    image: Artifact,
    target_triple: &str,
    chip: &str,
    flash_size: &str,
    flash_mode: &str,
    flash_freq: &str,
    xtal_freq: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let report_obj = elf_report
        .object
        .object_ref()
        .ok_or_else(|| fail("elf_report is not in the store".into()))?;
    let image_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("image is not in the store".into()))?;
    let report_path = store.path(&report_obj);
    let image_path = store.path(&image_obj);

    let target_triple = non_empty(target_triple);
    let chip = non_empty(chip);
    let flash_size = non_empty(flash_size);
    let flash_mode = non_empty(flash_mode);
    let flash_freq = non_empty(flash_freq);
    let xtal_freq = non_empty(xtal_freq);
    let image_kind = image.kind.to_string();

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("target_triple", target_triple.as_deref().unwrap_or(""))
        .config("chip", chip.as_deref().unwrap_or(""))
        .config("flash_size", flash_size.as_deref().unwrap_or(""))
        .config("flash_mode", flash_mode.as_deref().unwrap_or(""))
        .config("flash_freq", flash_freq.as_deref().unwrap_or(""))
        .config("xtal_freq", xtal_freq.as_deref().unwrap_or(""))
        .config("image_kind", &image_kind)
        .input("elf_report", report_obj.digest)
        .input("image", image_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("manifest", Path::new(MANIFEST_FILE))],
        |work| {
            let report_bytes = std::fs::read(&report_path)
                .map_err(|e| fail(format!("reading elf_report: {e}")))?;
            let elf: ElfSizeInput = serde_json::from_slice(&report_bytes)
                .map_err(|e| fail(format!("parsing elf_report: {e}")))?;
            if elf.format != "gaia.elf-size" || elf.version != 1 {
                return Err(fail(format!(
                    "elf_report has format `{}` version {}, expected `gaia.elf-size` version 1",
                    elf.format, elf.version
                )));
            }
            let image_size = std::fs::metadata(&image_path)
                .map_err(|e| fail(format!("stat image: {e}")))?
                .len();
            let flash = if flash_size.is_some()
                || flash_mode.is_some()
                || flash_freq.is_some()
                || xtal_freq.is_some()
            {
                Some(FlashMetadata {
                    size: flash_size.clone(),
                    mode: flash_mode.clone(),
                    freq: flash_freq.clone(),
                    xtal_freq: xtal_freq.clone(),
                })
            } else {
                None
            };
            let manifest = FirmwareManifest {
                format: FIRMWARE_FORMAT.into(),
                version: FIRMWARE_VERSION,
                target_triple: target_triple.clone(),
                chip: chip.clone(),
                flash,
                elf: ElfManifestEntry {
                    path: elf.elf,
                    size_bytes: elf.elf_bytes,
                    sha256: elf.elf_sha256,
                    text_bytes: elf.text_bytes,
                    rodata_bytes: elf.rodata_bytes,
                    data_bytes: elf.data_bytes,
                    bss_bytes: elf.bss_bytes,
                    flash_bytes: elf.flash_bytes,
                    ram_bytes: elf.ram_bytes,
                },
                image: ImageManifestEntry {
                    kind: image_kind.clone(),
                    size_bytes: image_size,
                    sha256: image_obj.digest.hex(),
                },
            };
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing manifest: {e}")))?;
            std::fs::write(work.dir().join(MANIFEST_FILE), json)
                .map_err(|e| fail(format!("writing {MANIFEST_FILE}: {e}")))
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("manifest"),
        object: made.outputs["manifest"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{logs_dir, step_records};

    fn put_file(store: &Store, bytes: &[u8], kind: &str) -> Artifact {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("item");
        std::fs::write(&file, bytes).expect("write");
        Artifact {
            kind: ArtifactKind::parse(kind),
            object: store.put_file(&file).expect("put_file").into(),
        }
    }

    const SAMPLE_ELF_REPORT: &str = r#"{
        "format": "gaia.elf-size",
        "version": 1,
        "elf": "bin/fw",
        "elf_sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "elf_bytes": 12345,
        "text_bytes": 4000,
        "rodata_bytes": 1000,
        "data_bytes": 256,
        "bss_bytes": 2048,
        "flash_bytes": 5256,
        "ram_bytes": 2304
    }"#;

    #[test]
    fn emits_deterministic_manifest_caches_and_reproduces_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");

        let rep_a = put_file(&store_a, SAMPLE_ELF_REPORT.as_bytes(), "report");
        let img_a = put_file(&store_a, b"PACKED-BIN-DATA", "bin");
        let rep_b = put_file(&store_b, SAMPLE_ELF_REPORT.as_bytes(), "report");
        let img_b = put_file(&store_b, b"PACKED-BIN-DATA", "bin");

        let run = |store_dir: &Path, rep: Artifact, img: Artifact| {
            report_firmware(
                &store_dir.display().to_string(),
                rep,
                img,
                "riscv32imac-unknown-none-elf",
                "esp32c5",
                "4mb",
                "dio",
                "40mhz",
                "48mhz",
                &Ctx::new(),
            )
            .expect("manifest")
        };

        let m_a1 = run(&store_a_path, rep_a.clone(), img_a.clone());
        let m_a2 = run(&store_a_path, rep_a, img_a);
        let m_b = run(&store_b_path, rep_b, img_b);

        assert_eq!(m_a1.kind, ArtifactKind::Other("manifest".into()));
        assert_eq!(m_a1.object, m_a2.object);
        assert_eq!(m_a1.object, m_b.object);

        let parsed: FirmwareManifest = serde_json::from_slice(
            &std::fs::read(m_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, FIRMWARE_FORMAT);
        assert_eq!(parsed.version, FIRMWARE_VERSION);
        assert_eq!(
            parsed.target_triple.as_deref(),
            Some("riscv32imac-unknown-none-elf")
        );
        assert_eq!(parsed.chip.as_deref(), Some("esp32c5"));
        assert_eq!(parsed.elf.flash_bytes, 5256);
        assert_eq!(parsed.elf.ram_bytes, 2304);
        assert_eq!(parsed.image.kind, "bin");
        assert_eq!(parsed.image.size_bytes, 15);
        assert_eq!(parsed.image.sha256.len(), 64);

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().map(|r| r.made).collect();
        assert_eq!(made, [true, false]);
    }

    #[test]
    fn refuses_unexpected_report_format() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_path = work.path().join("store");
        let store = Store::open(&store_path).expect("store");
        let bad_rep = put_file(&store, br#"{"format":"other","version":1,"elf":"x","elf_sha256":"0","elf_bytes":1,"text_bytes":0,"rodata_bytes":0,"data_bytes":0,"bss_bytes":0,"flash_bytes":0,"ram_bytes":0}"#, "report");
        let img = put_file(&store, b"BIN", "bin");
        let err = report_firmware(
            &store_path.display().to_string(),
            bad_rep,
            img,
            "",
            "",
            "",
            "",
            "",
            "",
            &Ctx::new(),
        )
        .expect_err("bad format refused");
        assert!(err.to_string().contains("gaia.elf-size"), "{err}");
    }
}
