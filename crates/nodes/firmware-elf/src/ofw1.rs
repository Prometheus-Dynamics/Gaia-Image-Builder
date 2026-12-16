//! `gaia.firmware.ota-header`: pure-Rust, zero-unsafe encoder and verifier for
//! the 40-byte little-endian `OFW1` anti-downgrade & target-compatibility
//! firmware image header/trailer.
//!
//! Wire layout (40 bytes, little-endian):
//! ```text
//! [0..4]   magic          ("OFW1")
//! [4..6]   header_version (u16 LE = 1)
//! [6..8]   flags          (u16 LE = 0)
//! [8..12]  version        (u32 LE, monotonic anti-downgrade version)
//! [12..14] hw_rev_min     (u16 LE, inclusive minimum hardware revision)
//! [14..16] hw_rev_max     (u16 LE, inclusive maximum hardware revision)
//! [16..32] target         ([u8; 16], 1..=16 UTF-8 bytes, zero-padded, no NULs)
//! [32..36] payload_len    (u32 LE, total stamped image byte length including this 40-byte header)
//! [36..40] header_crc     (u32 LE, Castagnoli CRC-32C of bytes [0..36])
//! ```
//!
//! Supports `trailer` placement (appended as the last 40 bytes, keeping offset
//! `0` untouched for hardware vector tables and bootloader headers) and
//! `prepend` placement (first 40 bytes).

use crate::ota::crc32c;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::path::Path;

const NAME: &str = "gaia.firmware.ota-header";
const RECIPE_VERSION: u32 = 1;
const IMAGE_FILE: &str = "firmware-ofw1.bin";
const HEADER_FILE: &str = "ofw1-header.json";

/// Magic bytes starting every `OFW1` header/trailer.
pub const OFW1_MAGIC: [u8; 4] = *b"OFW1";
/// Fixed wire length of an `OFW1` header/trailer in bytes.
pub const OFW1_HEADER_LEN: usize = 40;
/// Current `OFW1` wire format version.
pub const OFW1_HEADER_VERSION: u16 = 1;
/// Maximum byte length of the zero-padded `target_id` field.
pub const OFW1_TARGET_LEN: usize = 16;

/// Schema identifier of [`Ofw1HeaderInfo`].
pub const OFW1_META_FORMAT: &str = "gaia.ofw1-header";
/// Schema version of [`Ofw1HeaderInfo`].
pub const OFW1_META_VERSION: u32 = 1;

/// Where the 40-byte `OFW1` block sits in the stamped firmware image.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Ofw1Location {
    /// Appended as the last 40 bytes of the image (leaves offset `0` untouched).
    Trailer,
    /// Prepended as the first 40 bytes of the image.
    Prepend,
}

impl Ofw1Location {
    /// Parses a location string (`""`/`"trailer"`/`"append"` or `"prepend"`/`"header"`/`"at:0"`).
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "trailer" | "append" => Ok(Self::Trailer),
            "prepend" | "header" | "at:0" => Ok(Self::Prepend),
            other => Err(format!(
                "invalid OFW1 location `{other}` (expected `trailer` or `prepend`)"
            )),
        }
    }

    /// Lowercase canonical label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trailer => "trailer",
            Self::Prepend => "prepend",
        }
    }
}

/// Decoded and verified metadata for an `OFW1` header/trailer (`ofw1-header.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ofw1HeaderInfo {
    pub format: String,
    pub version: u32,
    pub location: Ofw1Location,
    pub target_id: String,
    pub hw_rev_min: u16,
    pub hw_rev_max: u16,
    pub firmware_version: u32,
    pub payload_len: u32,
    pub header_crc32c: String,
    pub raw_payload_bytes: u64,
}

/// Decoded fields from a raw 40-byte `OFW1` block before attaching location context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ofw1Decoded {
    pub target_id: String,
    pub hw_rev_min: u16,
    pub hw_rev_max: u16,
    pub firmware_version: u32,
    pub payload_len: u32,
    pub header_crc32c: u32,
}

fn encode_target_id(target_id: &str) -> Result<[u8; OFW1_TARGET_LEN], String> {
    let trimmed = target_id.trim();
    let bytes = trimmed.as_bytes();
    if bytes.is_empty() || bytes.len() > OFW1_TARGET_LEN {
        return Err(format!(
            "`target_id` must be 1..={OFW1_TARGET_LEN} UTF-8 bytes, got {} bytes",
            bytes.len()
        ));
    }
    if bytes.contains(&0) {
        return Err("`target_id` must not contain NUL bytes".into());
    }
    let mut out = [0u8; OFW1_TARGET_LEN];
    out[..bytes.len()].copy_from_slice(bytes);
    Ok(out)
}

