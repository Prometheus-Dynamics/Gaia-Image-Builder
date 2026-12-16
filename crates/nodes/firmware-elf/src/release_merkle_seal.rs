//! `gaia.firmware.release-merkle-seal` & `gaia.check.release-merkle-seal`:
//! pure-Rust, zero-external-tool, zero-unsafe domain-separated SHA-256 binary
//! Merkle release bundle sealer and offline inclusion-proof verifier (schemas
//! `gaia.release-merkle-seal` v1 / `gaia.release-merkle-seal-verify` v1).
//!
//! Cryptographic construction:
//! - Canonical leaf ordering: sorted strictly by `(logical_name, sha256)` with
//!   unique `logical_name`s (FanIn-order independent).
//! - Domain-separated leaf hash:
//!   `leaf = SHA256(0x00 || logical_name_utf8 || 0x00 || raw_bytes)`
//! - Domain-separated internal node hash:
//!   `node = SHA256(0x01 || left_32b || right_32b)`
//! - Odd-leaf promotion rule: when a tree level has an odd number of nodes,
//!   the trailing node is duplicated as its own right sibling.
//!
//! Emits deterministic, host-path-free, zero-timestamp `release-merkle-seal.json`
//! and `release-merkle-seal.md` containing the single 64-hex `merkle_root_sha256`
//! plus per-leaf `sha256`, `byte_len`, and exact sibling `merkle_proof` hex
//! arrays (strictly zero forbidden `min` keys).

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

const MAKE_NAME: &str = "gaia.firmware.release-merkle-seal";
const CHECK_NAME: &str = "gaia.check.release-merkle-seal";
const RECIPE_VERSION: u32 = 1;

const SEAL_FILE: &str = "release-merkle-seal.json";
const SUMMARY_FILE: &str = "release-merkle-seal.md";
const VERIFY_FILE: &str = "release-merkle-seal-verify.json";

/// Schema identifier of [`ReleaseMerkleSeal`].
pub const RELEASE_MERKLE_SEAL_FORMAT: &str = "gaia.release-merkle-seal";
/// Schema version of [`ReleaseMerkleSeal`].
pub const RELEASE_MERKLE_SEAL_VERSION: u32 = 1;

/// Schema identifier of [`ReleaseMerkleSealVerifyReport`].
pub const RELEASE_MERKLE_SEAL_VERIFY_FORMAT: &str = "gaia.release-merkle-seal-verify";
/// Schema version of [`ReleaseMerkleSealVerifyReport`].
pub const RELEASE_MERKLE_SEAL_VERIFY_VERSION: u32 = 1;

/// Domain-separation prefix byte for Merkle tree leaves (`0x00`).
pub const MERKLE_LEAF_DOMAIN: u8 = 0x00;
/// Domain-separation prefix byte for Merkle tree internal nodes (`0x01`).
pub const MERKLE_NODE_DOMAIN: u8 = 0x01;

/// One canonically sorted release artifact leaf and its Merkle inclusion proof.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseMerkleLeaf {
    pub leaf_index: usize,
    pub logical_name: String,
    pub byte_len: u64,
    pub sha256: String,
    pub leaf_hash_sha256: String,
    pub merkle_proof: Vec<String>,
}

/// Deterministic SHA-256 Merkle release seal manifest (`release-merkle-seal.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseMerkleSeal {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub hash_algorithm: String,
    pub leaf_domain_byte: u8,
    pub node_domain_byte: u8,
    pub release_version: String,
    pub git_rev: String,
    pub leaf_count: usize,
    pub tree_depth: usize,
    pub total_bytes: u64,
    pub merkle_root_sha256: String,
    pub leaves: Vec<ReleaseMerkleLeaf>,
}

