//! Signing a slot bundle on the machine running Gaia, never in a sandbox.
//!
//! The tool writes the bundle unsigned. Gaia reads the key, checks it is
//! the key the build names, and puts the signature in. The result is
//! byte for byte what the tool writes when it signs with the key itself.
//!
//! The one format is `lemnos-slot-bundle`: a tar of `slot.json` (the
//! manifest), then `slot.sig` when signed, then the rest. `slot.sig` is the
//! 108-byte record `LMNSSIG1`, the algorithm byte 1 (Ed25519), three zero
//! bytes, the key id (SHA-256 of the 32-byte public key) and the Ed25519
//! signature over `lemnos-slot-bundle\0`, a u32 LE version (1), a u32 LE
//! length and the manifest's bytes. The member's header is the tar
//! writer's that wrote the rest: ustar, mode `0000644`, no owner, time 0.
//!
//! The key file is a raw Ed25519 seed: 32 bytes, or 64 hex digits with at
//! most one trailing newline. It is readable by its owner only (mode 0600
//! or 0400). Errors name the file and never hold a byte of it.

use ed25519_dalek::{Signer as _, SigningKey};
use sha2::{Digest as _, Sha256};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use zeroize::Zeroizing;

/// The formats Gaia signs, by the name a component's runs give as
/// `signature`.
pub use gaia_types::SIGNATURE_FORMATS as FORMATS;

const BLOCK: usize = 512;
const MANIFEST: &str = "slot.json";
const SIGNATURE: &str = "slot.sig";
const DOMAIN: &[u8] = b"lemnos-slot-bundle\0";
const VERSION: u32 = 1;
const MAGIC: &[u8; 8] = b"LMNSSIG1";
/// The largest manifest read: what the installer takes, with room.
const MAX_MANIFEST: u64 = 1 << 20;

/// A signing key read from its file.
pub struct Key {
    key: SigningKey,
}

/// Its key id only: never a byte of the key.
impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Key {{ id: {} }}", self.id())
    }
}

impl Key {
    /// The key in the file at `path`, named in errors as `what`.
    pub fn read(path: &Path, what: &str) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{what}: {e}"))?;
        if !meta.is_file() {
            return Err(format!("{what}: {} is not a regular file", path.display()));
        }
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(format!(
                "{what}: {} is mode {mode:04o}: a signing key must be readable by its owner only (0600 or 0400)",
                path.display()
            ));
        }
        if meta.size() > 66 {
            return Err(format!(
                "{what}: {} is {} bytes: a signing key is a raw 32-byte Ed25519 seed, or 64 hex digits",
                path.display(),
                meta.size()
            ));
        }
        let bytes = Zeroizing::new(std::fs::read(path).map_err(|e| format!("{what}: {e}"))?);
        let seed = seed_of(&bytes).map_err(|why| format!("{what}: {}: {why}", path.display()))?;
        Ok(Self {
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// The key id, as 64 lowercase hex digits: SHA-256 of the public key.
    pub fn id(&self) -> String {
        hex(&Sha256::digest(self.key.verifying_key().as_bytes()))
    }

    fn id_bytes(&self) -> [u8; 32] {
        Sha256::digest(self.key.verifying_key().as_bytes()).into()
    }
}

/// The 32-byte seed of a key file's bytes.
fn seed_of(bytes: &[u8]) -> Result<Zeroizing<[u8; 32]>, String> {
    let mut seed = Zeroizing::new([0u8; 32]);
    if bytes.len() == 32 {
        seed.copy_from_slice(bytes);
        return Ok(seed);
    }
    let text = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    if text.len() != 64 {
        return Err(format!(
            "{} bytes: a signing key is a raw 32-byte Ed25519 seed, or 64 hex digits with at most one trailing newline",
            bytes.len()
        ));
    }
    for (slot, pair) in seed.iter_mut().zip(text.chunks(2)) {
        let digit = |b: u8| (b as char).to_digit(16);
        match (digit(pair[0]), digit(pair[1])) {
            (Some(high), Some(low)) => *slot = (high * 16 + low) as u8,
            _ => return Err("64 characters, and not all of them hex digits".into()),
        }
    }
    Ok(seed)
}

/// What a signed file is: its length and SHA-256, as 64 hex digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signed {
    pub bytes: u64,
    pub sha256: String,
}

/// A writer that counts and hashes what passes.
struct Hashing<W> {
    inner: W,
    sha: Sha256,
    bytes: u64,
}

