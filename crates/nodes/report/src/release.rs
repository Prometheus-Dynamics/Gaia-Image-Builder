//! `gaia.report.firmware-release`: assembles a deterministic, content-addressed
//! firmware release `Tree` ready for OTA servers or release tarballs, plus its
//! standalone `SHA256SUMS` `Artifact` (`checksums`) ready to wire directly into
//! `gaia.sign` and `gaia.verify`.
//!
//! Layout of the emitted `Tree`:
//! - `SHA256SUMS` (canonical sorted `<sha256>  <relpath>\n`, GNU `sha256sum -c` compatible)
//! - `bundle-verify.json` (`gaia.firmware-bundle-verify` v1)
//! - `fleet-manifest.json` (`gaia.firmware-bundle` v1)
//! - `fleet-summary.md` (fleet Markdown summary table)
//! - `images/<name>.<kind>` (every verified packed image, sorted by name)
//! - `sbom.json` (optional `gaia.cargo-sbom` v1, when `sbom` input is wired)
//!
//! Zero host paths, zero timestamps, fixed file permissions (`0o644` files,
//! `0o755` directories), fan-in order independent, and byte-identical across
//! fresh stores.

use crate::bundle::{BUNDLE_FORMAT, BUNDLE_VERSION, FirmwareBundle};
use crate::bundle_check::{BUNDLE_VERIFY_FORMAT, BUNDLE_VERIFY_VERSION, BundleVerifyReport};
use crate::clip_bundle::{
    CLIP_BUNDLE_FORMAT, CLIP_BUNDLE_VERSION, ClipManifest, validate_frame_geometry,
};
use crate::firmware_sbom::{
    FIRMWARE_SBOM_RELEASE_FILE, FirmwareSbom, SbomVerifyPolicy, validate_firmware_sbom,
};
use crate::flash_manifest::{
    FLASH_MANIFEST_FILE, FLASH_MANIFEST_FORMAT, FLASH_MANIFEST_VERSION, FlashManifest,
    verify_flash_manifest_in_tree,
};
use crate::ota_manifest::{
    OTA_CATALOG_FILE, OTA_CATALOG_FORMAT, OTA_CATALOG_VERSION, OtaCatalog,
    verify_ota_manifest_in_tree,
};
use crate::sbom::{CargoSbom, SBOM_FORMAT, SBOM_VERSION};
use crate::web_bundle::{WebBundleManifest, validate_web_bundle_manifest};
use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.report.firmware-release";
const RECIPE_VERSION: u32 = 14;
const RELEASE_DIR: &str = "release";
const SUMS_FILE: &str = "SHA256SUMS";
const SECTION_MAP_FILE: &str = "section-map.json";
const SECTION_MAP_FORMAT: &str = "gaia.section-map";
const SECTION_MAP_VERSION: u32 = 1;
/// Canonical filename of an embedded `gaia.clip-bundle` v1 manifest inside a release tree.
pub const CLIP_MANIFEST_RELEASE_FILE: &str = "clip-manifest.json";
/// Canonical filename of an embedded `gaia.elf-repro` v1 report inside a release tree.
pub const ELF_REPRO_RELEASE_FILE: &str = "elf-repro.json";
/// Canonical filename of an embedded `gaia.web-bundle` v1 manifest inside a release tree.
pub const WEB_BUNDLE_MANIFEST_RELEASE_FILE: &str = "web-bundle.json";
/// Canonical filename of an embedded `gaia.image-inspect` v1 report inside a release tree.
pub const IMAGE_INSPECT_RELEASE_FILE: &str = "image-inspect.json";
/// Canonical filename of an embedded visual flash-map SVG inside a release tree.
pub const IMAGE_INSPECT_SVG_RELEASE_FILE: &str = "image-inspect.svg";
/// Canonical filename of an embedded `gaia.bloat-diff` v1 report inside a release tree.
pub const BLOAT_DIFF_RELEASE_FILE: &str = "bloat-diff.json";
/// Canonical filename of an embedded Flash bloat waterfall SVG inside a release tree.
pub const BLOAT_DIFF_SVG_RELEASE_FILE: &str = "bloat-diff.svg";
/// Canonical filename of an embedded `gaia.symbol-audit` v1 report inside a release tree.
pub const SYMBOL_AUDIT_RELEASE_FILE: &str = "symbol-audit.json";
const ELF_REPRO_FORMAT: &str = "gaia.elf-repro";
const ELF_REPRO_VERSION: u32 = 1;
const IMAGE_INSPECT_FORMAT: &str = "gaia.image-inspect";
const IMAGE_INSPECT_VERSION: u32 = 1;
const BLOAT_DIFF_FORMAT: &str = "gaia.bloat-diff";
const BLOAT_DIFF_VERSION: u32 = 1;
const SYMBOL_AUDIT_FORMAT: &str = "gaia.symbol-audit";
const SYMBOL_AUDIT_VERSION: u32 = 1;
/// Canonical filename of an embedded `gaia.memory-budget` v1 report inside a release tree.
pub const MEMORY_BUDGET_RELEASE_FILE: &str = "memory-budget.json";
/// Canonical filename of an embedded dark-mode memory-region headroom SVG inside a release tree.
pub const MEMORY_BUDGET_SVG_RELEASE_FILE: &str = "memory-budget.svg";
const MEMORY_BUDGET_FORMAT: &str = "gaia.memory-budget";
const MEMORY_BUDGET_VERSION: u32 = 1;
/// Canonical filename of an embedded `gaia.stack-budget` v1 report inside a release tree.
pub const STACK_BUDGET_RELEASE_FILE: &str = "stack-budget.json";
/// Canonical filename of an embedded dark-mode stack-frame budget SVG inside a release tree.
pub const STACK_BUDGET_SVG_RELEASE_FILE: &str = "stack-budget.svg";
const STACK_BUDGET_FORMAT: &str = "gaia.stack-budget";
const STACK_BUDGET_VERSION: u32 = 1;
/// Canonical filename of an embedded `gaia.elf-strings-audit` v1 report inside a release tree.
pub const ELF_STRINGS_AUDIT_RELEASE_FILE: &str = "elf-strings-audit.json";
const ELF_STRINGS_AUDIT_FORMAT: &str = "gaia.elf-strings-audit";
const ELF_STRINGS_AUDIT_VERSION: u32 = 1;

