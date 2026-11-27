//! `gaia.firmware.web-bundle` & `gaia.check.web-bundle`: pure-Rust, zero-unsafe
//! deterministic static asset bundler and fail-closed verifier for embedded MCU
//! web UIs (HTML, CSS, JS, SVG, JSON, etc., schema `gaia.web-bundle` v1 /
//! `gaia.web-bundle-verify` v1).
//!
//! Layout of the emitted `Tree`:
//! - `assets.bin` (`0o644`, flat concatenated raw asset bytes in sorted route
//!   order, ready to embed via `include_bytes!` into MCU flash)
//! - `web-bundle.json` (`0o644`, `gaia.web-bundle` v1 manifest with canonical
//!   MIME types, strong SHA-256 ETags, byte offsets, sizes, SHA-256, and
//!   Castagnoli CRC-32C)
//! - `web_bundle_index.rs` (`0o644`, zero-allocation `no_std` Rust const lookup
//!   table + slice helper for serving static assets straight from MCU flash)
//!
//! Enforces configurable `max_total_bytes` flash budget, forbids symlinks and
//! path traversal, reproduces byte-for-byte across fresh stores, and fails
//! closed on any single-bit tamper in `assets.bin`, `web-bundle.json`, or
//! `web_bundle_index.rs`.

use crate::flash_manifest::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path};

const MAKE_NAME: &str = "gaia.firmware.web-bundle";
const CHECK_NAME: &str = "gaia.check.web-bundle";
const RECIPE_VERSION: u32 = 3;
const BUNDLE_DIR: &str = "web-bundle";
const ASSETS_FILE: &str = "assets.bin";
const MANIFEST_FILE: &str = "web-bundle.json";
const INDEX_RS_FILE: &str = "web_bundle_index.rs";
const VERIFY_FILE: &str = "web-bundle-verify.json";

/// Schema identifier of [`WebBundleManifest`].
pub const WEB_BUNDLE_FORMAT: &str = "gaia.web-bundle";
/// Schema version of [`WebBundleManifest`].
pub const WEB_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`WebBundleVerifyReport`].
pub const WEB_BUNDLE_VERIFY_FORMAT: &str = "gaia.web-bundle-verify";
/// Schema version of [`WebBundleVerifyReport`].
pub const WEB_BUNDLE_VERIFY_VERSION: u32 = 1;

/// One static web asset record inside [`WebBundleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAssetRecord {
    pub route: String,
    pub path: String,
    pub mime_type: String,
    pub etag: String,
    pub offset: u64,
    pub size_bytes: u64,
    pub sha256: String,
    pub crc32c: String,
}

/// Deterministic embedded web UI bundle manifest (`web-bundle.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebBundleManifest {
    pub format: String,
    pub version: u32,
    pub assets_file: String,
    pub index_rs_file: String,
    pub asset_count: usize,
    pub total_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_bytes: Option<u64>,
    pub assets_sha256: String,
    pub assets_crc32c: String,
    pub assets: Vec<WebAssetRecord>,
}