/// Encodes a 40-byte little-endian `OFW1` header/trailer with Castagnoli CRC-32C.
///
/// `total_image_len` is the complete image length in bytes **including** this
/// 40-byte header/trailer.
pub fn encode_ofw1_header(
    target_id: &str,
    hw_rev_min: u16,
    hw_rev_max: u16,
    firmware_version: u32,
    total_image_len: u32,
) -> Result<[u8; OFW1_HEADER_LEN], String> {
    if hw_rev_min > hw_rev_max {
        return Err(format!(
            "`hw_rev_min` ({hw_rev_min}) exceeds `hw_rev_max` ({hw_rev_max})"
        ));
    }
    if (total_image_len as usize) < OFW1_HEADER_LEN {
        return Err(format!(
            "`payload_len` ({total_image_len}) must be >= {OFW1_HEADER_LEN} bytes"
        ));
    }
    let target = encode_target_id(target_id)?;

    let mut out = [0u8; OFW1_HEADER_LEN];
    out[0..4].copy_from_slice(&OFW1_MAGIC);
    out[4..6].copy_from_slice(&OFW1_HEADER_VERSION.to_le_bytes());
    out[6..8].copy_from_slice(&0u16.to_le_bytes());
    out[8..12].copy_from_slice(&firmware_version.to_le_bytes());
    out[12..14].copy_from_slice(&hw_rev_min.to_le_bytes());
    out[14..16].copy_from_slice(&hw_rev_max.to_le_bytes());
    out[16..32].copy_from_slice(&target);
    out[32..36].copy_from_slice(&total_image_len.to_le_bytes());
    let crc = crc32c(&out[..36]);
    out[36..40].copy_from_slice(&crc.to_le_bytes());
    Ok(out)
}

/// Decodes and CRC-32C verifies a 40-byte `OFW1` block, failing closed on any
/// truncation, bad CRC, magic/version/flags mismatch, invalid hardware revision
/// range, or malformed `target_id`.
pub fn decode_ofw1_header(raw: &[u8]) -> Result<Ofw1Decoded, String> {
    if raw.len() < OFW1_HEADER_LEN {
        return Err(format!(
            "OFW1 header truncated: got {} bytes, need {OFW1_HEADER_LEN}",
            raw.len()
        ));
    }
    let block = &raw[..OFW1_HEADER_LEN];
    if &block[0..4] != OFW1_MAGIC.as_slice() {
        return Err("OFW1 magic mismatch (expected \"OFW1\")".into());
    }
    let stored_crc = u32::from_le_bytes([block[36], block[37], block[38], block[39]]);
    let computed_crc = crc32c(&block[..36]);
    if stored_crc != computed_crc {
        return Err(format!(
            "OFW1 header CRC-32C mismatch (stored {stored_crc:08x}, computed {computed_crc:08x})"
        ));
    }
    let hdr_ver = u16::from_le_bytes([block[4], block[5]]);
    if hdr_ver != OFW1_HEADER_VERSION {
        return Err(format!(
            "unsupported OFW1 header_version {hdr_ver} (expected {OFW1_HEADER_VERSION})"
        ));
    }
    let flags = u16::from_le_bytes([block[6], block[7]]);
    if flags != 0 {
        return Err(format!("non-zero OFW1 flags {flags:#06x} (expected 0)"));
    }
    let firmware_version = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
    let hw_rev_min = u16::from_le_bytes([block[12], block[13]]);
    let hw_rev_max = u16::from_le_bytes([block[14], block[15]]);
    if hw_rev_min > hw_rev_max {
        return Err(format!(
            "invalid OFW1 hardware revision range: hw_rev_min ({hw_rev_min}) > hw_rev_max ({hw_rev_max})"
        ));
    }
    let target_raw = &block[16..32];
    let nul = target_raw
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(OFW1_TARGET_LEN);
    if nul == 0 {
        return Err("OFW1 target_id is empty".into());
    }
    if !target_raw[nul..].iter().all(|&b| b == 0) {
        return Err("OFW1 target_id has non-zero padding after NUL byte".into());
    }
    let target_id = std::str::from_utf8(&target_raw[..nul])
        .map_err(|_| "OFW1 target_id is not valid UTF-8".to_string())?
        .to_string();
    let payload_len = u32::from_le_bytes([block[32], block[33], block[34], block[35]]);
    if (payload_len as usize) < OFW1_HEADER_LEN {
        return Err(format!(
            "OFW1 payload_len ({payload_len}) is smaller than header length ({OFW1_HEADER_LEN})"
        ));
    }

    Ok(Ofw1Decoded {
        target_id,
        hw_rev_min,
        hw_rev_max,
        firmware_version,
        payload_len,
        header_crc32c: stored_crc,
    })
}

