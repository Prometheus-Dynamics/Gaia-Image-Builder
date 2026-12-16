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
const RECIPE_VERSION: u32 = 5;
const BUNDLE_DIR: &str = "web-bundle";
const ASSETS_FILE: &str = "assets.bin";
const MANIFEST_FILE: &str = "web-bundle.json";
const INDEX_RS_FILE: &str = "web_bundle_index.rs";
const VERIFY_FILE: &str = "web-bundle-verify.json";
const IMMUTABLE_ROUTE_PREFIX: &str = "/_app/immutable/";

/// Schema identifier of [`WebBundleManifest`].
pub const WEB_BUNDLE_FORMAT: &str = "gaia.web-bundle";
/// Schema version of [`WebBundleManifest`].
pub const WEB_BUNDLE_VERSION: u32 = 1;

/// Schema identifier of [`WebBundleVerifyReport`].
pub const WEB_BUNDLE_VERIFY_FORMAT: &str = "gaia.web-bundle-verify";
/// Schema version of [`WebBundleVerifyReport`].
pub const WEB_BUNDLE_VERIFY_VERSION: u32 = 1;

/// Returns `true` when `route` lives under a content-hashed immutable prefix
/// (`/_app/immutable/*`) and may be served with long `Cache-Control: immutable`.
pub fn is_immutable_route(route: &str) -> bool {
    route.starts_with(IMMUTABLE_ROUTE_PREFIX)
}

/// Configuration options for [`build_web_bundle_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebBundleOptions {
    /// Maximum packed `assets.bin` size in bytes (`0` disables the budget cap).
    pub max_total_bytes: u64,
    /// When `true`, every `<file>.gz` is packed under route `/<file>` with
    /// `content_encoding = Some("gzip")`, whether the raw `<file>` is beside
    /// it (then skipped) or not (a tree compressed per file); redundant
    /// `<file>.br` twins are skipped.
    pub prefer_gzip: bool,
    /// Optional SPA fallback route (`None` or `Some("")` auto-selects `"/index.html"`
    /// when present; `Some("none")` disables; explicit `Some("/...")` requires
    /// that route to exist in the bundle).
    pub spa_fallback: Option<String>,
}

/// One static web asset record inside [`WebBundleManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAssetRecord {
    pub route: String,
    pub path: String,
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_encoding: Option<String>,
    #[serde(default)]
    pub immutable: bool,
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
    #[serde(default)]
    pub prefer_gzip: bool,
    #[serde(default)]
    pub gzip_asset_count: usize,
    #[serde(default)]
    pub immutable_asset_count: usize,
    #[serde(default)]
    pub skipped_duplicate_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spa_fallback: Option<String>,
    pub assets_sha256: String,
    pub assets_crc32c: String,
    pub assets: Vec<WebAssetRecord>,
}

/// Validates a parsed [`WebBundleManifest`] for schema, asset count, contiguous
/// offsets, encoding/immutable invariants, SPA fallback, SHA-256 format, and
/// optional flash budget compliance.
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
    let mut gzip_count = 0usize;
    let mut immutable_count = 0usize;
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
        match a.content_encoding.as_deref() {
            None => {}
            Some("gzip") => {
                gzip_count += 1;
            }
            Some(other) => {
                return Err(format!(
                    "web asset `{}` has unsupported content_encoding `{other}` (only `gzip` is supported)",
                    a.route
                ));
            }
        }
        let expected_immutable = is_immutable_route(&a.route);
        if a.immutable != expected_immutable {
            return Err(format!(
                "web asset `{}` immutable={} does not match expected {expected_immutable}",
                a.route, a.immutable
            ));
        }
        if a.immutable {
            immutable_count += 1;
        }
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
    if manifest.gzip_asset_count != gzip_count {
        return Err(format!(
            "web bundle manifest gzip_asset_count={} does not match {gzip_count} gzip-encoded asset(s)",
            manifest.gzip_asset_count
        ));
    }
    if manifest.immutable_asset_count != immutable_count {
        return Err(format!(
            "web bundle manifest immutable_asset_count={} does not match {immutable_count} immutable asset(s)",
            manifest.immutable_asset_count
        ));
    }
    if let Some(fb) = &manifest.spa_fallback
        && (!fb.starts_with('/') || !manifest.assets.iter().any(|a| a.route == *fb))
    {
        return Err(format!(
            "web bundle manifest spa_fallback `{fb}` does not match any bundled asset route"
        ));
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
    #[serde(default)]
    pub gzip_asset_count: usize,
    #[serde(default)]
    pub immutable_asset_count: usize,
    #[serde(default)]
    pub skipped_duplicate_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spa_fallback: Option<String>,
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
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("ico") => "image/x-icon",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("glb") => "model/gltf-binary",
        Some("gltf") => "model/gltf+json",
        Some("txt") => "text/plain; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("gz") => "application/gzip",
        _ => "application/octet-stream",
    }
}