/// Deterministic fail-closed offline verification report (`release-merkle-seal-verify.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseMerkleSealVerifyReport {
    pub format: String,
    pub version: u32,
    pub pass: bool,
    pub verified: bool,
    pub all_proofs_verified: bool,
    pub release_version: String,
    pub git_rev: String,
    pub leaf_count: usize,
    pub tree_depth: usize,
    pub total_bytes: u64,
    pub merkle_root_sha256: String,
    pub seal_sha256: String,
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<PathBuf, String> {
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("stat artifact `{}`: {e}", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err("symlink artifact input is forbidden".into());
    }
    if meta.is_file() {
        return Ok(path.to_path_buf());
    }
    if !meta.is_dir() {
        return Err(format!(
            "artifact `{}` is neither a regular file nor a directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let m = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if m.file_type().is_symlink() {
                return Err("symlink inside artifact directory is forbidden".into());
            }
            if m.is_dir() {
                walk(&p, found)?;
            } else if m.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact directory contains no regular file".into()),
        many => Err(format!(
            "artifact directory contains {} regular files (expected 1)",
            many.len()
        )),
    }
}

fn reject_forbidden_min_keys(val: &Value, path: &str) -> Result<(), String> {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                let lower = k.to_ascii_lowercase();
                if lower == "min"
                    || lower == "min_us"
                    || lower == "min_ms"
                    || lower.starts_with("min_")
                    || lower.ends_with("_min_us")
                    || lower.ends_with("_min_ms")
                {
                    let loc = if path.is_empty() {
                        k.clone()
                    } else {
                        format!("{path}.{k}")
                    };
                    return Err(format!(
                        "forbidden `min` latency metric key `{loc}` is prohibited"
                    ));
                }
                let child = if path.is_empty() {
                    k.clone()
                } else {
                    format!("{path}.{k}")
                };
                reject_forbidden_min_keys(v, &child)?;
            }
        }
        Value::Array(arr) => {
            for (i, item) in arr.iter().enumerate() {
                reject_forbidden_min_keys(item, &format!("{path}[{i}]"))?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn validate_clean_token(field: &str, raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err(format!("`{field}` must not be empty"));
    }
    if s.chars().any(|c| c.is_control()) || s.contains('/') || s.contains('\\') || s.contains("..")
    {
        return Err(format!(
            "`{field}` `{s}` contains forbidden control or path characters"
        ));
    }
    Ok(s.to_string())
}

fn validate_logical_name(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("logical artifact name must not be empty".into());
    }
    if s.bytes().any(|b| b == 0 || b.is_ascii_control())
        || s.starts_with('/')
        || s.ends_with('/')
        || s.contains('\\')
        || s.split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return Err(format!(
            "logical artifact name `{s}` contains forbidden path or control characters"
        ));
    }
    Ok(s.to_string())
}

