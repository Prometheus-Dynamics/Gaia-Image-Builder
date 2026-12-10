//! `gaia.package.signed-archive` and `gaia.verify.signed-archive`: a stored
//! tree as one signed file an installer checks before it unpacks anything.
//!
//! The file is `<name>-<version>-<architecture>.<extension>`, an
//! uncompressed ustar archive (every header mode 0644, owner 0, time 0, no
//! owner names), its members in this order:
//!
//! 1. the package's member files, in the order the component names them;
//! 2. `payload.tar.zst`: the tree as a tar with no root entry and no `./`,
//!    sorted by path, times 0, owners and modes as the tree has them, its
//!    first entry `files.sha256` (one `<sha256 hex>  <path>` line per
//!    regular file of the tree, sorted by path); zstd at level 19, one
//!    frame, with its content checksum;
//! 3. `SHA256SUMS`: `<sha256 hex>  <member>` for each member above, in
//!    order;
//! 4. the signature member the description names: the 108-byte `LMNSSIG1`
//!    record ([`gaia_sign::record`]) over the message [`message`] makes.
//!
//! The signed message is the description's domain and a NUL, a u32 LE 1,
//! the package name and the version each as a u32 LE length and its bytes,
//! and the 32-byte SHA-256 of `SHA256SUMS`. A domain starting `lemnos-` is
//! refused: those are the slot, first-flash and security-switch formats', and
//! a package key must never make one of their messages.
//!
//! The secret key is read on this machine from the file the environment
//! variable `key_env` names, and must be the key `key_id` names (SHA-256 of
//! its public key). The step is keyed on the key id, never the key.

use crate::archive::{tree_tar, walk};
use daedalus::prelude::*;
use gaia_sign::record::{PublicKey, RECORD_LIBS, SeedKey};
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Control, Tree, owned_digest};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;

const PACK: &str = "gaia.package.signed-archive";
const VERIFY: &str = "gaia.verify.signed-archive";
/// The payload member.
pub const PAYLOAD: &str = "payload.tar.zst";
/// The member listing every other member's hash.
pub const SUMS: &str = "SHA256SUMS";
/// The payload's first entry: the hash of each of its regular files.
pub const FILE_SUMS: &str = "files.sha256";
/// The version of the signed message's layout.
const MESSAGE_VERSION: u32 = 1;
/// The payload's zstd level.
const ZSTD_LEVEL: i32 = 19;
/// The largest member besides the payload a check reads into memory.
const MAX_SMALL: u64 = 16 << 20;

/// The libraries the two nodes link beyond the tar crate: libzstd as it
/// reports its version, and the record code's.
fn libs() -> Vec<(&'static str, &'static str)> {
    let mut libs = vec![
        ("tar", "0.4.46"),
        ("libzstd", zstd::zstd_safe::version_string()),
    ];
    libs.extend_from_slice(RECORD_LIBS);
    libs
}

