//! `gaia.firmware.sbom` & `gaia.check.sbom`: pure-Rust, zero-unsafe,
//! zero-external-tool CycloneDX 1.5 compatible firmware Software Bill of
//! Materials generator and fail-closed verifier (`gaia.sbom` v1 /
//! `gaia.sbom-verify` v1).
//!
//! Directly parses `Cargo.lock` (v3/v4, zero `cargo-cyclonedx` or network
//! access), binds the compiled ELF SHA-256 and optional `flash-manifest` /
//! `symbol-audit` provenance metadata into a deterministic CycloneDX 1.5 JSON
//! document (`firmware-sbom.cdx.json`) plus a human-readable Markdown BOM
//! (`firmware-sbom.md`), and verifies every component, PURL, checksum,
//! dependency edge, ELF hash, lockfile match, and security policy fail-closed.
//!
//! Zero host paths, zero timestamps, zero random UUIDs (deterministic RFC 4122
//! v5-shaped `serialNumber`), and byte-reproducible across fresh stores.

use crate::flash_manifest::{FLASH_MANIFEST_FORMAT, FLASH_MANIFEST_VERSION, FlashManifest};
use crate::masking::{MASK, mask_url};
use crate::sbom::{CargoSbom, PackageSourceKind, SbomCounts, parse_cargo_lock};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::{Digest, file_digest};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

const GEN_NAME: &str = "gaia.firmware.sbom";
const CHECK_NAME: &str = "gaia.check.sbom";
const RECIPE_VERSION: u32 = 1;
const SBOM_FILE: &str = "firmware-sbom.cdx.json";
const SUMMARY_FILE: &str = "firmware-sbom.md";
const VERIFY_FILE: &str = "sbom-verify.json";

/// Schema identifier of [`FirmwareSbom`].
pub const FIRMWARE_SBOM_FORMAT: &str = "gaia.sbom";
/// Schema version of [`FirmwareSbom`].
pub const FIRMWARE_SBOM_VERSION: u32 = 1;

/// Schema identifier of [`FirmwareSbomVerifyReport`].
pub const FIRMWARE_SBOM_VERIFY_FORMAT: &str = "gaia.sbom-verify";
/// Schema version of [`FirmwareSbomVerifyReport`].
pub const FIRMWARE_SBOM_VERIFY_VERSION: u32 = 1;

/// CycloneDX `bomFormat` string.
pub const CYCLONEDX_BOM_FORMAT: &str = "CycloneDX";
/// CycloneDX `specVersion` string.
pub const CYCLONEDX_SPEC_VERSION: &str = "1.5";

/// Canonical filename embedded inside a `gaia.report.firmware-release` tree.
pub const FIRMWARE_SBOM_RELEASE_FILE: &str = "firmware-sbom.cdx.json";

/// CycloneDX cryptographic hash object (`alg` + lowercase hex `content`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxHash {
    pub alg: String,
    pub content: String,
}

/// CycloneDX key/value property entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxProperty {
    pub name: String,
    pub value: String,
}

/// CycloneDX external reference (VCS or distribution registry URL, masked).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxExternalReference {
    #[serde(rename = "type")]
    pub ref_type: String,
    pub url: String,
}

/// CycloneDX generator tool entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxTool {
    pub vendor: String,
    pub name: String,
    pub version: String,
}

/// CycloneDX component (firmware root or locked Cargo library).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxComponent {
    #[serde(rename = "type")]
    pub component_type: String,
    #[serde(rename = "bom-ref")]
    pub bom_ref: String,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purl: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hashes: Vec<CdxHash>,
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        rename = "externalReferences"
    )]
    pub external_references: Vec<CdxExternalReference>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub properties: Vec<CdxProperty>,
}

/// CycloneDX top-level metadata section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxMetadata {
    pub component: CdxComponent,
    pub tools: Vec<CdxTool>,
}

/// CycloneDX dependency graph edge list for one component `bom-ref`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CdxDependency {
    #[serde(rename = "ref")]
    pub r#ref: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "dependsOn")]
    pub depends_on: Vec<String>,
}

/// Gaia-specific structured provenance block embedded in [`FirmwareSbom`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareSbomProvenance {
    pub lockfile: String,
    pub lockfile_version: u32,
    pub lockfile_sha256: String,
    pub elf_sha256: String,
    pub elf_size_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_triple: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chip: Option<String>,
    pub counts: SbomCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_manifest_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flash_image_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_audit_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_audit_passed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_audit_offending_count: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub symbol_audit_profiles: Vec<String>,
}

/// Deterministic CycloneDX 1.5 compatible firmware SBOM (`gaia.sbom` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareSbom {
    pub format: String,
    pub version: u32,
    #[serde(rename = "bomFormat")]
    pub bom_format: String,
    #[serde(rename = "specVersion")]
    pub spec_version: String,
    #[serde(rename = "serialNumber")]
    pub serial_number: String,
    pub metadata: CdxMetadata,
    pub components: Vec<CdxComponent>,
    pub dependencies: Vec<CdxDependency>,
    pub gaia: FirmwareSbomProvenance,
}

/// Optional provenance metadata passed to [`build_firmware_sbom`].
#[derive(Debug, Clone, Default)]
pub struct FirmwareSbomExtras {
    pub target_triple: Option<String>,
    pub chip: Option<String>,
    pub flash_manifest_sha256: Option<String>,
    pub flash_image_count: Option<usize>,
    pub symbol_audit_sha256: Option<String>,
    pub symbol_audit_passed: Option<bool>,
    pub symbol_audit_offending_count: Option<usize>,
    pub symbol_audit_profiles: Vec<String>,
}

/// Verification policy flags for [`validate_firmware_sbom`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SbomVerifyPolicy {
    pub forbid_git_sources: bool,
    pub require_registry_checksums: bool,
    pub require_symbol_audit_pass: bool,
}

