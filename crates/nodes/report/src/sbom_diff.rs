//! `gaia.report.sbom-diff`: compares two `gaia.cargo-sbom` v1 artifacts
//! (`baseline` vs `current`), classifies every crate change (`added`,
//! `removed`, `upgraded`, `downgraded`, `source_changed`), enforces optional
//! supply-chain CI policy gates (`fail_on_new_git_deps`,
//! `fail_on_added_crates`), and emits both `sbom-diff.json`
//! (`gaia.cargo-sbom-diff` v1) and a PR-ready Markdown table `sbom-diff.md`.

use crate::sbom::{CargoSbom, PackageSourceKind, SBOM_FORMAT, SBOM_VERSION, SbomPackage};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "gaia.report.sbom-diff";
const RECIPE_VERSION: u32 = 1;
const DIFF_FILE: &str = "sbom-diff.json";
const SUMMARY_FILE: &str = "sbom-diff.md";

/// Schema identifier of [`CargoSbomDiff`].
pub const SBOM_DIFF_FORMAT: &str = "gaia.cargo-sbom-diff";
/// Schema version of [`CargoSbomDiff`].
pub const SBOM_DIFF_VERSION: u32 = 1;

/// Package identity entry for added or removed crates in [`CargoSbomDiff`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SbomPackageRef {
    pub name: String,
    pub version: String,
    pub source_kind: PackageSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

impl From<&SbomPackage> for SbomPackageRef {
    fn from(pkg: &SbomPackage) -> Self {
        Self {
            name: pkg.name.clone(),
            version: pkg.version.clone(),
            source_kind: pkg.source_kind,
            source: pkg.source.clone(),
            checksum: pkg.checksum.clone(),
        }
    }
}

/// Version or source transition for a crate present in both baseline and current SBOMs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SbomVersionChange {
    pub name: String,
    pub baseline_version: String,
    pub current_version: String,
    pub baseline_source_kind: PackageSourceKind,
    pub current_source_kind: PackageSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_checksum: Option<String>,
}

impl SbomVersionChange {
    fn from_pair(base: &SbomPackage, cur: &SbomPackage) -> Self {
        Self {
            name: cur.name.clone(),
            baseline_version: base.version.clone(),
            current_version: cur.version.clone(),
            baseline_source_kind: base.source_kind,
            current_source_kind: cur.source_kind,
            baseline_source: base.source.clone(),
            current_source: cur.source.clone(),
            baseline_checksum: base.checksum.clone(),
            current_checksum: cur.checksum.clone(),
        }
    }
}

/// Deterministic Cargo SBOM diff report (`sbom-diff.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CargoSbomDiff {
    pub format: String,
    pub version: u32,
    pub baseline_lockfile: String,
    pub current_lockfile: String,
    pub baseline_sha256: String,
    pub current_sha256: String,
    pub baseline_total: usize,
    pub current_total: usize,
    pub unchanged_count: usize,
    pub added: Vec<SbomPackageRef>,
    pub removed: Vec<SbomPackageRef>,
    pub upgraded: Vec<SbomVersionChange>,
    pub downgraded: Vec<SbomVersionChange>,
    pub source_changed: Vec<SbomVersionChange>,
}

fn cmp_prerelease(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(pa), Some(pb)) => {
                let ord = match (pa.parse::<u64>(), pb.parse::<u64>()) {
                    (Ok(na), Ok(nb)) => na.cmp(&nb),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => pa.cmp(pb),
                };
                if ord != Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

/// Compares two SemVer 2.0.0 strings (numeric core + prerelease precedence).
fn cmp_semver(a: &str, b: &str) -> Ordering {
    fn split_version(s: &str) -> (&str, Option<&str>) {
        let no_build = s.split('+').next().unwrap_or(s);
        match no_build.split_once('-') {
            Some((core, pre)) => (core, Some(pre)),
            None => (no_build, None),
        }
    }
    let (a_core, a_pre) = split_version(a);
    let (b_core, b_pre) = split_version(b);
    let parse_core = |c: &str| -> Option<Vec<u64>> {
        c.split('.').map(|part| part.parse::<u64>().ok()).collect()
    };
    let core_ord = match (parse_core(a_core), parse_core(b_core)) {
        (Some(va), Some(vb)) => va.cmp(&vb),
        _ => a_core.cmp(b_core),
    };
    if core_ord != Ordering::Equal {
        return core_ord;
    }
    match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(pa), Some(pb)) => cmp_prerelease(pa, pb),
    }
}

fn exact_match(a: &SbomPackage, b: &SbomPackage) -> bool {
    a.version == b.version
        && a.source_kind == b.source_kind
        && a.source == b.source
        && a.checksum == b.checksum
}