/// The bytes signed for the package `name` at `version` whose `SHA256SUMS`
/// has the SHA-256 `sums`, in the format `domain` names.
pub fn message(domain: &str, name: &str, version: &str, sums: &[u8; 32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(domain.len() + 1 + 12 + name.len() + version.len() + 32);
    out.extend_from_slice(domain.as_bytes());
    out.push(0);
    out.extend_from_slice(&MESSAGE_VERSION.to_le_bytes());
    for field in [name, version] {
        out.extend_from_slice(&(field.len() as u32).to_le_bytes());
        out.extend_from_slice(field.as_bytes());
    }
    out.extend_from_slice(sums);
    out
}

/// Why `domain` cannot name a signed format, or `Ok`.
fn check_domain(domain: &str) -> Result<(), String> {
    let legal = !domain.is_empty()
        && domain.len() <= 64
        && domain
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !legal {
        return Err(format!(
            "domain {domain:?} must be 1 to 64 lowercase letters, digits and `-`"
        ));
    }
    if domain.starts_with("lemnos-") {
        return Err(format!(
            "domain {domain:?}: `lemnos-` names the slot, first-flash and security-switch formats; a package signs in a domain of its own"
        ));
    }
    Ok(())
}

/// Why a member name the format writes itself cannot be `name`, or `Ok`.
fn check_member_names(control: &Control, signature: &str) -> Result<(), String> {
    if !gaia_types::member_name_ok(signature) {
        return Err(format!(
            "signature member {signature:?} must be a plain file name"
        ));
    }
    let own = [PAYLOAD, SUMS, signature];
    if signature == PAYLOAD || signature == SUMS {
        return Err(format!(
            "signature member {signature:?} is a name the format gives another member"
        ));
    }
    if let Some(m) = control
        .members
        .iter()
        .find(|m| own.contains(&m.name.as_str()))
    {
        return Err(format!(
            "member {:?} is a name the format gives its own member ({})",
            m.name,
            own.join(", ")
        ));
    }
    Ok(())
}

/// The file name of the package: `<name>-<version>-<architecture>.<extension>`.
fn file_name(control: &Control, extension: &str) -> Result<String, String> {
    let name = format!(
        "{}-{}-{}.{extension}",
        control.package, control.version, control.architecture
    );
    let plain = !extension.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_' | '~'));
    if !plain {
        return Err(format!(
            "{name:?} is not a plain file name: the name, version, architecture and extension take letters, digits and . - + _ ~"
        ));
    }
    Ok(name)
}

/// The tree as a signed archive, described by `control`.
#[node(
    id = "gaia.package.signed-archive",
    inputs(store, tree, control, domain, signature, extension, key_env, key_id),
    outputs(package)
)]
#[allow(clippy::too_many_arguments)]
pub fn signed_archive(
    store: &str,
    tree: Tree,
    control: Control,
    domain: &str,
    signature: &str,
    extension: &str,
    key_env: &str,
    key_id: &str,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(PACK))?;
    let err = |e: &dyn std::fmt::Display| StepError::body(PACK, e.to_string());
    control.check().map_err(|e| err(&e))?;
    check_domain(domain).map_err(|e| err(&e))?;
    check_member_names(&control, signature).map_err(|e| err(&e))?;
    let file = file_name(&control, extension).map_err(|e| err(&e))?;
    let key_id = key_id.trim().to_ascii_lowercase();
    if key_id.len() != 64 || !key_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(err(&format!(
            "key_id {key_id:?} must be the signing key's id: 64 hex digits, SHA-256 of its public key"
        )));
    }
    if key_env.is_empty() {
        return Err(err(
            &"key_env names no variable; a signed archive is always signed",
        ));
    }
    if let Some(why) = gaia_types::xattrs_not_kept(&tree, "this package's payload tar") {
        return Err(err(&why));
    }
    let owned = owned_digest(&tree).ok_or_else(|| err(&"a tree that is not in the store"))?;
    let root = tree
        .object
        .path_in(&store)
        .ok_or_else(|| err(&"a tree that is not in the store"))?;
    let libs = libs();
    let key = KeyBuilder::new(PACK, 1)
        .config(
            "control",
            serde_json::to_vec(&control).map_err(|e| err(&e))?,
        )
        .config("domain", domain)
        .config("signature", signature)
        .config("extension", extension)
        .config("key id", &key_id)
        .input("tree", owned)
        .libs(&libs)
        .finish();
    let made = Step::new(&store, cx, PACK, key).look_up_or_make(
        &[("package", Path::new(&file))],
        |work| {
            let seed = SeedKey::from_env(key_env).map_err(|e| err(&e))?;
            if seed.id() != key_id {
                return Err(err(&format!(
                    "{key_env} names key {}, not the key {key_id} the build names",
                    seed.id()
                )));
            }
            let dir = work.dir().to_path_buf();
            let payload = dir.join(PAYLOAD);
            write_payload(&payload, &root, &tree).map_err(|e| err(&e))?;
            let mut sums = String::new();
            for m in &control.members {
                sums.push_str(&format!(
                    "{}  {}\n",
                    hex(&Sha256::digest(m.text.as_bytes())),
                    m.name
                ));
            }
            sums.push_str(&format!(
                "{}  {PAYLOAD}\n",
                hex(&sha256_file(&payload).map_err(|e| err(&e))?)
            ));
            let sums_hash: [u8; 32] = Sha256::digest(sums.as_bytes()).into();
            let record = seed.sign_record(&message(
                domain,
                &control.package,
                &control.version,
                &sums_hash,
            ));
            let out = BufWriter::new(File::create(dir.join(&file)).map_err(|e| err(&e))?);
            let mut archive = tar::Builder::new(out);
            for m in &control.members {
                member(
                    &mut archive,
                    &m.name,
                    m.text.len() as u64,
                    m.text.as_bytes(),
                )
                .map_err(|e| err(&e))?;
            }
            let size = std::fs::metadata(&payload).map_err(|e| err(&e))?.len();
            member(
                &mut archive,
                PAYLOAD,
                size,
                File::open(&payload).map_err(|e| err(&e))?,
            )
            .map_err(|e| err(&e))?;
            member(&mut archive, SUMS, sums.len() as u64, sums.as_bytes()).map_err(|e| err(&e))?;
            member(&mut archive, signature, record.len() as u64, &record[..])
                .map_err(|e| err(&e))?;
            let out = archive.into_inner().map_err(|e| err(&e))?;
            out.into_inner()
                .map_err(|e| err(&e.into_error()))?
                .sync_all()
                .map_err(|e| err(&e))?;
            let _ = std::fs::remove_file(&payload);
            Ok(())
        },
    )?;
    Ok(Artifact {
        kind: ArtifactKind::parse("package"),
        object: made.outputs["package"].into(),
    })
}

