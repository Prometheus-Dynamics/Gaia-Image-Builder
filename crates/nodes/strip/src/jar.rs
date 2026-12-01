//! The native libraries inside a Java archive: a `.jar` is a zip, and a
//! program that loads JNI natives (OpenCV, WPILib, a camera binding) unpacks
//! them from it at run time, so their `DT_NEEDED` is as real as a library's
//! in `usr/lib`.
//!
//! Only what that needs is read: the central directory (zip64 included), and
//! the members whose name is a shared library's (`*.so`, `*.so.*`), stored
//! or deflated. A jar inside a jar is not opened.

use std::io::Read as _;

const EOCD: u32 = 0x0605_4b50;
const EOCD64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;

struct At<'a>(&'a [u8]);

impl At<'_> {
    fn bytes(&self, at: u64, len: u64) -> Result<&[u8], String> {
        let start = usize::try_from(at).map_err(|_| "offset out of range")?;
        let len = usize::try_from(len).map_err(|_| "length out of range")?;
        start
            .checked_add(len)
            .and_then(|end| self.0.get(start..end))
            .ok_or_else(|| format!("truncated at byte {at}"))
    }
    fn u16(&self, at: u64) -> Result<u16, String> {
        let b = self.bytes(at, 2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }
    fn u32(&self, at: u64) -> Result<u32, String> {
        let b = self.bytes(at, 4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&self, at: u64) -> Result<u64, String> {
        let b = self.bytes(at, 8)?;
        Ok(u64::from_le_bytes(b.try_into().expect("8 bytes")))
    }
}

/// Whether a member's name is a shared library's.
pub fn is_library(name: &str) -> bool {
    let file = name.rsplit('/').next().unwrap_or(name);
    file.ends_with(".so") || file.contains(".so.")
}

/// Each shared-library member of the zip `bytes`, by name, with its
/// contents.
pub fn libraries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let r = At(bytes);
    let len = bytes.len() as u64;
    // The end record: its comment is at most 65535 bytes.
    let floor = len.saturating_sub(22 + 0xffff);
    let eocd = (floor..=len.saturating_sub(22))
        .rev()
        .find(|at| r.u32(*at).is_ok_and(|sig| sig == EOCD))
        .ok_or("not a zip: no end of central directory")?;
    let (mut count, mut offset) = (u64::from(r.u16(eocd + 10)?), u64::from(r.u32(eocd + 16)?));
    if (count == 0xffff || offset == 0xffff_ffff) && eocd >= 20 && r.u32(eocd - 20)? == LOCATOR64 {
        let end64 = r.u64(eocd - 20 + 8)?;
        if r.u32(end64)? != EOCD64 {
            return Err("zip64 end record not found where its locator says".into());
        }
        count = r.u64(end64 + 32)?;
        offset = r.u64(end64 + 48)?;
    }
    let mut found = Vec::new();
    let mut at = offset;
    for _ in 0..count {
        if r.u32(at)? != CENTRAL {
            return Err(format!("central directory entry expected at byte {at}"));
        }
        let method = r.u16(at + 10)?;
        let mut packed = u64::from(r.u32(at + 20)?);
        let mut size = u64::from(r.u32(at + 24)?);
        let name_len = u64::from(r.u16(at + 28)?);
        let extra_len = u64::from(r.u16(at + 30)?);
        let comment_len = u64::from(r.u16(at + 32)?);
        let mut local = u64::from(r.u32(at + 42)?);
        let name = String::from_utf8_lossy(r.bytes(at + 46, name_len)?).into_owned();
        // zip64: the fields set to all ones are in extra field 1, in order.
        let mut extra = at + 46 + name_len;
        let extra_end = extra + extra_len;
        while extra + 4 <= extra_end {
            let (id, field_len) = (r.u16(extra)?, u64::from(r.u16(extra + 2)?));
            if id == 1 {
                let mut field = extra + 4;
                for value in [&mut size, &mut packed, &mut local] {
                    if *value == 0xffff_ffff {
                        *value = r.u64(field)?;
                        field += 8;
                    }
                }
            }
            extra += 4 + field_len;
        }
        at = extra_end + comment_len;
        if name.ends_with('/') || !is_library(&name) {
            continue;
        }
        if r.u32(local)? != LOCAL {
            return Err(format!("{name}: no local header at byte {local}"));
        }
        let data = local + 30 + u64::from(r.u16(local + 26)?) + u64::from(r.u16(local + 28)?);
        let raw = r.bytes(data, packed)?;
        let contents = match method {
            0 => raw.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
                flate2::read::DeflateDecoder::new(raw)
                    .take(size + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("{name}: {e}"))?;
                out
            }
            other => return Err(format!("{name}: compression method {other}")),
        };
        if contents.len() as u64 != size {
            return Err(format!(
                "{name}: {} bytes, where the directory says {size}",
                contents.len()
            ));
        }
        found.push((name, contents));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write as _;

    /// A zip of `members` (name, contents, deflated), with no CRCs: the
    /// reader does not check them.
    fn zip(members: &[(&str, &[u8], bool)]) -> Vec<u8> {
        let (mut out, mut central) = (Vec::new(), Vec::new());
        for (name, contents, deflate) in members {
            let data = if *deflate {
                let mut e =
                    flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                e.write_all(contents).expect("deflate");
                e.finish().expect("deflate")
            } else {
                contents.to_vec()
            };
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend(LOCAL.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0; 8]);
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((contents.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend([0, 0]);
            out.extend(name.as_bytes());
            out.extend(&data);
            central.extend(CENTRAL.to_le_bytes());
            central.extend([20, 0, 20, 0, 0, 0]);
            central.extend(method.to_le_bytes());
            central.extend([0; 8]);
            central.extend((data.len() as u32).to_le_bytes());
            central.extend((contents.len() as u32).to_le_bytes());
            central.extend((name.len() as u16).to_le_bytes());
            central.extend([0; 12]);
            central.extend(offset.to_le_bytes());
            central.extend(name.as_bytes());
        }
        let at = out.len() as u32;
        let n = members.len() as u16;
        out.extend(&central);
        out.extend(EOCD.to_le_bytes());
        out.extend([0; 4]);
        out.extend(n.to_le_bytes());
        out.extend(n.to_le_bytes());
        out.extend((central.len() as u32).to_le_bytes());
        out.extend(at.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn shared_libraries_are_read_stored_or_deflated_and_the_rest_skipped() {
        let jar = zip(&[
            ("META-INF/", b"", false),
            ("org/x/A.class", b"\xca\xfe\xba\xbe", true),
            ("linux/arm64/libjni.so", b"\x7fELF stored", false),
            (
                "linux/arm64/libdep.so.4.10",
                b"\x7fELF deflated, deflated",
                true,
            ),
            ("linux/arm64/lib.sox", b"not a library", false),
        ]);
        let found = libraries(&jar).expect("reads");
        assert_eq!(
            found,
            [
                (
                    "linux/arm64/libjni.so".to_string(),
                    b"\x7fELF stored".to_vec()
                ),
                (
                    "linux/arm64/libdep.so.4.10".to_string(),
                    b"\x7fELF deflated, deflated".to_vec()
                ),
            ]
        );
    }

    #[test]
    fn what_is_not_a_zip_says_so() {
        assert!(libraries(b"plain text, not a jar").is_err_and(|e| e.contains("not a zip")));
        let mut jar = zip(&[("libx.so", b"0123456789", false)]);
        // The directory points past the end.
        let n = jar.len();
        jar[n - 6..n - 2].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(libraries(&jar).is_err());
    }
}