fn parse_names_list(raw: &str) -> Vec<String> {
    raw.split([',', ';', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn parse_hex32(label: &str, hex: &str) -> Result<[u8; 32], String> {
    if hex.len() != 64
        || !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!(
            "{label} `{hex}` is not a valid 64-char lowercase SHA-256 hex digest"
        ));
    }
    Digest::parse(hex)
        .map(|d| *d.as_bytes())
        .ok_or_else(|| format!("{label} `{hex}` failed SHA-256 hex decode"))
}

fn hex_of_32(bytes: &[u8; 32]) -> String {
    Digest::from_bytes(*bytes).hex()
}

/// Computes the domain-separated Merkle leaf digest:
/// `SHA256(0x00 || logical_name || 0x00 || raw_bytes)`.
pub fn merkle_leaf_hash(logical_name: &str, raw_bytes: &[u8]) -> [u8; 32] {
    let mut buf = Vec::with_capacity(2 + logical_name.len() + raw_bytes.len());
    buf.push(MERKLE_LEAF_DOMAIN);
    buf.extend_from_slice(logical_name.as_bytes());
    buf.push(0x00);
    buf.extend_from_slice(raw_bytes);
    *Digest::of_bytes(&buf).as_bytes()
}

/// Computes the domain-separated Merkle internal node digest:
/// `SHA256(0x01 || left || right)`.
pub fn merkle_node_hash(left: &[u8; 32], right: &[u8; 32]) -> [u8; 32] {
    let mut buf = [0u8; 65];
    buf[0] = MERKLE_NODE_DOMAIN;
    buf[1..33].copy_from_slice(left);
    buf[33..65].copy_from_slice(right);
    *Digest::of_bytes(&buf).as_bytes()
}

/// Exact number of sibling hashes in a Merkle inclusion proof for `leaf_count` leaves
/// (`ceil(log2(leaf_count))`, `0` when `leaf_count <= 1`).
pub fn merkle_proof_depth(leaf_count: usize) -> usize {
    if leaf_count <= 1 {
        return 0;
    }
    let mut depth = 0usize;
    let mut width = leaf_count;
    while width > 1 {
        width = width.div_ceil(2);
        depth += 1;
    }
    depth
}

/// Verifies one leaf's Merkle inclusion proof against `expected_root`.
pub fn verify_merkle_inclusion_proof(
    leaf_index: usize,
    leaf_count: usize,
    leaf_hash: &[u8; 32],
    merkle_proof: &[String],
    expected_root: &[u8; 32],
) -> Result<(), String> {
    if leaf_count == 0 || leaf_index >= leaf_count {
        return Err(format!(
            "leaf_index {leaf_index} out of bounds for leaf_count {leaf_count}"
        ));
    }
    let expected_depth = merkle_proof_depth(leaf_count);
    if merkle_proof.len() != expected_depth {
        return Err(format!(
            "leaf[{leaf_index}] merkle_proof has {} siblings, expected {expected_depth}",
            merkle_proof.len()
        ));
    }

    let mut cur = *leaf_hash;
    let mut idx = leaf_index;
    for (level, sib_hex) in merkle_proof.iter().enumerate() {
        let sib = parse_hex32(
            &format!("leaf[{leaf_index}].merkle_proof[{level}]"),
            sib_hex,
        )?;
        cur = if idx.is_multiple_of(2) {
            merkle_node_hash(&cur, &sib)
        } else {
            merkle_node_hash(&sib, &cur)
        };
        idx /= 2;
    }

    if &cur != expected_root {
        return Err(format!(
            "leaf[{leaf_index}] Merkle inclusion proof root mismatch: computed {} != expected {}",
            hex_of_32(&cur),
            hex_of_32(expected_root)
        ));
    }
    Ok(())
}

/// Pure-Rust builder for a deterministic domain-separated SHA-256 Merkle release
/// seal over `(logical_name, raw_bytes)` release artifacts.
pub fn build_release_merkle_seal(
    release_version: &str,
    git_rev: &str,
    entries: &[(&str, &[u8])],
) -> Result<ReleaseMerkleSeal, String> {
    let release_version = validate_clean_token("release_version", release_version)?;
    let git_rev = validate_clean_token("git_rev", git_rev)?;
    if entries.is_empty() {
        return Err("at least one release artifact is required to compute a Merkle seal".into());
    }

    struct PreparedLeaf {
        logical_name: String,
        byte_len: u64,
        sha256: String,
        leaf_hash: [u8; 32],
    }

    let mut seen_names: BTreeSet<String> = BTreeSet::new();
    let mut prepared = Vec::with_capacity(entries.len());

    for (raw_name, bytes) in entries {
        let logical_name = validate_logical_name(raw_name)?;
        if !seen_names.insert(logical_name.clone()) {
            return Err(format!(
                "duplicate logical artifact name `{logical_name}` in Merkle release seal"
            ));
        }
        // Fail closed on forbidden `min` keys inside JSON release artifacts.
        if logical_name.ends_with(".json")
            && let Ok(val) = serde_json::from_slice::<Value>(bytes)
        {
            reject_forbidden_min_keys(&val, &logical_name)?;
        }
        let sha256 = Digest::of_bytes(bytes).hex();
        let leaf_hash = merkle_leaf_hash(&logical_name, bytes);
        prepared.push(PreparedLeaf {
            logical_name,
            byte_len: bytes.len() as u64,
            sha256,
            leaf_hash,
        });
    }

    // Canonical sort by (logical_name, sha256) — independent of FanIn order.
    prepared.sort_by(|a, b| {
        a.logical_name
            .cmp(&b.logical_name)
            .then_with(|| a.sha256.cmp(&b.sha256))
    });

    let leaf_count = prepared.len();
    let tree_depth = merkle_proof_depth(leaf_count);
    let mut proofs: Vec<Vec<String>> = vec![Vec::with_capacity(tree_depth); leaf_count];
    let mut indices: Vec<usize> = (0..leaf_count).collect();
    let mut level: Vec<[u8; 32]> = prepared.iter().map(|l| l.leaf_hash).collect();

    while level.len() > 1 {
        for leaf_i in 0..leaf_count {
            let pos = indices[leaf_i];
            let sib_hash = if pos.is_multiple_of(2) {
                level.get(pos + 1).copied().unwrap_or(level[pos])
            } else {
                level[pos - 1]
            };
            proofs[leaf_i].push(hex_of_32(&sib_hash));
            indices[leaf_i] = pos / 2;
        }
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut i = 0usize;
        while i < level.len() {
            let left = level[i];
            let right = level.get(i + 1).copied().unwrap_or(left);
            next.push(merkle_node_hash(&left, &right));
            i += 2;
        }
        level = next;
    }

    let root = level[0];
    let merkle_root_sha256 = hex_of_32(&root);
    let total_bytes: u64 = prepared.iter().map(|l| l.byte_len).sum();

    let mut leaves = Vec::with_capacity(leaf_count);
    for (idx, (leaf, proof)) in prepared.into_iter().zip(proofs).enumerate() {
        verify_merkle_inclusion_proof(idx, leaf_count, &leaf.leaf_hash, &proof, &root)?;
        leaves.push(ReleaseMerkleLeaf {
            leaf_index: idx,
            logical_name: leaf.logical_name,
            byte_len: leaf.byte_len,
            sha256: leaf.sha256,
            leaf_hash_sha256: hex_of_32(&leaf.leaf_hash),
            merkle_proof: proof,
        });
    }

    Ok(ReleaseMerkleSeal {
        format: RELEASE_MERKLE_SEAL_FORMAT.into(),
        version: RELEASE_MERKLE_SEAL_VERSION,
        pass: true,
        verified: true,
        hash_algorithm: "sha256".into(),
        leaf_domain_byte: MERKLE_LEAF_DOMAIN,
        node_domain_byte: MERKLE_NODE_DOMAIN,
        release_version,
        git_rev,
        leaf_count,
        tree_depth,
        total_bytes,
        merkle_root_sha256,
        leaves,
    })
}

/// Renders a deterministic, host-path-free Markdown summary for [`ReleaseMerkleSeal`].
pub fn render_release_merkle_seal_markdown(seal: &ReleaseMerkleSeal) -> String {
    let mut out = String::new();
    let badge = if seal.pass && seal.verified {
        "PASS"
    } else {
        "FAIL"
    };
    let _ = writeln!(
        out,
        "# Release Merkle Seal: v{} (`{}`) — {badge}\n",
        seal.release_version, seal.git_rev
    );
    let _ = writeln!(
        out,
        "- **Merkle Root (SHA-256):** `{}`",
        seal.merkle_root_sha256
    );
    let _ = writeln!(
        out,
        "- **Domain Separation:** leaf=`0x{:02x}`, node=`0x{:02x}` | **Leaves:** {} | **Depth:** {} | **Total Sealed Bytes:** {}\n",
        seal.leaf_domain_byte,
        seal.node_domain_byte,
        seal.leaf_count,
        seal.tree_depth,
        seal.total_bytes
    );
    out.push_str(
        "| # | Logical Artifact | Bytes | Content SHA-256 | Leaf Hash SHA-256 | Proof Siblings |\n",
    );
    out.push_str("|---:|---|---:|---|---|---:|\n");
    for l in &seal.leaves {
        let short_c = l.sha256.get(..12).unwrap_or(&l.sha256);
        let short_l = l.leaf_hash_sha256.get(..12).unwrap_or(&l.leaf_hash_sha256);
        let _ = writeln!(
            out,
            "| {} | `{}` | {} | `{}` | `{}` | {} |",
            l.leaf_index,
            l.logical_name,
            l.byte_len,
            short_c,
            short_l,
            l.merkle_proof.len()
        );
    }
    out
}

/// Pure-Rust fail-closed offline verifier for `release-merkle-seal.json` and
/// every sealed artifact byte payload.
pub fn verify_release_merkle_seal_bytes(
    seal_bytes: &[u8],
    artifacts: &[(&str, &[u8])],
) -> Result<ReleaseMerkleSealVerifyReport, String> {
    let val: Value =
        serde_json::from_slice(seal_bytes).map_err(|e| format!("parsing {SEAL_FILE}: {e}"))?;
    reject_forbidden_min_keys(&val, "release-merkle-seal")?;

    let seal: ReleaseMerkleSeal =
        serde_json::from_value(val).map_err(|e| format!("deserializing {SEAL_FILE}: {e}"))?;

    if seal.format != RELEASE_MERKLE_SEAL_FORMAT || seal.version != RELEASE_MERKLE_SEAL_VERSION {
        return Err(format!(
            "{SEAL_FILE} has format `{}` v{}, expected `{RELEASE_MERKLE_SEAL_FORMAT}` v{RELEASE_MERKLE_SEAL_VERSION}",
            seal.format, seal.version
        ));
    }
    if !seal.pass || !seal.verified {
        return Err(format!(
            "{SEAL_FILE} is not passing (pass={}, verified={})",
            seal.pass, seal.verified
        ));
    }
    if seal.hash_algorithm != "sha256"
        || seal.leaf_domain_byte != MERKLE_LEAF_DOMAIN
        || seal.node_domain_byte != MERKLE_NODE_DOMAIN
    {
        return Err(format!(
            "{SEAL_FILE} uses unsupported hash/domain parameters (alg={}, leaf={:#04x}, node={:#04x})",
            seal.hash_algorithm, seal.leaf_domain_byte, seal.node_domain_byte
        ));
    }
    validate_clean_token("release_version", &seal.release_version)?;
    validate_clean_token("git_rev", &seal.git_rev)?;

    if seal.leaves.is_empty() || seal.leaf_count != seal.leaves.len() {
        return Err(format!(
            "{SEAL_FILE} leaf_count ({}) does not match leaves.len() ({})",
            seal.leaf_count,
            seal.leaves.len()
        ));
    }
    let expected_depth = merkle_proof_depth(seal.leaf_count);
    if seal.tree_depth != expected_depth {
        return Err(format!(
            "{SEAL_FILE} tree_depth ({}) != expected ({expected_depth})",
            seal.tree_depth
        ));
    }
    let root = parse_hex32("merkle_root_sha256", &seal.merkle_root_sha256)?;

    // Build lookup map of supplied raw artifacts (rejecting duplicates).
    let mut supplied: BTreeMap<String, &[u8]> = BTreeMap::new();
    for (raw_name, bytes) in artifacts {
        let name = validate_logical_name(raw_name)?;
        if supplied.insert(name.clone(), *bytes).is_some() {
            return Err(format!(
                "duplicate supplied artifact `{name}` passed to verifier"
            ));
        }
    }
    if supplied.len() != seal.leaf_count {
        return Err(format!(
            "supplied artifact count ({}) does not match sealed leaf_count ({})",
            supplied.len(),
            seal.leaf_count
        ));
    }

    let mut prev_sort_key: Option<(String, String)> = None;
    let mut sum_bytes = 0u64;
    let mut recomputed_entries: Vec<(&str, &[u8])> = Vec::with_capacity(seal.leaf_count);

    for (expected_idx, leaf) in seal.leaves.iter().enumerate() {
        if leaf.leaf_index != expected_idx {
            return Err(format!(
                "leaf `{}` has leaf_index {}, expected {expected_idx}",
                leaf.logical_name, leaf.leaf_index
            ));
        }
        let name = validate_logical_name(&leaf.logical_name)?;
        let _ = parse_hex32(&format!("leaf[{expected_idx}].sha256"), &leaf.sha256)?;
        let expected_leaf_hash = parse_hex32(
            &format!("leaf[{expected_idx}].leaf_hash_sha256"),
            &leaf.leaf_hash_sha256,
        )?;
        let sort_key = (name.clone(), leaf.sha256.clone());
        if let Some(prev) = &prev_sort_key {
            if sort_key.0 == prev.0 {
                return Err(format!("duplicate leaf logical_name `{name}` in seal"));
            }
            if &sort_key < prev {
                return Err(format!(
                    "seal leaves are not canonically sorted: {:?} before {:?}",
                    prev, sort_key
                ));
            }
        }
        prev_sort_key = Some(sort_key);

        let raw = supplied.get(&name).copied().ok_or_else(|| {
            format!("sealed artifact `{name}` is missing from supplied artifacts")
        })?;
        if raw.len() as u64 != leaf.byte_len {
            return Err(format!(
                "artifact `{name}` byte length mismatch: actual {} != sealed {}",
                raw.len(),
                leaf.byte_len
            ));
        }
        let actual_sha = Digest::of_bytes(raw).hex();
        if actual_sha != leaf.sha256 {
            return Err(format!(
                "artifact `{name}` SHA-256 mismatch: actual {actual_sha} != sealed {}",
                leaf.sha256
            ));
        }
        let actual_leaf_hash = merkle_leaf_hash(&name, raw);
        if actual_leaf_hash != expected_leaf_hash {
            return Err(format!(
                "artifact `{name}` domain-separated leaf hash mismatch: actual {} != sealed {}",
                hex_of_32(&actual_leaf_hash),
                leaf.leaf_hash_sha256
            ));
        }
        verify_merkle_inclusion_proof(
            expected_idx,
            seal.leaf_count,
            &actual_leaf_hash,
            &leaf.merkle_proof,
            &root,
        )?;
        sum_bytes = sum_bytes
            .checked_add(leaf.byte_len)
            .ok_or_else(|| "total_bytes overflow".to_string())?;
        recomputed_entries.push((&leaf.logical_name, raw));
    }

    if sum_bytes != seal.total_bytes {
        return Err(format!(
            "{SEAL_FILE} total_bytes ({}) != sum of leaf bytes ({sum_bytes})",
            seal.total_bytes
        ));
    }

    // Independently rebuild the entire Merkle tree and verify exact equality.
    let rebuilt =
        build_release_merkle_seal(&seal.release_version, &seal.git_rev, &recomputed_entries)?;
    if rebuilt.merkle_root_sha256 != seal.merkle_root_sha256 || rebuilt.leaves != seal.leaves {
        return Err("rebuilt Merkle tree does not match sealed manifest".into());
    }

    Ok(ReleaseMerkleSealVerifyReport {
        format: RELEASE_MERKLE_SEAL_VERIFY_FORMAT.into(),
        version: RELEASE_MERKLE_SEAL_VERIFY_VERSION,
        pass: true,
        verified: true,
        all_proofs_verified: true,
        release_version: seal.release_version,
        git_rev: seal.git_rev,
        leaf_count: seal.leaf_count,
        tree_depth: seal.tree_depth,
        total_bytes: seal.total_bytes,
        merkle_root_sha256: seal.merkle_root_sha256,
        seal_sha256: Digest::of_bytes(seal_bytes).hex(),
    })
}

fn resolve_named_artifacts(
    store: &Store,
    names_raw: &str,
    artifacts: &[Artifact],
) -> Result<Vec<(String, PathBuf, Digest)>, String> {
    if artifacts.is_empty() {
        return Err("at least one artifact must be connected on `artifacts`".into());
    }
    let explicit_names = parse_names_list(names_raw);
    if !explicit_names.is_empty() && explicit_names.len() != artifacts.len() {
        return Err(format!(
            "`names` lists {} logical names but {} artifacts were connected",
            explicit_names.len(),
            artifacts.len()
        ));
    }

    let mut resolved = Vec::with_capacity(artifacts.len());
    for (idx, art) in artifacts.iter().enumerate() {
        let obj = art
            .object
            .object_ref()
            .ok_or_else(|| format!("`artifacts[{idx}]` is not in the store"))?;
        let path = resolve_artifact_file(&store.path(&obj))?;
        let name = if let Some(explicit) = explicit_names.get(idx) {
            validate_logical_name(explicit)?
        } else {
            let fname = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("`artifacts[{idx}]` has non-UTF-8 file name"))?;
            validate_logical_name(fname)?
        };
        resolved.push((name, path, obj.digest));
    }
    Ok(resolved)
}