/// Stamps `raw_payload` with a 40-byte `OFW1` trailer or prepended header and
/// returns `(stamped_bytes, header_info)`.
pub fn stamp_ofw1_image(
    raw_payload: &[u8],
    target_id: &str,
    hw_rev_min: u16,
    hw_rev_max: u16,
    firmware_version: u32,
    location: Ofw1Location,
) -> Result<(Vec<u8>, Ofw1HeaderInfo), String> {
    if raw_payload.is_empty() {
        return Err("firmware image payload is empty".into());
    }
    let total_len_usize = raw_payload
        .len()
        .checked_add(OFW1_HEADER_LEN)
        .ok_or_else(|| "stamped image length overflows usize".to_string())?;
    let total_len = u32::try_from(total_len_usize)
        .map_err(|_| format!("stamped image length ({total_len_usize} bytes) exceeds u32::MAX"))?;

    let header = encode_ofw1_header(
        target_id,
        hw_rev_min,
        hw_rev_max,
        firmware_version,
        total_len,
    )?;
    let crc = u32::from_le_bytes([header[36], header[37], header[38], header[39]]);

    let mut stamped = Vec::with_capacity(total_len_usize);
    match location {
        Ofw1Location::Trailer => {
            stamped.extend_from_slice(raw_payload);
            stamped.extend_from_slice(&header);
        }
        Ofw1Location::Prepend => {
            stamped.extend_from_slice(&header);
            stamped.extend_from_slice(raw_payload);
        }
    }

    let info = Ofw1HeaderInfo {
        format: OFW1_META_FORMAT.into(),
        version: OFW1_META_VERSION,
        location,
        target_id: target_id.trim().to_string(),
        hw_rev_min,
        hw_rev_max,
        firmware_version,
        payload_len: total_len,
        header_crc32c: format!("{crc:08x}"),
        raw_payload_bytes: raw_payload.len() as u64,
    };
    Ok((stamped, info))
}

/// Detects and strictly verifies an `OFW1` trailer (last 40 bytes) or prepended
/// header (first 40 bytes) on `image_bytes`.
///
/// Returns:
/// - `Ok(Some((info, inner_payload)))` when an `OFW1` block is present and valid
///   (including exact `payload_len == image_bytes.len()`).
/// - `Ok(None)` when neither end carries the `"OFW1"` magic.
/// - `Err(...)` (fail-closed) when `"OFW1"` magic is present at either end but
///   the header is corrupt or `payload_len` does not match `image_bytes.len()`.
pub fn detect_and_verify_ofw1(
    image_bytes: &[u8],
) -> Result<Option<(Ofw1HeaderInfo, &[u8])>, String> {
    if image_bytes.len() < OFW1_HEADER_LEN {
        return Ok(None);
    }
    let len = image_bytes.len();
    let has_trailer =
        &image_bytes[len - OFW1_HEADER_LEN..len - OFW1_HEADER_LEN + 4] == OFW1_MAGIC.as_slice();
    let has_prepend = &image_bytes[0..4] == OFW1_MAGIC.as_slice();

    let (location, block, inner) = if has_trailer {
        (
            Ofw1Location::Trailer,
            &image_bytes[len - OFW1_HEADER_LEN..],
            &image_bytes[..len - OFW1_HEADER_LEN],
        )
    } else if has_prepend {
        (
            Ofw1Location::Prepend,
            &image_bytes[..OFW1_HEADER_LEN],
            &image_bytes[OFW1_HEADER_LEN..],
        )
    } else {
        return Ok(None);
    };

    let decoded = decode_ofw1_header(block)?;
    if decoded.payload_len as usize != len {
        return Err(format!(
            "OFW1 payload_len mismatch: header declares {} bytes, actual image is {len} bytes",
            decoded.payload_len
        ));
    }

    let info = Ofw1HeaderInfo {
        format: OFW1_META_FORMAT.into(),
        version: OFW1_META_VERSION,
        location,
        target_id: decoded.target_id,
        hw_rev_min: decoded.hw_rev_min,
        hw_rev_max: decoded.hw_rev_max,
        firmware_version: decoded.firmware_version,
        payload_len: decoded.payload_len,
        header_crc32c: format!("{:08x}", decoded.header_crc32c),
        raw_payload_bytes: inner.len() as u64,
    };
    Ok(Some((info, inner)))
}