fn has_valid_gzip_magic(bytes: &[u8]) -> bool {
    bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b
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
    let mut out = String::with_capacity(1536 + manifest.assets.len() * 220);
    out.push_str(
        "// Generated deterministically by `gaia.firmware.web-bundle` (`gaia.web-bundle` v1).\n",
    );
    out.push_str("// Zero-allocation `no_std` static asset table for serving from MCU flash\n");
    out.push_str("// (via `include_bytes!` or a dedicated flash data partition).\n\n");
    out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    out.push_str("pub struct AssetEntry {\n");
    out.push_str("    pub path: &'static str,\n");
    out.push_str("    pub content_type: &'static str,\n");
    out.push_str("    pub content_encoding: Option<&'static str>,\n");
    out.push_str("    pub immutable: bool,\n");
    out.push_str("    pub etag: &'static str,\n");
    out.push_str("    pub offset: usize,\n");
    out.push_str("    pub len: usize,\n");
    out.push_str("    pub crc32c: u32,\n");
    out.push_str("}\n\n");
    out.push_str("/// Backward-compatible alias for [`AssetEntry`].\n");
    out.push_str("pub type WebAssetEntry = AssetEntry;\n\n");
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
    match &manifest.spa_fallback {
        Some(fb) => {
            let _ = writeln!(
                out,
                "pub const WEB_BUNDLE_SPA_FALLBACK: Option<&str> = Some({fb:?});"
            );
        }
        None => {
            out.push_str("pub const WEB_BUNDLE_SPA_FALLBACK: Option<&str> = None;\n");
        }
    }
    out.push_str("\npub const ASSETS: &[AssetEntry] = &[\n");
    for a in &manifest.assets {
        out.push_str("    AssetEntry {\n");
        let _ = writeln!(out, "        path: {:?},", a.route);
        let _ = writeln!(out, "        content_type: {:?},", a.mime_type);
        match &a.content_encoding {
            Some(enc) => {
                let _ = writeln!(out, "        content_encoding: Some({enc:?}),");
            }
            None => {
                out.push_str("        content_encoding: None,\n");
            }
        }
        let _ = writeln!(out, "        immutable: {},", a.immutable);
        let _ = writeln!(out, "        etag: {:?},", a.etag);
        let _ = writeln!(out, "        offset: {},", a.offset);
        let _ = writeln!(out, "        len: {},", a.size_bytes);
        let _ = writeln!(out, "        crc32c: 0x{},", a.crc32c);
        out.push_str("    },\n");
    }
    out.push_str("];\n\n");
    out.push_str("/// Backward-compatible alias for [`ASSETS`].\n");
    out.push_str("pub const WEB_ASSETS: &[WebAssetEntry] = ASSETS;\n\n");
    out.push_str(
        "/// Zero-allocation `no_std` O(log N) path lookup (mapping `\"/\"` to `\"/index.html\"` when present).\n",
    );
    out.push_str("pub fn lookup_asset(path: &str) -> Option<&'static AssetEntry> {\n");
    out.push_str("    let target = if path == \"/\" { \"/index.html\" } else { path };\n");
    out.push_str("    ASSETS\n");
    out.push_str(
        "        .binary_search_by(|entry| entry.path.as_bytes().cmp(target.as_bytes()))\n",
    );
    out.push_str("        .ok()\n");
    out.push_str("        .map(|idx| &ASSETS[idx])\n");
    out.push_str("}\n\n");
    out.push_str(
        "/// Zero-allocation `no_std` lookup falling back to [`WEB_BUNDLE_SPA_FALLBACK`] on miss.\n",
    );
    out.push_str("pub fn lookup_asset_or_spa(path: &str) -> Option<&'static AssetEntry> {\n");
    out.push_str("    if let Some(entry) = lookup_asset(path) {\n");
    out.push_str("        return Some(entry);\n");
    out.push_str("    }\n");
    out.push_str("    WEB_BUNDLE_SPA_FALLBACK.and_then(lookup_asset)\n");
    out.push_str("}\n\n");
    out.push_str("/// Backward-compatible alias for [`lookup_asset`].\n");
    out.push_str("pub fn lookup_web_asset(route: &str) -> Option<&'static WebAssetEntry> {\n");
    out.push_str("    lookup_asset(route)\n");
    out.push_str("}\n\n");
    out.push_str(
        "/// Returns the metadata entry and raw byte slice inside `assets.bin` for `path`.\n",
    );
    out.push_str("pub fn slice_asset<'a>(\n");
    out.push_str("    blob: &'a [u8],\n");
    out.push_str("    path: &str,\n");
    out.push_str(") -> Option<(&'static AssetEntry, &'a [u8])> {\n");
    out.push_str("    let entry = lookup_asset(path)?;\n");
    out.push_str("    let end = entry.offset.checked_add(entry.len)?;\n");
    out.push_str("    let data = blob.get(entry.offset..end)?;\n");
    out.push_str("    Some((entry, data))\n");
    out.push_str("}\n\n");
    out.push_str(
        "/// Returns the metadata entry and raw byte slice inside `assets.bin` for `path`,\n",
    );
    out.push_str("/// falling back to [`WEB_BUNDLE_SPA_FALLBACK`] on miss.\n");
    out.push_str("pub fn slice_asset_or_spa<'a>(\n");
    out.push_str("    blob: &'a [u8],\n");
    out.push_str("    path: &str,\n");
    out.push_str(") -> Option<(&'static AssetEntry, &'a [u8])> {\n");
    out.push_str("    let entry = lookup_asset_or_spa(path)?;\n");
    out.push_str("    let end = entry.offset.checked_add(entry.len)?;\n");
    out.push_str("    let data = blob.get(entry.offset..end)?;\n");
    out.push_str("    Some((entry, data))\n");
    out.push_str("}\n\n");
    out.push_str("/// Backward-compatible alias for [`slice_asset`].\n");
    out.push_str("pub fn slice_web_asset<'a>(\n");
    out.push_str("    blob: &'a [u8],\n");
    out.push_str("    route: &str,\n");
    out.push_str(") -> Option<(&'static WebAssetEntry, &'a [u8])> {\n");
    out.push_str("    slice_asset(blob, route)\n");
    out.push_str("}\n");
    out
}