/// Optional companion manifests and verification reports embedded into a
/// `gaia.report.firmware-release` tree and covered by `SHA256SUMS`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ReleaseExtras<'a> {
    pub sbom: Option<&'a Artifact>,
    pub flash_manifest: Option<&'a Artifact>,
    pub ota_manifest: Option<&'a Artifact>,
    pub section_map: Option<&'a Artifact>,
    pub clip_bundle_manifest: Option<&'a Artifact>,
    pub elf_repro: Option<&'a Artifact>,
    pub web_bundle_manifest: Option<&'a Artifact>,
    pub image_inspect: Option<&'a Artifact>,
    pub image_inspect_svg: Option<&'a Artifact>,
    pub bloat_diff: Option<&'a Artifact>,
    pub bloat_diff_svg: Option<&'a Artifact>,
    pub symbol_audit: Option<&'a Artifact>,
    pub firmware_sbom: Option<&'a Artifact>,
    pub memory_budget: Option<&'a Artifact>,
    pub memory_budget_svg: Option<&'a Artifact>,
    pub stack_budget: Option<&'a Artifact>,
    pub stack_budget_svg: Option<&'a Artifact>,
    pub elf_strings_audit: Option<&'a Artifact>,
}

fn parse_names(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_ascii_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn safe_token(label: &str, value: &str) -> Result<(), String> {
    let ok = !value.is_empty()
        && value != "."
        && value != ".."
        && !value.contains('/')
        && !value.contains('\\')
        && !value.contains('\0')
        && !value.chars().any(char::is_whitespace);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "unsafe {label} `{value}` in firmware release bundle"
        ))
    }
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

/// Assembles `fleet-manifest.json`, `fleet-summary.md`, `bundle-verify.json`,
/// verified packed `images/<name>.<kind>`, optional `sbom.json`
/// (`gaia.cargo-sbom` v1), and a canonical sorted `SHA256SUMS` into one
/// content-addressed release `Tree`, plus the standalone `sha256sums`
/// `Artifact` for direct signing with `gaia.sign`.
#[node(
    id = "gaia.report.firmware-release",
    inputs(
        store,
        bundle,
        summary,
        verify,
        names,
        images,
        sbom,
        flash_manifest,
        ota_manifest,
        section_map,
        clip_bundle_manifest,
        elf_repro,
        web_bundle_manifest,
        image_inspect,
        image_inspect_svg,
        bloat_diff,
        bloat_diff_svg,
        symbol_audit,
        firmware_sbom,
        memory_budget,
        memory_budget_svg,
        stack_budget,
        stack_budget_svg,
        elf_strings_audit
    ),
    outputs(release, sha256sums)
)]
#[allow(clippy::too_many_arguments)]
pub fn report_firmware_release(
    store: &str,
    bundle: Artifact,
    summary: Artifact,
    verify: Artifact,
    names: &str,
    images: FanIn<'_, Artifact>,
    sbom: Option<&Artifact>,
    flash_manifest: Option<&Artifact>,
    ota_manifest: Option<&Artifact>,
    section_map: Option<&Artifact>,
    clip_bundle_manifest: Option<&Artifact>,
    elf_repro: Option<&Artifact>,
    web_bundle_manifest: Option<&Artifact>,
    image_inspect: Option<&Artifact>,
    image_inspect_svg: Option<&Artifact>,
    bloat_diff: Option<&Artifact>,
    bloat_diff_svg: Option<&Artifact>,
    symbol_audit: Option<&Artifact>,
    firmware_sbom: Option<&Artifact>,
    memory_budget: Option<&Artifact>,
    memory_budget_svg: Option<&Artifact>,
    stack_budget: Option<&Artifact>,
    stack_budget_svg: Option<&Artifact>,
    elf_strings_audit: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let list: Vec<Artifact> = images.iter().map(|a| (*a).clone()).collect();
    build_firmware_release_with_extras(
        store,
        &bundle,
        &summary,
        &verify,
        names,
        &list,
        &ReleaseExtras {
            sbom,
            flash_manifest,
            ota_manifest,
            section_map,
            clip_bundle_manifest,
            elf_repro,
            web_bundle_manifest,
            image_inspect,
            image_inspect_svg,
            bloat_diff,
            bloat_diff_svg,
            symbol_audit,
            firmware_sbom,
            memory_budget,
            memory_budget_svg,
            stack_budget,
            stack_budget_svg,
            elf_strings_audit,
        },
        cx,
    )
}

/// [`report_firmware_release`] on a slice of packed image artifacts and an
/// optional Cargo SBOM artifact.
#[allow(clippy::too_many_arguments)]
pub fn build_firmware_release(
    store: &str,
    bundle: &Artifact,
    summary: &Artifact,
    verify: &Artifact,
    names: &str,
    images: &[Artifact],
    sbom: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    build_firmware_release_with_extras(
        store,
        bundle,
        summary,
        verify,
        names,
        images,
        &ReleaseExtras {
            sbom,
            ..Default::default()
        },
        cx,
    )
}

/// [`report_firmware_release`] on a slice of packed image artifacts, an
/// optional Cargo SBOM artifact, and an optional `gaia.flash-manifest` v1
/// artifact (`flash-manifest.json`).
#[allow(clippy::too_many_arguments)]
pub fn build_firmware_release_with_flash(
    store: &str,
    bundle: &Artifact,
    summary: &Artifact,
    verify: &Artifact,
    names: &str,
    images: &[Artifact],
    sbom: Option<&Artifact>,
    flash_manifest: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    build_firmware_release_with_extras(
        store,
        bundle,
        summary,
        verify,
        names,
        images,
        &ReleaseExtras {
            sbom,
            flash_manifest,
            ..Default::default()
        },
        cx,
    )
}