/// Stamps a firmware image artifact with a deterministic 40-byte `OFW1`
/// anti-downgrade & target-compatibility trailer or prepended header, emitting
/// the stamped binary (`image`) and metadata report (`header`).
#[node(
    id = "gaia.firmware.ota-header",
    inputs(
        store,
        image,
        target_id,
        hw_rev_min,
        hw_rev_max,
        firmware_version,
        location
    ),
    outputs(image, header)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_ota_header(
    store: &str,
    image: Artifact,
    target_id: &str,
    hw_rev_min: u64,
    hw_rev_max: u64,
    firmware_version: u64,
    location: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let img_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` artifact is not in the store".into()))?;
    let loc = Ofw1Location::parse(location).map_err(fail)?;
    let rev_min = u16::try_from(hw_rev_min)
        .map_err(|_| fail(format!("`hw_rev_min` ({hw_rev_min}) exceeds u16::MAX")))?;
    let rev_max = u16::try_from(hw_rev_max)
        .map_err(|_| fail(format!("`hw_rev_max` ({hw_rev_max}) exceeds u16::MAX")))?;
    let fw_ver = u32::try_from(firmware_version).map_err(|_| {
        fail(format!(
            "`firmware_version` ({firmware_version}) exceeds u32::MAX"
        ))
    })?;
    let target_trim = target_id.trim();
    // Validate parameters eagerly before step execution.
    let _ = encode_target_id(target_trim).map_err(fail)?;
    if rev_min > rev_max {
        return Err(fail(format!(
            "`hw_rev_min` ({rev_min}) exceeds `hw_rev_max` ({rev_max})"
        )));
    }

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("target_id", target_trim)
        .config("hw_rev_min", rev_min.to_string())
        .config("hw_rev_max", rev_max.to_string())
        .config("firmware_version", fw_ver.to_string())
        .config("location", loc.as_str())
        .input("image", img_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("image", Path::new(IMAGE_FILE)),
            ("header", Path::new(HEADER_FILE)),
        ],
        |work| {
            let raw = std::fs::read(store.path(&img_obj))
                .map_err(|e| fail(format!("reading firmware image: {e}")))?;
            let (stamped, info) =
                stamp_ofw1_image(&raw, target_trim, rev_min, rev_max, fw_ver, loc).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&info)
                .map_err(|e| fail(format!("serializing {HEADER_FILE}: {e}")))?;
            std::fs::write(work.dir().join(IMAGE_FILE), stamped)
                .map_err(|e| fail(format!("writing {IMAGE_FILE}: {e}")))?;
            std::fs::write(work.dir().join(HEADER_FILE), json)
                .map_err(|e| fail(format!("writing {HEADER_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("bin"),
            object: made.outputs["image"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["header"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{logs_dir, step_records};

    #[test]
    fn encodes_exact_40_byte_ofw1_wire_layout_and_round_trips() {
        let raw = encode_ofw1_header("mcu-alpha", 1, 3, 42, 4096).expect("encode");
        assert_eq!(raw.len(), 40);
        assert_eq!(&raw[0..4], b"OFW1");
        assert_eq!(u16::from_le_bytes([raw[4], raw[5]]), 1);
        assert_eq!(u16::from_le_bytes([raw[6], raw[7]]), 0);
        assert_eq!(u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]), 42);
        assert_eq!(u16::from_le_bytes([raw[12], raw[13]]), 1);
        assert_eq!(u16::from_le_bytes([raw[14], raw[15]]), 3);
        let mut expected_target = [0u8; 16];
        expected_target[..9].copy_from_slice(b"mcu-alpha");
        assert_eq!(&raw[16..32], &expected_target);
        assert_eq!(
            u32::from_le_bytes([raw[32], raw[33], raw[34], raw[35]]),
            4096
        );
        assert_eq!(
            u32::from_le_bytes([raw[36], raw[37], raw[38], raw[39]]),
            crc32c(&raw[..36])
        );

        let dec = decode_ofw1_header(&raw).expect("decode");
        assert_eq!(dec.target_id, "mcu-alpha");
        assert_eq!(dec.hw_rev_min, 1);
        assert_eq!(dec.hw_rev_max, 3);
        assert_eq!(dec.firmware_version, 42);
        assert_eq!(dec.payload_len, 4096);

        // Single-bit flip in body fails CRC-32C.
        let mut bad_crc = raw;
        bad_crc[8] ^= 0x01;
        let err = decode_ofw1_header(&bad_crc).expect_err("bad crc");
        assert!(err.contains("CRC-32C mismatch"), "{err}");

        // Validation refusals.
        assert!(encode_ofw1_header("", 0, 1, 1, 40).is_err());
        assert!(encode_ofw1_header("0123456789abcdefX", 0, 1, 1, 40).is_err());
        assert!(encode_ofw1_header("mcu-alpha", 5, 2, 1, 40).is_err());
        assert!(encode_ofw1_header("mcu-alpha", 0, 1, 1, 39).is_err());
    }

    #[test]
    fn node_stamps_trailer_and_prepend_reproducibly_and_caches() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let payload = vec![0x5Au8; 512];
        let p = work.path().join("raw.bin");
        std::fs::write(&p, &payload).expect("write");
        let art_a = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_a.put_file(&p).expect("put a").into(),
        };
        let art_b = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_b.put_file(&p).expect("put b").into(),
        };

        let (img_a1, hdr_a1) = firmware_ota_header(
            &sa,
            art_a.clone(),
            "board-rv32",
            1,
            4,
            7,
            "trailer",
            &Ctx::new(),
        )
        .expect("stamp a1");
        let (img_a2, hdr_a2) = firmware_ota_header(
            &sa,
            art_a.clone(),
            "board-rv32",
            1,
            4,
            7,
            "", // default == trailer -> cache hit!
            &Ctx::new(),
        )
        .expect("stamp a2");
        assert_eq!(img_a1.object, img_a2.object);
        assert_eq!(hdr_a1.object, hdr_a2.object);

        let (img_b, hdr_b) =
            firmware_ota_header(&sb, art_b, "board-rv32", 1, 4, 7, "trailer", &Ctx::new())
                .expect("stamp b");
        assert_eq!(img_a1.object, img_b.object);
        assert_eq!(hdr_a1.object, hdr_b.object);

        let stamped =
            std::fs::read(img_a1.object.path_in(&store_a).expect("in store")).expect("read");
        assert_eq!(stamped.len(), 512 + 40);
        let (info, inner) = detect_and_verify_ofw1(&stamped)
            .expect("verify")
            .expect("present");
        assert_eq!(info.location, Ofw1Location::Trailer);
        assert_eq!(info.target_id, "board-rv32");
        assert_eq!(info.hw_rev_min, 1);
        assert_eq!(info.hw_rev_max, 4);
        assert_eq!(info.firmware_version, 7);
        assert_eq!(info.payload_len, 552);
        assert_eq!(inner, payload.as_slice());

        // Prepend mode leaves trailer free and places OFW1 at offset 0.
        let (pre_img, _) =
            firmware_ota_header(&sa, art_a, "board-rv32", 1, 4, 8, "prepend", &Ctx::new())
                .expect("stamp prepend");
        let pre_bytes =
            std::fs::read(pre_img.object.path_in(&store_a).expect("in store")).expect("read");
        let (pre_info, pre_inner) = detect_and_verify_ofw1(&pre_bytes)
            .expect("verify prepend")
            .expect("present");
        assert_eq!(pre_info.location, Ofw1Location::Prepend);
        assert_eq!(pre_info.firmware_version, 8);
        assert_eq!(pre_inner, payload.as_slice());

        // Truncating 1 byte breaks payload_len fail-closed!
        let err_len = detect_and_verify_ofw1(&pre_bytes[..pre_bytes.len() - 1])
            .expect_err("truncated payload_len mismatch");
        assert!(err_len.contains("payload_len mismatch"), "{err_len}");

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records.iter().map(|r| r.made).collect();
        assert_eq!(made, [true, false, true]);
    }
}