/// Computes a deterministic [`CargoSbomDiff`] comparing `baseline` to `current`.
pub fn diff_sboms(
    baseline: &CargoSbom,
    baseline_sha256: &str,
    current: &CargoSbom,
    current_sha256: &str,
) -> CargoSbomDiff {
    let mut base_by_name: BTreeMap<&str, Vec<&SbomPackage>> = BTreeMap::new();
    for pkg in &baseline.packages {
        base_by_name.entry(pkg.name.as_str()).or_default().push(pkg);
    }
    let mut cur_by_name: BTreeMap<&str, Vec<&SbomPackage>> = BTreeMap::new();
    for pkg in &current.packages {
        cur_by_name.entry(pkg.name.as_str()).or_default().push(pkg);
    }

    let mut all_names: BTreeSet<&str> = BTreeSet::new();
    all_names.extend(base_by_name.keys().copied());
    all_names.extend(cur_by_name.keys().copied());

    let mut unchanged_count = 0usize;
    let mut added = Vec::new();
    let mut removed = Vec::new();
    let mut upgraded = Vec::new();
    let mut downgraded = Vec::new();
    let mut source_changed = Vec::new();

    for name in all_names {
        let base_list = base_by_name.remove(name).unwrap_or_default();
        let cur_list = cur_by_name.remove(name).unwrap_or_default();

        let mut base_used = vec![false; base_list.len()];
        let mut cur_used = vec![false; cur_list.len()];

        // 1) Exact matches (unchanged).
        for (bi, bp) in base_list.iter().enumerate() {
            if let Some(ci) = cur_list
                .iter()
                .enumerate()
                .position(|(ci, cp)| !cur_used[ci] && exact_match(bp, cp))
            {
                base_used[bi] = true;
                cur_used[ci] = true;
                unchanged_count += 1;
            }
        }

        // 2) Same version, changed source/checksum.
        for (bi, bp) in base_list.iter().enumerate() {
            if base_used[bi] {
                continue;
            }
            if let Some(ci) = cur_list
                .iter()
                .enumerate()
                .position(|(ci, cp)| !cur_used[ci] && bp.version == cp.version)
            {
                base_used[bi] = true;
                cur_used[ci] = true;
                source_changed.push(SbomVersionChange::from_pair(bp, cur_list[ci]));
            }
        }

        let rem_base: Vec<&SbomPackage> = base_list
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (!base_used[i]).then_some(*p))
            .collect();
        let rem_cur: Vec<&SbomPackage> = cur_list
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (!cur_used[i]).then_some(*p))
            .collect();

        // 3) Single remaining baseline + current version -> upgrade or downgrade.
        if let ([bp], [cp]) = (rem_base.as_slice(), rem_cur.as_slice()) {
            let change = SbomVersionChange::from_pair(bp, cp);
            match cmp_semver(&bp.version, &cp.version) {
                Ordering::Less => upgraded.push(change),
                Ordering::Greater => downgraded.push(change),
                Ordering::Equal => source_changed.push(change),
            }
        } else {
            for bp in rem_base {
                removed.push(SbomPackageRef::from(bp));
            }
            for cp in rem_cur {
                added.push(SbomPackageRef::from(cp));
            }
        }
    }

    let sort_refs = |list: &mut Vec<SbomPackageRef>| {
        list.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.version.cmp(&b.version))
                .then_with(|| a.source_kind.cmp(&b.source_kind))
                .then_with(|| a.source.cmp(&b.source))
        });
    };
    let sort_changes = |list: &mut Vec<SbomVersionChange>| {
        list.sort_by(|a, b| {
            a.name
                .cmp(&b.name)
                .then_with(|| a.baseline_version.cmp(&b.baseline_version))
                .then_with(|| a.current_version.cmp(&b.current_version))
        });
    };
    sort_refs(&mut added);
    sort_refs(&mut removed);
    sort_changes(&mut upgraded);
    sort_changes(&mut downgraded);
    sort_changes(&mut source_changed);

    CargoSbomDiff {
        format: SBOM_DIFF_FORMAT.into(),
        version: SBOM_DIFF_VERSION,
        baseline_lockfile: baseline.lockfile.clone(),
        current_lockfile: current.lockfile.clone(),
        baseline_sha256: baseline_sha256.to_string(),
        current_sha256: current_sha256.to_string(),
        baseline_total: baseline.counts.total,
        current_total: current.counts.total,
        unchanged_count,
        added,
        removed,
        upgraded,
        downgraded,
        source_changed,
    }
}