/// [`report_firmware_release`] on a slice of packed image artifacts with
/// optional Cargo SBOM (`sbom.json`), `gaia.flash-manifest` v1
/// (`flash-manifest.json`), and `gaia.ota-manifest` v1 (`ota-manifest.json`).
#[allow(clippy::too_many_arguments)]
pub fn build_firmware_release_full(
    store: &str,
    bundle: &Artifact,
    summary: &Artifact,
    verify: &Artifact,
    names: &str,
    images: &[Artifact],
    sbom: Option<&Artifact>,
    flash_manifest: Option<&Artifact>,
    ota_manifest: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    build_firmware_release_with_extras(
        store,
        bundle,
        summary,
        verify,
        names,
        images,
        &ReleaseExtras {
            sbom,
            flash_manifest,
            ota_manifest,
            ..Default::default()
        },
        cx,
    )
}

/// [`report_firmware_release`] with optional `sbom.json`, `flash-manifest.json`,
/// `ota-manifest.json`, and `section-map.json` (`gaia.section-map` v1).
#[allow(clippy::too_many_arguments)]
pub fn build_firmware_release_with_section_map(
    store: &str,
    bundle: &Artifact,
    summary: &Artifact,
    verify: &Artifact,
    names: &str,
    images: &[Artifact],
    sbom: Option<&Artifact>,
    flash_manifest: Option<&Artifact>,
    ota_manifest: Option<&Artifact>,
    section_map: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    build_firmware_release_with_extras(
        store,
        bundle,
        summary,
        verify,
        names,
        images,
        &ReleaseExtras {
            sbom,
            flash_manifest,
            ota_manifest,
            section_map,
            ..Default::default()
        },
        cx,
    )
}

