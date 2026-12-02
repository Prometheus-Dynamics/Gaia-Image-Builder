//! The native libraries inside a Java archive: a `.jar` is a zip, and a
//! program that loads JNI natives (OpenCV, WPILib, a camera binding) unpacks
//! them from it at run time, so their `DT_NEEDED` is as real as a library's
//! in `usr/lib`.
//!
//! Only what that needs is read: the central directory (zip64 included), and
//! the members whose name is a shared library's (`*.so`, `*.so.*`), stored
//! or deflated. A jar inside a jar is not opened.

use std::fs::File;
#[cfg(test)]
use std::io::Cursor;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

const EOCD: u32 = 0x0605_4b50;
const EOCD64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const CENTRAL: u32 = 0x0201_4b50;
const LOCAL: u32 = 0x0403_4b50;
const TAIL_FAST: u64 = 4096;
const TAIL_MAX: u64 = 22 + 0xffff;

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
#[cfg(test)]
pub fn libraries(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, String> {
    let mut found = Vec::new();
    visit_libraries_from(Cursor::new(bytes), |name, contents| {
        found.push((name, contents));
    })?;
    Ok(found)
}

/// Visits each shared-library member (`*.so`, `*.so.*`) of the zip file at
/// `path` without reading non-library members into memory.
pub fn visit_libraries_in_file(
    path: &Path,
    visit: impl FnMut(String, Vec<u8>),
) -> Result<(), String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    visit_libraries_from(file, visit)
}

fn read_exact_at<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    len: usize,
) -> Result<Vec<u8>, String> {
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|e| e.to_string())?;
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .map_err(|_| format!("truncated at byte {offset}"))?;
    Ok(buf)
}

fn find_eocd<R: Read + Seek>(reader: &mut R, len: u64) -> Result<(u64, Vec<u8>, u64), String> {
    if len < 22 {
        return Err("not a zip: no end of central directory".into());
    }
    for window in [TAIL_FAST, TAIL_MAX] {
        let start = len.saturating_sub(window);
        let tail_len = usize::try_from(len - start).map_err(|_| "length out of range")?;
        let tail = read_exact_at(reader, start, tail_len)?;
        let r = At(&tail);
        let max_rel = (tail.len() as u64).saturating_sub(22);
        if let Some(rel) = (0..=max_rel)
            .rev()
            .find(|at| r.u32(*at).is_ok_and(|sig| sig == EOCD))
        {
            return Ok((start + rel, tail, start));
        }
        if start == 0 {
            break;
        }
    }
    Err("not a zip: no end of central directory".into())
}

struct Member {
    name: String,
    method: u16,
    packed: u64,
    size: u64,
    local: u64,
}