/// Checks `diff` against optional CI supply-chain policy gates.
pub fn check_sbom_policy(
    diff: &CargoSbomDiff,
    fail_on_new_git_deps: bool,
    fail_on_added_crates: bool,
) -> Result<(), String> {
    let mut violations = Vec::new();
    if fail_on_added_crates && !diff.added.is_empty() {
        let list: Vec<String> = diff
            .added
            .iter()
            .map(|p| format!("{}@{} ({})", p.name, p.version, p.source_kind.as_str()))
            .collect();
        violations.push(format!(
            "{} added crate(s) forbidden by fail_on_added_crates: {}",
            diff.added.len(),
            list.join(", ")
        ));
    }
    if fail_on_new_git_deps {
        let mut new_git = Vec::new();
        for p in &diff.added {
            if p.source_kind == PackageSourceKind::Git {
                new_git.push(format!(
                    "{}@{} ({})",
                    p.name,
                    p.version,
                    p.source.as_deref().unwrap_or("git")
                ));
            }
        }
        for c in diff
            .upgraded
            .iter()
            .chain(&diff.downgraded)
            .chain(&diff.source_changed)
        {
            if c.current_source_kind == PackageSourceKind::Git
                && (c.baseline_source_kind != PackageSourceKind::Git
                    || c.baseline_source != c.current_source)
            {
                new_git.push(format!(
                    "{}@{} ({})",
                    c.name,
                    c.current_version,
                    c.current_source.as_deref().unwrap_or("git")
                ));
            }
        }
        if !new_git.is_empty() {
            violations.push(format!(
                "{} new/changed git dependency(ies) forbidden by fail_on_new_git_deps: {}",
                new_git.len(),
                new_git.join(", ")
            ));
        }
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(violations.join("; "))
    }
}

fn short_sha(hex: &str) -> &str {
    hex.get(..12).unwrap_or(hex)
}

/// Renders a [`CargoSbomDiff`] as a deterministic CI/PR-ready Markdown table.
pub fn render_sbom_diff_markdown(diff: &CargoSbomDiff) -> String {
    let mut out = String::new();
    out.push_str("# Cargo SBOM Diff\n\n");
    let _ = writeln!(
        out,
        "- Baseline: `{}` (`{}`, {} packages)",
        diff.baseline_lockfile,
        short_sha(&diff.baseline_sha256),
        diff.baseline_total
    );
    let _ = writeln!(
        out,
        "- Current: `{}` (`{}`, {} packages)",
        diff.current_lockfile,
        short_sha(&diff.current_sha256),
        diff.current_total
    );
    let _ = writeln!(
        out,
        "- Summary: {} added, {} removed, {} upgraded, {} downgraded, {} source-changed, {} unchanged\n",
        diff.added.len(),
        diff.removed.len(),
        diff.upgraded.len(),
        diff.downgraded.len(),
        diff.source_changed.len(),
        diff.unchanged_count
    );

    let has_rows = !(diff.added.is_empty()
        && diff.removed.is_empty()
        && diff.upgraded.is_empty()
        && diff.downgraded.is_empty()
        && diff.source_changed.is_empty());
    if !has_rows {
        out.push_str("_No package changes._\n");
        return out;
    }

    out.push_str("| Status | Package | Baseline | Current | Source |\n");
    out.push_str("|---|---|---|---|---|\n");
    for p in &diff.added {
        let _ = writeln!(
            out,
            "| added | {} | - | {} | {} |",
            p.name,
            p.version,
            p.source_kind.as_str()
        );
    }
    for p in &diff.removed {
        let _ = writeln!(
            out,
            "| removed | {} | {} | - | {} |",
            p.name,
            p.version,
            p.source_kind.as_str()
        );
    }
    for c in &diff.upgraded {
        let _ = writeln!(
            out,
            "| upgraded | {} | {} | {} | {} |",
            c.name,
            c.baseline_version,
            c.current_version,
            c.current_source_kind.as_str()
        );
    }
    for c in &diff.downgraded {
        let _ = writeln!(
            out,
            "| downgraded | {} | {} | {} | {} |",
            c.name,
            c.baseline_version,
            c.current_version,
            c.current_source_kind.as_str()
        );
    }
    for c in &diff.source_changed {
        let _ = writeln!(
            out,
            "| source-changed | {} | {} ({}) | {} ({}) | {} |",
            c.name,
            c.baseline_version,
            c.baseline_source_kind.as_str(),
            c.current_version,
            c.current_source_kind.as_str(),
            c.current_source_kind.as_str()
        );
    }
    out
}

