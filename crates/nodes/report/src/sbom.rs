//! `gaia.report.cargo-sbom`: pure-Rust, zero-external-tool deterministic Cargo
//! SBOM generator for Rust workspace and MCU firmware builds.
//!
//! Reads a `Cargo.lock` (format v3 or v4) from a source `Tree`, extracts every
//! `[[package]]` entry (`name`, `version`, `source`, `checksum`,
//! `dependencies`), sorts all packages and dependency lists deterministically,
//! masks any embedded URL credentials/secrets, and emits both `sbom.json`
//! (`gaia.cargo-sbom` v1) and a human-readable Markdown summary `sbom.md` with
//! zero host paths and zero timestamps.

use crate::masking::mask_url;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

const NAME: &str = "gaia.report.cargo-sbom";
const RECIPE_VERSION: u32 = 1;
const SBOM_FILE: &str = "sbom.json";
const SUMMARY_FILE: &str = "sbom.md";

/// Schema identifier of [`CargoSbom`].
pub const SBOM_FORMAT: &str = "gaia.cargo-sbom";
/// Schema version of [`CargoSbom`].
pub const SBOM_VERSION: u32 = 1;

/// Origin category of a locked Cargo package.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PackageSourceKind {
    Registry,
    Git,
    WorkspacePath,
}

impl PackageSourceKind {
    /// Kebab-case label matching JSON serialization and Markdown output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Registry => "registry",
            Self::Git => "git",
            Self::WorkspacePath => "workspace-path",
        }
    }
}

/// Package counts grouped by source origin.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SbomCounts {
    pub total: usize,
    pub registry: usize,
    pub git: usize,
    pub workspace_path: usize,
}

/// One locked package extracted from `Cargo.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SbomPackage {
    pub name: String,
    pub version: String,
    pub source_kind: PackageSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// Deterministic Cargo SBOM report (`sbom.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CargoSbom {
    pub format: String,
    pub version: u32,
    pub lockfile: String,
    pub lockfile_version: u32,
    pub lockfile_sha256: String,
    pub counts: SbomCounts,
    pub packages: Vec<SbomPackage>,
}

fn classify_and_mask_source(raw: Option<String>) -> (PackageSourceKind, Option<String>) {
    let Some(s) = raw else {
        return (PackageSourceKind::WorkspacePath, None);
    };
    for (prefix, kind) in [
        ("registry+", PackageSourceKind::Registry),
        ("sparse+", PackageSourceKind::Registry),
        ("git+", PackageSourceKind::Git),
    ] {
        if let Some(url) = s.strip_prefix(prefix) {
            return (kind, Some(format!("{prefix}{}", mask_url(url))));
        }
    }
    (PackageSourceKind::WorkspacePath, Some(mask_url(&s)))
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quotes {
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn parse_toml_string(raw: &str, line_no: usize) -> Result<String, String> {
    let trimmed = raw.trim();
    let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(format!(
            "Cargo.lock line {line_no}: expected quoted string, got `{trimmed}`"
        ));
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => {
                    return Err(format!(
                        "Cargo.lock line {line_no}: trailing backslash in string"
                    ));
                }
            }
        } else {
            out.push(ch);
        }
    }
    Ok(out)
}

fn collect_array_strings(
    segment: &str,
    out: &mut Vec<String>,
    line_no: usize,
) -> Result<bool, String> {
    let mut rest = segment.trim();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            return Ok(false);
        }
        if let Some(after) = rest.strip_prefix(']') {
            if !after.trim().is_empty() {
                return Err(format!(
                    "Cargo.lock line {line_no}: unexpected trailing text after `]`: `{}`",
                    after.trim()
                ));
            }
            return Ok(true);
        }
        if let Some(after) = rest.strip_prefix(',') {
            rest = after;
            continue;
        }
        if !rest.starts_with('"') {
            return Err(format!(
                "Cargo.lock line {line_no}: expected string item in dependencies array, got `{rest}`"
            ));
        }
        let mut end = None;
        let mut escaped = false;
        for (idx, ch) in rest.char_indices().skip(1) {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                end = Some(idx);
                break;
            }
        }
        let Some(end_idx) = end else {
            return Err(format!(
                "Cargo.lock line {line_no}: unterminated string in dependencies array"
            ));
        };
        let item = parse_toml_string(&rest[..=end_idx], line_no)?;
        out.push(item);
        rest = &rest[end_idx + 1..];
    }
}