/// The payload at `path`: `files.sha256`, then the tree, as a tar in zstd.
fn write_payload(path: &Path, root: &Path, tree: &Tree) -> io::Result<()> {
    let mut paths = BTreeMap::new();
    walk(root, "", &mut paths)?;
    if paths.contains_key(FILE_SUMS) {
        return Err(io::Error::other(format!(
            "the tree has its own {FILE_SUMS}, the name the payload's file hashes take"
        )));
    }
    let mut list = String::new();
    for (rel, full) in &paths {
        if std::fs::symlink_metadata(full)?.file_type().is_file() {
            list.push_str(&format!("{}  {rel}\n", hex(&sha256_file(full)?)));
        }
    }
    let mut encoder = zstd::Encoder::new(BufWriter::new(File::create(path)?), ZSTD_LEVEL)?;
    encoder.include_checksum(true)?;
    let (encoder, _) = tree_tar(
        encoder,
        root,
        &tree.entries,
        "",
        false,
        &[(FILE_SUMS, list.as_bytes())],
    )?;
    let out = encoder.finish()?;
    out.into_inner().map_err(|e| e.into_error())?.sync_all()
}

/// One ustar member: mode 0644, owner 0, time 0, no owner names.
fn member<W: Write, R: Read>(
    archive: &mut tar::Builder<W>,
    name: &str,
    size: u64,
    data: R,
) -> io::Result<()> {
    let mut header = tar::Header::new_ustar();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_mtime(0);
    header.set_size(size);
    header.set_path(name)?;
    header.set_cksum();
    archive.append(&header, data)
}

/// `package`, once its signature over `control`'s name and version checks
/// against the trusted key and every hash in it holds: each member's against `SHA256SUMS`, and each payload
/// file's against `files.sha256`. The trusted key is `trusted` (64 hex
/// digits) or, when that is empty, the public key file the environment
/// variable `trusted_env` names.
#[node(
    id = "gaia.verify.signed-archive",
    inputs(store, package, control, domain, signature, trusted, trusted_env),
    outputs(package)
)]
#[allow(clippy::too_many_arguments)]
pub fn verify_signed_archive(
    store: &str,
    package: Artifact,
    control: Control,
    domain: &str,
    signature: &str,
    trusted: &str,
    trusted_env: &str,
    _cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(VERIFY))?;
    let err = |e: &dyn std::fmt::Display| StepError::body(VERIFY, e.to_string());
    check_domain(domain).map_err(|e| err(&e))?;
    let key = if trusted.trim().is_empty() {
        let path = std::env::var_os(trusted_env)
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                err(&format!(
                    "no trusted key: `trusted` is empty and {trusted_env:?} names no public key file"
                ))
            })?;
        PublicKey::read(Path::new(&path), trusted_env).map_err(|e| err(&e))?
    } else {
        PublicKey::parse(trusted).map_err(|e| err(&format!("trusted: {e}")))?
    };
    let path = package
        .object
        .path_in(&store)
        .ok_or_else(|| err(&"a package that is not in the store"))?;
    check_archive(
        &path,
        domain,
        signature,
        &key,
        &control.package,
        &control.version,
    )
    .map_err(|e| err(&e))?;
    Ok(package)
}