/// [`report_firmware_release`] with all optional companion artifacts configured
/// via [`ReleaseExtras`] (`sbom.json`, `flash-manifest.json`,
/// `ota-manifest.json`, `section-map.json`, `clip-manifest.json`, and
/// `elf-repro.json`).
#[allow(clippy::too_many_arguments)]
pub fn build_firmware_release_with_extras(
    store: &str,
    bundle: &Artifact,
    summary: &Artifact,
    verify: &Artifact,
    names: &str,
    images: &[Artifact],
    extras: &ReleaseExtras<'_>,
    cx: &Ctx,
) -> Result<(Tree, Artifact), StepError> {
    let ReleaseExtras {
        sbom,
        flash_manifest,
        ota_manifest,
        section_map,
        clip_bundle_manifest,
        elf_repro,
        web_bundle_manifest,
        image_inspect,
        image_inspect_svg,
        bloat_diff,
        bloat_diff_svg,
        symbol_audit,
        firmware_sbom,
        memory_budget,
        memory_budget_svg,
        stack_budget,
        stack_budget_svg,
        elf_strings_audit,
    } = *extras;
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);

    let bundle_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` artifact is not in the store".into()))?;
    let summary_obj = summary
        .object
        .object_ref()
        .ok_or_else(|| fail("`summary` artifact is not in the store".into()))?;
    let verify_obj = verify
        .object
        .object_ref()
        .ok_or_else(|| fail("`verify` artifact is not in the store".into()))?;

    let bundle_raw =
        std::fs::read(store.path(&bundle_obj)).map_err(|e| fail(format!("reading bundle: {e}")))?;
    let parsed_bundle: FirmwareBundle =
        serde_json::from_slice(&bundle_raw).map_err(|e| fail(format!("parsing bundle: {e}")))?;
    if parsed_bundle.format != BUNDLE_FORMAT || parsed_bundle.version != BUNDLE_VERSION {
        return Err(fail(format!(
            "bundle has format `{}` version {}, expected `{BUNDLE_FORMAT}` version {BUNDLE_VERSION}",
            parsed_bundle.format, parsed_bundle.version
        )));
    }
    if parsed_bundle.images.is_empty() {
        return Err(fail("bundle contains no images".into()));
    }

    let verify_raw = std::fs::read(store.path(&verify_obj))
        .map_err(|e| fail(format!("reading verify report: {e}")))?;
    let parsed_verify: BundleVerifyReport = serde_json::from_slice(&verify_raw)
        .map_err(|e| fail(format!("parsing verify report: {e}")))?;
    if parsed_verify.format != BUNDLE_VERIFY_FORMAT
        || parsed_verify.version != BUNDLE_VERIFY_VERSION
    {
        return Err(fail(format!(
            "verify report has format `{}` version {}, expected `{BUNDLE_VERIFY_FORMAT}` version {BUNDLE_VERIFY_VERSION}",
            parsed_verify.format, parsed_verify.version
        )));
    }
    if !parsed_verify.verified {
        return Err(fail("verify report is not marked verified".into()));
    }
    let bundle_sha = bundle_obj.digest.hex();
    if parsed_verify.bundle_sha256 != bundle_sha {
        return Err(fail(format!(
            "verify report is for bundle {}, not {}",
            parsed_verify.bundle_sha256, bundle_sha
        )));
    }
    if parsed_verify.product != parsed_bundle.product {
        return Err(fail(format!(
            "verify report product `{}` does not match bundle product `{}`",
            parsed_verify.product, parsed_bundle.product
        )));
    }

    let given_names = parse_names(names);
    if !given_names.is_empty() && given_names.len() != images.len() {
        return Err(fail(format!(
            "`names` lists {} image name(s), but {} image artifact(s) were given",
            given_names.len(),
            images.len()
        )));
    }
    if given_names.is_empty() && images.len() != parsed_bundle.images.len() {
        return Err(fail(format!(
            "bundle lists {} image(s), but {} image artifact(s) were given (pass `names` to map explicitly)",
            parsed_bundle.images.len(),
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
            parsed_bundle.images[idx].name.clone()
        };
        if image_map.insert(name.clone(), obj).is_some() {
            return Err(fail(format!(
                "duplicate image name `{name}` in `names` input"
            )));
        }
    }

    let sbom_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(sbom_art) = sbom {
        let obj = sbom_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`sbom` artifact is not in the store".into()))?;
        let raw =
            std::fs::read(store.path(&obj)).map_err(|e| fail(format!("reading sbom: {e}")))?;
        let parsed: CargoSbom =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing sbom: {e}")))?;
        if parsed.format != SBOM_FORMAT || parsed.version != SBOM_VERSION {
            return Err(fail(format!(
                "sbom has format `{}` version {}, expected `{SBOM_FORMAT}` version {SBOM_VERSION}",
                parsed.format, parsed.version
            )));
        }
        Some((obj, raw))
    } else {
        None
    };

    let flash_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(fm_art) =
        flash_manifest
    {
        let obj = fm_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`flash_manifest` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading flash_manifest: {e}")))?;
        let parsed: FlashManifest = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing flash_manifest: {e}")))?;
        if parsed.format != FLASH_MANIFEST_FORMAT || parsed.version != FLASH_MANIFEST_VERSION {
            return Err(fail(format!(
                "flash_manifest has format `{}` version {}, expected `{FLASH_MANIFEST_FORMAT}` version {FLASH_MANIFEST_VERSION}",
                parsed.format, parsed.version
            )));
        }
        if parsed.product != parsed_bundle.product {
            return Err(fail(format!(
                "flash_manifest product `{}` does not match bundle product `{}`",
                parsed.product, parsed_bundle.product
            )));
        }
        Some((obj, raw))
    } else {
        None
    };

    let ota_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(ota_art) = ota_manifest
    {
        let obj = ota_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`ota_manifest` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading ota_manifest: {e}")))?;
        let parsed: OtaCatalog =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing ota_manifest: {e}")))?;
        if parsed.format != OTA_CATALOG_FORMAT || parsed.version != OTA_CATALOG_VERSION {
            return Err(fail(format!(
                "ota_manifest has format `{}` version {}, expected `{OTA_CATALOG_FORMAT}` version {OTA_CATALOG_VERSION}",
                parsed.format, parsed.version
            )));
        }
        if parsed.product != parsed_bundle.product {
            return Err(fail(format!(
                "ota_manifest product `{}` does not match bundle product `{}`",
                parsed.product, parsed_bundle.product
            )));
        }
        Some((obj, raw))
    } else {
        None
    };

    let smap_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(sm_art) = section_map {
        let obj = sm_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`section_map` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading section_map: {e}")))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing section_map: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(SECTION_MAP_FORMAT) || ver != Some(u64::from(SECTION_MAP_VERSION)) {
            return Err(fail(format!(
                "section_map has format {fmt:?} version {ver:?}, expected `{SECTION_MAP_FORMAT}` version {SECTION_MAP_VERSION}"
            )));
        }
        Some((obj, raw))
    } else {
        None
    };

    let clip_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(clip_art) =
        clip_bundle_manifest
    {
        let obj = clip_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`clip_bundle_manifest` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading clip_bundle_manifest: {e}")))?;
        let parsed: ClipManifest = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing clip_bundle_manifest: {e}")))?;
        if parsed.format != CLIP_BUNDLE_FORMAT || parsed.version != CLIP_BUNDLE_VERSION {
            return Err(fail(format!(
                "clip_bundle_manifest has format `{}` version {}, expected `{CLIP_BUNDLE_FORMAT}` version {CLIP_BUNDLE_VERSION}",
                parsed.format, parsed.version
            )));
        }
        if parsed.frame_count == 0 || parsed.frames.len() != parsed.frame_count as usize {
            return Err(fail(format!(
                "clip_bundle_manifest declares {} frame(s), but lists {}",
                parsed.frame_count,
                parsed.frames.len()
            )));
        }
        validate_frame_geometry(
            &parsed.fourcc,
            parsed.width,
            parsed.height,
            parsed.frame_bytes,
        )
        .map_err(|e| fail(format!("clip_bundle_manifest geometry invalid: {e}")))?;
        let expected_total = parsed
            .frame_bytes
            .saturating_mul(u64::from(parsed.frame_count));
        if parsed.total_bytes != expected_total {
            return Err(fail(format!(
                "clip_bundle_manifest total_bytes={} does not match frame_bytes * frame_count ({expected_total})",
                parsed.total_bytes
            )));
        }
        Some((obj, raw))
    } else {
        None
    };

    let repro_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(repro_art) = elf_repro
    {
        let obj = repro_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`elf_repro` artifact is not in the store".into()))?;
        let raw =
            std::fs::read(store.path(&obj)).map_err(|e| fail(format!("reading elf_repro: {e}")))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing elf_repro: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(ELF_REPRO_FORMAT) || ver != Some(u64::from(ELF_REPRO_VERSION)) {
            return Err(fail(format!(
                "elf_repro has format {fmt:?} version {ver:?}, expected `{ELF_REPRO_FORMAT}` version {ELF_REPRO_VERSION}"
            )));
        }
        let reproducible = val
            .get("reproducible")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| fail("elf_repro is missing boolean `reproducible` field".into()))?;
        if !reproducible {
            return Err(fail(
                "elf_repro report is not reproducible (`reproducible: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let web_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(web_art) = web_bundle_manifest {
            let obj = web_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`web_bundle_manifest` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading web_bundle_manifest: {e}")))?;
            let parsed: WebBundleManifest = serde_json::from_slice(&raw)
                .map_err(|e| fail(format!("parsing web_bundle_manifest: {e}")))?;
            validate_web_bundle_manifest(&parsed)
                .map_err(|e| fail(format!("web_bundle_manifest invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let inspect_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(insp_art) =
        image_inspect
    {
        let obj = insp_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`image_inspect` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading image_inspect: {e}")))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing image_inspect: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(IMAGE_INSPECT_FORMAT) || ver != Some(u64::from(IMAGE_INSPECT_VERSION)) {
            return Err(fail(format!(
                "image_inspect has format {fmt:?} version {ver:?}, expected `{IMAGE_INSPECT_FORMAT}` version {IMAGE_INSPECT_VERSION}"
            )));
        }
        if val.get("verified").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "image_inspect report is not marked `verified: true`".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let inspect_svg_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(svg_art) = image_inspect_svg {
            let obj = svg_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`image_inspect_svg` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading image_inspect_svg: {e}")))?;
            let text = std::str::from_utf8(&raw)
                .map_err(|_| fail("image_inspect_svg is not valid UTF-8".into()))?;
            crate::release_html::sanitize_inline_svg(text)
                .map_err(|e| fail(format!("image_inspect_svg invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let bloat_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(bd_art) = bloat_diff {
        let obj = bd_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`bloat_diff` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading bloat_diff: {e}")))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing bloat_diff: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(BLOAT_DIFF_FORMAT) || ver != Some(u64::from(BLOAT_DIFF_VERSION)) {
            return Err(fail(format!(
                "bloat_diff has format {fmt:?} version {ver:?}, expected `{BLOAT_DIFF_FORMAT}` version {BLOAT_DIFF_VERSION}"
            )));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "bloat_diff report failed regression caps (`passed: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let bloat_svg_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(svg_art) = bloat_diff_svg {
            let obj = svg_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`bloat_diff_svg` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading bloat_diff_svg: {e}")))?;
            let text = std::str::from_utf8(&raw)
                .map_err(|_| fail("bloat_diff_svg is not valid UTF-8".into()))?;
            crate::release_html::sanitize_inline_svg(text)
                .map_err(|e| fail(format!("bloat_diff_svg invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let audit_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(sa_art) = symbol_audit
    {
        let obj = sa_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`symbol_audit` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading symbol_audit: {e}")))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing symbol_audit: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(SYMBOL_AUDIT_FORMAT) || ver != Some(u64::from(SYMBOL_AUDIT_VERSION)) {
            return Err(fail(format!(
                "symbol_audit has format {fmt:?} version {ver:?}, expected `{SYMBOL_AUDIT_FORMAT}` version {SYMBOL_AUDIT_VERSION}"
            )));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "symbol_audit report failed hot-path audit (`passed: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let fw_sbom_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(fs_art) = firmware_sbom {
            let obj = fs_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`firmware_sbom` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading firmware_sbom: {e}")))?;
            let parsed: FirmwareSbom = serde_json::from_slice(&raw)
                .map_err(|e| fail(format!("parsing firmware_sbom: {e}")))?;
            validate_firmware_sbom(&parsed, None, None, &SbomVerifyPolicy::default())
                .map_err(|e| fail(format!("firmware_sbom invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let mem_budget_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(mb_art) =
        memory_budget
    {
        let obj = mb_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`memory_budget` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading memory_budget: {e}")))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing memory_budget: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(MEMORY_BUDGET_FORMAT) || ver != Some(u64::from(MEMORY_BUDGET_VERSION)) {
            return Err(fail(format!(
                "memory_budget has format {fmt:?} version {ver:?}, expected `{MEMORY_BUDGET_FORMAT}` version {MEMORY_BUDGET_VERSION}"
            )));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "memory_budget report failed region caps (`passed: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let mem_budget_svg_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(svg_art) = memory_budget_svg {
            let obj = svg_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`memory_budget_svg` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading memory_budget_svg: {e}")))?;
            let text = std::str::from_utf8(&raw)
                .map_err(|_| fail("memory_budget_svg is not valid UTF-8".into()))?;
            crate::release_html::sanitize_inline_svg(text)
                .map_err(|e| fail(format!("memory_budget_svg invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let stack_budget_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(sb_art) =
        stack_budget
    {
        let obj = sb_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`stack_budget` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading stack_budget: {e}")))?;
        let val: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|e| fail(format!("parsing stack_budget: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(STACK_BUDGET_FORMAT) || ver != Some(u64::from(STACK_BUDGET_VERSION)) {
            return Err(fail(format!(
                "stack_budget has format {fmt:?} version {ver:?}, expected `{STACK_BUDGET_FORMAT}` version {STACK_BUDGET_VERSION}"
            )));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "stack_budget report failed stack cap (`passed: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let stack_budget_svg_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> =
        if let Some(svg_art) = stack_budget_svg {
            let obj = svg_art
                .object
                .object_ref()
                .ok_or_else(|| fail("`stack_budget_svg` artifact is not in the store".into()))?;
            let raw = std::fs::read(store.path(&obj))
                .map_err(|e| fail(format!("reading stack_budget_svg: {e}")))?;
            let text = std::str::from_utf8(&raw)
                .map_err(|_| fail("stack_budget_svg is not valid UTF-8".into()))?;
            crate::release_html::sanitize_inline_svg(text)
                .map_err(|e| fail(format!("stack_budget_svg invalid: {e}")))?;
            Some((obj, raw))
        } else {
            None
        };

    let strings_audit_checked: Option<(gaia_store::ObjectRef, Vec<u8>)> = if let Some(str_art) =
        elf_strings_audit
    {
        let obj = str_art
            .object
            .object_ref()
            .ok_or_else(|| fail("`elf_strings_audit` artifact is not in the store".into()))?;
        let raw = std::fs::read(store.path(&obj))
            .map_err(|e| fail(format!("reading elf_strings_audit: {e}")))?;
        let val: serde_json::Value = serde_json::from_slice(&raw)
            .map_err(|e| fail(format!("parsing elf_strings_audit: {e}")))?;
        let fmt = val.get("format").and_then(serde_json::Value::as_str);
        let ver = val.get("version").and_then(serde_json::Value::as_u64);
        if fmt != Some(ELF_STRINGS_AUDIT_FORMAT)
            || ver != Some(u64::from(ELF_STRINGS_AUDIT_VERSION))
        {
            return Err(fail(format!(
                "elf_strings_audit has format {fmt:?} version {ver:?}, expected `{ELF_STRINGS_AUDIT_FORMAT}` version {ELF_STRINGS_AUDIT_VERSION}"
            )));
        }
        if val.get("passed").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err(fail(
                "elf_strings_audit report failed leak/bloat check (`passed: false`)".into(),
            ));
        }
        Some((obj, raw))
    } else {
        None
    };

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("bundle", bundle_obj.digest)
        .input("summary", summary_obj.digest)
        .input("verify", verify_obj.digest);
    if let Some((sbom_obj, _)) = &sbom_checked {
        key = key.input("sbom", sbom_obj.digest);
    }
    if let Some((fm_obj, _)) = &flash_checked {
        key = key.input("flash_manifest", fm_obj.digest);
    }
    if let Some((ota_obj, _)) = &ota_checked {
        key = key.input("ota_manifest", ota_obj.digest);
    }
    if let Some((sm_obj, _)) = &smap_checked {
        key = key.input("section_map", sm_obj.digest);
    }
    if let Some((clip_obj, _)) = &clip_checked {
        key = key.input("clip_bundle_manifest", clip_obj.digest);
    }
    if let Some((repro_obj, _)) = &repro_checked {
        key = key.input("elf_repro", repro_obj.digest);
    }
    if let Some((web_obj, _)) = &web_checked {
        key = key.input("web_bundle_manifest", web_obj.digest);
    }
    if let Some((insp_obj, _)) = &inspect_checked {
        key = key.input("image_inspect", insp_obj.digest);
    }
    if let Some((svg_obj, _)) = &inspect_svg_checked {
        key = key.input("image_inspect_svg", svg_obj.digest);
    }
    if let Some((bd_obj, _)) = &bloat_checked {
        key = key.input("bloat_diff", bd_obj.digest);
    }
    if let Some((bsvg_obj, _)) = &bloat_svg_checked {
        key = key.input("bloat_diff_svg", bsvg_obj.digest);
    }
    if let Some((sa_obj, _)) = &audit_checked {
        key = key.input("symbol_audit", sa_obj.digest);
    }
    if let Some((fs_obj, _)) = &fw_sbom_checked {
        key = key.input("firmware_sbom", fs_obj.digest);
    }
    if let Some((mb_obj, _)) = &mem_budget_checked {
        key = key.input("memory_budget", mb_obj.digest);
    }
    if let Some((mbs_obj, _)) = &mem_budget_svg_checked {
        key = key.input("memory_budget_svg", mbs_obj.digest);
    }
    if let Some((sb_obj, _)) = &stack_budget_checked {
        key = key.input("stack_budget", sb_obj.digest);
    }
    if let Some((sbs_obj, _)) = &stack_budget_svg_checked {
        key = key.input("stack_budget_svg", sbs_obj.digest);
    }
    if let Some((esa_obj, _)) = &strings_audit_checked {
        key = key.input("elf_strings_audit", esa_obj.digest);
    }
    for (idx, (name, obj)) in image_map.iter().enumerate() {
        key = key
            .config(&format!("image.{idx}.name"), name)
            .input(&format!("image.{idx}"), obj.digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("release", Path::new(RELEASE_DIR)),
            ("sha256sums", Path::new(SUMS_FILE)),
        ],
        |work| {
            let mut seen = BTreeSet::new();
            for entry in &parsed_bundle.images {
                safe_token("image name", &entry.name).map_err(fail)?;
                safe_token("image kind", &entry.image.kind).map_err(fail)?;
                if !seen.insert(entry.name.as_str()) {
                    return Err(fail(format!(
                        "duplicate image name `{}` in bundle",
                        entry.name
                    )));
                }
            }
            for name in image_map.keys() {
                if !seen.contains(name.as_str()) {
                    return Err(fail(format!(
                        "unexpected image `{name}` not present in bundle"
                    )));
                }
            }

            let root = work.dir().join(RELEASE_DIR);
            let images_dir = root.join("images");
            mkdir_0755(&root).map_err(fail)?;
            mkdir_0755(&images_dir).map_err(fail)?;

            let summary_raw = std::fs::read(store.path(&summary_obj))
                .map_err(|e| fail(format!("reading summary: {e}")))?;

            let mut checksums: BTreeMap<String, String> = BTreeMap::new();
            write_file_0644(&root.join("fleet-manifest.json"), &bundle_raw).map_err(fail)?;
            checksums.insert("fleet-manifest.json".into(), bundle_sha.clone());

            write_file_0644(&root.join("fleet-summary.md"), &summary_raw).map_err(fail)?;
            checksums.insert("fleet-summary.md".into(), summary_obj.digest.hex());

            write_file_0644(&root.join("bundle-verify.json"), &verify_raw).map_err(fail)?;
            checksums.insert("bundle-verify.json".into(), verify_obj.digest.hex());

            if let Some((sbom_obj, sbom_raw)) = &sbom_checked {
                write_file_0644(&root.join("sbom.json"), sbom_raw).map_err(fail)?;
                checksums.insert("sbom.json".into(), sbom_obj.digest.hex());
            }

            let mut sorted_entries: Vec<&_> = parsed_bundle.images.iter().collect();
            sorted_entries.sort_by(|a, b| a.name.cmp(&b.name));
            for entry in sorted_entries {
                let Some(obj) = image_map.get(&entry.name) else {
                    return Err(fail(format!(
                        "missing image artifact for `{}` listed in bundle",
                        entry.name
                    )));
                };
                let src = store.path(obj);
                let img_bytes = std::fs::read(&src)
                    .map_err(|e| fail(format!("reading `{}`: {e}", entry.name)))?;
                let actual_sha = file_digest(&src)
                    .map_err(|e| fail(format!("digest `{}`: {e}", entry.name)))?
                    .hex();
                if img_bytes.len() as u64 != entry.image.size_bytes
                    || actual_sha != entry.image.sha256
                {
                    return Err(fail(format!(
                        "`{}` does not match bundle entry (expected {} bytes {}, got {} bytes {})",
                        entry.name,
                        entry.image.size_bytes,
                        entry.image.sha256,
                        img_bytes.len(),
                        actual_sha
                    )));
                }
                let filename = format!("{}.{}", entry.name, entry.image.kind);
                let rel = format!("images/{filename}");
                write_file_0644(&images_dir.join(&filename), &img_bytes).map_err(fail)?;
                checksums.insert(rel, actual_sha);
            }

            if let Some((fm_obj, fm_raw)) = &flash_checked {
                let fm_sha = fm_obj.digest.hex();
                verify_flash_manifest_in_tree(&root, fm_raw, &fm_sha).map_err(fail)?;
                write_file_0644(&root.join(FLASH_MANIFEST_FILE), fm_raw).map_err(fail)?;
                checksums.insert(FLASH_MANIFEST_FILE.into(), fm_sha);
            }
            if let Some((ota_obj, ota_raw)) = &ota_checked {
                let ota_sha = ota_obj.digest.hex();
                verify_ota_manifest_in_tree(&root, ota_raw, &ota_sha).map_err(fail)?;
                write_file_0644(&root.join(OTA_CATALOG_FILE), ota_raw).map_err(fail)?;
                checksums.insert(OTA_CATALOG_FILE.into(), ota_sha);
            }
            if let Some((sm_obj, sm_raw)) = &smap_checked {
                write_file_0644(&root.join(SECTION_MAP_FILE), sm_raw).map_err(fail)?;
                checksums.insert(SECTION_MAP_FILE.into(), sm_obj.digest.hex());
            }
            if let Some((clip_obj, clip_raw)) = &clip_checked {
                write_file_0644(&root.join(CLIP_MANIFEST_RELEASE_FILE), clip_raw).map_err(fail)?;
                checksums.insert(CLIP_MANIFEST_RELEASE_FILE.into(), clip_obj.digest.hex());
            }
            if let Some((repro_obj, repro_raw)) = &repro_checked {
                write_file_0644(&root.join(ELF_REPRO_RELEASE_FILE), repro_raw).map_err(fail)?;
                checksums.insert(ELF_REPRO_RELEASE_FILE.into(), repro_obj.digest.hex());
            }
            if let Some((web_obj, web_raw)) = &web_checked {
                write_file_0644(&root.join(WEB_BUNDLE_MANIFEST_RELEASE_FILE), web_raw)
                    .map_err(fail)?;
                checksums.insert(
                    WEB_BUNDLE_MANIFEST_RELEASE_FILE.into(),
                    web_obj.digest.hex(),
                );
            }
            if let Some((insp_obj, insp_raw)) = &inspect_checked {
                write_file_0644(&root.join(IMAGE_INSPECT_RELEASE_FILE), insp_raw).map_err(fail)?;
                checksums.insert(IMAGE_INSPECT_RELEASE_FILE.into(), insp_obj.digest.hex());
            }
            if let Some((svg_obj, svg_raw)) = &inspect_svg_checked {
                write_file_0644(&root.join(IMAGE_INSPECT_SVG_RELEASE_FILE), svg_raw)
                    .map_err(fail)?;
                checksums.insert(IMAGE_INSPECT_SVG_RELEASE_FILE.into(), svg_obj.digest.hex());
            }
            if let Some((bd_obj, bd_raw)) = &bloat_checked {
                write_file_0644(&root.join(BLOAT_DIFF_RELEASE_FILE), bd_raw).map_err(fail)?;
                checksums.insert(BLOAT_DIFF_RELEASE_FILE.into(), bd_obj.digest.hex());
            }
            if let Some((bd_svg_obj, bd_svg_raw)) = &bloat_svg_checked {
                write_file_0644(&root.join(BLOAT_DIFF_SVG_RELEASE_FILE), bd_svg_raw)
                    .map_err(fail)?;
                checksums.insert(BLOAT_DIFF_SVG_RELEASE_FILE.into(), bd_svg_obj.digest.hex());
            }
            if let Some((sa_obj, sa_raw)) = &audit_checked {
                write_file_0644(&root.join(SYMBOL_AUDIT_RELEASE_FILE), sa_raw).map_err(fail)?;
                checksums.insert(SYMBOL_AUDIT_RELEASE_FILE.into(), sa_obj.digest.hex());
            }
            if let Some((fs_obj, fs_raw)) = &fw_sbom_checked {
                write_file_0644(&root.join(FIRMWARE_SBOM_RELEASE_FILE), fs_raw).map_err(fail)?;
                checksums.insert(FIRMWARE_SBOM_RELEASE_FILE.into(), fs_obj.digest.hex());
            }
            if let Some((mb_obj, mb_raw)) = &mem_budget_checked {
                write_file_0644(&root.join(MEMORY_BUDGET_RELEASE_FILE), mb_raw).map_err(fail)?;
                checksums.insert(MEMORY_BUDGET_RELEASE_FILE.into(), mb_obj.digest.hex());
            }
            if let Some((mbs_obj, mbs_raw)) = &mem_budget_svg_checked {
                write_file_0644(&root.join(MEMORY_BUDGET_SVG_RELEASE_FILE), mbs_raw)
                    .map_err(fail)?;
                checksums.insert(MEMORY_BUDGET_SVG_RELEASE_FILE.into(), mbs_obj.digest.hex());
            }
            if let Some((sb_obj, sb_raw)) = &stack_budget_checked {
                write_file_0644(&root.join(STACK_BUDGET_RELEASE_FILE), sb_raw).map_err(fail)?;
                checksums.insert(STACK_BUDGET_RELEASE_FILE.into(), sb_obj.digest.hex());
            }
            if let Some((sbs_obj, sbs_raw)) = &stack_budget_svg_checked {
                write_file_0644(&root.join(STACK_BUDGET_SVG_RELEASE_FILE), sbs_raw)
                    .map_err(fail)?;
                checksums.insert(STACK_BUDGET_SVG_RELEASE_FILE.into(), sbs_obj.digest.hex());
            }
            if let Some((esa_obj, esa_raw)) = &strings_audit_checked {
                write_file_0644(&root.join(ELF_STRINGS_AUDIT_RELEASE_FILE), esa_raw)
                    .map_err(fail)?;
                checksums.insert(ELF_STRINGS_AUDIT_RELEASE_FILE.into(), esa_obj.digest.hex());
            }

            let mut sums = String::new();
            for (rel, sha) in &checksums {
                let _ = writeln!(sums, "{sha}  {rel}");
            }
            write_file_0644(&root.join(SUMS_FILE), sums.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMS_FILE), sums.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["release"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("checksums"),
            object: made.outputs["sha256sums"].into(),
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
                size_bytes: flash + 256,
                sha256: "b".repeat(64),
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
    fn builds_reproducible_release_tree_with_sha256sums_and_refuses_stale_verify() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let (img1_a, man1_a) =
            make_image_and_manifest(&store_a, "bin/a", 12_000, 4_000, b"IMG-ALPHA");
        let (img2_a, man2_a) =
            make_image_and_manifest(&store_a, "bin/b", 18_000, 6_000, b"IMG-BETA!");
        let (img1_b, man1_b) =
            make_image_and_manifest(&store_b, "bin/a", 12_000, 4_000, b"IMG-ALPHA");
        let (img2_b, man2_b) =
            make_image_and_manifest(&store_b, "bin/b", 18_000, 6_000, b"IMG-BETA!");

        let (bun_a, sum_a) = bundle_manifests(
            &sa,
            "fleet-rel",
            "alpha,beta",
            &[man1_a, man2_a],
            &Ctx::new(),
        )
        .expect("bundle a");
        let ver_a = verify_firmware_bundle(
            &sa,
            &bun_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect("verify a");

        let (bun_b, sum_b) = bundle_manifests(
            &sb,
            "fleet-rel",
            "beta,alpha",
            &[man2_b, man1_b],
            &Ctx::new(),
        )
        .expect("bundle b");
        let ver_b = verify_firmware_bundle(
            &sb,
            &bun_b,
            "beta,alpha",
            &[img2_b.clone(), img1_b.clone()],
            0,
            0,
            &Ctx::new(),
        )
        .expect("verify b");

        // Order-independent release tree + standalone SHA256SUMS artifact + store cache hit.
        let (rel_a1, sums_a1) = build_firmware_release(
            &sa,
            &bun_a,
            &sum_a,
            &ver_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            None,
            &Ctx::new(),
        )
        .expect("release a1");
        let (rel_a2, sums_a2) = build_firmware_release(
            &sa,
            &bun_a,
            &sum_a,
            &ver_a,
            "beta,alpha",
            &[img2_a.clone(), img1_a.clone()],
            None,
            &Ctx::new(),
        )
        .expect("release a2 reversed");
        assert_eq!(rel_a1.object, rel_a2.object);
        assert_eq!(sums_a1.object, sums_a2.object);

        // Fresh store produces the exact same tree and SHA256SUMS digests.
        let (rel_b, sums_b) = build_firmware_release(
            &sb,
            &bun_b,
            &sum_b,
            &ver_b,
            "alpha beta",
            &[img1_b, img2_b],
            None,
            &Ctx::new(),
        )
        .expect("release b");
        assert_eq!(rel_a1.object, rel_b.object);
        assert_eq!(sums_a1.object, sums_b.object);

        // Verify tree files, standalone sha256sums artifact parity, and every entry in SHA256SUMS.
        let root = rel_a1.object.path_in(&store_a).expect("in store");
        let sums = std::fs::read_to_string(root.join("SHA256SUMS")).expect("read SHA256SUMS");
        let standalone_sums =
            std::fs::read_to_string(sums_a1.object.path_in(&store_a).expect("sums in store"))
                .expect("read standalone sha256sums");
        assert_eq!(sums, standalone_sums);
        assert!(
            !sums.contains(&work.path().display().to_string()),
            "no host path in SHA256SUMS"
        );
        let lines: Vec<&str> = sums.lines().collect();
        assert_eq!(lines.len(), 5, "{sums}");
        let paths: Vec<&str> = lines
            .iter()
            .map(|l| {
                let (sha, rel) = l.split_once("  ").expect("two spaces");
                let actual = file_digest(&root.join(rel)).expect("digest").hex();
                assert_eq!(sha, actual, "SHA256SUMS mismatch for {rel}");
                rel
            })
            .collect();
        assert_eq!(
            paths,
            vec![
                "bundle-verify.json",
                "fleet-manifest.json",
                "fleet-summary.md",
                "images/alpha.bin",
                "images/beta.bin",
            ]
        );

        let records = step_records(&logs_dir(&store_a));
        let rel_made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(rel_made, [true, false]);

        // Mismatched verify report (wrong bundle_sha256) is refused.
        let mut stale: BundleVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        stale.bundle_sha256 = "0".repeat(64);
        let stale_path = work.path().join("stale.json");
        std::fs::write(
            &stale_path,
            serde_json::to_vec_pretty(&stale).expect("json"),
        )
        .expect("write");
        let stale_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&stale_path).expect("put").into(),
        };
        let err = build_firmware_release(
            &sa,
            &bun_a,
            &sum_a,
            &stale_art,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            None,
            &Ctx::new(),
        )
        .expect_err("stale verify must fail");
        assert!(
            err.to_string().contains("verify report is for bundle"),
            "{err}"
        );

        // Optional SBOM artifact is included as sbom.json inside release/ and covered by SHA256SUMS.
        let lock_dir = work.path().join("lock-src");
        std::fs::create_dir_all(&lock_dir).expect("mkdir");
        std::fs::write(
            lock_dir.join("Cargo.lock"),
            "version = 4\n[[package]]\nname = \"fw\"\nversion = \"0.1.0\"\n",
        )
        .expect("write lock");
        let lock_tree = Tree {
            object: store_a.put_tree(&lock_dir).expect("put tree").into(),
            entries: Vec::new(),
        };
        let (sbom_art, _) =
            crate::sbom::report_cargo_sbom(&sa, lock_tree, "", &Ctx::new()).expect("sbom");
        let (rel_sbom, sums_sbom) = build_firmware_release(
            &sa,
            &bun_a,
            &sum_a,
            &ver_a,
            "alpha,beta",
            &[img1_a.clone(), img2_a.clone()],
            Some(&sbom_art),
            &Ctx::new(),
        )
        .expect("release with sbom");
        let sbom_root = rel_sbom.object.path_in(&store_a).expect("in store");
        assert!(sbom_root.join("sbom.json").is_file());
        let sbom_sums = std::fs::read_to_string(sums_sbom.object.path_in(&store_a).expect("sums"))
            .expect("read");
        assert!(sbom_sums.contains("  sbom.json\n"), "{sbom_sums}");
        assert_eq!(sbom_sums.lines().count(), 6, "{sbom_sums}");

        // Passing a non-SBOM JSON as `sbom` fails cleanly.
        assert!(
            build_firmware_release(
                &sa,
                &bun_a,
                &sum_a,
                &ver_a,
                "alpha,beta",
                &[img1_a, img2_a],
                Some(&bun_a),
                &Ctx::new(),
            )
            .is_err()
        );
    }
}