#[derive(Default)]
struct RawPackage {
    name: Option<String>,
    version: Option<String>,
    source: Option<String>,
    checksum: Option<String>,
    dependencies: Vec<String>,
}

fn finish_package(raw: RawPackage, idx: usize) -> Result<SbomPackage, String> {
    let name = raw
        .name
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Cargo.lock package[{idx}] is missing `name`"))?;
    let version = raw
        .version
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("Cargo.lock package `{name}` is missing `version`"))?;
    let (source_kind, source) = classify_and_mask_source(raw.source);
    let mut dependencies = raw.dependencies;
    dependencies.sort();
    dependencies.dedup();
    Ok(SbomPackage {
        name,
        version,
        source_kind,
        source,
        checksum: raw.checksum,
        dependencies,
    })
}

/// Parses a `Cargo.lock` (v3 or v4) into a deterministic [`CargoSbom`].
pub fn parse_cargo_lock(
    text: &str,
    lockfile: &str,
    lockfile_sha256: &str,
) -> Result<CargoSbom, String> {
    let mut lockfile_version: Option<u32> = None;
    let mut in_package = false;
    let mut in_deps = false;
    let mut current: Option<RawPackage> = None;
    let mut packages: Vec<SbomPackage> = Vec::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let clean = strip_comment(raw_line).trim();
        if clean.is_empty() {
            continue;
        }
        if in_deps {
            let pkg = current.as_mut().ok_or_else(|| {
                format!("Cargo.lock line {line_no}: dependencies outside [[package]]")
            })?;
            if collect_array_strings(clean, &mut pkg.dependencies, line_no)? {
                in_deps = false;
            }
            continue;
        }
        if clean == "[[package]]" {
            if let Some(prev) = current.take() {
                packages.push(finish_package(prev, packages.len())?);
            }
            current = Some(RawPackage::default());
            in_package = true;
            continue;
        }
        if clean.starts_with('[') && clean.ends_with(']') {
            if let Some(prev) = current.take() {
                packages.push(finish_package(prev, packages.len())?);
            }
            in_package = false;
            continue;
        }
        let Some((lhs, rhs)) = clean.split_once('=') else {
            return Err(format!(
                "Cargo.lock line {line_no}: expected `key = value`, got `{clean}`"
            ));
        };
        let key = lhs.trim();
        let val = rhs.trim();

        if !in_package {
            if key == "version" && current.is_none() && packages.is_empty() {
                let ver: u32 = val.parse().map_err(|_| {
                    format!("Cargo.lock line {line_no}: invalid `version` value `{val}`")
                })?;
                lockfile_version = Some(ver);
            }
            continue;
        }

        let pkg = current.as_mut().expect("in_package implies current");
        match key {
            "name" => pkg.name = Some(parse_toml_string(val, line_no)?),
            "version" => pkg.version = Some(parse_toml_string(val, line_no)?),
            "source" => pkg.source = Some(parse_toml_string(val, line_no)?),
            "checksum" => pkg.checksum = Some(parse_toml_string(val, line_no)?),
            "dependencies" => {
                let Some(rest) = val.strip_prefix('[') else {
                    return Err(format!(
                        "Cargo.lock line {line_no}: expected `[` for dependencies, got `{val}`"
                    ));
                };
                if !collect_array_strings(rest, &mut pkg.dependencies, line_no)? {
                    in_deps = true;
                }
            }
            _ => {}
        }
    }

    if in_deps {
        return Err("Cargo.lock ended inside an unterminated `dependencies = [` array".into());
    }
    if let Some(last) = current.take() {
        packages.push(finish_package(last, packages.len())?);
    }

    let lockfile_version = lockfile_version.ok_or_else(|| {
        "Cargo.lock is missing top-level `version = 3` or `version = 4`".to_string()
    })?;
    if !matches!(lockfile_version, 3 | 4) {
        return Err(format!(
            "unsupported Cargo.lock version {lockfile_version} (expected 3 or 4)"
        ));
    }
    if packages.is_empty() {
        return Err("Cargo.lock contains no [[package]] entries".into());
    }

    packages.sort_by(|a, b| {
        a.name
            .cmp(&b.name)
            .then_with(|| a.version.cmp(&b.version))
            .then_with(|| a.source_kind.cmp(&b.source_kind))
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.checksum.cmp(&b.checksum))
    });

    let mut counts = SbomCounts {
        total: packages.len(),
        ..SbomCounts::default()
    };
    for pkg in &packages {
        match pkg.source_kind {
            PackageSourceKind::Registry => counts.registry += 1,
            PackageSourceKind::Git => counts.git += 1,
            PackageSourceKind::WorkspacePath => counts.workspace_path += 1,
        }
    }

    Ok(CargoSbom {
        format: SBOM_FORMAT.into(),
        version: SBOM_VERSION,
        lockfile: lockfile.to_string(),
        lockfile_version,
        lockfile_sha256: lockfile_sha256.to_string(),
        counts,
        packages,
    })
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