/// Validates a parsed [`WebBundleManifest`] for schema, asset count, contiguous
/// offsets, SHA-256 format, and optional flash budget compliance.
pub fn validate_web_bundle_manifest(manifest: &WebBundleManifest) -> Result<(), String> {
    if manifest.format != WEB_BUNDLE_FORMAT || manifest.version != WEB_BUNDLE_VERSION {
        return Err(format!(
            "web bundle manifest has format `{}` version {}, expected `{WEB_BUNDLE_FORMAT}` version {WEB_BUNDLE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.asset_count == 0 || manifest.assets.len() != manifest.asset_count {
        return Err(format!(
            "web bundle manifest declares {} asset(s), but lists {}",
            manifest.asset_count,
            manifest.assets.len()
        ));
    }
    if manifest.assets_sha256.len() != 64
        || !manifest
            .assets_sha256
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(format!(
            "web bundle manifest has invalid assets_sha256 `{}`",
            manifest.assets_sha256
        ));
    }
    let mut cursor = 0u64;
    let mut prev_route: Option<&str> = None;
    for a in &manifest.assets {
        if !a.route.starts_with('/') {
            return Err(format!("web asset route `{}` must start with `/`", a.route));
        }
        if let Some(prev) = prev_route
            && a.route.as_str() <= prev
        {
            return Err(format!(
                "web asset routes are not strictly sorted (`{}` after `{prev}`)",
                a.route
            ));
        }
        prev_route = Some(&a.route);
        if a.offset != cursor {
            return Err(format!(
                "web asset `{}` offset {} does not match contiguous cursor {cursor}",
                a.route, a.offset
            ));
        }
        cursor = cursor
            .checked_add(a.size_bytes)
            .ok_or_else(|| format!("web asset `{}` size overflow", a.route))?;
    }
    if cursor != manifest.total_bytes {
        return Err(format!(
            "web bundle manifest total_bytes={} does not match sum of asset sizes ({cursor})",
            manifest.total_bytes
        ));
    }
    if let Some(budget) = manifest.max_total_bytes
        && budget > 0
        && manifest.total_bytes > budget
    {
        return Err(format!(
            "web bundle total_bytes={} exceeds manifest max_total_bytes={budget}",
            manifest.total_bytes
        ));
    }
    Ok(())
}

/// Deterministic fail-closed offline web bundle verification report (`web-bundle-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebBundleVerifyReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub asset_count: usize,
    pub total_bytes: u64,
    pub assets_sha256: String,
    pub assets_crc32c: String,
    pub index_rs_verified: bool,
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

fn is_plain_relpath(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.contains('\\')
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
}

/// Returns the canonical HTTP `Content-Type` for a static web asset path.
pub fn canonical_mime_type(rel_path: &str) -> &'static str {
    let ext = Path::new(rel_path)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

/// Computes a deterministic strong quoted HTTP ETag from an asset's SHA-256 hex digest.
pub fn strong_etag_from_sha256(sha256_hex: &str) -> String {
    let short = sha256_hex.get(..16).unwrap_or(sha256_hex);
    format!("\"{short}\"")
}

fn collect_asset_files(root: &Path, rel_prefix: &str, out: &mut Vec<String>) -> Result<(), String> {
    let dir = if rel_prefix.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel_prefix)
    };
    let mut entries: Vec<_> = std::fs::read_dir(&dir)
        .map_err(|e| format!("reading web assets directory `{rel_prefix}`: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating web assets directory `{rel_prefix}`: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in web assets tree".into());
        };
        if name_str.starts_with('.') {
            return Err(format!(
                "hidden entry `{name_str}` is forbidden in web assets tree"
            ));
        }
        let rel = if rel_prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{rel_prefix}/{name_str}")
        };
        let meta =
            std::fs::symlink_metadata(entry.path()).map_err(|e| format!("stat `{rel}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("symlink `{rel}` is forbidden in web assets tree"));
        }
        if meta.is_dir() {
            collect_asset_files(root, &rel, out)?;
        } else if meta.is_file() {
            out.push(rel);
        } else {
            return Err(format!(
                "non-regular file `{rel}` is forbidden in web assets tree"
            ));
        }
    }
    Ok(())
}