/// Seals >= 1 release artifacts into a deterministic domain-separated SHA-256
/// binary Merkle tree (`release-merkle-seal.json` + `release-merkle-seal.md`).
#[node(
    id = "gaia.firmware.release-merkle-seal",
    inputs(store, release_version, git_rev, names, artifacts),
    outputs(report, summary)
)]
pub fn firmware_release_merkle_seal(
    store: &str,
    release_version: &str,
    git_rev: &str,
    names: &str,
    artifacts: FanIn<'_, Artifact>,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(MAKE_NAME))?;
    let fail = |msg: String| StepError::body(MAKE_NAME, msg);

    let arts: Vec<Artifact> = artifacts.iter().map(|a| (*a).clone()).collect();
    let mut resolved = resolve_named_artifacts(&store, names, &arts).map_err(fail)?;
    // Canonical sort prior to KeyBuilder hashing -> FanIn-order independent cache key.
    resolved.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    let mut key = KeyBuilder::new(MAKE_NAME, RECIPE_VERSION)
        .config("release_version", release_version.trim())
        .config("git_rev", git_rev.trim());
    for (idx, (name, _, digest)) in resolved.iter().enumerate() {
        key = key
            .config(&format!("leaf[{idx}].name"), name)
            .input(&format!("leaf[{idx}].bytes"), *digest);
    }

    let made = Step::new(&store, cx, MAKE_NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(SEAL_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let mut owned: Vec<(&str, Vec<u8>)> = Vec::with_capacity(resolved.len());
            for (name, path, _) in &resolved {
                let bytes = std::fs::read(path)
                    .map_err(|e| fail(format!("reading artifact `{name}`: {e}")))?;
                owned.push((name.as_str(), bytes));
            }
            let borrowed: Vec<(&str, &[u8])> =
                owned.iter().map(|(n, b)| (*n, b.as_slice())).collect();
            let seal =
                build_release_merkle_seal(release_version, git_rev, &borrowed).map_err(fail)?;
            let mut json_bytes = serde_json::to_vec_pretty(&seal)
                .map_err(|e| fail(format!("serializing {SEAL_FILE}: {e}")))?;
            json_bytes.push(b'\n');
            let md = render_release_merkle_seal_markdown(&seal);

            write_file_0644(&work.dir().join(SEAL_FILE), &json_bytes).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)?;
            Ok(())
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["summary"].into(),
        },
    ))
}