/// Renders a [`CargoSbom`] as a deterministic Markdown summary table.
pub fn render_sbom_markdown(sbom: &CargoSbom) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Cargo SBOM: `{}`\n", sbom.lockfile);
    let _ = writeln!(
        out,
        "- Lockfile: v{} (`{}`)",
        sbom.lockfile_version,
        short_sha(&sbom.lockfile_sha256)
    );
    let _ = writeln!(
        out,
        "- Packages: {} total ({} registry, {} git, {} workspace-path)\n",
        sbom.counts.total, sbom.counts.registry, sbom.counts.git, sbom.counts.workspace_path
    );
    out.push_str("| Package | Version | Source | Checksum | Deps |\n");
    out.push_str("|---|---|---|---|---:|\n");
    for pkg in &sbom.packages {
        let chk = pkg
            .checksum
            .as_deref()
            .map(|c| format!("`{}`", short_sha(c)))
            .unwrap_or_else(|| "-".into());
        let _ = writeln!(
            out,
            "| {} | {} | {} | {} | {} |",
            pkg.name,
            pkg.version,
            pkg.source_kind.as_str(),
            chk,
            pkg.dependencies.len(),
        );
    }
    out
}

fn resolve_lockfile(lockfile: &str) -> Result<(String, PathBuf), String> {
    let raw = lockfile.trim();
    let rel = if raw.is_empty() { "Cargo.lock" } else { raw };
    let path = Path::new(rel);
    let plain = !rel.is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if !plain {
        return Err(format!(
            "`lockfile` `{rel}` must be a plain relative path inside the tree"
        ));
    }
    let normalized = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    Ok((normalized, path.to_path_buf()))
}