/// Deterministic verification report emitted by `gaia.check.sbom` (`gaia.sbom-verify` v1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FirmwareSbomVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub sbom_sha256: String,
    pub serial_number: String,
    pub product: String,
    pub firmware_version: String,
    pub component_count: usize,
    pub dependency_count: usize,
    pub counts: SbomCounts,
    pub elf_sha256: String,
    pub elf_sha256_verified: bool,
    pub lockfile_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol_audit_passed: Option<bool>,
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn normalize_lockfile_rel_path(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    let rel = if trimmed.is_empty() {
        "Cargo.lock"
    } else {
        trimmed
    };
    let p = Path::new(rel);
    if p.is_absolute() {
        return Err(format!("lockfile_path `{rel}` must be relative"));
    }
    let mut parts = Vec::new();
    for c in p.components() {
        match c {
            Component::Normal(s) => {
                parts.push(
                    s.to_str()
                        .ok_or_else(|| format!("lockfile_path `{rel}` is not valid UTF-8"))?
                        .to_string(),
                );
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "lockfile_path `{rel}` must not escape the source tree"
                ));
            }
        }
    }
    if parts.is_empty() {
        return Err("lockfile_path resolved to an empty path".into());
    }
    Ok(parts.join("/"))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err("artifact path does not exist".into());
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
    let mut files = Vec::new();
    walk(path, &mut files)?;
    if files.len() == 1 {
        return Ok(files.remove(0));
    }
    Err(format!(
        "artifact directory has {} files; expected a single ELF file",
        files.len()
    ))
}

fn deterministic_serial_number(
    product: &str,
    firmware_version: &str,
    lockfile_sha256: &str,
    elf_sha256: &str,
) -> String {
    let material =
        format!("gaia.sbom:v1:{product}:{firmware_version}:{lockfile_sha256}:{elf_sha256}");
    let digest = Digest::of_bytes(material.as_bytes());
    let raw = digest.as_bytes();
    let mut b = [0u8; 16];
    b.copy_from_slice(&raw[..16]);
    // RFC 4122 version 5 (SHA-derived) & variant 10xx
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "urn:uuid:{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0],
        b[1],
        b[2],
        b[3],
        b[4],
        b[5],
        b[6],
        b[7],
        b[8],
        b[9],
        b[10],
        b[11],
        b[12],
        b[13],
        b[14],
        b[15],
    )
}