/// Offline fail-closed verifier for `gaia.release-merkle-seal` v1: recomputes
/// every leaf digest & Merkle inclusion proof path against `merkle_root_sha256`
/// and checks every artifact byte-for-byte.
#[node(
    id = "gaia.check.release-merkle-seal",
    inputs(store, seal, names, artifacts),
    outputs(report)
)]
pub fn check_release_merkle_seal(
    store: &str,
    seal: Artifact,
    names: &str,
    artifacts: FanIn<'_, Artifact>,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(CHECK_NAME))?;
    let fail = |msg: String| StepError::body(CHECK_NAME, msg);

    let seal_obj = seal
        .object
        .object_ref()
        .ok_or_else(|| fail("`seal` artifact is not in the store".into()))?;
    let arts: Vec<Artifact> = artifacts.iter().map(|a| (*a).clone()).collect();
    let mut resolved = resolve_named_artifacts(&store, names, &arts).map_err(fail)?;
    resolved.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));

    let mut key = KeyBuilder::new(CHECK_NAME, RECIPE_VERSION).input("seal", seal_obj.digest);
    for (idx, (name, _, digest)) in resolved.iter().enumerate() {
        key = key
            .config(&format!("leaf[{idx}].name"), name)
            .input(&format!("leaf[{idx}].bytes"), *digest);
    }

    let made = Step::new(&store, cx, CHECK_NAME, key.finish()).look_up_or_make(
        &[("report", Path::new(VERIFY_FILE))],
        |work| {
            let seal_path = resolve_artifact_file(&store.path(&seal_obj)).map_err(fail)?;
            let seal_bytes =
                std::fs::read(&seal_path).map_err(|e| fail(format!("reading seal: {e}")))?;
            let mut owned: Vec<(&str, Vec<u8>)> = Vec::with_capacity(resolved.len());
            for (name, path, _) in &resolved {
                let bytes = std::fs::read(path)
                    .map_err(|e| fail(format!("reading artifact `{name}`: {e}")))?;
                owned.push((name.as_str(), bytes));
            }
            let borrowed: Vec<(&str, &[u8])> =
                owned.iter().map(|(n, b)| (*n, b.as_slice())).collect();
            let report = verify_release_merkle_seal_bytes(&seal_bytes, &borrowed).map_err(fail)?;
            let mut out = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {VERIFY_FILE}: {e}")))?;
            out.push(b'\n');
            write_file_0644(&work.dir().join(VERIFY_FILE), &out).map_err(fail)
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
    fn builds_and_verifies_odd_and_even_merkle_trees_order_independently() {
        let items: Vec<(&str, &[u8])> = vec![
            ("release.html", b"<!DOCTYPE html><html></html>"),
            ("flash-image.bin", b"\xE9\x04\x02\x20factory-flash-payload"),
            (
                "fleet-manifest.json",
                br#"{"format":"gaia.mcu-fleet-manifest","version":1}"#,
            ),
            ("ota-delta.gspd", b"GSPD\x01\x00delta-patch-bytes"),
            ("nvs.bin", b"\xFE\xFF\xFF\xFFnvs-partition-bytes"),
            ("calib.dmca.bin", b"DMCA\x01\x00calib-blob-bytes"),
            ("partitions.bin", b"\xAA\x50partition-table-bytes"),
        ];
        let reversed: Vec<(&str, &[u8])> = items.iter().copied().rev().collect();

        let seal_a = build_release_merkle_seal("2.5.0", "deadbeef1234", &items).expect("seal a");
        let seal_b = build_release_merkle_seal("2.5.0", "deadbeef1234", &reversed).expect("seal b");

        let ja = serde_json::to_vec_pretty(&seal_a).expect("ja");
        let jb = serde_json::to_vec_pretty(&seal_b).expect("jb");
        assert_eq!(ja, jb, "Merkle seal must be FanIn-order independent");
        assert_eq!(
            render_release_merkle_seal_markdown(&seal_a),
            render_release_merkle_seal_markdown(&seal_b)
        );

        assert_eq!(seal_a.leaf_count, 7);
        assert_eq!(seal_a.tree_depth, 3); // ceil(log2(7)) = 3
        assert_eq!(seal_a.merkle_root_sha256.len(), 64);
        assert!(seal_a.pass && seal_a.verified);

        // Domain-separation sanity: leaf hash != node hash on identical 64-byte payload.
        let h_a = [0x11u8; 32];
        let h_b = [0x22u8; 32];
        let mut concat = Vec::with_capacity(64);
        concat.extend_from_slice(&h_a);
        concat.extend_from_slice(&h_b);
        assert_ne!(merkle_leaf_hash("a", &concat), merkle_node_hash(&h_a, &h_b));

        // Verify with reversed artifact list too.
        let ver = verify_release_merkle_seal_bytes(&ja, &reversed).expect("verify ok");
        assert!(ver.verified && ver.pass && ver.all_proofs_verified);
        assert_eq!(ver.merkle_root_sha256, seal_a.merkle_root_sha256);
        assert_eq!(ver.leaf_count, 7);

        // Single-leaf edge case (depth 0, root == leaf hash).
        let single = build_release_merkle_seal("2.5.0", "deadbeef1234", &[("only.bin", b"hello")])
            .expect("single");
        assert_eq!(single.leaf_count, 1);
        assert_eq!(single.tree_depth, 0);
        assert!(single.leaves[0].merkle_proof.is_empty());
        assert_eq!(single.merkle_root_sha256, single.leaves[0].leaf_hash_sha256);
        let sj = serde_json::to_vec_pretty(&single).expect("sj");
        verify_release_merkle_seal_bytes(&sj, &[("only.bin", b"hello")]).expect("verify single");
    }

    #[test]
    fn fails_closed_on_bit_flip_tampered_proof_missing_or_extra_leaf_and_min_key() {
        let items: Vec<(&str, &[u8])> = vec![
            ("calib.dmca.bin", b"DMCA-payload"),
            ("flash-image.bin", b"FLASH-payload"),
            ("nvs.bin", b"NVS-payload"),
        ];
        let seal = build_release_merkle_seal("1.0.0", "abcdef01", &items).expect("seal");
        let seal_json = serde_json::to_vec_pretty(&seal).expect("json");

        // 1. 1-bit flip in an artifact fails closed.
        let mut flipped = b"NVS-payload".to_vec();
        flipped[0] ^= 0x01;
        let err = verify_release_merkle_seal_bytes(
            &seal_json,
            &[
                ("calib.dmca.bin", b"DMCA-payload"),
                ("flash-image.bin", b"FLASH-payload"),
                ("nvs.bin", &flipped),
            ],
        )
        .expect_err("1-bit flip must fail");
        assert!(err.contains("SHA-256 mismatch"), "{err}");

        // 2. Tampered proof sibling fails closed.
        let mut bad_proof = seal.clone();
        bad_proof.leaves[0].merkle_proof[0] = "00".repeat(32);
        let err =
            verify_release_merkle_seal_bytes(&serde_json::to_vec(&bad_proof).expect("bp"), &items)
                .expect_err("tampered proof must fail");
        assert!(err.contains("proof root mismatch"), "{err}");

        // 3. Missing artifact fails closed.
        let err = verify_release_merkle_seal_bytes(&seal_json, &items[..2])
            .expect_err("missing leaf must fail");
        assert!(err.contains("does not match sealed leaf_count"), "{err}");

        // 4. Extra artifact fails closed.
        let mut extra = items.clone();
        extra.push(("rogue.bin", b"evil"));
        let err =
            verify_release_merkle_seal_bytes(&seal_json, &extra).expect_err("extra leaf must fail");
        assert!(err.contains("does not match sealed leaf_count"), "{err}");

        // 5. Forbidden `min` key inside seal JSON fails closed.
        let mut v_min: Value = serde_json::from_slice(&seal_json).expect("v");
        v_min["min_us"] = serde_json::json!(42);
        let err = verify_release_merkle_seal_bytes(&serde_json::to_vec(&v_min).expect("s"), &items)
            .expect_err("min key in seal must fail");
        assert!(err.contains("forbidden `min`"), "{err}");

        // 6. Forbidden `min` key inside a sealed JSON artifact fails closed.
        let err = build_release_merkle_seal(
            "1.0.0",
            "abcdef01",
            &[("bad.json", br#"{"min_frame_us": 500}"#)],
        )
        .expect_err("min key in JSON artifact must fail");
        assert!(err.contains("forbidden `min`"), "{err}");
    }
}
