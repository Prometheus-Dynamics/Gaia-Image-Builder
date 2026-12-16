//! `gaia.firmware.web-partition`: a web bundle laid out as the contents of a
//! flash partition of its own, which a firmware serves from without being
//! built with it (format `gaia.web-partition` v1).
//!
//! The web bundle (`gaia.firmware.web-bundle`) gives the assets and a route
//! table as Rust source to compile into the firmware. A UI written to a
//! partition at first flash and rewritten only when the UI changes must carry
//! its own route table, so the firmware finds its files without being rebuilt.
//! This lays the bundle out so: its length and SHA-256 in front, for the
//! firmware to check the partition before it serves from it, then the table,
//! then the files.
//!
//! All integers are little-endian. Offsets in entries count from the start of
//! the body (the first byte after the header).
//!
//! ```text
//! header, 64 bytes:
//!   0   8  magic "GAIAWEB1"
//!   8   4  u32 header length (64)
//!   12  4  u32 entry count N
//!   16  4  u32 body length (bytes after the header)
//!   20  4  u32 index of the SPA fallback entry, or 0xFFFF_FFFF for none
//!   24 32  SHA-256 of the body
//!   56  8  zero
//! body:
//!   N entries of 32 bytes, sorted by route (bytewise), so a lookup can bisect:
//!     0   4  u32 route offset      4   2  u16 route length
//!     6   2  u16 MIME type length  8   4  u32 MIME type offset
//!     12  4  u32 data offset       16  4  u32 data length
//!     20  4  u32 CRC-32C (Castagnoli) of the data
//!     24  1  flags: bit 0 gzip-encoded, bit 1 immutable (cacheable forever)
//!     25  7  zero
//!   the routes, then the MIME types, as UTF-8 with no terminator
//!   zero bytes to a multiple of 4
//!   the data, each file's bytes as the bundle has them, in entry order
//! ```
//!
//! The data is the bundle's `assets.bin` byte for byte, so a file is sent as
//! it was built (`gzip`-encoded when its flag says so). The output is the
//! partition's contents only: whatever follows it in the partition is not
//! part of it (the body length says where it ends).

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::web_bundle::{WebBundleManifest, verify_web_bundle_dir};

const NAME: &str = "gaia.firmware.web-partition";
const RECIPE_VERSION: u32 = 1;
const OUTPUT: &str = "web-partition.bin";

/// The partition's magic.
pub const WEB_PARTITION_MAGIC: &[u8; 8] = b"GAIAWEB1";
/// The header's length.
pub const WEB_PARTITION_HEADER_LEN: usize = 64;
/// One entry's length.
pub const WEB_PARTITION_ENTRY_LEN: usize = 32;
/// The fallback index when there is none.
pub const WEB_PARTITION_NO_FALLBACK: u32 = u32::MAX;
/// Entry flag: the data is gzip-encoded.
pub const WEB_PARTITION_GZIP: u8 = 1;
/// Entry flag: the route is immutable.
pub const WEB_PARTITION_IMMUTABLE: u8 = 2;

fn u32_of(value: usize, what: &str) -> Result<u32, String> {
    u32::try_from(value).map_err(|_| format!("{what} ({value}) does not fit in 32 bits"))
}

fn u16_of(value: usize, what: &str) -> Result<u16, String> {
    u16::try_from(value).map_err(|_| format!("{what} ({value} bytes) does not fit in 16 bits"))
}