fn valid_urn_uuid(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("urn:uuid:") else {
        return false;
    };
    if hex.len() != 36 {
        return false;
    }
    for (idx, b) in hex.bytes().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

fn pct_encode_purl_param(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for b in raw.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn build_cargo_purl(
    name: &str,
    version: &str,
    kind: PackageSourceKind,
    source: Option<&str>,
) -> String {
    let base = format!("pkg:cargo/{name}@{version}");
    if kind == PackageSourceKind::Git
        && let Some(src) = source
    {
        let clean = src.strip_prefix("git+").unwrap_or(src);
        let masked = mask_url(clean);
        return format!("{base}?vcs_url={}", pct_encode_purl_param(&masked));
    }
    base
}

fn parse_dep_spec(spec: &str) -> (&str, Option<&str>) {
    let mut parts = spec.split_whitespace();
    let name = parts.next().unwrap_or("");
    let ver = parts
        .next()
        .filter(|tok| !tok.starts_with('(') && !tok.is_empty());
    (name, ver)
}

/// Builds a deterministic CycloneDX 1.5 compatible [`FirmwareSbom`] (`gaia.sbom` v1)
/// from a parsed [`CargoSbom`], compiled ELF SHA-256 & byte size, and optional
/// provenance metadata.
pub fn build_firmware_sbom(
    product: &str,
    firmware_version: &str,
    cargo: &CargoSbom,
    elf_sha256: &str,
    elf_size_bytes: u64,
    extras: &FirmwareSbomExtras,
) -> Result<FirmwareSbom, String> {
    let product = product.trim();
    if product.is_empty() {
        return Err("product name must not be empty".into());
    }
    let firmware_version = firmware_version.trim();
    if firmware_version.is_empty() {
        return Err("firmware_version must not be empty".into());
    }
    if !is_hex64(elf_sha256) {
        return Err(format!(
            "elf_sha256 `{elf_sha256}` must be a 64-character lowercase hex SHA-256"
        ));
    }
    if !is_hex64(&cargo.lockfile_sha256) {
        return Err(format!(
            "lockfile_sha256 `{}` must be a 64-character lowercase hex SHA-256",
            cargo.lockfile_sha256
        ));
    }

    let serial_number = deterministic_serial_number(
        product,
        firmware_version,
        &cargo.lockfile_sha256,
        elf_sha256,
    );
    let root_ref = format!("firmware:{product}@{firmware_version}");

    let mut root_props = vec![
        CdxProperty {
            name: "gaia:lockfile".into(),
            value: cargo.lockfile.clone(),
        },
        CdxProperty {
            name: "gaia:lockfile-sha256".into(),
            value: cargo.lockfile_sha256.clone(),
        },
        CdxProperty {
            name: "gaia:elf-size-bytes".into(),
            value: elf_size_bytes.to_string(),
        },
    ];
    if let Some(t) = &extras.target_triple {
        root_props.push(CdxProperty {
            name: "gaia:target-triple".into(),
            value: t.clone(),
        });
    }
    if let Some(c) = &extras.chip {
        root_props.push(CdxProperty {
            name: "gaia:chip".into(),
            value: c.clone(),
        });
    }
    if let Some(fm_sha) = &extras.flash_manifest_sha256 {
        root_props.push(CdxProperty {
            name: "gaia:flash-manifest-sha256".into(),
            value: fm_sha.clone(),
        });
    }
    if let Some(cnt) = extras.flash_image_count {
        root_props.push(CdxProperty {
            name: "gaia:flash-image-count".into(),
            value: cnt.to_string(),
        });
    }
    if let Some(sa_sha) = &extras.symbol_audit_sha256 {
        root_props.push(CdxProperty {
            name: "gaia:symbol-audit-sha256".into(),
            value: sa_sha.clone(),
        });
    }
    if let Some(passed) = extras.symbol_audit_passed {
        root_props.push(CdxProperty {
            name: "gaia:symbol-audit-passed".into(),
            value: passed.to_string(),
        });
    }
    if let Some(off) = extras.symbol_audit_offending_count {
        root_props.push(CdxProperty {
            name: "gaia:symbol-audit-offending-count".into(),
            value: off.to_string(),
        });
    }
    let mut profiles = extras.symbol_audit_profiles.clone();
    profiles.sort();
    profiles.dedup();
    if !profiles.is_empty() {
        root_props.push(CdxProperty {
            name: "gaia:symbol-audit-profiles".into(),
            value: profiles.join(","),
        });
    }

    let root_component = CdxComponent {
        component_type: "firmware".into(),
        bom_ref: root_ref.clone(),
        name: product.into(),
        version: firmware_version.into(),
        purl: Some(format!("pkg:generic/{product}@{firmware_version}")),
        hashes: vec![CdxHash {
            alg: "SHA-256".into(),
            content: elf_sha256.into(),
        }],
        external_references: Vec::new(),
        properties: root_props,
    };

    // Assign unique canonical bom-refs for every locked package.
    let mut name_ver_counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    for p in &cargo.packages {
        *name_ver_counts
            .entry((p.name.as_str(), p.version.as_str()))
            .or_insert(0) += 1;
    }

    let mut pkg_refs: Vec<String> = Vec::with_capacity(cargo.packages.len());
    let mut by_name: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut by_name_ver: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    let mut components = Vec::with_capacity(cargo.packages.len());
    let mut workspace_refs = Vec::new();

    for p in &cargo.packages {
        let base_ref = format!("pkg:cargo/{}@{}", p.name, p.version);
        let bom_ref = if name_ver_counts
            .get(&(p.name.as_str(), p.version.as_str()))
            .copied()
            .unwrap_or(0)
            > 1
        {
            let disamb = Digest::of_bytes(
                format!(
                    "{}:{}:{}:{}",
                    p.name,
                    p.version,
                    p.source_kind.as_str(),
                    p.source.as_deref().unwrap_or("")
                )
                .as_bytes(),
            )
            .hex();
            format!("{base_ref}#{}", short_sha(&disamb))
        } else {
            base_ref
        };

        let purl = build_cargo_purl(&p.name, &p.version, p.source_kind, p.source.as_deref());
        let hashes = match &p.checksum {
            Some(c) => vec![CdxHash {
                alg: "SHA-256".into(),
                content: c.clone(),
            }],
            None => Vec::new(),
        };
        let external_references = match &p.source {
            Some(src) => {
                let ref_type = match p.source_kind {
                    PackageSourceKind::Git => "vcs",
                    PackageSourceKind::Registry | PackageSourceKind::WorkspacePath => {
                        "distribution"
                    }
                };
                vec![CdxExternalReference {
                    ref_type: ref_type.into(),
                    url: src.clone(),
                }]
            }
            None => Vec::new(),
        };
        let properties = vec![CdxProperty {
            name: "gaia:source-kind".into(),
            value: p.source_kind.as_str().into(),
        }];

        if p.source_kind == PackageSourceKind::WorkspacePath {
            workspace_refs.push(bom_ref.clone());
        }
        by_name
            .entry(p.name.as_str())
            .or_default()
            .push(bom_ref.clone());
        by_name_ver
            .entry((p.name.as_str(), p.version.as_str()))
            .or_default()
            .push(bom_ref.clone());
        pkg_refs.push(bom_ref.clone());

        components.push(CdxComponent {
            component_type: "library".into(),
            bom_ref,
            name: p.name.clone(),
            version: p.version.clone(),
            purl: Some(purl),
            hashes,
            external_references,
            properties,
        });
    }

    components.sort_by(|a, b| a.bom_ref.cmp(&b.bom_ref));

    // Build canonical CycloneDX dependency graph.
    let mut dep_map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let root_deps = dep_map.entry(root_ref.clone()).or_default();
    if workspace_refs.is_empty() {
        for r in &pkg_refs {
            root_deps.insert(r.clone());
        }
    } else {
        for r in &workspace_refs {
            root_deps.insert(r.clone());
        }
    }

    for (idx, p) in cargo.packages.iter().enumerate() {
        let from_ref = &pkg_refs[idx];
        let set = dep_map.entry(from_ref.clone()).or_default();
        for dep in &p.dependencies {
            let (dname, dver) = parse_dep_spec(dep);
            if let Some(v) = dver
                && let Some(matches) = by_name_ver.get(&(dname, v))
            {
                for m in matches {
                    set.insert(m.clone());
                }
            } else if let Some(matches) = by_name.get(dname) {
                for m in matches {
                    set.insert(m.clone());
                }
            }
        }
    }

    let dependencies: Vec<CdxDependency> = dep_map
        .into_iter()
        .map(|(r, deps)| CdxDependency {
            r#ref: r,
            depends_on: deps.into_iter().collect(),
        })
        .collect();

    Ok(FirmwareSbom {
        format: FIRMWARE_SBOM_FORMAT.into(),
        version: FIRMWARE_SBOM_VERSION,
        bom_format: CYCLONEDX_BOM_FORMAT.into(),
        spec_version: CYCLONEDX_SPEC_VERSION.into(),
        serial_number,
        metadata: CdxMetadata {
            component: root_component,
            tools: vec![CdxTool {
                vendor: "Gaia".into(),
                name: GEN_NAME.into(),
                version: FIRMWARE_SBOM_VERSION.to_string(),
            }],
        },
        components,
        dependencies,
        gaia: FirmwareSbomProvenance {
            lockfile: cargo.lockfile.clone(),
            lockfile_version: cargo.lockfile_version,
            lockfile_sha256: cargo.lockfile_sha256.clone(),
            elf_sha256: elf_sha256.into(),
            elf_size_bytes,
            target_triple: extras.target_triple.clone(),
            chip: extras.chip.clone(),
            counts: cargo.counts.clone(),
            flash_manifest_sha256: extras.flash_manifest_sha256.clone(),
            flash_image_count: extras.flash_image_count,
            symbol_audit_sha256: extras.symbol_audit_sha256.clone(),
            symbol_audit_passed: extras.symbol_audit_passed,
            symbol_audit_offending_count: extras.symbol_audit_offending_count,
            symbol_audit_profiles: profiles,
        },
    })
}

/// Validates a [`FirmwareSbom`] fail-closed against CycloneDX 1.5 structure,
/// Gaia schema/provenance invariants, optional ELF SHA-256, optional re-parsed
/// `Cargo.lock`, and optional security policy gates.
pub fn validate_firmware_sbom(
    sbom: &FirmwareSbom,
    expected_elf_sha256: Option<&str>,
    expected_lock: Option<&CargoSbom>,
    policy: &SbomVerifyPolicy,
) -> Result<(), String> {
    if sbom.format != FIRMWARE_SBOM_FORMAT || sbom.version != FIRMWARE_SBOM_VERSION {
        return Err(format!(
            "firmware SBOM has format `{}` version {}, expected `{FIRMWARE_SBOM_FORMAT}` version {FIRMWARE_SBOM_VERSION}",
            sbom.format, sbom.version
        ));
    }
    if sbom.bom_format != CYCLONEDX_BOM_FORMAT {
        return Err(format!(
            "firmware SBOM has bomFormat `{}`, expected `{CYCLONEDX_BOM_FORMAT}`",
            sbom.bom_format
        ));
    }
    if sbom.spec_version != CYCLONEDX_SPEC_VERSION {
        return Err(format!(
            "firmware SBOM has specVersion `{}`, expected `{CYCLONEDX_SPEC_VERSION}`",
            sbom.spec_version
        ));
    }
    if !valid_urn_uuid(&sbom.serial_number) {
        return Err(format!(
            "firmware SBOM has invalid CycloneDX serialNumber `{}`",
            sbom.serial_number
        ));
    }
    let root = &sbom.metadata.component;
    if root.component_type != "firmware"
        || root.name.trim().is_empty()
        || root.version.trim().is_empty()
        || root.bom_ref.trim().is_empty()
    {
        return Err("firmware SBOM metadata.component must be a named `firmware` component".into());
    }
    if !is_hex64(&sbom.gaia.elf_sha256) {
        return Err(format!(
            "firmware SBOM gaia.elf_sha256 `{}` is not a valid 64-hex SHA-256",
            sbom.gaia.elf_sha256
        ));
    }
    if !is_hex64(&sbom.gaia.lockfile_sha256) {
        return Err(format!(
            "firmware SBOM gaia.lockfile_sha256 `{}` is not a valid 64-hex SHA-256",
            sbom.gaia.lockfile_sha256
        ));
    }

    let expected_serial = deterministic_serial_number(
        &root.name,
        &root.version,
        &sbom.gaia.lockfile_sha256,
        &sbom.gaia.elf_sha256,
    );
    if sbom.serial_number != expected_serial {
        return Err(format!(
            "firmware SBOM serialNumber `{}` does not match canonical provenance digest `{expected_serial}`",
            sbom.serial_number
        ));
    }

    let root_sha = root
        .hashes
        .iter()
        .find(|h| h.alg == "SHA-256")
        .map(|h| h.content.as_str())
        .ok_or_else(|| "firmware SBOM metadata.component is missing SHA-256 hash".to_string())?;
    if root_sha != sbom.gaia.elf_sha256 {
        return Err(format!(
            "firmware SBOM metadata.component SHA-256 `{root_sha}` disagrees with gaia.elf_sha256 `{}`",
            sbom.gaia.elf_sha256
        ));
    }
    if let Some(exp_elf) = expected_elf_sha256
        && sbom.gaia.elf_sha256 != exp_elf
    {
        return Err(format!(
            "firmware SBOM elf_sha256 `{}` does not match compiled ELF `{exp_elf}`",
            sbom.gaia.elf_sha256
        ));
    }

    if sbom.components.is_empty() {
        return Err("firmware SBOM contains zero components".into());
    }

    let mut declared_refs: BTreeSet<&str> = BTreeSet::new();
    declared_refs.insert(root.bom_ref.as_str());
    let mut counts = SbomCounts::default();
    let mut prev_ref: Option<&str> = None;

    for (idx, c) in sbom.components.iter().enumerate() {
        if c.bom_ref.trim().is_empty() || c.name.trim().is_empty() || c.version.trim().is_empty() {
            return Err(format!(
                "component[{idx}] has empty bom-ref, name, or version"
            ));
        }
        if let Some(prev) = prev_ref
            && c.bom_ref.as_str() < prev
        {
            return Err(format!(
                "component[{idx}] `{}` is not sorted canonically (follows `{prev}`)",
                c.bom_ref
            ));
        }
        prev_ref = Some(c.bom_ref.as_str());
        if !declared_refs.insert(c.bom_ref.as_str()) {
            return Err(format!("duplicate component bom-ref `{}`", c.bom_ref));
        }
        let purl = c
            .purl
            .as_deref()
            .ok_or_else(|| format!("component `{}` is missing purl", c.bom_ref))?;
        if !purl.starts_with("pkg:cargo/") {
            return Err(format!(
                "component `{}` has invalid cargo purl `{purl}`",
                c.bom_ref
            ));
        }
        if purl.contains('@') && purl.contains("://") && !purl.contains(MASK) {
            // Check only if vcs_url has raw userinfo like https://user:pass@host
            if let Some((_, rhs)) = purl.split_once("://")
                && let Some((authority, _)) = rhs.split_once('/')
                && authority.contains('@')
            {
                return Err(format!(
                    "component `{}` purl leaks unmasked URL credentials",
                    c.bom_ref
                ));
            }
        }
        for ext in &c.external_references {
            if let Some((_, rhs)) = ext.url.split_once("://")
                && let Some((authority, _)) = rhs.split_once('/')
                && authority.contains('@')
                && !authority.contains(MASK)
            {
                return Err(format!(
                    "component `{}` externalReference leaks unmasked URL credentials",
                    c.bom_ref
                ));
            }
        }
        for h in &c.hashes {
            if h.alg == "SHA-256" && !is_hex64(&h.content) {
                return Err(format!(
                    "component `{}` has invalid SHA-256 hash `{}`",
                    c.bom_ref, h.content
                ));
            }
        }

        let source_kind = c
            .properties
            .iter()
            .find(|p| p.name == "gaia:source-kind")
            .map(|p| p.value.as_str())
            .unwrap_or("workspace-path");
        counts.total += 1;
        match source_kind {
            "registry" => {
                counts.registry += 1;
                if policy.require_registry_checksums
                    && !c
                        .hashes
                        .iter()
                        .any(|h| h.alg == "SHA-256" && is_hex64(&h.content))
                {
                    return Err(format!(
                        "registry component `{}` is missing required SHA-256 checksum",
                        c.bom_ref
                    ));
                }
            }
            "git" => {
                counts.git += 1;
                if policy.forbid_git_sources {
                    return Err(format!(
                        "git component `{}` is forbidden by SBOM policy",
                        c.bom_ref
                    ));
                }
            }
            "workspace-path" => counts.workspace_path += 1,
            other => {
                return Err(format!(
                    "component `{}` has unknown gaia:source-kind `{other}`",
                    c.bom_ref
                ));
            }
        }
    }

    if counts != sbom.gaia.counts {
        return Err(format!(
            "firmware SBOM gaia.counts ({:?}) does not match actual components ({counts:?})",
            sbom.gaia.counts
        ));
    }

    for (idx, dep) in sbom.dependencies.iter().enumerate() {
        if !declared_refs.contains(dep.r#ref.as_str()) {
            return Err(format!(
                "dependencies[{idx}].ref `{}` does not match any declared component",
                dep.r#ref
            ));
        }
        for target in &dep.depends_on {
            if !declared_refs.contains(target.as_str()) {
                return Err(format!(
                    "dependencies[{idx}] (`{}`) depends on undeclared component `{target}`",
                    dep.r#ref
                ));
            }
        }
    }

    if policy.require_symbol_audit_pass {
        match (
            sbom.gaia.symbol_audit_passed,
            sbom.gaia.symbol_audit_offending_count,
        ) {
            (Some(true), Some(0)) => {}
            (Some(true), None) => {}
            _ => {
                return Err(
                    "SBOM policy requires a passing symbol-audit with 0 offending symbols".into(),
                );
            }
        }
    }

    if let Some(lock) = expected_lock {
        if sbom.gaia.lockfile_sha256 != lock.lockfile_sha256 {
            return Err(format!(
                "firmware SBOM lockfile_sha256 `{}` does not match Cargo.lock `{}`",
                sbom.gaia.lockfile_sha256, lock.lockfile_sha256
            ));
        }
        if sbom.components.len() != lock.packages.len() {
            return Err(format!(
                "firmware SBOM has {} components, but Cargo.lock has {} packages",
                sbom.components.len(),
                lock.packages.len()
            ));
        }
        let mut expected_pairs: Vec<(&str, &str)> = lock
            .packages
            .iter()
            .map(|p| (p.name.as_str(), p.version.as_str()))
            .collect();
        expected_pairs.sort();
        let mut actual_pairs: Vec<(&str, &str)> = sbom
            .components
            .iter()
            .map(|c| (c.name.as_str(), c.version.as_str()))
            .collect();
        actual_pairs.sort();
        if actual_pairs != expected_pairs {
            return Err(
                "firmware SBOM component set does not match Cargo.lock [[package]] entries".into(),
            );
        }
    }

    Ok(())
}

/// Renders a deterministic Markdown provenance & dependency BOM (`firmware-sbom.md`).
pub fn render_firmware_sbom_markdown(sbom: &FirmwareSbom) -> String {
    let mut out = String::new();
    let root = &sbom.metadata.component;
    let _ = writeln!(
        out,
        "# Firmware SBOM (`CycloneDX {}` / `gaia.sbom` v{}): `{}` v{}\n",
        sbom.spec_version, sbom.version, root.name, root.version
    );
    let _ = writeln!(out, "- Serial Number: `{}`", sbom.serial_number);
    let _ = writeln!(
        out,
        "- ELF SHA-256: `{}` ({} bytes)",
        sbom.gaia.elf_sha256, sbom.gaia.elf_size_bytes
    );
    if let Some(t) = &sbom.gaia.target_triple {
        let _ = writeln!(out, "- Target Triple: `{t}`");
    }
    if let Some(c) = &sbom.gaia.chip {
        let _ = writeln!(out, "- Chip: `{c}`");
    }
    let _ = writeln!(
        out,
        "- Lockfile: `{}` (format v{}, SHA-256 `{}`)",
        sbom.gaia.lockfile,
        sbom.gaia.lockfile_version,
        short_sha(&sbom.gaia.lockfile_sha256)
    );
    let _ = writeln!(
        out,
        "- Components: {} total ({} registry, {} git, {} workspace-path) | Dependency Nodes: {}",
        sbom.gaia.counts.total,
        sbom.gaia.counts.registry,
        sbom.gaia.counts.git,
        sbom.gaia.counts.workspace_path,
        sbom.dependencies.len()
    );
    if let Some(fm_sha) = &sbom.gaia.flash_manifest_sha256 {
        let _ = writeln!(
            out,
            "- Flash Manifest: `{}` ({} images)",
            short_sha(fm_sha),
            sbom.gaia.flash_image_count.unwrap_or(0)
        );
    }
    if let Some(sa_sha) = &sbom.gaia.symbol_audit_sha256 {
        let st = match sbom.gaia.symbol_audit_passed {
            Some(true) => "PASS",
            Some(false) => "FAIL",
            None => "UNKNOWN",
        };
        let _ = writeln!(
            out,
            "- Symbol Audit: `{st}` (`{}`, offending={}, profiles={})",
            short_sha(sa_sha),
            sbom.gaia.symbol_audit_offending_count.unwrap_or(0),
            if sbom.gaia.symbol_audit_profiles.is_empty() {
                "custom".to_string()
            } else {
                sbom.gaia.symbol_audit_profiles.join(",")
            }
        );
    }
    out.push('\n');
    out.push_str("| Component | Version | Origin | SHA-256 | PURL |\n");
    out.push_str("| :--- | :--- | :--- | :--- | :--- |\n");
    for c in &sbom.components {
        let origin = c
            .properties
            .iter()
            .find(|p| p.name == "gaia:source-kind")
            .map(|p| p.value.as_str())
            .unwrap_or("-");
        let sha = c
            .hashes
            .iter()
            .find(|h| h.alg == "SHA-256")
            .map(|h| short_sha(&h.content))
            .unwrap_or("-");
        let purl = c.purl.as_deref().unwrap_or("-");
        let _ = writeln!(
            out,
            "| `{}` | `{}` | {} | `{sha}` | `{purl}` |",
            c.name, c.version, origin
        );
    }
    out
}

/// Generates a deterministic CycloneDX 1.5 compatible firmware SBOM
/// (`firmware-sbom.cdx.json`, `gaia.sbom` v1) and Markdown provenance BOM
/// (`firmware-sbom.md`) directly from a source tree's `Cargo.lock`, compiled
/// ELF artifact, and optional `flash_manifest` / `symbol_audit` metadata.
#[node(
    id = "gaia.firmware.sbom",
    inputs(
        store,
        product,
        firmware_version,
        source,
        lockfile_path,
        elf,
        target_triple,
        chip,
        flash_manifest,
        symbol_audit
    ),
    outputs(sbom, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_sbom(
    store: &str,
    product: &str,
    firmware_version: &str,
    source: Tree,
    lockfile_path: &str,
    elf: Artifact,
    target_triple: &str,
    chip: &str,
    flash_manifest: Option<&Artifact>,
    symbol_audit: Option<&Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(GEN_NAME))?;
    let fail = |msg: String| StepError::body(GEN_NAME, msg);

    let rel_lock = normalize_lockfile_rel_path(lockfile_path).map_err(fail)?;
    let src_obj = source
        .object
        .object_ref()
        .ok_or_else(|| fail("`source` tree is not in the store".into()))?;
    let elf_obj = elf
        .object
        .object_ref()
        .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?;
    let fm_obj = match flash_manifest {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`flash_manifest` artifact is not in the store".into()))?,
        ),
        None => None,
    };
    let sa_obj = match symbol_audit {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`symbol_audit` artifact is not in the store".into()))?,
        ),
        None => None,
    };

    let target_opt = (!target_triple.trim().is_empty()).then(|| target_triple.trim().to_string());
    let chip_opt = (!chip.trim().is_empty()).then(|| chip.trim().to_string());

    let mut key = KeyBuilder::new(GEN_NAME, RECIPE_VERSION)
        .config("product", product.trim())
        .config("firmware_version", firmware_version.trim())
        .config("lockfile_path", &rel_lock)
        .config("target_triple", target_opt.as_deref().unwrap_or(""))
        .config("chip", chip_opt.as_deref().unwrap_or(""))
        .input("source", src_obj.digest)
        .input("elf", elf_obj.digest);
    if let Some(o) = fm_obj {
        key = key.input("flash_manifest", o.digest);
    }
    if let Some(o) = sa_obj {
        key = key.input("symbol_audit", o.digest);
    }

    let made = Step::new(&store, cx, GEN_NAME, key.finish()).look_up_or_make(
        &[
            ("sbom", Path::new(SBOM_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let lock_file = store.path(&src_obj).join(&rel_lock);
            let lock_text = std::fs::read_to_string(&lock_file)
                .map_err(|e| fail(format!("reading `{rel_lock}` in source tree: {e}")))?;
            let lock_sha = file_digest(&lock_file)
                .map_err(|e| fail(format!("hashing `{rel_lock}`: {e}")))?
                .hex();
            let cargo = parse_cargo_lock(&lock_text, &rel_lock, &lock_sha).map_err(fail)?;

            let elf_file = resolve_artifact_file(&store.path(&elf_obj)).map_err(fail)?;
            let elf_meta = std::fs::metadata(&elf_file)
                .map_err(|e| fail(format!("stat elf: {e}")))?;
            let elf_sha = file_digest(&elf_file)
                .map_err(|e| fail(format!("hashing elf: {e}")))?
                .hex();

            let mut extras = FirmwareSbomExtras {
                target_triple: target_opt.clone(),
                chip: chip_opt.clone(),
                ..FirmwareSbomExtras::default()
            };

            if let Some(o) = fm_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading flash_manifest: {e}")))?;
                let parsed: FlashManifest = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing flash_manifest: {e}")))?;
                if parsed.format != FLASH_MANIFEST_FORMAT
                    || parsed.version != FLASH_MANIFEST_VERSION
                {
                    return Err(fail(format!(
                        "flash_manifest has format `{}` version {}, expected `{FLASH_MANIFEST_FORMAT}` version {FLASH_MANIFEST_VERSION}",
                        parsed.format, parsed.version
                    )));
                }
                extras.flash_manifest_sha256 = Some(o.digest.hex());
                extras.flash_image_count = Some(parsed.images.len());
            }

            if let Some(o) = sa_obj {
                let raw = std::fs::read(store.path(&o))
                    .map_err(|e| fail(format!("reading symbol_audit: {e}")))?;
                let parsed: Value = serde_json::from_slice(&raw)
                    .map_err(|e| fail(format!("parsing symbol_audit: {e}")))?;
                if parsed.get("format").and_then(Value::as_str) != Some("gaia.symbol-audit")
                    || parsed.get("version").and_then(Value::as_u64) != Some(1)
                {
                    return Err(fail(
                        "symbol_audit has invalid format/version (expected `gaia.symbol-audit` v1)"
                            .into(),
                    ));
                }
                extras.symbol_audit_sha256 = Some(o.digest.hex());
                extras.symbol_audit_passed = parsed.get("passed").and_then(Value::as_bool);
                extras.symbol_audit_offending_count = parsed
                    .get("offending_count")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize);
                if let Some(arr) = parsed.get("profiles").and_then(Value::as_array) {
                    extras.symbol_audit_profiles = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect();
                }
            }

            let sbom = build_firmware_sbom(
                product,
                firmware_version,
                &cargo,
                &elf_sha,
                elf_meta.len(),
                &extras,
            )
            .map_err(fail)?;
            let mut json = serde_json::to_string_pretty(&sbom)
                .map_err(|e| fail(format!("serializing {SBOM_FILE}: {e}")))?;
            json.push('\n');
            let md = render_firmware_sbom_markdown(&sbom);

            write_file_0644(&work.dir().join(SBOM_FILE), json.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["sbom"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Fail-closed verifier for a produced CycloneDX-compatible `gaia.sbom` v1
/// artifact. Validates schema, deterministic `serialNumber`, component
/// ordering/uniqueness/PURLs/hashes, dependency graph referential integrity,
/// optional ELF SHA-256 match, optional `Cargo.lock` exact match, and security
/// policy flags (`forbid_git_sources`, `require_registry_checksums`,
/// `require_symbol_audit_pass`).
#[node(
    id = "gaia.check.sbom",
    inputs(
        store,
        sbom,
        elf,
        source,
        lockfile_path,
        forbid_git_sources,
        require_registry_checksums,
        require_symbol_audit_pass
    ),
    outputs(report)
)]
#[allow(clippy::too_many_arguments)]
pub fn check_sbom(
    store: &str,
    sbom: Artifact,
    elf: Option<&Artifact>,
    source: Option<Tree>,
    lockfile_path: &str,
    forbid_git_sources: bool,
    require_registry_checksums: bool,
    require_symbol_audit_pass: bool,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let sbom_obj = sbom
        .object
        .object_ref()
        .ok_or_else(|| fail("`sbom` artifact is not in the store".into()))?;
    let elf_obj = match elf {
        Some(a) => Some(
            a.object
                .object_ref()
                .ok_or_else(|| fail("`elf` artifact is not in the store".into()))?,
        ),
        None => None,
    };
    let src_obj = match source {
        Some(t) => Some(
            t.object
                .object_ref()
                .ok_or_else(|| fail("`source` tree is not in the store".into()))?,
        ),
        None => None,
    };
    let rel_lock = if src_obj.is_some() {
        Some(normalize_lockfile_rel_path(lockfile_path).map_err(fail)?)
    } else {
        None
    };

    let policy = SbomVerifyPolicy {
        forbid_git_sources,
        require_registry_checksums,
        require_symbol_audit_pass,
    };

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("forbid_git_sources", forbid_git_sources.to_string())
        .config(
            "require_registry_checksums",
            require_registry_checksums.to_string(),
        )
        .config(
            "require_symbol_audit_pass",
            require_symbol_audit_pass.to_string(),
        )
        .config("lockfile_path", rel_lock.as_deref().unwrap_or(""))
        .input("sbom", sbom_obj.digest);
    if let Some(o) = elf_obj {
        key = key.input("elf", o.digest);
    }
    if let Some(o) = src_obj {
        key = key.input("source", o.digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let raw = std::fs::read(store.path(&sbom_obj))
                .map_err(|e| fail(format!("reading sbom: {e}")))?;
            let parsed: FirmwareSbom = serde_json::from_slice(&raw)
                .map_err(|e| fail(format!("parsing sbom JSON: {e}")))?;

            let expected_elf_sha = match elf_obj {
                Some(o) => {
                    let elf_file = resolve_artifact_file(&store.path(&o)).map_err(fail)?;
                    Some(
                        file_digest(&elf_file)
                            .map_err(|e| fail(format!("hashing elf: {e}")))?
                            .hex(),
                    )
                }
                None => None,
            };

            let expected_lock = match (src_obj, rel_lock.as_deref()) {
                (Some(o), Some(rel)) => {
                    let lock_file = store.path(&o).join(rel);
                    let text = std::fs::read_to_string(&lock_file)
                        .map_err(|e| fail(format!("reading `{rel}` in source tree: {e}")))?;
                    let sha = file_digest(&lock_file)
                        .map_err(|e| fail(format!("hashing `{rel}`: {e}")))?
                        .hex();
                    Some(parse_cargo_lock(&text, rel, &sha).map_err(fail)?)
                }
                _ => None,
            };

            validate_firmware_sbom(
                &parsed,
                expected_elf_sha.as_deref(),
                expected_lock.as_ref(),
                &policy,
            )
            .map_err(fail)?;

            let report = FirmwareSbomVerifyReport {
                format: FIRMWARE_SBOM_VERIFY_FORMAT.into(),
                version: FIRMWARE_SBOM_VERIFY_VERSION,
                verified: true,
                sbom_sha256: sbom_obj.digest.hex(),
                serial_number: parsed.serial_number.clone(),
                product: parsed.metadata.component.name.clone(),
                firmware_version: parsed.metadata.component.version.clone(),
                component_count: parsed.components.len(),
                dependency_count: parsed.dependencies.len(),
                counts: parsed.gaia.counts.clone(),
                elf_sha256: parsed.gaia.elf_sha256.clone(),
                elf_sha256_verified: expected_elf_sha.is_some(),
                lockfile_verified: expected_lock.is_some(),
                symbol_audit_passed: parsed.gaia.symbol_audit_passed,
            };
            let mut json = serde_json::to_string_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            json.push('\n');
            write_file_0644(&work.dir().join(VERIFY_FILE), json.as_bytes()).map_err(fail)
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
    use serde_json::json;

    const SAMPLE_LOCK: &str = r#"# Auto-generated by Cargo.
version = 4

[[package]]
name = "app-fw"
version = "0.2.0"
dependencies = [
 "dsp-core",
 "hal-bus",
]

[[package]]
name = "dsp-core"
version = "1.4.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "hal-bus"
version = "0.9.0"
source = "git+https://token:secret@example.invalid/org/hal.git?rev=deadbeef#deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"
"#;

    #[test]
    fn generates_verifies_cyclonedx_firmware_sbom_reproducibly_and_fails_closed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let src_dir = root.join("src");
        std::fs::create_dir_all(&src_dir).expect("mkdir src");
        std::fs::write(src_dir.join("Cargo.lock"), SAMPLE_LOCK).expect("write lock");

        let elf_path = root.join("app.elf");
        std::fs::write(&elf_path, b"\x7fELFsynthetic-firmware-binary").expect("write elf");
        let elf_other = root.join("other.elf");
        std::fs::write(&elf_other, b"\x7fELFdifferent-firmware-binary").expect("write other");

        let audit_path = root.join("symbol-audit.json");
        std::fs::write(
            &audit_path,
            serde_json::to_vec(&json!({
                "format": "gaia.symbol-audit",
                "version": 1,
                "passed": true,
                "offending_count": 0,
                "profiles": ["no-soft-f64", "no-core-fmt"]
            }))
            .expect("json"),
        )
        .expect("write audit");

        let store_a = Store::open(root.join("store-a")).expect("store a");
        let store_b = Store::open(root.join("store-b")).expect("store b");
        let sa = root.join("store-a").display().to_string();
        let sb = root.join("store-b").display().to_string();

        let run = |store: &Store, sp: &str| {
            let tree = Tree {
                object: store.put_tree(&src_dir).expect("put tree").into(),
                entries: Vec::new(),
            };
            let elf_art = Artifact {
                kind: ArtifactKind::parse("elf"),
                object: store.put_file(&elf_path).expect("put elf").into(),
            };
            let sa_art = Artifact {
                kind: ArtifactKind::parse("report"),
                object: store.put_file(&audit_path).expect("put audit").into(),
            };
            let (sbom_art, md_art) = firmware_sbom(
                sp,
                "demo-mcu",
                "0.2.0",
                tree.clone(),
                "Cargo.lock",
                elf_art.clone(),
                "riscv32imac-unknown-none-elf",
                "rv32-soc",
                None,
                Some(&sa_art),
                &Ctx::new(),
            )
            .expect("firmware_sbom");
            let ver_art = check_sbom(
                sp,
                sbom_art.clone(),
                Some(&elf_art),
                Some(tree),
                "Cargo.lock",
                false,
                true,
                true,
                &Ctx::new(),
            )
            .expect("check_sbom pass");
            (sbom_art, md_art, ver_art)
        };

        let (sbom_a, md_a, ver_a) = run(&store_a, &sa);
        let (sbom_b, md_b, ver_b) = run(&store_b, &sb);
        assert_eq!(sbom_a.object, sbom_b.object, "SBOM JSON must reproduce");
        assert_eq!(md_a.object, md_b.object, "SBOM MD must reproduce");
        assert_eq!(ver_a.object, ver_b.object, "SBOM verify must reproduce");

        let sbom_raw = std::fs::read_to_string(sbom_a.object.path_in(&store_a).expect("path"))
            .expect("read sbom");
        assert!(!sbom_raw.contains("token:secret"), "must mask credentials");
        assert!(
            !sbom_raw.contains(&root.display().to_string()),
            "zero host paths"
        );
        let parsed: FirmwareSbom = serde_json::from_str(&sbom_raw).expect("parse sbom");
        assert_eq!(parsed.format, FIRMWARE_SBOM_FORMAT);
        assert_eq!(parsed.version, FIRMWARE_SBOM_VERSION);
        assert_eq!(parsed.bom_format, CYCLONEDX_BOM_FORMAT);
        assert_eq!(parsed.spec_version, CYCLONEDX_SPEC_VERSION);
        assert!(valid_urn_uuid(&parsed.serial_number));
        assert_eq!(parsed.components.len(), 3);
        assert_eq!(parsed.gaia.counts.registry, 1);
        assert_eq!(parsed.gaia.counts.git, 1);
        assert_eq!(parsed.gaia.counts.workspace_path, 1);
        assert_eq!(parsed.gaia.symbol_audit_passed, Some(true));
        assert_eq!(parsed.gaia.symbol_audit_offending_count, Some(0));

        let ver: FirmwareSbomVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert!(ver.verified);
        assert!(ver.elf_sha256_verified);
        assert!(ver.lockfile_verified);
        assert_eq!(ver.component_count, 3);

        // Fail closed on forbid_git_sources = true
        let err_git = check_sbom(
            &sa,
            sbom_a.clone(),
            None,
            None,
            "",
            true,
            true,
            false,
            &Ctx::new(),
        )
        .expect_err("forbid_git_sources must fail");
        assert!(err_git.to_string().contains("git"), "{err_git}");

        // Fail closed on wrong ELF
        let other_art = Artifact {
            kind: ArtifactKind::parse("elf"),
            object: store_a.put_file(&elf_other).expect("put other").into(),
        };
        let err_elf = check_sbom(
            &sa,
            sbom_a.clone(),
            Some(&other_art),
            None,
            "",
            false,
            true,
            false,
            &Ctx::new(),
        )
        .expect_err("mismatched ELF must fail");
        assert!(err_elf.to_string().contains("compiled ELF"), "{err_elf}");

        // Fail closed on tampered component SHA-256
        let mut tampered = parsed.clone();
        tampered.components[1].hashes.clear();
        let tamper_path = root.join("tampered-sbom.json");
        std::fs::write(&tamper_path, serde_json::to_vec(&tampered).expect("json"))
            .expect("write tampered");
        let tamper_art = Artifact {
            kind: ArtifactKind::parse("report"),
            object: store_a.put_file(&tamper_path).expect("put tampered").into(),
        };
        let err_chk = check_sbom(
            &sa,
            tamper_art,
            None,
            None,
            "",
            false,
            true,
            false,
            &Ctx::new(),
        )
        .expect_err("missing registry checksum must fail");
        assert!(err_chk.to_string().contains("checksum"), "{err_chk}");
    }
}