fn read_sbom(
    store: &Store,
    artifact: &Artifact,
    label: &str,
) -> Result<(CargoSbom, gaia_store::ObjectRef), String> {
    let obj = artifact
        .object
        .object_ref()
        .ok_or_else(|| format!("`{label}` SBOM is not in the store"))?;
    let raw =
        std::fs::read(store.path(&obj)).map_err(|e| format!("reading `{label}` SBOM: {e}"))?;
    let parsed: CargoSbom =
        serde_json::from_slice(&raw).map_err(|e| format!("parsing `{label}` SBOM: {e}"))?;
    if parsed.format != SBOM_FORMAT || parsed.version != SBOM_VERSION {
        return Err(format!(
            "`{label}` has format `{}` version {}, expected `{SBOM_FORMAT}` version {SBOM_VERSION}",
            parsed.format, parsed.version
        ));
    }
    Ok((parsed, obj))
}

/// Compares `baseline` and `current` `gaia.cargo-sbom` v1 JSON artifacts,
/// enforces optional `fail_on_new_git_deps` and `fail_on_added_crates` CI
/// policy gates, and emits `diff` (`sbom-diff.json`) and `summary`
/// (`sbom-diff.md`).
#[node(
    id = "gaia.report.sbom-diff",
    inputs(store, baseline, current, fail_on_new_git_deps, fail_on_added_crates),
    outputs(diff, summary)
)]
pub fn report_sbom_diff(
    store: &str,
    baseline: Artifact,
    current: Artifact,
    fail_on_new_git_deps: bool,
    fail_on_added_crates: bool,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base_obj = baseline
        .object
        .object_ref()
        .ok_or_else(|| fail("`baseline` SBOM is not in the store".into()))?;
    let cur_obj = current
        .object
        .object_ref()
        .ok_or_else(|| fail("`current` SBOM is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("fail_on_new_git_deps", fail_on_new_git_deps.to_string())
        .config("fail_on_added_crates", fail_on_added_crates.to_string())
        .input("baseline", base_obj.digest)
        .input("current", cur_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("diff", Path::new(DIFF_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let (base_sbom, base_ref) = read_sbom(&store, &baseline, "baseline").map_err(fail)?;
            let (cur_sbom, cur_ref) = read_sbom(&store, &current, "current").map_err(fail)?;
            let diff = diff_sboms(
                &base_sbom,
                &base_ref.digest.hex(),
                &cur_sbom,
                &cur_ref.digest.hex(),
            );
            check_sbom_policy(&diff, fail_on_new_git_deps, fail_on_added_crates).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&diff)
                .map_err(|e| fail(format!("serializing SBOM diff: {e}")))?;
            std::fs::write(work.dir().join(DIFF_FILE), json)
                .map_err(|e| fail(format!("writing {DIFF_FILE}: {e}")))?;
            let md = render_sbom_diff_markdown(&diff);
            std::fs::write(work.dir().join(SUMMARY_FILE), md)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["diff"].into(),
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
    use crate::sbom::report_cargo_sbom;
    use gaia_step::{logs_dir, step_records};
    use gaia_types::Tree;

    const LOCK_V1: &str = r#"version = 4

[[package]]
name = "stay"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "bump"
version = "1.9.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "2222222222222222222222222222222222222222222222222222222222222222"

[[package]]
name = "drop-ver"
version = "2.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "3333333333333333333333333333333333333333333333333333333333333333"

[[package]]
name = "re-sourced"
version = "0.5.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "4444444444444444444444444444444444444444444444444444444444444444"

[[package]]
name = "gone"
version = "0.1.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "5555555555555555555555555555555555555555555555555555555555555555"
"#;

    const LOCK_V2: &str = r#"version = 4

[[package]]
name = "stay"
version = "1.0.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "1111111111111111111111111111111111111111111111111111111111111111"

[[package]]
name = "bump"
version = "1.10.0"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "6666666666666666666666666666666666666666666666666666666666666666"

[[package]]
name = "drop-ver"
version = "2.0.9"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "7777777777777777777777777777777777777777777777777777777777777777"

[[package]]
name = "re-sourced"
version = "0.5.0"
source = "git+https://example.com/org/re-sourced.git?rev=abcdef#abcdef"

[[package]]
name = "fresh-git"
version = "0.3.0"
source = "git+https://example.com/org/fresh.git?rev=123456#123456"
"#;

    fn make_sbom(store: &Store, sp: &str, lock: &str) -> Artifact {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("Cargo.lock"), lock).expect("write lock");
        let tree = Tree {
            object: store.put_tree(dir.path()).expect("put tree").into(),
            entries: Vec::new(),
        };
        report_cargo_sbom(sp, tree, "", &Ctx::new())
            .expect("cargo sbom")
            .0
    }

    #[test]
    fn diffs_sboms_semver_accurately_caches_reproduces_and_enforces_policies() {
        let work = tempfile::tempdir().expect("tempdir");
        let store_a_path = work.path().join("a/store");
        let store_b_path = work.path().join("b/store");
        let store_a = Store::open(&store_a_path).expect("store a");
        let store_b = Store::open(&store_b_path).expect("store b");
        let sa = store_a_path.display().to_string();
        let sb = store_b_path.display().to_string();

        let base_a = make_sbom(&store_a, &sa, LOCK_V1);
        let cur_a = make_sbom(&store_a, &sa, LOCK_V2);
        let base_b = make_sbom(&store_b, &sb, LOCK_V1);
        let cur_b = make_sbom(&store_b, &sb, LOCK_V2);

        let (diff_a1, md_a1) = report_sbom_diff(
            &sa,
            base_a.clone(),
            cur_a.clone(),
            false,
            false,
            &Ctx::new(),
        )
        .expect("diff a1");
        let (diff_a2, md_a2) = report_sbom_diff(
            &sa,
            base_a.clone(),
            cur_a.clone(),
            false,
            false,
            &Ctx::new(),
        )
        .expect("diff a2");
        assert_eq!(diff_a1.object, diff_a2.object);
        assert_eq!(md_a1.object, md_a2.object);

        let (diff_b, md_b) =
            report_sbom_diff(&sb, base_b, cur_b, false, false, &Ctx::new()).expect("diff b");
        assert_eq!(diff_a1.object, diff_b.object);
        assert_eq!(md_a1.object, md_b.object);

        let parsed: CargoSbomDiff = serde_json::from_slice(
            &std::fs::read(diff_a1.object.path_in(&store_a).expect("in store")).expect("read"),
        )
        .expect("json");
        assert_eq!(parsed.format, SBOM_DIFF_FORMAT);
        assert_eq!(parsed.version, SBOM_DIFF_VERSION);
        assert_eq!(parsed.unchanged_count, 1);
        assert_eq!(parsed.added.len(), 1);
        assert_eq!(parsed.added[0].name, "fresh-git");
        assert_eq!(parsed.removed.len(), 1);
        assert_eq!(parsed.removed[0].name, "gone");
        // SemVer: 1.9.0 -> 1.10.0 is upgraded (not lexicographically downgraded).
        assert_eq!(parsed.upgraded.len(), 1);
        assert_eq!(parsed.upgraded[0].name, "bump");
        assert_eq!(parsed.upgraded[0].baseline_version, "1.9.0");
        assert_eq!(parsed.upgraded[0].current_version, "1.10.0");
        assert_eq!(parsed.downgraded.len(), 1);
        assert_eq!(parsed.downgraded[0].name, "drop-ver");
        assert_eq!(parsed.source_changed.len(), 1);
        assert_eq!(parsed.source_changed[0].name, "re-sourced");

        let md = std::fs::read_to_string(md_a1.object.path_in(&store_a).expect("in store"))
            .expect("read md");
        assert!(md.contains("# Cargo SBOM Diff"), "{md}");
        assert!(
            md.contains(
                "1 added, 1 removed, 1 upgraded, 1 downgraded, 1 source-changed, 1 unchanged"
            ),
            "{md}"
        );
        assert!(
            md.contains("| upgraded | bump | 1.9.0 | 1.10.0 | registry |"),
            "{md}"
        );
        assert!(
            md.contains("| added | fresh-git | - | 0.3.0 | git |"),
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

        // Policy gates: both fail_on_new_git_deps and fail_on_added_crates fire cleanly.
        let err = report_sbom_diff(&sa, base_a.clone(), cur_a, true, true, &Ctx::new())
            .expect_err("policy gates must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("fail_on_added_crates") && msg.contains("fresh-git@0.3.0"),
            "{msg}"
        );
        assert!(
            msg.contains("fail_on_new_git_deps")
                && msg.contains("fresh-git@0.3.0")
                && msg.contains("re-sourced@0.5.0"),
            "{msg}"
        );

        // Identical SBOMs pass even with strict policy gates enabled.
        let (_, empty_md) = report_sbom_diff(&sa, base_a.clone(), base_a, true, true, &Ctx::new())
            .expect("identical SBOMs pass strict gates");
        let empty_text =
            std::fs::read_to_string(empty_md.object.path_in(&store_a).expect("in store"))
                .expect("read");
        assert!(empty_text.contains("_No package changes._"), "{empty_text}");
    }
}