/// The partition's bytes for a bundle's manifest and its `assets.bin`.
pub fn render_web_partition(
    manifest: &WebBundleManifest,
    assets: &[u8],
) -> Result<Vec<u8>, String> {
    let mut entries: Vec<_> = manifest.assets.iter().collect();
    entries.sort_by(|a, b| a.route.as_bytes().cmp(b.route.as_bytes()));
    let count = entries.len();
    let table = count * WEB_PARTITION_ENTRY_LEN;
    let mut strings = Vec::new();
    let mut routes = Vec::with_capacity(count);
    for a in &entries {
        routes.push((table + strings.len(), a.route.len()));
        strings.extend_from_slice(a.route.as_bytes());
    }
    let mut mimes = Vec::with_capacity(count);
    for a in &entries {
        mimes.push((table + strings.len(), a.mime_type.len()));
        strings.extend_from_slice(a.mime_type.as_bytes());
    }
    let data_start = (table + strings.len()).next_multiple_of(4);
    let mut body = Vec::with_capacity(data_start + assets.len());
    for (i, a) in entries.iter().enumerate() {
        let start = usize::try_from(a.offset).map_err(|_| "an asset offset too large")?;
        let len = usize::try_from(a.size_bytes).map_err(|_| "an asset size too large")?;
        let data = assets
            .get(start..start + len)
            .ok_or_else(|| format!("asset `{}` lies outside assets.bin", a.route))?;
        let mut flags = 0u8;
        match a.content_encoding.as_deref() {
            None => {}
            Some("gzip") => flags |= WEB_PARTITION_GZIP,
            Some(other) => return Err(format!("asset `{}` has encoding `{other}`", a.route)),
        }
        if a.immutable {
            flags |= WEB_PARTITION_IMMUTABLE;
        }
        body.extend_from_slice(&u32_of(routes[i].0, "a route offset")?.to_le_bytes());
        body.extend_from_slice(
            &u16_of(routes[i].1, &format!("route `{}`", a.route))?.to_le_bytes(),
        );
        body.extend_from_slice(&u16_of(mimes[i].1, "a MIME type")?.to_le_bytes());
        body.extend_from_slice(&u32_of(mimes[i].0, "a MIME type offset")?.to_le_bytes());
        body.extend_from_slice(&u32_of(data_start + start, "a data offset")?.to_le_bytes());
        body.extend_from_slice(&u32_of(len, "a file's length")?.to_le_bytes());
        body.extend_from_slice(&crate::flash_manifest::crc32c(data).to_le_bytes());
        body.push(flags);
        body.extend_from_slice(&[0u8; 7]);
    }
    body.extend_from_slice(&strings);
    body.resize(data_start, 0);
    body.extend_from_slice(assets);
    let fallback = match &manifest.spa_fallback {
        None => WEB_PARTITION_NO_FALLBACK,
        Some(route) => {
            let at = entries
                .iter()
                .position(|a| &a.route == route)
                .ok_or_else(|| format!("the SPA fallback `{route}` is no asset's route"))?;
            u32_of(at, "the fallback index")?
        }
    };
    let mut out = Vec::with_capacity(WEB_PARTITION_HEADER_LEN + body.len());
    out.extend_from_slice(WEB_PARTITION_MAGIC);
    out.extend_from_slice(&(WEB_PARTITION_HEADER_LEN as u32).to_le_bytes());
    out.extend_from_slice(&u32_of(count, "the entry count")?.to_le_bytes());
    out.extend_from_slice(&u32_of(body.len(), "the body length")?.to_le_bytes());
    out.extend_from_slice(&fallback.to_le_bytes());
    out.extend_from_slice(Digest::of_bytes(&body).as_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&body);
    Ok(out)
}

/// One file as a reader of the partition finds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPartitionEntry {
    pub route: String,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub gzip: bool,
    pub immutable: bool,
}