/// What a check of the signed archive at `path`, for the package `name` at
/// `version`, found wrong, or `Ok`.
pub fn check_archive(
    path: &Path,
    domain: &str,
    signature: &str,
    key: &PublicKey,
    name: &str,
    version: &str,
) -> Result<(), String> {
    let mut archive = tar::Archive::new(BufReader::new(
        File::open(path).map_err(|e| format!("{}: {e}", path.display()))?,
    ));
    // Every member before the signature: its name and SHA-256; the
    // payload's bytes are hashed as they pass, the others kept.
    let mut seen: Vec<(String, [u8; 32])> = Vec::new();
    let mut sums_text: Option<Vec<u8>> = None;
    let mut record: Option<Vec<u8>> = None;
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let mut entry = entry.map_err(|e| format!("reading the archive: {e}"))?;
        let name = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        if record.is_some() {
            return Err(format!("member {name} follows the signature"));
        }
        if entry.header().entry_type() != tar::EntryType::Regular {
            return Err(format!("member {name} is not a regular file"));
        }
        if name == signature {
            let mut bytes = Vec::new();
            entry
                .by_ref()
                .take(4096)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            record = Some(bytes);
        } else if name == SUMS {
            if sums_text.is_some() {
                return Err(format!("a second {SUMS}"));
            }
            let mut bytes = Vec::new();
            entry
                .by_ref()
                .take(MAX_SMALL)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            sums_text = Some(bytes);
        } else {
            if sums_text.is_some() {
                return Err(format!("member {name} follows {SUMS}"));
            }
            let mut sha = Sha256::new();
            io::copy(&mut entry, &mut HashWriter(&mut sha)).map_err(|e| e.to_string())?;
            seen.push((name, sha.finalize().into()));
        }
    }
    let record = record.ok_or_else(|| format!("no signature member {signature}"))?;
    let sums = sums_text.ok_or_else(|| format!("no {SUMS} member"))?;
    // The signature first: nothing else is believed until it holds.
    let sums_hash: [u8; 32] = Sha256::digest(&sums).into();
    key.check_record(&record, &message(domain, name, version, &sums_hash))
        .map_err(|e| format!("{signature}: {e}"))?;
    let sums = String::from_utf8(sums).map_err(|_| format!("{SUMS} is not text"))?;
    let listed = parse_sums(&sums).map_err(|e| format!("{SUMS}: {e}"))?;
    let names: Vec<&str> = seen.iter().map(|(n, _)| n.as_str()).collect();
    let listed_names: Vec<&str> = listed.iter().map(|(_, n)| n.as_str()).collect();
    if names != listed_names {
        return Err(format!(
            "{SUMS} lists {} and the archive holds {}",
            listed_names.join(", "),
            names.join(", ")
        ));
    }
    for ((name, got), (want, _)) in seen.iter().zip(&listed) {
        if hex(got) != *want {
            return Err(format!(
                "member {name}: its SHA-256 is not the one {SUMS} lists"
            ));
        }
    }
    if !names.contains(&PAYLOAD) {
        return Err(format!("no {PAYLOAD} member"));
    }
    check_canonical(path)?;
    check_payload(path)
}