/// Parses a `Cargo.lock` (v3 or v4) from `tree` and emits a deterministic
/// `sbom` (`sbom.json`, format `gaia.cargo-sbom` v1) and `summary` (`sbom.md`).
#[node(
    id = "gaia.report.cargo-sbom",
    inputs(store, tree, lockfile),
    outputs(sbom, summary)
)]
pub fn report_cargo_sbom(
    store: &str,
    tree: Tree,
    lockfile: &str,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let tree_obj = tree
        .object
        .object_ref()
        .ok_or_else(|| fail("`tree` is not in the store".into()))?;
    let (rel_name, rel_path) = resolve_lockfile(lockfile).map_err(fail)?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("lockfile", &rel_name)
        .input("tree", tree_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("sbom", Path::new(SBOM_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let full = store.path(&tree_obj).join(&rel_path);
            if !full.is_file() {
                return Err(fail(format!(
                    "`{rel_name}` is not a file in the input tree"
                )));
            }
            let text = std::fs::read_to_string(&full)
                .map_err(|e| fail(format!("reading `{rel_name}`: {e}")))?;
            let sha = file_digest(&full)
                .map_err(|e| fail(format!("digesting `{rel_name}`: {e}")))?
                .hex();
            let sbom = parse_cargo_lock(&text, &rel_name, &sha).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&sbom)
                .map_err(|e| fail(format!("serializing SBOM: {e}")))?;
            std::fs::write(work.dir().join(SBOM_FILE), json)
                .map_err(|e| fail(format!("writing {SBOM_FILE}: {e}")))?;
            let md = render_sbom_markdown(&sbom);
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("sbom"),
            object: made.outputs["sbom"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gaia_step::{logs_dir, step_records};

    const SAMPLE_LOCK_V3: &str = r#"# This file is automatically @generated by Cargo.
version = 3

[[package]]
name = "zeta"
version = "0.2.0"
dependencies = [
 "alpha",
 "git-dep",
]

[[package]]
name = "alpha"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"

[[package]]
name = "git-dep"
version = "0.5.0"
source = "git+https://user:secretpass@example.com/org/repo.git?token=topsecret#deadbeef"
dependencies = ["alpha"]
"#;

    #[test]
    fn parses_lockfile_sorts_masks_secrets_and_reproduces_across_stores() {
        let work = tempfile::tempdir().expect("tempdir");
        let src = work.path().join("src");
        std::fs::create_dir_all(&src).expect("mkdir");
        std::fs::write(src.join("Cargo.lock"), SAMPLE_LOCK_V3).expect("write lock");

        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let tree_a = Tree {
            object: store_a.put_tree(&src).expect("put tree a").into(),
            entries: Vec::new(),
        };
        let tree_b = Tree {
            object: store_b.put_tree(&src).expect("put tree b").into(),
            entries: Vec::new(),
        };

        let (sbom_a1, md_a1) = report_cargo_sbom(&sa, tree_a.clone(), "", &Ctx::new()).expect("a1");
        let (sbom_a2, md_a2) =
            report_cargo_sbom(&sa, tree_a, "Cargo.lock", &Ctx::new()).expect("a2");
        assert_eq!(sbom_a1.object, sbom_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (sbom_b, md_b) = report_cargo_sbom(&sb, tree_b, "", &Ctx::new()).expect("b");
        assert_eq!(sbom_a1.object, sbom_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: CargoSbom = serde_json::from_slice(
            &std::fs::read(sbom_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, SBOM_FORMAT);
        assert_eq!(parsed.version, SBOM_VERSION);
        assert_eq!(parsed.lockfile, "Cargo.lock");
        assert_eq!(parsed.lockfile_version, 3);
        assert_eq!(parsed.counts.total, 3);
        assert_eq!(parsed.counts.registry, 1);
        assert_eq!(parsed.counts.git, 1);
        assert_eq!(parsed.counts.workspace_path, 1);

        let names: Vec<&str> = parsed.packages.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "git-dep", "zeta"]);
        assert_eq!(parsed.packages[0].source_kind, PackageSourceKind::Registry);
        assert_eq!(parsed.packages[1].source_kind, PackageSourceKind::Git);
        assert_eq!(
            parsed.packages[2].source_kind,
            PackageSourceKind::WorkspacePath
        );
        let git_src = parsed.packages[1].source.as_deref().expect("git source");
        assert!(
            !git_src.contains("secretpass") && !git_src.contains("topsecret"),
            "secrets must be masked in SBOM source: {git_src}"
        );

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Cargo SBOM: `Cargo.lock`"), "{md}");
        assert!(
            md.contains("3 total (1 registry, 1 git, 1 workspace-path)"),
            "{md}"
        );
        assert!(
            md.contains("| alpha | 1.0.0 | registry | `aaaaaaaaaaaa` | 0 |"),
            "{md}"
        );
        assert!(
            !md.contains(&work.path().display().to_string()),
            "no host paths in markdown"
        );

        let records = step_records(&logs_dir(&store_a));
        let made: Vec<bool> = records
            .iter()
            .filter(|r| r.step == NAME)
            .map(|r| r.made)
            .collect();
        assert_eq!(made, [true, false]);
    }

    #[test]
    fn refuses_bad_version_empty_lock_and_traversal_path() {
        assert!(
            parse_cargo_lock(
                "version = 2\n[[package]]\nname=\"a\"\nversion=\"1\"\n",
                "Cargo.lock",
                "0"
            )
            .is_err()
        );
        assert!(parse_cargo_lock("version = 4\n", "Cargo.lock", "0").is_err());
        assert!(resolve_lockfile("../Cargo.lock").is_err());
        assert!(resolve_lockfile("/etc/passwd").is_err());
    }
}