/// Reads a partition back as a firmware would: the header, the body's length
/// and SHA-256, and every entry with its data and CRC-32C. Bytes after the
/// body are ignored (the rest of the partition). Returns the entries in their
/// order and the fallback's index.
pub fn read_web_partition(bytes: &[u8]) -> Result<(Vec<WebPartitionEntry>, Option<usize>), String> {
    // Every caller reads inside a slice it has measured.
    let u32_at = |b: &[u8], at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let u16_at = |b: &[u8], at: usize| u16::from_le_bytes([b[at], b[at + 1]]);
    if bytes.len() < WEB_PARTITION_HEADER_LEN || &bytes[..8] != WEB_PARTITION_MAGIC {
        return Err("not a web partition: no GAIAWEB1 header".into());
    }
    if u32_at(bytes, 8) as usize != WEB_PARTITION_HEADER_LEN || bytes[56..64] != [0; 8] {
        return Err("a header of another length or with reserved bytes set".into());
    }
    let count = u32_at(bytes, 12) as usize;
    let body_len = u32_at(bytes, 16) as usize;
    let body = bytes
        .get(WEB_PARTITION_HEADER_LEN..WEB_PARTITION_HEADER_LEN + body_len)
        .ok_or("the body is shorter than the header says")?;
    if Digest::of_bytes(body).as_bytes()[..] != bytes[24..56] {
        return Err("the body's SHA-256 is not the header's".into());
    }
    let fallback = match u32_at(bytes, 20) {
        WEB_PARTITION_NO_FALLBACK => None,
        at if (at as usize) < count => Some(at as usize),
        at => {
            return Err(format!(
                "the fallback index {at} is past the {count} entries"
            ));
        }
    };
    let text = |off: usize, len: usize| -> Result<String, String> {
        let raw = body
            .get(off..off + len)
            .ok_or("a string outside the body")?;
        String::from_utf8(raw.to_vec()).map_err(|_| "a string that is not UTF-8".to_string())
    };
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let e = body
            .get(i * WEB_PARTITION_ENTRY_LEN..(i + 1) * WEB_PARTITION_ENTRY_LEN)
            .ok_or("the entry table is longer than the body")?;
        if e[25..32] != [0; 7] || e[24] & !(WEB_PARTITION_GZIP | WEB_PARTITION_IMMUTABLE) != 0 {
            return Err(format!("entry {i} has reserved bits set"));
        }
        let (data_off, data_len) = (u32_at(e, 12) as usize, u32_at(e, 16) as usize);
        let data = body
            .get(data_off..data_off + data_len)
            .ok_or_else(|| format!("entry {i}'s data lies outside the body"))?;
        if crate::flash_manifest::crc32c(data) != u32_at(e, 20) {
            return Err(format!("entry {i}'s CRC-32C does not match its data"));
        }
        let entry = WebPartitionEntry {
            route: text(u32_at(e, 0) as usize, u16_at(e, 4) as usize)?,
            mime_type: text(u32_at(e, 8) as usize, u16_at(e, 6) as usize)?,
            data: data.to_vec(),
            gzip: e[24] & WEB_PARTITION_GZIP != 0,
            immutable: e[24] & WEB_PARTITION_IMMUTABLE != 0,
        };
        if let Some(prev) = out.last().map(|p: &WebPartitionEntry| p.route.clone())
            && prev.as_bytes() >= entry.route.as_bytes()
        {
            return Err(format!("entry {i} is not after `{prev}` in route order"));
        }
        out.push(entry);
    }
    Ok((out, fallback))
}

