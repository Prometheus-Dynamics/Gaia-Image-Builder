//! Raw Ed25519 keys and the 108-byte signature record the on-board
//! installers read (`LMNSSIG1`), for formats that sign a message of their
//! own in a domain of their own.
//!
//! The record is the magic `LMNSSIG1`, the algorithm byte 1 (Ed25519), three
//! zero bytes, the key id (SHA-256 of the 32-byte public key) and the 64-byte
//! Ed25519 signature. A format's signed message starts with its domain tag,
//! a NUL-ended name no other format uses, so a signature made for one format
//! is never a valid signature in another.
//!
//! A secret key file is a raw Ed25519 seed: 32 bytes, or 64 hex digits with
//! at most one trailing newline, readable by its owner only (mode 0600 or
//! 0400). A public key file is the 32-byte key, the same 64 hex digits, or
//! lines of `<64 hex> <owner>` (the first key is taken). Errors name the file
//! and never hold a byte of a secret key.

use ed25519_dalek::{Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey};
use sha2::{Digest as _, Sha256};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use zeroize::Zeroizing;

/// The libraries the record code links, pinned in this crate's Cargo.toml:
/// a node that signs or checks a record names them in its step key.
pub const RECORD_LIBS: &[(&str, &str)] = &[("ed25519-dalek", "3.0.0"), ("sha2", "0.11.3")];

/// The record's first bytes.
pub const MAGIC: &[u8; 8] = b"LMNSSIG1";
/// The algorithm byte of an Ed25519 record.
pub const ED25519: u8 = 1;
/// The record's length.
pub const RECORD_LEN: usize = 108;

/// A secret key read from its file.
pub struct SeedKey {
    key: SigningKey,
}

/// Its key id only: never a byte of the key.
impl std::fmt::Debug for SeedKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SeedKey {{ id: {} }}", self.id())
    }
}

impl SeedKey {
    /// The key in the file at `path`, named in errors as `what`.
    pub fn read(path: &Path, what: &str) -> Result<Self, String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{what}: {}", e.kind()))?;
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
        let bytes =
            Zeroizing::new(std::fs::read(path).map_err(|e| format!("{what}: {}", e.kind()))?);
        let mut seed = Zeroizing::new([0u8; 32]);
        if bytes.len() == 32 {
            seed.copy_from_slice(&bytes);
        } else {
            let text = bytes.strip_suffix(b"\n").unwrap_or(&bytes);
            if text.len() != 64 || !unhex_into(text, &mut seed[..]) {
                return Err(format!(
                    "{what}: {}: a signing key is a raw 32-byte Ed25519 seed, or 64 hex digits with at most one trailing newline",
                    path.display()
                ));
            }
        }
        Ok(Self {
            key: SigningKey::from_bytes(&seed),
        })
    }

    /// The key in the file the environment variable `name` holds the path of.
    pub fn from_env(name: &str) -> Result<Self, String> {
        let path = std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| format!("{name} is not set; it names the signing key's file"))?;
        Self::read(Path::new(&path), name)
    }

    /// The public half.
    pub fn public(&self) -> PublicKey {
        PublicKey(self.key.verifying_key())
    }

    /// The key id, as 64 lowercase hex digits.
    pub fn id(&self) -> String {
        self.public().id()
    }

    /// The record of this key's signature over `message`.
    pub fn sign_record(&self, message: &[u8]) -> [u8; RECORD_LEN] {
        let signature = self.key.sign(message).to_bytes();
        record(&self.public().id_bytes(), &signature)
    }
}

/// A public key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicKey(VerifyingKey);

impl PublicKey {
    /// The key in `text`: 64 hex digits, alone or first on a line followed
    /// by its owner; the first such line is taken.
    pub fn parse(text: &str) -> Result<Self, String> {
        let first = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .ok_or("no public key")?;
        let word = first.split_whitespace().next().unwrap_or_default();
        let mut bytes = [0u8; 32];
        if word.len() != 64 || !unhex_into(word.as_bytes(), &mut bytes) {
            return Err("a public key is 64 hex digits".into());
        }
        Self::from_bytes(&bytes)
    }

    /// The key in the file at `path`: 32 raw bytes, or the text [`parse`](Self::parse) reads.
    pub fn read(path: &Path, what: &str) -> Result<Self, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{what}: {}", e.kind()))?;
        if bytes.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Self::from_bytes(&key).map_err(|e| format!("{what}: {e}"));
        }
        let text = String::from_utf8(bytes).map_err(|_| format!("{what}: not a public key"))?;
        Self::parse(&text).map_err(|e| format!("{what}: {e}"))
    }

    fn from_bytes(bytes: &[u8; 32]) -> Result<Self, String> {
        VerifyingKey::from_bytes(bytes)
            .map(Self)
            .map_err(|_| "not an Ed25519 public key".into())
    }

    /// The key id, as 64 lowercase hex digits: SHA-256 of the key.
    pub fn id(&self) -> String {
        hex(&self.id_bytes())
    }

    fn id_bytes(&self) -> [u8; 32] {
        Sha256::digest(self.0.as_bytes()).into()
    }

    /// Whether `record` is this key's well-formed signature over `message`,
    /// with the reason when it is not.
    pub fn check_record(&self, record: &[u8], message: &[u8]) -> Result<(), String> {
        let (key_id, signature) = parse_record(record)?;
        if key_id != self.id_bytes() {
            return Err(format!(
                "signed by key {}, not the trusted key {}",
                hex(&key_id),
                self.id()
            ));
        }
        self.0
            .verify(message, &Signature::from_bytes(&signature))
            .map_err(|_| "the signature does not verify".into())
    }
}

/// The record of `signature` by the key `key_id`.
pub fn record(key_id: &[u8; 32], signature: &[u8; 64]) -> [u8; RECORD_LEN] {
    let mut out = [0u8; RECORD_LEN];
    out[..8].copy_from_slice(MAGIC);
    out[8] = ED25519;
    out[12..44].copy_from_slice(key_id);
    out[44..].copy_from_slice(signature);
    out
}

/// The key id and signature of a well-formed record.
pub fn parse_record(bytes: &[u8]) -> Result<([u8; 32], [u8; 64]), String> {
    if bytes.len() != RECORD_LEN
        || bytes[..8] != *MAGIC
        || bytes[8] != ED25519
        || bytes[9..12] != [0, 0, 0]
    {
        return Err("a malformed signature record".into());
    }
    let mut key_id = [0u8; 32];
    key_id.copy_from_slice(&bytes[12..44]);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(&bytes[44..]);
    Ok((key_id, signature))
}

/// Writes the bytes the hex `text` spells into `out`, whose length is half
/// of it; false when a character is not a hex digit.
fn unhex_into(text: &[u8], out: &mut [u8]) -> bool {
    if text.len() != out.len() * 2 {
        return false;
    }
    for (slot, pair) in out.iter_mut().zip(text.chunks(2)) {
        let digit = |b: u8| (b as char).to_digit(16);
        match (digit(pair[0]), digit(pair[1])) {
            (Some(high), Some(low)) => *slot = (high * 16 + low) as u8,
            _ => return false,
        }
    }
    true
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