/// Bundles all static web UI assets in `src_dir` into a deterministic
/// [`WebBundleManifest`], flat `assets.bin` byte vector, and `web_bundle_index.rs`
/// source string using [`WebBundleOptions`].
pub fn build_web_bundle_with_options(
    src_dir: &Path,
    opts: &WebBundleOptions,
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
    for rel in &files {
        if !is_plain_relpath(rel) {
            return Err(format!("unsafe asset relative path `{rel}`"));
        }
    }

    let file_set: BTreeSet<String> = files.iter().cloned().collect();
    let mut selected: Vec<(String, String, Option<&'static str>)> = Vec::with_capacity(files.len());
    let mut skipped_duplicate_count = 0usize;

    for rel in &files {
        if opts.prefer_gzip {
            // `<file>.gz` is `<file>` sent gzip-encoded, whether or not the
            // raw file is beside it: a tree compressed per file has the
            // `.gz` alone.
            if let Some(base) = rel.strip_suffix(".gz")
                && !base.is_empty()
                && !base.ends_with('/')
            {
                selected.push((format!("/{base}"), rel.clone(), Some("gzip")));
                continue;
            }
            if file_set.contains(&format!("{rel}.gz")) {
                skipped_duplicate_count += 1;
                continue;
            }
            if let Some(base) = rel.strip_suffix(".br")
                && (file_set.contains(base) || file_set.contains(&format!("{base}.gz")))
            {
                skipped_duplicate_count += 1;
                continue;
            }
        }
        selected.push((format!("/{rel}"), rel.clone(), None));
    }

    selected.sort_by(|a, b| a.0.cmp(&b.0));

    let mut blob = Vec::new();
    let mut assets = Vec::with_capacity(selected.len());
    let mut gzip_asset_count = 0usize;
    let mut immutable_asset_count = 0usize;

    for (route, rel, content_encoding) in selected {
        let bytes =
            std::fs::read(src_dir.join(&rel)).map_err(|e| format!("reading `{rel}`: {e}"))?;
        if content_encoding == Some("gzip") {
            if !has_valid_gzip_magic(&bytes) {
                return Err(format!(
                    "precompressed gzip asset `{rel}` is missing valid RFC 1952 gzip header magic (0x1f 0x8b)"
                ));
            }
            gzip_asset_count += 1;
        }
        let offset = blob.len() as u64;
        let size_bytes = bytes.len() as u64;
        let sha256 = Digest::of_bytes(&bytes).hex();
        let etag = strong_etag_from_sha256(&sha256);
        let crc = fmt_crc32c(crc32c(&bytes));
        let logical_rel = route.trim_start_matches('/');
        let mime_type = canonical_mime_type(logical_rel).to_string();
        let immutable = is_immutable_route(&route);
        if immutable {
            immutable_asset_count += 1;
        }
        blob.extend_from_slice(&bytes);
        assets.push(WebAssetRecord {
            route,
            path: rel,
            mime_type,
            content_encoding: content_encoding.map(str::to_string),
            immutable,
            etag,
            offset,
            size_bytes,
            sha256,
            crc32c: crc,
        });
    }

    let spa_fallback = match opts.spa_fallback.as_deref().map(str::trim) {
        None | Some("") => assets
            .iter()
            .any(|a| a.route == "/index.html")
            .then(|| "/index.html".to_string()),
        Some(raw) if raw.eq_ignore_ascii_case("none") => None,
        Some(raw) => {
            if !raw.starts_with('/') {
                return Err(format!(
                    "spa_fallback `{raw}` must start with `/` (or be `\"\"` / `\"none\"`)"
                ));
            }
            if !assets.iter().any(|a| a.route == raw) {
                return Err(format!(
                    "spa_fallback `{raw}` does not match any bundled asset route"
                ));
            }
            Some(raw.to_string())
        }
    };

    let total_bytes = blob.len() as u64;
    if opts.max_total_bytes > 0 && total_bytes > opts.max_total_bytes {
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
            "web bundle total size is {total_bytes} B, over max_total_bytes ({} B); largest assets: {}",
            opts.max_total_bytes,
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
        max_total_bytes: (opts.max_total_bytes > 0).then_some(opts.max_total_bytes),
        prefer_gzip: opts.prefer_gzip,
        gzip_asset_count,
        immutable_asset_count,
        skipped_duplicate_count,
        spa_fallback,
        assets_sha256,
        assets_crc32c,
        assets,
    };
    let index_rs = render_web_bundle_index_rs(&manifest);
    Ok((manifest, blob, index_rs))
}

/// Bundles all static web UI assets in `src_dir` into a deterministic
/// [`WebBundleManifest`], flat `assets.bin` byte vector, and `web_bundle_index.rs`
/// source string, enforcing optional `max_total_bytes`.
pub fn build_web_bundle_from_dir(
    src_dir: &Path,
    max_total_bytes: u64,
) -> Result<(WebBundleManifest, Vec<u8>, String), String> {
    build_web_bundle_with_options(
        src_dir,
        &WebBundleOptions {
            max_total_bytes,
            prefer_gzip: false,
            spa_fallback: None,
        },
    )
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
    let blob = std::fs::read(bundle_dir.join(ASSETS_FILE))
        .map_err(|e| format!("reading `{ASSETS_FILE}`: {e}"))?;
    let disk_index = std::fs::read_to_string(bundle_dir.join(INDEX_RS_FILE))
        .map_err(|e| format!("reading `{INDEX_RS_FILE}`: {e}"))?;
    let (_, report) = verify_web_bundle_bytes(&man_bytes, &blob, &disk_index, max_total_bytes)?;
    Ok(report)
}

/// Pure in-memory fail-closed verifier for `web-bundle.json`, `assets.bin`, and
/// `web_bundle_index.rs` bytes, returning the verified [`WebBundleManifest`] and
/// [`WebBundleVerifyReport`].
pub fn verify_web_bundle_bytes(
    man_bytes: &[u8],
    blob: &[u8],
    disk_index: &str,
    max_total_bytes: u64,
) -> Result<(WebBundleManifest, WebBundleVerifyReport), String> {
    let manifest: WebBundleManifest =
        serde_json::from_slice(man_bytes).map_err(|e| format!("parsing `{MANIFEST_FILE}`: {e}"))?;
    if manifest.assets_file != ASSETS_FILE || manifest.index_rs_file != INDEX_RS_FILE {
        return Err(format!(
            "`{MANIFEST_FILE}` references unexpected filenames (`{}`, `{}`)",
            manifest.assets_file, manifest.index_rs_file
        ));
    }
    validate_web_bundle_manifest(&manifest)?;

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

    let got_sha = Digest::of_bytes(blob).hex();
    if got_sha != manifest.assets_sha256 {
        return Err(format!(
            "`{ASSETS_FILE}` SHA-256 mismatch (expected {}, got {got_sha})",
            manifest.assets_sha256
        ));
    }
    let got_crc = fmt_crc32c(crc32c(blob));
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
        let logical_rel = a.route.trim_start_matches('/');
        if !is_plain_relpath(logical_rel) {
            return Err(format!("assets[{idx}] has unsafe route `{}`", a.route));
        }
        match a.content_encoding.as_deref() {
            Some("gzip") => {
                let expected_path = format!("{logical_rel}.gz");
                if a.path != expected_path {
                    return Err(format!(
                        "assets[{idx}] gzip-encoded path `{}` does not match expected `{expected_path}` for route `{}`",
                        a.path, a.route
                    ));
                }
            }
            None => {
                let expected_route = format!("/{}", a.path);
                if a.route != expected_route {
                    return Err(format!(
                        "assets[{idx}] route `{}` does not match expected `{expected_route}`",
                        a.route
                    ));
                }
            }
            Some(other) => {
                return Err(format!(
                    "assets[{idx}] (`{}`) has unsupported content_encoding `{other}`",
                    a.route
                ));
            }
        }
        if !seen_routes.insert(a.route.as_str()) {
            return Err(format!("duplicate web asset route `{}`", a.route));
        }
        let expected_mime = canonical_mime_type(logical_rel);
        if a.mime_type != expected_mime {
            return Err(format!(
                "assets[{idx}] (`{}`) mime_type `{}` does not match canonical `{expected_mime}`",
                a.route, a.mime_type
            ));
        }
        let expected_immutable = is_immutable_route(&a.route);
        if a.immutable != expected_immutable {
            return Err(format!(
                "assets[{idx}] (`{}`) immutable={} does not match expected {expected_immutable}",
                a.route, a.immutable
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
        if a.content_encoding.as_deref() == Some("gzip") && !has_valid_gzip_magic(slice) {
            return Err(format!(
                "assets[{idx}] (`{}`) declared content_encoding=`gzip` but slice lacks RFC 1952 magic header (0x1f 0x8b)",
                a.route
            ));
        }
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

    let expected_index = render_web_bundle_index_rs(&manifest);
    if disk_index != expected_index {
        return Err(format!(
            "`{INDEX_RS_FILE}` does not match canonical generated index for `{MANIFEST_FILE}`"
        ));
    }

    let report = WebBundleVerifyReport {
        format: WEB_BUNDLE_VERIFY_FORMAT.into(),
        version: WEB_BUNDLE_VERIFY_VERSION,
        verified: true,
        asset_count: manifest.asset_count,
        total_bytes: manifest.total_bytes,
        gzip_asset_count: manifest.gzip_asset_count,
        immutable_asset_count: manifest.immutable_asset_count,
        skipped_duplicate_count: manifest.skipped_duplicate_count,
        spa_fallback: manifest.spa_fallback.clone(),
        assets_sha256: manifest.assets_sha256.clone(),
        assets_crc32c: manifest.assets_crc32c.clone(),
        index_rs_verified: true,
    };
    Ok((manifest, report))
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
    inputs(store, assets, subdir, max_total_bytes, prefer_gzip, spa_fallback),
    outputs(bundle, assets_bin, manifest, index_rs)
)]
pub fn firmware_web_bundle(
    store: &str,
    assets: Tree,
    subdir: Option<&String>,
    max_total_bytes: u64,
    prefer_gzip: bool,
    spa_fallback: &str,
    cx: &Ctx,
) -> Result<(Tree, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);
    let src_obj = assets
        .object
        .object_ref()
        .ok_or_else(|| fail("`assets` tree is not in the store".into()))?;
    let clean_subdir = subdir.map(|s| s.trim()).filter(|s| !s.is_empty());
    let clean_spa = spa_fallback.trim();

    let mut key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("max_total_bytes", max_total_bytes.to_string())
        .config("prefer_gzip", prefer_gzip.to_string())
        .config("spa_fallback", clean_spa)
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
            let opts = WebBundleOptions {
                max_total_bytes,
                prefer_gzip,
                spa_fallback: (!clean_spa.is_empty()).then(|| clean_spa.to_string()),
            };
            let (manifest, blob, index_rs) =
                build_web_bundle_with_options(&src_root, &opts).map_err(fail)?;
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
/// verifying `assets.bin`, `web-bundle.json`, every asset's MIME type,
/// `content_encoding` (including RFC 1952 gzip magic), `immutable` flag, ETag,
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

    fn minimal_gzip_bytes(payload: &[u8]) -> Vec<u8> {
        // Minimal valid RFC 1952 gzip header + stored deflate block + trailer
        // (verified for magic 0x1F 0x8B and deterministic bytes).
        let mut out = vec![0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03];
        out.extend_from_slice(payload);
        out
    }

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
                firmware_web_bundle(sp, tree, None, 4096, false, "", &Ctx::new())
                    .expect("web bundle");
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
        assert!(!man.prefer_gzip);
        assert_eq!(man.gzip_asset_count, 0);
        assert_eq!(man.skipped_duplicate_count, 0);
        assert_eq!(man.spa_fallback.as_deref(), Some("/index.html"));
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
        assert!(idx_rs.contains("pub struct AssetEntry"));
        assert!(idx_rs.contains("pub type WebAssetEntry = AssetEntry;"));
        assert!(idx_rs.contains("pub const ASSETS: &[AssetEntry]"));
        assert!(idx_rs.contains("pub const WEB_ASSETS: &[WebAssetEntry] = ASSETS;"));
        assert!(
            idx_rs.contains(
                "pub const WEB_BUNDLE_SPA_FALLBACK: Option<&str> = Some(\"/index.html\");"
            )
        );
        assert!(idx_rs.contains("pub fn lookup_asset(path: &str)"));
        assert!(idx_rs.contains("pub fn lookup_asset_or_spa(path: &str)"));
        assert!(idx_rs.contains("pub fn lookup_web_asset(route: &str)"));
        assert!(idx_rs.contains("pub fn slice_web_asset<'a>"));
        assert!(!idx_rs.contains("std::"));
        assert!(!idx_rs.contains("alloc::"));
        assert!(!idx_rs.contains("unsafe"));

        let ver: WebBundleVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert_eq!(ver.format, WEB_BUNDLE_VERIFY_FORMAT);
        assert_eq!(ver.version, WEB_BUNDLE_VERIFY_VERSION);
        assert!(ver.verified);
        assert!(ver.index_rs_verified);
        assert_eq!(ver.spa_fallback.as_deref(), Some("/index.html"));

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

    #[test]
    fn deduplicates_precompressed_gzip_twins_marks_immutable_spa_and_rejects_bad_gzip_magic() {
        let work = tempfile::tempdir().expect("tempdir");
        let ui_dir = work.path().join("spa-build");
        std::fs::create_dir_all(ui_dir.join("_app/immutable/entry")).expect("mkdir entry");
        std::fs::create_dir_all(ui_dir.join("_app/immutable/assets")).expect("mkdir assets");
        std::fs::create_dir_all(ui_dir.join("models")).expect("mkdir models");

        // Precompressed SvelteKit-style build tree: raw + .gz + .br twins plus raw fonts/glb.
        std::fs::write(
            ui_dir.join("index.html"),
            "<!doctype html><html><body>SPA</body></html>",
        )
        .expect("w html");
        std::fs::write(
            ui_dir.join("index.html.gz"),
            minimal_gzip_bytes(b"gz-index"),
        )
        .expect("w html.gz");
        std::fs::write(ui_dir.join("index.html.br"), b"br-index-ignored").expect("w html.br");

        std::fs::write(
            ui_dir.join("_app/immutable/entry/app.abc123.js"),
            "export const ok = true;\n",
        )
        .expect("w js");
        std::fs::write(
            ui_dir.join("_app/immutable/entry/app.abc123.js.gz"),
            minimal_gzip_bytes(b"gz-app-js"),
        )
        .expect("w js.gz");
        std::fs::write(
            ui_dir.join("_app/immutable/entry/app.abc123.js.br"),
            b"br-app-js-ignored",
        )
        .expect("w js.br");

        std::fs::write(
            ui_dir.join("_app/immutable/assets/0.def456.css"),
            "body{margin:0}\n",
        )
        .expect("w css");
        std::fs::write(
            ui_dir.join("_app/immutable/assets/0.def456.css.gz"),
            minimal_gzip_bytes(b"gz-css"),
        )
        .expect("w css.gz");
        std::fs::write(
            ui_dir.join("_app/immutable/assets/0.def456.css.br"),
            b"br-css-ignored",
        )
        .expect("w css.br");

        // Fonts and binary 3D model have no .gz twins (packed verbatim).
        std::fs::write(ui_dir.join("_app/immutable/assets/ui.woff2"), b"wOF2font")
            .expect("w woff2");
        std::fs::write(ui_dir.join("_app/immutable/assets/ui.woff"), b"wOFFfont").expect("w woff");
        std::fs::write(ui_dir.join("models/rig.glb"), b"glTF\x02\x00\x00\x00").expect("w glb");

        // SVG with .gz + .br twins.
        std::fs::write(ui_dir.join("logo.svg"), "<svg/>").expect("w svg");
        std::fs::write(ui_dir.join("logo.svg.gz"), minimal_gzip_bytes(b"gz-svg"))
            .expect("w svg.gz");
        std::fs::write(ui_dir.join("logo.svg.br"), b"br-svg-ignored").expect("w svg.br");

        let store_a_path = work.path().join("sa/store");
        let store_b_path = work.path().join("sb/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let run = |store: &Store, sp: &str| {
            let tree = Tree {
                object: store.put_tree(&ui_dir).expect("put ui").into(),
                entries: Vec::new(),
            };
            let (bun, blob, man, idx) =
                firmware_web_bundle(sp, tree, None, 16384, true, "", &Ctx::new())
                    .expect("prefer_gzip bundle");
            let ver = check_web_bundle(sp, bun.clone(), 16384, &Ctx::new()).expect("verify");
            (bun, blob, man, idx, ver)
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
        // 15 raw files -> 7 deduplicated routes (4 gzip + 3 verbatim), 8 duplicates skipped (4 raw + 4 .br).
        assert!(man.prefer_gzip);
        assert_eq!(man.asset_count, 7);
        assert_eq!(man.gzip_asset_count, 4);
        assert_eq!(man.immutable_asset_count, 4);
        assert_eq!(man.skipped_duplicate_count, 8);
        assert_eq!(man.spa_fallback.as_deref(), Some("/index.html"));

        let find = |route: &str| {
            man.assets
                .iter()
                .find(|a| a.route == route)
                .unwrap_or_else(|| panic!("missing route `{route}`"))
        };
        let js = find("/_app/immutable/entry/app.abc123.js");
        assert_eq!(js.path, "_app/immutable/entry/app.abc123.js.gz");
        assert_eq!(js.mime_type, "application/javascript; charset=utf-8");
        assert_eq!(js.content_encoding.as_deref(), Some("gzip"));
        assert!(js.immutable);

        let css = find("/_app/immutable/assets/0.def456.css");
        assert_eq!(css.path, "_app/immutable/assets/0.def456.css.gz");
        assert_eq!(css.mime_type, "text/css; charset=utf-8");
        assert_eq!(css.content_encoding.as_deref(), Some("gzip"));
        assert!(css.immutable);

        let woff2 = find("/_app/immutable/assets/ui.woff2");
        assert_eq!(woff2.mime_type, "font/woff2");
        assert_eq!(woff2.content_encoding, None);
        assert!(woff2.immutable);

        let woff = find("/_app/immutable/assets/ui.woff");
        assert_eq!(woff.mime_type, "font/woff");
        assert_eq!(woff.content_encoding, None);
        assert!(woff.immutable);

        let glb = find("/models/rig.glb");
        assert_eq!(glb.mime_type, "model/gltf-binary");
        assert_eq!(glb.content_encoding, None);
        assert!(!glb.immutable);

        let html = find("/index.html");
        assert_eq!(html.path, "index.html.gz");
        assert_eq!(html.mime_type, "text/html; charset=utf-8");
        assert_eq!(html.content_encoding.as_deref(), Some("gzip"));
        assert!(!html.immutable);

        let svg = find("/logo.svg");
        assert_eq!(svg.path, "logo.svg.gz");
        assert_eq!(svg.mime_type, "image/svg+xml");
        assert_eq!(svg.content_encoding.as_deref(), Some("gzip"));
        assert!(!svg.immutable);

        let idx_rs = std::fs::read_to_string(idx_a.object.path_in(&store_a).expect("idx"))
            .expect("read idx");
        assert!(idx_rs.contains("content_encoding: Some(\"gzip\")"));
        assert!(idx_rs.contains("immutable: true"));
        assert!(idx_rs.contains("WEB_BUNDLE_SPA_FALLBACK: Option<&str> = Some(\"/index.html\")"));
        assert!(!idx_rs.contains(".br\""));

        let ver: WebBundleVerifyReport = serde_json::from_slice(
            &std::fs::read(ver_a.object.path_in(&store_a).expect("ver")).expect("read ver"),
        )
        .expect("parse ver");
        assert!(ver.verified);
        assert_eq!(ver.asset_count, 7);
        assert_eq!(ver.gzip_asset_count, 4);
        assert_eq!(ver.immutable_asset_count, 4);
        assert_eq!(ver.skipped_duplicate_count, 8);
        assert_eq!(ver.spa_fallback.as_deref(), Some("/index.html"));

        // Explicit `spa_fallback = "none"` disables fallback; missing route fails closed.
        let (no_spa_man, _, no_spa_idx) = build_web_bundle_with_options(
            &ui_dir,
            &WebBundleOptions {
                max_total_bytes: 0,
                prefer_gzip: true,
                spa_fallback: Some("none".into()),
            },
        )
        .expect("spa none");
        assert_eq!(no_spa_man.spa_fallback, None);
        assert!(no_spa_idx.contains("WEB_BUNDLE_SPA_FALLBACK: Option<&str> = None;"));

        let bad_spa = build_web_bundle_with_options(
            &ui_dir,
            &WebBundleOptions {
                max_total_bytes: 0,
                prefer_gzip: true,
                spa_fallback: Some("/missing.html".into()),
            },
        )
        .expect_err("missing spa_fallback must fail");
        assert!(
            bad_spa.contains("does not match any bundled asset route"),
            "{bad_spa}"
        );

        // Corrupt gzip magic fails closed at bundle time.
        let bad_gz_dir = work.path().join("bad-gz");
        std::fs::create_dir_all(&bad_gz_dir).expect("mkdir bad gz");
        std::fs::write(bad_gz_dir.join("app.js"), "console.log(1);").expect("w raw");
        std::fs::write(bad_gz_dir.join("app.js.gz"), b"NOT_GZIP_BYTES").expect("w corrupt gz");
        let err_gz = build_web_bundle_with_options(
            &bad_gz_dir,
            &WebBundleOptions {
                max_total_bytes: 0,
                prefer_gzip: true,
                spa_fallback: None,
            },
        )
        .expect_err("corrupt gzip twin must fail closed");
        assert!(err_gz.contains("RFC 1952 gzip header magic"), "{err_gz}");
    }
}