/// A checked web bundle (`gaia.firmware.web-bundle`'s `bundle`) as the
/// contents of a flash partition: the body's length and SHA-256 in front, a
/// route table, and the files (see the module's documentation).
#[node(
    id = "gaia.firmware.web-partition",
    inputs(store, bundle),
    outputs(image)
)]
pub fn firmware_web_partition(store: &str, bundle: Tree, cx: &Ctx) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let object = bundle
        .object
        .object_ref()
        .ok_or_else(|| fail("`bundle` tree is not in the store".into()))?;
    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .input("bundle", object.digest)
        .finish();
    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[("image", Path::new(OUTPUT))],
        |work| {
            let dir = store.path(&object);
            verify_web_bundle_dir(&dir, 0).map_err(fail)?;
            let manifest: WebBundleManifest = serde_json::from_slice(
                &std::fs::read(dir.join("web-bundle.json"))
                    .map_err(|e| fail(format!("web-bundle.json: {e}")))?,
            )
            .map_err(|e| fail(format!("web-bundle.json: {e}")))?;
            let assets = std::fs::read(dir.join(&manifest.assets_file))
                .map_err(|e| fail(format!("{}: {e}", manifest.assets_file)))?;
            let bytes = render_web_partition(&manifest, &assets).map_err(fail)?;
            read_web_partition(&bytes).map_err(|e| fail(format!("read back: {e}")))?;
            let out = work.dir().join(OUTPUT);
            std::fs::write(&out, &bytes).map_err(|e| fail(format!("{OUTPUT}: {e}")))?;
            std::fs::set_permissions(&out, std::fs::Permissions::from_mode(0o644))
                .map_err(|e| fail(format!("{OUTPUT}: {e}")))
        },
    )?;
    Ok(Artifact {
        kind: ArtifactKind::parse("bin"),
        object: made.outputs["image"].into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_bundle::{WebBundleOptions, build_web_bundle_with_options};

    fn gz(bytes: &[u8]) -> Vec<u8> {
        // A stored (level 0) gzip member: RFC 1952 header, raw deflate
        // block, CRC-32 and length. Enough for the bundle's magic check.
        let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 1];
        let len = bytes.len() as u16;
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(bytes);
        out.extend_from_slice(&[0; 8]);
        out
    }

    fn bundle(files: &[(&str, Vec<u8>)]) -> (WebBundleManifest, Vec<u8>) {
        let dir = tempfile::tempdir().expect("tempdir");
        for (rel, bytes) in files {
            let path = dir.path().join(rel);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, bytes).expect("write");
        }
        let opts = WebBundleOptions {
            max_total_bytes: 0,
            prefer_gzip: true,
            spa_fallback: None,
        };
        let (manifest, blob, _) = build_web_bundle_with_options(dir.path(), &opts).expect("bundle");
        (manifest, blob)
    }

    /// A tree compressed per file (`<file>.gz` alone) is served by the names
    /// without `.gz`, gzip-encoded, and the partition reads back to the same
    /// files, sorted, with the fallback, its length and SHA-256 in front.
    #[test]
    fn a_gzip_per_file_tree_reads_back_from_its_partition() {
        let (manifest, blob) = bundle(&[
            ("index.html.gz", gz(b"<!doctype html>")),
            ("_app/immutable/app.js.gz", gz(b"export default 1")),
            ("logo.svg", b"<svg/>".to_vec()),
        ]);
        let routes: Vec<_> = manifest
            .assets
            .iter()
            .map(|a| (a.route.as_str(), a.content_encoding.as_deref()))
            .collect();
        assert_eq!(
            routes,
            [
                ("/_app/immutable/app.js", Some("gzip")),
                ("/index.html", Some("gzip")),
                ("/logo.svg", None),
            ]
        );
        let bytes = render_web_partition(&manifest, &blob).expect("render");
        assert_eq!(&bytes[..8], WEB_PARTITION_MAGIC);
        let body_len = u32::from_le_bytes(bytes[16..20].try_into().expect("4")) as usize;
        assert_eq!(bytes.len(), WEB_PARTITION_HEADER_LEN + body_len);
        // The rest of a partition after the image is not read.
        let mut in_partition = bytes.clone();
        in_partition.extend_from_slice(&[0xFF; 4096]);
        let (entries, fallback) = read_web_partition(&in_partition).expect("read back");
        assert_eq!(fallback, Some(1), "/index.html, the second route");
        assert_eq!(entries[0].route, "/_app/immutable/app.js");
        assert!(entries[0].gzip && entries[0].immutable);
        assert_eq!(
            entries[0].mime_type,
            "application/javascript; charset=utf-8"
        );
        assert_eq!(entries[1].data, gz(b"<!doctype html>"));
        assert_eq!(entries[2].data, b"<svg/>");
        assert!(!entries[2].gzip && !entries[2].immutable);
        // The data is the bundle's assets.bin, 4-byte aligned.
        let first = u32::from_le_bytes(bytes[64 + 12..64 + 16].try_into().expect("4")) as usize;
        assert_eq!(first % 4, 0);
        assert_eq!(&bytes[WEB_PARTITION_HEADER_LEN..][first..], &blob[..]);
        assert_eq!(
            render_web_partition(&manifest, &blob).expect("again"),
            bytes
        );
    }

    /// Any changed byte of the body is caught by the SHA-256 in front.
    #[test]
    fn a_changed_byte_is_refused() {
        let (manifest, blob) = bundle(&[("a.txt", b"one".to_vec()), ("b.txt", b"two".to_vec())]);
        let bytes = render_web_partition(&manifest, &blob).expect("render");
        for at in [WEB_PARTITION_HEADER_LEN, bytes.len() - 1] {
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            let error = read_web_partition(&bad).expect_err("refused");
            assert!(error.contains("SHA-256"), "{error}");
        }
        let mut short = bytes.clone();
        short.truncate(bytes.len() - 1);
        assert!(
            read_web_partition(&short)
                .expect_err("short")
                .contains("shorter")
        );
        assert!(read_web_partition(b"not a partition").is_err());
    }
}