/// Whether the file is byte for byte the archive its members make, as the
/// packer writes it: an edit to a header field the hashes do not cover (a
/// mode, a time) or to the padding between members is refused too.
fn check_canonical(path: &Path) -> Result<(), String> {
    let mut archive =
        tar::Archive::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?));
    let mut sha = Sha256::new();
    let mut rebuilt = tar::Builder::new(HashWriter(&mut sha));
    for entry in archive.entries().map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        let size = entry.header().size().map_err(|e| e.to_string())?;
        member(&mut rebuilt, &name, size, entry).map_err(|e| e.to_string())?;
    }
    rebuilt.into_inner().map_err(|e| e.to_string())?;
    let made: [u8; 32] = sha.finalize().into();
    if made != sha256_file(path).map_err(|e| e.to_string())? {
        return Err(
            "the file is not the archive its members make: a header field or the padding between members was changed"
                .into(),
        );
    }
    Ok(())
}

/// The payload's tar: each regular file's SHA-256 against `files.sha256`,
/// which must come first and list exactly the regular files.
fn check_payload(path: &Path) -> Result<(), String> {
    let mut archive =
        tar::Archive::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?));
    let mut entries = archive.entries().map_err(|e| e.to_string())?;
    let payload = loop {
        let entry = entries
            .next()
            .ok_or(format!("no {PAYLOAD}"))?
            .map_err(|e| e.to_string())?;
        if entry.path().map_err(|e| e.to_string())?.as_os_str() == PAYLOAD {
            break entry;
        }
    };
    let decoder = zstd::Decoder::new(payload).map_err(|e| format!("{PAYLOAD}: {e}"))?;
    let mut inner = tar::Archive::new(decoder);
    let mut listed: Option<Vec<(String, String)>> = None;
    let mut got: Vec<(String, String)> = Vec::new();
    for entry in inner.entries().map_err(|e| format!("{PAYLOAD}: {e}"))? {
        let mut entry = entry.map_err(|e| format!("{PAYLOAD}: {e}"))?;
        let name = entry
            .path()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .into_owned();
        if listed.is_none() {
            if name != FILE_SUMS {
                return Err(format!(
                    "{PAYLOAD}: its first entry is {name}, not {FILE_SUMS}"
                ));
            }
            let mut text = String::new();
            entry
                .by_ref()
                .take(MAX_SMALL)
                .read_to_string(&mut text)
                .map_err(|e| format!("{FILE_SUMS}: {e}"))?;
            listed = Some(parse_sums(&text).map_err(|e| format!("{FILE_SUMS}: {e}"))?);
            continue;
        }
        if entry.header().entry_type() == tar::EntryType::Regular {
            let mut sha = Sha256::new();
            io::copy(&mut entry, &mut HashWriter(&mut sha))
                .map_err(|e| format!("{PAYLOAD}: {name}: {e}"))?;
            got.push((hex(&sha.finalize()), name));
        }
    }
    let mut listed = listed.ok_or(format!("{PAYLOAD} is empty"))?;
    listed.sort_by(|a, b| a.1.cmp(&b.1));
    got.sort_by(|a, b| a.1.cmp(&b.1));
    if listed.len() != got.len() || listed.iter().zip(&got).any(|(l, g)| l.1 != g.1) {
        return Err(format!(
            "{FILE_SUMS} lists {} files and the payload holds {} other ones",
            listed.len(),
            got.len()
        ));
    }
    if let Some((_, name)) = listed
        .iter()
        .zip(&got)
        .find(|(l, g)| l.0 != g.0)
        .map(|(l, _)| l)
    {
        return Err(format!(
            "{PAYLOAD}: {name}: its SHA-256 is not the one {FILE_SUMS} lists"
        ));
    }
    Ok(())
}

/// `<64 hex>  <name>` lines.
fn parse_sums(text: &str) -> Result<Vec<(String, String)>, String> {
    text.lines()
        .map(|line| {
            let (sum, name) = line
                .split_once("  ")
                .ok_or_else(|| format!("{line:?} is not `<sha256>  <name>`"))?;
            if sum.len() != 64 || !sum.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')) {
                return Err(format!("{line:?}: not a lowercase SHA-256"));
            }
            Ok((sum.to_string(), name.to_string()))
        })
        .collect()
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn sha256_file(path: &Path) -> io::Result<[u8; 32]> {
    let mut sha = Sha256::new();
    io::copy(&mut File::open(path)?, &mut HashWriter(&mut sha))?;
    Ok(sha.finalize().into())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