impl<W: Write> Write for Hashing<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.sha.update(&buf[..n]);
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Signs the unsigned bundle at `path` with `key`, in place: `slot.sig`
/// goes in right after `slot.json`, and nothing else changes.
pub fn sign_slot_bundle(path: &Path, key: &Key) -> Result<Signed, String> {
    let mut input = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut header = [0u8; BLOCK];
    input
        .read_exact(&mut header)
        .map_err(|_| "the bundle is shorter than one tar header".to_string())?;
    if name_of(&header) != MANIFEST || header[156] != b'0' {
        return Err(format!(
            "the bundle's first member is {:?}, not slot.json: not a slot bundle",
            name_of(&header)
        ));
    }
    let size = octal(&header[124..136]).ok_or("slot.json's size is not a tar size")?;
    if size > MAX_MANIFEST {
        return Err(format!("slot.json is {size} bytes: too large a manifest"));
    }
    let size = size as usize;
    let mut body = vec![0u8; size + padding(size)];
    input
        .read_exact(&mut body)
        .map_err(|_| "the bundle ends inside slot.json".to_string())?;
    let mut next = [0u8; BLOCK];
    input
        .read_exact(&mut next)
        .map_err(|_| "the bundle ends after slot.json".to_string())?;
    if name_of(&next) == SIGNATURE {
        return Err("the bundle already has a slot.sig: the tool signed it".into());
    }
    let manifest = &body[..size];
    let mut message = Vec::with_capacity(DOMAIN.len() + 8 + size);
    message.extend_from_slice(DOMAIN);
    message.extend_from_slice(&VERSION.to_le_bytes());
    message.extend_from_slice(&(size as u32).to_le_bytes());
    message.extend_from_slice(manifest);
    let signature = key.key.sign(&message).to_bytes();
    let record = record(&key.id_bytes(), &signature);

    let partial = path.with_extension("signing");
    let written = (|| -> std::io::Result<Signed> {
        let mut out = Hashing {
            inner: std::io::BufWriter::new(std::fs::File::create(&partial)?),
            sha: Sha256::new(),
            bytes: 0,
        };
        out.write_all(&header)?;
        out.write_all(&body)?;
        out.write_all(&member_header(SIGNATURE, record.len() as u64))?;
        out.write_all(&record)?;
        out.write_all(&vec![0u8; padding(record.len())])?;
        out.write_all(&next)?;
        std::io::copy(&mut input, &mut out)?;
        let Hashing { inner, sha, bytes } = out;
        inner
            .into_inner()
            .map_err(std::io::IntoInnerError::into_error)?
            .sync_all()?;
        Ok(Signed {
            bytes,
            sha256: hex(&sha.finalize()),
        })
    })();
    let signed = match written {
        Ok(signed) => signed,
        Err(e) => {
            let _ = std::fs::remove_file(&partial);
            return Err(format!("writing the signed bundle: {e}"));
        }
    };
    std::fs::rename(&partial, path).map_err(|e| format!("writing the signed bundle: {e}"))?;
    Ok(signed)
}

/// The 108-byte record of `signature` by the key `key_id`.
fn record(key_id: &[u8; 32], signature: &[u8; 64]) -> Vec<u8> {
    let mut out = Vec::with_capacity(108);
    out.extend_from_slice(MAGIC);
    out.push(1);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(key_id);
    out.extend_from_slice(signature);
    out
}

/// A file member's ustar header, as the bundle's writer makes one.
fn member_header(name: &str, size: u64) -> [u8; BLOCK] {
    let mut h = [0u8; BLOCK];
    h[..name.len()].copy_from_slice(name.as_bytes());
    h[100..107].copy_from_slice(b"0000644");
    h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
    h[136..147].copy_from_slice(b"00000000000");
    h[156] = b'0';
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].copy_from_slice(b"        ");
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
    h
}

fn padding(size: usize) -> usize {
    (BLOCK - size % BLOCK) % BLOCK
}

fn name_of(header: &[u8; BLOCK]) -> String {
    let name = &header[..100];
    let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
    String::from_utf8_lossy(&name[..end]).into_owned()
}

fn octal(field: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(field).ok()?;
    let text = text.trim_matches(|c: char| c == '\0' || c == ' ');
    u64::from_str_radix(text, 8).ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lemnos's documented vector: the seed `[7; 32]` and the manifest
    /// `{"id":"vector"}` give this record.
    #[test]
    fn the_record_is_the_documented_vector() {
        let key = Key {
            key: SigningKey::from_bytes(&[7; 32]),
        };
        assert_eq!(
            key.id(),
            "fe812c12f3ab4ce6ac5db69ac352f906cb1b11ef43fb33e252ef7ff552263889"
        );
        let manifest = br#"{"id":"vector"}"#;
        let mut message = DOMAIN.to_vec();
        message.extend_from_slice(&VERSION.to_le_bytes());
        message.extend_from_slice(&(manifest.len() as u32).to_le_bytes());
        message.extend_from_slice(manifest);
        assert_eq!(
            hex(&message),
            "6c656d6e6f732d736c6f742d62756e646c6500010000000f0000007b226964223a22766563746f72227d"
        );
        let record = record(&key.id_bytes(), &key.key.sign(&message).to_bytes());
        assert_eq!(
            hex(&record),
            "4c4d4e535349473101000000fe812c12f3ab4ce6ac5db69ac352f906cb1b11ef43fb33e252ef7ff55226388956be579db020703eb207da579036a89f0321fcd8ce2bac78a9aa939a58217e265ad27a7e1fc05829b0db05d37ac4d8dba35263c7a1b2644322b45ada4a101402"
        );
    }

    #[test]
    fn a_seed_is_32_bytes_or_64_hex_digits() {
        assert_eq!(*seed_of(&[7; 32]).expect("raw"), [7; 32]);
        assert_eq!(*seed_of("07".repeat(32).as_bytes()).expect("hex"), [7; 32]);
        assert_eq!(
            *seed_of(format!("{}\n", "07".repeat(32)).as_bytes()).expect("newline"),
            [7; 32]
        );
        assert!(seed_of(&[7; 31]).is_err());
        assert!(seed_of("zz".repeat(32).as_bytes()).is_err());
    }
}