fn visit_libraries_from<R: Read + Seek>(
    mut reader: R,
    mut visit: impl FnMut(String, Vec<u8>),
) -> Result<(), String> {
    let len = reader.seek(SeekFrom::End(0)).map_err(|e| e.to_string())?;
    let (eocd, tail, tail_start) = find_eocd(&mut reader, len)?;
    let r = At(&tail);
    let rel = eocd - tail_start;
    let mut count = u64::from(r.u16(rel + 10)?);
    let mut cd_size = u64::from(r.u32(rel + 12)?);
    let mut offset = u64::from(r.u32(rel + 16)?);
    if (count == 0xffff || cd_size == 0xffff_ffff || offset == 0xffff_ffff) && eocd >= 20 {
        let loc = read_exact_at(&mut reader, eocd - 20, 20)?;
        let loc_r = At(&loc);
        if loc_r.u32(0)? == LOCATOR64 {
            let end64 = loc_r.u64(8)?;
            let e64 = read_exact_at(&mut reader, end64, 56)?;
            let e64_r = At(&e64);
            if e64_r.u32(0)? != EOCD64 {
                return Err("zip64 end record not found where its locator says".into());
            }
            count = e64_r.u64(32)?;
            cd_size = e64_r.u64(40)?;
            offset = e64_r.u64(48)?;
        }
    }
    let cd_end = offset
        .checked_add(cd_size)
        .filter(|&end| end <= len)
        .ok_or_else(|| format!("truncated at byte {offset}"))?;
    let cd_len = usize::try_from(cd_end - offset).map_err(|_| "length out of range")?;
    let central = read_exact_at(&mut reader, offset, cd_len)?;
    let cd = At(&central);

    let mut wanted = Vec::new();
    let mut at = 0_u64;
    for _ in 0..count {
        if cd.u32(at)? != CENTRAL {
            return Err(format!(
                "central directory entry expected at byte {}",
                offset + at
            ));
        }
        let method = cd.u16(at + 10)?;
        let mut packed = u64::from(cd.u32(at + 20)?);
        let mut size = u64::from(cd.u32(at + 24)?);
        let name_len = u64::from(cd.u16(at + 28)?);
        let extra_len = u64::from(cd.u16(at + 30)?);
        let comment_len = u64::from(cd.u16(at + 32)?);
        let mut local = u64::from(cd.u32(at + 42)?);
        let name = String::from_utf8_lossy(cd.bytes(at + 46, name_len)?).into_owned();
        // zip64: the fields set to all ones are in extra field 1, in order.
        let mut extra = at + 46 + name_len;
        let extra_end = extra + extra_len;
        while extra + 4 <= extra_end {
            let (id, field_len) = (cd.u16(extra)?, u64::from(cd.u16(extra + 2)?));
            if id == 1 {
                let mut field = extra + 4;
                for value in [&mut size, &mut packed, &mut local] {
                    if *value == 0xffff_ffff {
                        *value = cd.u64(field)?;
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
        wanted.push(Member {
            name,
            method,
            packed,
            size,
            local,
        });
    }

    for member in wanted {
        let hdr = read_exact_at(&mut reader, member.local, 30)?;
        let hdr_r = At(&hdr);
        if hdr_r.u32(0)? != LOCAL {
            return Err(format!(
                "{}: no local header at byte {}",
                member.name, member.local
            ));
        }
        let data = member.local + 30 + u64::from(hdr_r.u16(26)?) + u64::from(hdr_r.u16(28)?);
        if data.checked_add(member.packed).is_none_or(|end| end > len) {
            return Err(format!("truncated at byte {data}"));
        }
        reader
            .seek(SeekFrom::Start(data))
            .map_err(|e| e.to_string())?;
        let contents = match member.method {
            0 => {
                let packed = usize::try_from(member.packed).map_err(|_| "length out of range")?;
                let mut out = vec![0u8; packed];
                reader
                    .read_exact(&mut out)
                    .map_err(|_| format!("truncated at byte {data}"))?;
                out
            }
            8 => {
                let mut out = Vec::with_capacity(usize::try_from(member.size).unwrap_or(0));
                let limited = BufReader::new(reader.by_ref().take(member.packed));
                flate2::read::DeflateDecoder::new(limited)
                    .take(member.size + 1)
                    .read_to_end(&mut out)
                    .map_err(|e| format!("{}: {e}", member.name))?;
                out
            }
            other => return Err(format!("{}: compression method {other}", member.name)),
        };
        if contents.len() as u64 != member.size {
            return Err(format!(
                "{}: {} bytes, where the directory says {}",
                member.name,
                contents.len(),
                member.size
            ));
        }
        visit(member.name, contents);
    }
    Ok(())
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

    #[test]
    fn visit_libraries_in_file_matches_in_memory_slice_and_handles_large_tail() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("app.jar");
        let mut bytes = zip(&[
            ("org/x/Big.class", &vec![0xCA; 32 * 1024], false),
            ("linux/arm64/libjni.so", b"\x7fELF stored", false),
            (
                "linux/arm64/libdep.so.4.10",
                b"\x7fELF deflated, deflated",
                true,
            ),
        ]);
        // Append a >4 KiB ZIP comment to exercise the TAIL_MAX fallback path.
        let comment = vec![b'c'; 5000];
        let eocd_comment_len = bytes.len() - 2;
        bytes[eocd_comment_len..].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        bytes.extend_from_slice(&comment);
        std::fs::write(&path, &bytes).expect("write");

        let expected = libraries(&bytes).expect("in-memory");
        let mut from_file = Vec::new();
        visit_libraries_in_file(&path, |name, data| from_file.push((name, data))).expect("file");
        assert_eq!(from_file, expected);
    }
}