/// Generates a deterministic, zero-allocation `no_std` Rust const lookup index
/// (`web_bundle_index.rs`) from a [`WebBundleManifest`].
pub fn render_web_bundle_index_rs(manifest: &WebBundleManifest) -> String {
    let mut out = String::with_capacity(1024 + manifest.assets.len() * 160);
    out.push_str(
        "// Generated deterministically by `gaia.firmware.web-bundle` (`gaia.web-bundle` v1).\n",
    );
    out.push_str("// Zero-allocation `no_std` static asset table for serving from MCU flash.\n\n");
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct WebAssetEntry {\n");
    out.push_str("    pub route: &'static str,\n");
    out.push_str("    pub mime_type: &'static str,\n");
    out.push_str("    pub etag: &'static str,\n");
    out.push_str("    pub offset: usize,\n");
    out.push_str("    pub len: usize,\n");
    out.push_str("    pub crc32c: u32,\n");
    out.push_str("}\n\n");
    let _ = writeln!(
        out,
        "pub const WEB_BUNDLE_TOTAL_BYTES: usize = {};",
        manifest.total_bytes
    );
    let _ = writeln!(
        out,
        "pub const WEB_BUNDLE_CRC32C: u32 = 0x{};",
        manifest.assets_crc32c
    );
    let _ = writeln!(
        out,
        "pub const WEB_BUNDLE_SHA256: &str = {:?};",
        manifest.assets_sha256
    );
    out.push_str("\npub const WEB_ASSETS: &[WebAssetEntry] = &[\n");
    for a in &manifest.assets {
        out.push_str("    WebAssetEntry {\n");
        let _ = writeln!(out, "        route: {:?},", a.route);
        let _ = writeln!(out, "        mime_type: {:?},", a.mime_type);
        let _ = writeln!(out, "        etag: {:?},", a.etag);
        let _ = writeln!(out, "        offset: {},", a.offset);
        let _ = writeln!(out, "        len: {},", a.size_bytes);
        let _ = writeln!(out, "        crc32c: 0x{},", a.crc32c);
        out.push_str("    },\n");
    }
    out.push_str("];\n\n");
    out.push_str("/// Zero-allocation `no_std` route lookup (mapping `\"/\"` to `\"/index.html\"` when present).\n");
    out.push_str("pub fn lookup_web_asset(route: &str) -> Option<&'static WebAssetEntry> {\n");
    out.push_str("    let target = if route == \"/\" { \"/index.html\" } else { route };\n");
    out.push_str("    let mut i = 0;\n");
    out.push_str("    while i < WEB_ASSETS.len() {\n");
    out.push_str("        if WEB_ASSETS[i].route.as_bytes() == target.as_bytes() {\n");
    out.push_str("            return Some(&WEB_ASSETS[i]);\n");
    out.push_str("        }\n");
    out.push_str("        i += 1;\n");
    out.push_str("    }\n");
    out.push_str("    None\n");
    out.push_str("}\n\n");
    out.push_str(
        "/// Returns the metadata entry and raw byte slice inside `assets.bin` for `route`.\n",
    );
    out.push_str("pub fn slice_web_asset<'a>(\n");
    out.push_str("    blob: &'a [u8],\n");
    out.push_str("    route: &str,\n");
    out.push_str(") -> Option<(&'static WebAssetEntry, &'a [u8])> {\n");
    out.push_str("    let entry = lookup_web_asset(route)?;\n");
    out.push_str("    let end = entry.offset.checked_add(entry.len)?;\n");
    out.push_str("    let data = blob.get(entry.offset..end)?;\n");
    out.push_str("    Some((entry, data))\n");
    out.push_str("}\n");
    out
}

/// Bundles all static web UI assets in `src_dir` into a deterministic
/// [`WebBundleManifest`], flat `assets.bin` byte vector, and `web_bundle_index.rs`
/// source string, enforcing optional `max_total_bytes`.
pub fn build_web_bundle_from_dir(
    src_dir: &Path,
    max_total_bytes: u64,
) -> Result<(WebBundleManifest, Vec<u8>, String), String> {
    if !src_dir.is_dir() {
        return Err("web assets input is not a directory".into());
    }
    let mut files = Vec::new();
    collect_asset_files(src_dir, "", &mut files)?;
    files.sort();
    if files.is_empty() {
        return Err("web assets tree contains no regular files".into());
    }

    let mut blob = Vec::new();
    let mut assets = Vec::with_capacity(files.len());
    for rel in files {
        if !is_plain_relpath(&rel) {
            return Err(format!("unsafe asset relative path `{rel}`"));
        }
        let bytes =
            std::fs::read(src_dir.join(&rel)).map_err(|e| format!("reading `{rel}`: {e}"))?;
        let offset = blob.len() as u64;
        let size_bytes = bytes.len() as u64;
        let sha256 = Digest::of_bytes(&bytes).hex();
        let etag = strong_etag_from_sha256(&sha256);
        let crc = fmt_crc32c(crc32c(&bytes));
        let mime_type = canonical_mime_type(&rel).to_string();
        let route = format!("/{rel}");
        blob.extend_from_slice(&bytes);
        assets.push(WebAssetRecord {
            route,
            path: rel,
            mime_type,
            etag,
            offset,
            size_bytes,
            sha256,
            crc32c: crc,
        });
    }

    let total_bytes = blob.len() as u64;
    if max_total_bytes > 0 && total_bytes > max_total_bytes {
        let mut by_size: Vec<&WebAssetRecord> = assets.iter().collect();
        by_size.sort_by(|a, b| {
            b.size_bytes
                .cmp(&a.size_bytes)
                .then_with(|| a.route.cmp(&b.route))
        });
        let top: Vec<String> = by_size
            .iter()
            .take(3)
            .map(|a| format!("{} ({} B)", a.route, a.size_bytes))
            .collect();
        return Err(format!(
            "web bundle total size is {total_bytes} B, over max_total_bytes ({max_total_bytes} B); largest assets: {}",
            top.join(", ")
        ));
    }

    let assets_sha256 = Digest::of_bytes(&blob).hex();
    let assets_crc32c = fmt_crc32c(crc32c(&blob));
    let manifest = WebBundleManifest {
        format: WEB_BUNDLE_FORMAT.into(),
        version: WEB_BUNDLE_VERSION,
        assets_file: ASSETS_FILE.into(),
        index_rs_file: INDEX_RS_FILE.into(),
        asset_count: assets.len(),
        total_bytes,
        max_total_bytes: (max_total_bytes > 0).then_some(max_total_bytes),
        assets_sha256,
        assets_crc32c,
        assets,
    };
    let index_rs = render_web_bundle_index_rs(&manifest);
    Ok((manifest, blob, index_rs))
}

/// Fail-closed offline verifier for a produced `web-bundle/` directory on disk.
pub fn verify_web_bundle_dir(
    bundle_dir: &Path,
    max_total_bytes: u64,
) -> Result<WebBundleVerifyReport, String> {
    if !bundle_dir.is_dir() {
        return Err("web-bundle root is not a directory".into());
    }

    let mut entries: Vec<_> = std::fs::read_dir(bundle_dir)
        .map_err(|e| format!("reading web-bundle directory: {e}"))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("iterating web-bundle directory: {e}"))?;
    entries.sort_by_key(|e| e.file_name());

    let mut found = BTreeSet::new();
    for entry in entries {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err("non-UTF-8 filename in web-bundle tree".into());
        };
        let meta = std::fs::symlink_metadata(entry.path())
            .map_err(|e| format!("stat `{name_str}`: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "symlink `{name_str}` is forbidden in web-bundle tree"
            ));
        }
        if !meta.is_file() {
            return Err(format!(
                "non-regular file `{name_str}` is forbidden in web-bundle tree"
            ));
        }
        found.insert(name_str.to_string());
    }

    let allowed: BTreeSet<String> = [
        ASSETS_FILE.to_string(),
        MANIFEST_FILE.to_string(),
        INDEX_RS_FILE.to_string(),
    ]
    .into_iter()
    .collect();
    if found != allowed {
        return Err(format!(
            "web-bundle tree must contain exactly `{ASSETS_FILE}`, `{MANIFEST_FILE}`, and `{INDEX_RS_FILE}`, found {:?}",
            found
        ));
    }

    let man_bytes = std::fs::read(bundle_dir.join(MANIFEST_FILE))
        .map_err(|e| format!("reading `{MANIFEST_FILE}`: {e}"))?;
    let manifest: WebBundleManifest = serde_json::from_slice(&man_bytes)
        .map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.format != WEB_BUNDLE_FORMAT || manifest.version != WEB_BUNDLE_VERSION {
        return Err(format!(
            "`{MANIFEST_FILE}` has format `{}` version {}, expected `{WEB_BUNDLE_FORMAT}` version {WEB_BUNDLE_VERSION}",
            manifest.format, manifest.version
        ));
    }
    if manifest.assets_file != ASSETS_FILE || manifest.index_rs_file != INDEX_RS_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` references unexpected filenames (`{}`, `{}`)",
            manifest.assets_file, manifest.index_rs_file
        ));
    }
    if manifest.assets.is_empty() || manifest.asset_count != manifest.assets.len() {
        return Err(format!(
            "`{MANIFEST_FILE}` asset_count={} does not match {} listed asset(s)",
            manifest.asset_count,
            manifest.assets.len()
        ));
    }

    let blob = std::fs::read(bundle_dir.join(ASSETS_FILE))
        .map_err(|e| format!("reading `{ASSETS_FILE}`: {e}"))?;
    if blob.len() as u64 != manifest.total_bytes {
        return Err(format!(
            "`{ASSETS_FILE}` size mismatch (expected {} B, got {} B)",
            manifest.total_bytes,
            blob.len()
        ));
    }
    if max_total_bytes > 0 && manifest.total_bytes > max_total_bytes {
        return Err(format!(
            "web bundle total size {} B exceeds max_total_bytes ({max_total_bytes} B)",
            manifest.total_bytes
        ));
    }

    let got_sha = Digest::of_bytes(&blob).hex();
    if got_sha != manifest.assets_sha256 {
        return Err(format!(
            "`{ASSETS_FILE}` SHA-256 mismatch (expected {}, got {got_sha})",
            manifest.assets_sha256
        ));
    }
    let got_crc = fmt_crc32c(crc32c(&blob));
    if got_crc != manifest.assets_crc32c {
        return Err(format!(
            "`{ASSETS_FILE}` CRC-32C mismatch (expected {}, got {got_crc})",
            manifest.assets_crc32c
        ));
    }

    let mut seen_routes = BTreeSet::new();
    let mut cursor = 0u64;
    for (idx, a) in manifest.assets.iter().enumerate() {
        if !is_plain_relpath(&a.path) {
            return Err(format!("assets[{idx}] has unsafe path `{}`", a.path));
        }
        let expected_route = format!("/{}", a.path);
        if a.route != expected_route {
            return Err(format!(
                "assets[{idx}] route `{}` does not match expected `{expected_route}`",
                a.route
            ));
        }
        if !seen_routes.insert(a.route.as_str()) {
            return Err(format!("duplicate web asset route `{}`", a.route));
        }
        let expected_mime = canonical_mime_type(&a.path);
        if a.mime_type != expected_mime {
            return Err(format!(
                "assets[{idx}] (`{}`) mime_type `{}` does not match canonical `{expected_mime}`",
                a.route, a.mime_type
            ));
        }
        if a.offset != cursor {
            return Err(format!(
                "assets[{idx}] (`{}`) offset {} is not contiguous (expected {cursor})",
                a.route, a.offset
            ));
        }
        let start =
            usize::try_from(a.offset).map_err(|_| format!("assets[{idx}] offset overflow"))?;
        let len =
            usize::try_from(a.size_bytes).map_err(|_| format!("assets[{idx}] size overflow"))?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| format!("assets[{idx}] end overflow"))?;
        if end > blob.len() {
            return Err(format!(
                "assets[{idx}] (`{}`) slice {start}..{end} out of bounds ({} B)",
                a.route,
                blob.len()
            ));
        }
        let slice = &blob[start..end];
        let slice_sha = Digest::of_bytes(slice).hex();
        if slice_sha != a.sha256 {
            return Err(format!(
                "assets[{idx}] (`{}`) SHA-256 mismatch (expected {}, got {slice_sha})",
                a.route, a.sha256
            ));
        }
        let slice_crc = fmt_crc32c(crc32c(slice));
        if slice_crc != a.crc32c {
            return Err(format!(
                "assets[{idx}] (`{}`) CRC-32C mismatch (expected {}, got {slice_crc})",
                a.route, a.crc32c
            ));
        }
        let expected_etag = strong_etag_from_sha256(&slice_sha);
        if a.etag != expected_etag {
            return Err(format!(
                "assets[{idx}] (`{}`) etag `{}` does not match expected `{expected_etag}`",
                a.route, a.etag
            ));
        }
        cursor = cursor.saturating_add(a.size_bytes);
    }

    if cursor != manifest.total_bytes {
        return Err(format!(
            "asset slices covered {cursor} B, expected total_bytes={}",
            manifest.total_bytes
        ));
    }

    let disk_index = std::fs::read_to_string(bundle_dir.join(INDEX_RS_FILE))
        .map_err(|e| format!("reading `{INDEX_RS_FILE}`: {e}"))?;
    let expected_index = render_web_bundle_index_rs(&manifest);
    if disk_index != expected_index {
        return Err(format!(
            "`{INDEX_RS_FILE}` does not match canonical generated index for `{MANIFEST_FILE}`"
        ));
    }

    Ok(WebBundleVerifyReport {
        format: WEB_BUNDLE_VERIFY_FORMAT.into(),
        version: WEB_BUNDLE_VERIFY_VERSION,
        verified: true,
        asset_count: manifest.asset_count,
        total_bytes: manifest.total_bytes,
        assets_sha256: manifest.assets_sha256,
        assets_crc32c: manifest.assets_crc32c,
        index_rs_verified: true,
    })
}

fn resolve_web_subdir(base: &Path, subdir: Option<&str>) -> Result<std::path::PathBuf, String> {
    let Some(raw) = subdir.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(base.to_path_buf());
    };
    let mut cur = base.to_path_buf();
    let mut saw_any = false;
    for comp in Path::new(raw).components() {
        match comp {
            Component::Normal(seg) => {
                saw_any = true;
                cur.push(seg);
                let meta = std::fs::symlink_metadata(&cur)
                    .map_err(|e| format!("stat web subdir `{raw}`: {e}"))?;
                if meta.file_type().is_symlink() {
                    return Err(format!("symlink in web subdir `{raw}` is forbidden"));
                }
            }
            _ => {
                return Err(format!(
                    "`subdir` (`{raw}`) must be a plain relative path without `.` or `..`"
                ));
            }
        }
    }
    if !saw_any {
        Ok(base.to_path_buf())
    } else {
        Ok(cur)
    }
}

/// Deterministic static web UI asset bundler node emitting `web-bundle/` `Tree`
/// (`assets.bin`, `web-bundle.json`, `web_bundle_index.rs`) plus standalone
/// `assets_bin`, `manifest`, and `index_rs` `Artifact`s.
#[node(
    id = "gaia.firmware.web-bundle",
    inputs(store, assets, subdir, max_total_bytes),
    outputs(bundle, assets_bin, manifest, index_rs)
)]
pub fn firmware_web_bundle(
    store: &str,
    assets: Tree,
    subdir: Option<&String>,
    max_total_bytes: u64,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let src_obj = assets
        .object
        .object_ref()
        .ok_or_else(|| fail("`assets` tree is not in the store".into()))?;
    let clean_subdir = subdir.map(|s| s.trim()).filter(|s| !s.is_empty());

    let mut key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("max_total_bytes", max_total_bytes.to_string())
        .input("assets", src_obj.digest);
    if let Some(sub) = clean_subdir {
        key = key.config("subdir", sub);
    }

    let made = Step::new(&store, cx, MAKE_NAME, key.finish()).look_up_or_make(
        &[
            ("bundle", Path::new(BUNDLE_DIR)),
            ("assets_bin", Path::new(ASSETS_FILE)),
            ("manifest", Path::new(MANIFEST_FILE)),
            ("index_rs", Path::new(INDEX_RS_FILE)),
        ],
        |work| {
            let src_root = resolve_web_subdir(&store.path(&src_obj), clean_subdir).map_err(fail)?;
            let (manifest, blob, index_rs) =
                build_web_bundle_from_dir(&src_root, max_total_bytes).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&manifest)
                .map_err(|e| fail(format!("serializing {MANIFEST_FILE}: {e}")))?;

            let root = work.dir().join(BUNDLE_DIR);
            mkdir_0755(&root).map_err(fail)?;
            write_file_0644(&root.join(ASSETS_FILE), &blob).map_err(fail)?;
            write_file_0644(&root.join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&root.join(INDEX_RS_FILE), index_rs.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(ASSETS_FILE), &blob).map_err(fail)?;
            write_file_0644(&work.dir().join(MANIFEST_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(INDEX_RS_FILE), index_rs.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Tree {
            object: made.outputs["bundle"].into(),
            entries: Vec::new(),
        },
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["assets_bin"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("manifest"),
            object: made.outputs["manifest"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("rust"),
            object: made.outputs["index_rs"].into(),
        },
    ))
}

/// Fail-closed offline verifier node for a `gaia.firmware.web-bundle` `Tree`,
/// verifying `assets.bin`, `web-bundle.json`, every asset's MIME type, ETag,
/// SHA-256, and CRC-32C, `web_bundle_index.rs` byte-for-byte, and optional
/// `max_total_bytes` flash budget.
#[node(
    id = "gaia.check.web-bundle",
    inputs(store, bundle, max_total_bytes),
    outputs(report)
)]
pub fn check_web_bundle(
    store: &str,
    bundle: Tree,
    max_total_bytes: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);
    let bun_obj = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;

    let key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION)
        .config("max_total_bytes", max_total_bytes.to_string())
        .input("bundle", bun_obj.digest)
        .finish();

    let made = Step::new(&store, cx, CHECK_NAME, key).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let report =
                verify_web_bundle_dir(&store.path(&bun_obj), max_total_bytes).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            std::fs::write(work.dir().join(VERIFY_FILE), json)
                .map_err(|e| fail(format!("writing {VERIFY_FILE}: {e}")))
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
    fn bundles_verifies_web_assets_generates_no_std_index_and_fails_closed_on_budget_or_tamper() {
        let work = tempfile::tempdir().expect("tempdir");
        let ui_dir = work.path().join("ui");
        std::fs::create_dir_all(ui_dir.join("assets")).expect("mkdir");
        std::fs::write(
            ui_dir.join("index.html"),
            "<!DOCTYPE html><html><link rel=\"stylesheet\" href=\"/app.css\"><script src=\"/app.js\"></script></html>",
        )
        .expect("w html");
        std::fs::write(
            ui_dir.join("app.css"),
            "body{background:#0d1117;color:#e6edf3}",
        )
        .expect("w css");
        std::fs::write(ui_dir.join("app.js"), "console.log('ready');").expect("w js");
        std::fs::write(
            ui_dir.join("assets/logo.svg"),
            "<svg width=\"16\" height=\"16\"></svg>",
        )
        .expect("w svg");
        std::fs::write(ui_dir.join("config.json"), "{\"fps\":30}").expect("w json");

        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let run = |store: &Store, sp: &str| {
            let tree = Tree {
                object: store.put_tree(&ui_dir).expect("put ui").into(),
                entries: Vec::new(),
            };
            let (bun, blob_art, man, idx) =
                firmware_web_bundle(sp, tree, None, 4096, &Ctx::new()).expect("web bundle");
            let ver = check_web_bundle(sp, bun.clone(), 4096, &Ctx::new()).expect("verify web");
            (bun, blob_art, man, idx, ver)
        };

        let (bun_a, blob_a, man_a, idx_a, ver_a) = run(&store_a, &sa);
        let (bun_b, blob_b, man_b, idx_b, ver_b) = run(&store_b, &sb);
        assert_eq!(bun_a.object, bun_b.object);
        assert_eq!(blob_a.object, blob_b.object);
        assert_eq!(man_a.object, man_b.object);
        assert_eq!(idx_a.object, idx_b.object);
        assert_eq!(ver_a.object, ver_b.object);

        let man: WebBundleManifest = serde_json::from_slice(
            &std::fs::read(man_a.object.path_in(&store_a).expect("man")).expect("read man"),
        )
        .expect("parse man");
        assert_eq!(man.format, WEB_BUNDLE_FORMAT);
        assert_eq!(man.version, WEB_BUNDLE_VERSION);
        assert_eq!(man.asset_count, 5);
        assert!(
            man.assets
                .iter()
                .any(|a| a.route == "/index.html" && a.mime_type == "text/html; charset=utf-8")
        );
        assert!(
            man.assets
                .iter()
                .any(|a| a.route == "/assets/logo.svg" && a.mime_type == "image/svg+xml")
        );
        assert!(
            man.assets
                .iter()
                .any(|a| a.route == "/config.json"
                    && a.mime_type == "application/json; charset=utf-8")
        );

        let idx_rs = std::fs::read_to_string(idx_a.object.path_in(&store_a).expect("idx"))
            .expect("read idx");
        assert!(idx_rs.contains("pub struct WebAssetEntry"));
        assert!(idx_rs.contains("pub const WEB_ASSETS: &[WebAssetEntry]"));
        assert!(idx_rs.contains("pub fn lookup_web_asset(route: &str)"));
        assert!(idx_rs.contains("pub fn slice_web_asset<'a>"));
        assert!(!idx_rs.contains("std::"));
        assert!(!idx_rs.contains("unsafe"));

        let ver: WebBundleVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert_eq!(ver.format, WEB_BUNDLE_VERIFY_FORMAT);
        assert_eq!(ver.version, WEB_BUNDLE_VERIFY_VERSION);
        assert!(ver.verified);
        assert!(ver.index_rs_verified);

        // 1) Over flash byte budget fails closed naming largest assets.
        let err_cap = build_web_bundle_from_dir(&ui_dir, 64).expect_err("over budget must fail");
        assert!(err_cap.contains("over max_total_bytes (64 B)"), "{err_cap}");
        assert!(err_cap.contains("/index.html"), "{err_cap}");

        // 2) Tampering a byte in assets.bin fails closed.
        let src_bun = bun_a.object.path_in(&store_a).expect("bun dir");
        let tam_blob = work.path().join("tamper-blob");
        std::fs::create_dir_all(&tam_blob).expect("mkdir");
        gaia_store::copy_file(src_bun.join(MANIFEST_FILE), tam_blob.join(MANIFEST_FILE))
            .expect("cp man");
        gaia_store::copy_file(src_bun.join(INDEX_RS_FILE), tam_blob.join(INDEX_RS_FILE))
            .expect("cp idx");
        let mut raw = std::fs::read(src_bun.join(ASSETS_FILE)).expect("read blob");
        raw[5] ^= 0x01;
        std::fs::write(tam_blob.join(ASSETS_FILE), raw).expect("w bad blob");
        let err_b = verify_web_bundle_dir(&tam_blob, 0).expect_err("tampered blob must fail");
        assert!(err_b.contains("SHA-256 mismatch"), "{err_b}");

        // 3) Tampering web_bundle_index.rs fails closed.
        let tam_rs = work.path().join("tamper-rs");
        std::fs::create_dir_all(&tam_rs).expect("mkdir");
        gaia_store::copy_file(src_bun.join(MANIFEST_FILE), tam_rs.join(MANIFEST_FILE))
            .expect("cp man");
        gaia_store::copy_file(src_bun.join(ASSETS_FILE), tam_rs.join(ASSETS_FILE))
            .expect("cp blob");
        std::fs::write(tam_rs.join(INDEX_RS_FILE), format!("{idx_rs}// tampered\n"))
            .expect("w bad rs");
        let err_r = verify_web_bundle_dir(&tam_rs, 0).expect_err("tampered index_rs must fail");
        assert!(
            err_r.contains("does not match canonical generated index"),
            "{err_r}"
        );
    }
}
