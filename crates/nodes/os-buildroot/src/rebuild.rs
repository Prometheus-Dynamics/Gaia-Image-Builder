//! Why a Buildroot step builds from nothing.
//!
//! A Buildroot step's output is a store result under its key: any change to
//! what the key holds is a new key, and the make starts in an empty output
//! directory. That is correct, and on a twenty-minute build it should never
//! go unexplained. So every Buildroot step that builds (a miss, not a
//! look-up) says why before its make, in its log and in the run's summary
//! (the `clean-build` detail), by comparing what it is made from with a
//! record of the last build of the same output in the same store:
//!
//! - `config changed`: a config option's value (`BR2_X "a" -> "b"`), a
//!   fragment's text, or for the host tools the host packages built;
//! - `toolchain changed`: the host tools a build starts from, the toolchain
//!   defaults, or the make program;
//! - `source changed`: the Buildroot source, Gaia's patches, an input tree,
//!   an override or an external;
//! - `cache missing`: no earlier build of the output is recorded, or the
//!   one recorded has this very key and the store no longer has its
//!   outputs (removed by `gaia clean`, or never finished);
//! - `forced`: a dev build that keeps its output directory emptied it, for
//!   the reason it gives.
//!
//! The record (`buildroot-builds/` in the store) is written after every
//! step that ends with its outputs, made or looked up, so the next build
//! compares with the build last used. It holds no path of the store and is
//! in no key.

use crate::ConfigFragment;
use gaia_step::{Digest, Work};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The step detail the reasons are recorded under.
pub const DETAIL: &str = "clean-build";
/// The store's directory of records, one per output.
pub(crate) const DIR: &str = "buildroot-builds";
const UNSET: &str = "unset";

/// The value each symbol ends at, after `fragments` in order.
pub fn settings(fragments: &[ConfigFragment]) -> Result<BTreeMap<String, String>, String> {
    let mut values = BTreeMap::new();
    for fragment in fragments {
        for (number, line) in fragment.text.lines().enumerate() {
            let line = line.trim();
            let parsed = if let Some(rest) = line.strip_prefix("# ") {
                rest.strip_suffix(" is not set").map(|name| (name, UNSET))
            } else if line.is_empty() || line.starts_with('#') {
                None
            } else {
                line.split_once('=')
            };
            let Some((name, value)) = parsed else {
                continue;
            };
            let valid = name.starts_with("BR2_")
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
            if !valid {
                return Err(format!(
                    "fragment {:?}, line {}: {name:?} is not a BR2_ symbol",
                    fragment.name,
                    number + 1
                ));
            }
            values.insert(name.to_string(), value.to_string());
        }
    }
    Ok(values)
}

/// The config options that differ between `previous` and `current`, one
/// line each, sorted by option. Empty when no option changed.
///
/// With no previous fragments there is no earlier build, and the one reason
/// is that. When the options are the same but a fragment's text changed,
/// the reason names that fragment: its key changed, so the build is still
/// clean.
pub fn reasons(
    previous: &[ConfigFragment],
    current: &[ConfigFragment],
) -> Result<Vec<String>, String> {
    if previous.is_empty() {
        return Ok(vec!["no earlier build of this output".into()]);
    }
    option_changes(previous, current)
}

fn option_changes(
    previous: &[ConfigFragment],
    current: &[ConfigFragment],
) -> Result<Vec<String>, String> {
    let before = settings(previous)?;
    let after = settings(current)?;
    let symbols: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut lines = Vec::new();
    for symbol in symbols {
        let old = before.get(symbol).map_or(UNSET, String::as_str);
        let new = after.get(symbol).map_or(UNSET, String::as_str);
        if old != new {
            lines.push(format!("{symbol} {old} -> {new}"));
        }
    }
    if lines.is_empty() {
        lines = fragment_changes(previous, current);
    }
    Ok(lines)
}

/// The fragments whose text changed, by name, when no option value did.
fn fragment_changes(previous: &[ConfigFragment], current: &[ConfigFragment]) -> Vec<String> {
    let text_of = |fragments: &[ConfigFragment]| {
        fragments
            .iter()
            .map(|fragment| (fragment.name.clone(), fragment.text.clone()))
            .collect::<BTreeMap<_, _>>()
    };
    let (before, after) = (text_of(previous), text_of(current));
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    let mut lines = Vec::new();
    for name in names {
        match (before.get(name), after.get(name)) {
            (Some(old), Some(new)) if old != new => {
                lines.push(format!("fragment {name} changed, no option value changed"));
            }
            (None, Some(_)) => lines.push(format!("fragment {name} added")),
            (Some(_), None) => lines.push(format!("fragment {name} removed")),
            _ => {}
        }
    }
    lines
}

/// What a build of one output was made from: the parts its key has that a
/// person changes, by kind. Values are as the key has them (a digest's hex,
/// a text).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Built {
    /// The step's key, hex.
    pub key: String,
    /// The config fragments, as written.
    #[serde(default)]
    pub fragments: Vec<ConfigFragment>,
    /// Other config the key holds, by name (the host tools' packages).
    #[serde(default)]
    pub config: BTreeMap<String, String>,
    /// What the build compiles with, by name.
    #[serde(default)]
    pub toolchain: BTreeMap<String, String>,
    /// What the build is made from, by name.
    #[serde(default)]
    pub sources: BTreeMap<String, String>,
}

/// The record of `output`'s last build by `step` in the store at `root`.
/// An output with no name (a step outside a plan) is named by its
/// fragments' and inputs' names.
pub fn record_path(root: &Path, step: &str, output: &str, built: &Built) -> PathBuf {
    let name = if output.is_empty() {
        let fragments: Vec<&str> = built.fragments.iter().map(|f| f.name.as_str()).collect();
        let inputs: Vec<&str> = built.sources.keys().map(String::as_str).collect();
        format!("{step}\n{}\n{}", fragments.join(" "), inputs.join(" "))
    } else {
        format!("{step}\n{output}")
    };
    root.join(DIR)
        .join(format!("{}.json", Digest::of_bytes(name.as_bytes()).hex()))
}

/// The record at `path`, if there is one that reads.
pub fn read(path: &Path) -> Option<Built> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

/// Writes `built` at `path`, whole or not at all.
pub fn write(path: &Path, built: &Built) -> io::Result<()> {
    static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let count = WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = parent.join(format!(".record.{}.{count}", std::process::id()));
    let text = serde_json::to_vec_pretty(built).map_err(io::Error::other)?;
    fs::write(&temp, text)?;
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// A value short enough for one line: a long or multi-line one by its
/// digest's first twelve digits.
fn shown(value: Option<&String>) -> String {
    match value {
        None => "none".into(),
        Some(v) if v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => v[..12].into(),
        Some(v) if v.len() > 40 || v.contains('\n') => {
            Digest::of_bytes(v.as_bytes()).hex()[..12].to_string()
        }
        Some(v) if v.is_empty() => "empty".into(),
        Some(v) => v.clone(),
    }
}

/// `kind changed: name old -> new` for each entry that differs.
fn map_changes(
    kind: &str,
    before: &BTreeMap<String, String>,
    after: &BTreeMap<String, String>,
) -> Vec<String> {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    names
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .map(|name| {
            format!(
                "{kind} changed: {name} {} -> {}",
                shown(before.get(name)),
                shown(after.get(name))
            )
        })
        .collect()
}

/// The host packages added and removed, from two `goals` lists.
fn goal_changes(before: &str, after: &str) -> Vec<String> {
    let old: BTreeSet<&str> = before.split_whitespace().collect();
    let new: BTreeSet<&str> = after.split_whitespace().collect();
    let added: Vec<&str> = new.difference(&old).copied().collect();
    let removed: Vec<&str> = old.difference(&new).copied().collect();
    let mut lines = Vec::new();
    if !added.is_empty() {
        lines.push(format!(
            "config changed: host packages added: {}",
            added.join(" ")
        ));
    }
    if !removed.is_empty() {
        lines.push(format!(
            "config changed: host packages removed: {}",
            removed.join(" ")
        ));
    }
    lines
}

/// Why a build of `current` starts from nothing, given the last build of
/// the same output (`previous`). Never empty.
pub fn explain(previous: Option<&Built>, current: &Built) -> Vec<String> {
    let Some(previous) = previous else {
        return vec!["cache missing: no earlier build of this output in this store".into()];
    };
    if previous.key == current.key {
        return vec![
            "cache missing: the store had this build, with this key, and no longer has its \
             outputs (removed by gaia clean, or never finished)"
                .into(),
        ];
    }
    let mut lines = Vec::new();
    if previous.fragments != current.fragments {
        let changes = option_changes(&previous.fragments, &current.fragments)
            .unwrap_or_else(|_| fragment_changes(&previous.fragments, &current.fragments));
        lines.extend(
            changes
                .into_iter()
                .map(|line| format!("config changed: {line}")),
        );
    }
    let mut config_before = previous.config.clone();
    let mut config_after = current.config.clone();
    if let (Some(old), Some(new)) = (config_before.remove("goals"), config_after.remove("goals")) {
        lines.extend(goal_changes(&old, &new));
    }
    lines.extend(map_changes("config", &config_before, &config_after));
    lines.extend(map_changes(
        "toolchain",
        &previous.toolchain,
        &current.toolchain,
    ));
    lines.extend(map_changes("source", &previous.sources, &current.sources));
    if lines.is_empty() {
        lines.push(
            "key changed: by a part no reason here names (the step's own version, or an \
             entry such as the seen path)"
                .into(),
        );
    }
    lines
}

/// The reasons of a dev build that empties its kept output directory:
/// `forced`, with dev's own reason, then why its key is new.
pub fn forced(why: &str, lines: &[String]) -> Vec<String> {
    let mut all = vec![format!(
        "forced: the dev build's kept directory was emptied: {why}"
    )];
    all.extend(lines.iter().cloned());
    all
}

/// Says why the step builds from nothing: one line in its log (and so on
/// the console), and the `clean-build` detail the run's summary reads.
///
/// A build that continues a kept make directory (its first line is
/// `resumed: ...`, see `crate::resume`) says that instead, and its detail
/// has `"resumed": true`.
pub fn announce(work: &mut Work<'_>, step: &str, output: &str, lines: &[String]) {
    let what = if output.is_empty() { step } else { output };
    let resumed = lines
        .first()
        .is_some_and(|line| line.starts_with("resumed: "));
    if resumed {
        eprintln!("{step}: {what}: {}", lines.join("; "));
    } else {
        eprintln!(
            "{step}: {what}: building from nothing: {}",
            lines.join("; ")
        );
    }
    work.detail(
        DETAIL,
        serde_json::json!({ "output": what, "reasons": lines, "resumed": resumed }),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fragment(name: &str, text: &str) -> ConfigFragment {
        ConfigFragment {
            name: name.into(),
            text: text.into(),
        }
    }

    fn built(key: &str, os: &str) -> Built {
        Built {
            key: key.into(),
            fragments: vec![fragment("board", "BR2_aarch64=y\n"), fragment("os", os)],
            config: BTreeMap::new(),
            toolchain: BTreeMap::from([
                ("host tools".to_string(), "a".repeat(64)),
                ("make".to_string(), "/usr/bin/make".to_string()),
            ]),
            sources: BTreeMap::from([("Buildroot source".to_string(), "c".repeat(64))]),
        }
    }

    #[test]
    fn the_option_that_changed_is_named_with_its_old_and_new_value() {
        let before = [
            fragment("base", "BR2_aarch64=y\n"),
            fragment("host", "BR2_TARGET_GENERIC_HOSTNAME=\"one\"\n"),
        ];
        let after = [
            fragment("base", "BR2_aarch64=y\n"),
            fragment("host", "BR2_TARGET_GENERIC_HOSTNAME=\"two\"\n"),
        ];
        assert_eq!(
            reasons(&before, &after).expect("reasons"),
            vec!["BR2_TARGET_GENERIC_HOSTNAME \"one\" -> \"two\"".to_string()]
        );
    }

    #[test]
    fn a_later_fragment_decides_the_value_and_unset_is_a_value() {
        let before = [fragment("a", "BR2_PACKAGE_BUSYBOX=y\n")];
        let after = [
            fragment("a", "BR2_PACKAGE_BUSYBOX=y\n"),
            fragment("off", "# BR2_PACKAGE_BUSYBOX is not set\n"),
        ];
        assert_eq!(
            reasons(&before, &after).expect("reasons"),
            vec!["BR2_PACKAGE_BUSYBOX y -> unset".to_string()]
        );
    }

    #[test]
    fn a_repeated_setting_with_the_same_value_is_no_option_change() {
        let before = [fragment("a", "BR2_x=y\nBR2_x=y\n")];
        let after = [fragment("a", "BR2_x=y\n")];
        assert_eq!(
            settings(&before).expect("before"),
            settings(&after).expect("after")
        );
        // The text changed, so the key did: the fragment is named, no option is.
        assert_eq!(
            reasons(&before, &after).expect("reasons"),
            vec!["fragment a changed, no option value changed".to_string()]
        );
    }

    #[test]
    fn a_text_change_with_the_same_options_names_its_fragment() {
        let before = [fragment("note", "# a comment\nBR2_aarch64=y\n")];
        let after = [fragment("note", "# another comment\nBR2_aarch64=y\n")];
        assert_eq!(
            reasons(&before, &after).expect("reasons"),
            vec!["fragment note changed, no option value changed".to_string()]
        );
    }

    #[test]
    fn no_earlier_build_is_its_own_reason() {
        assert_eq!(
            reasons(&[], &[fragment("a", "BR2_x=y\n")]).expect("reasons"),
            vec!["no earlier build of this output".to_string()]
        );
    }

    #[test]
    fn a_line_that_is_not_a_br2_symbol_is_an_error() {
        let why = settings(&[fragment("bad", "CONFIG_X=y\n")]).expect_err("bad");
        assert!(why.contains("is not a BR2_ symbol"), "{why}");
    }

    #[test]
    fn a_config_change_is_named_by_option() {
        let before = built("k1", "BR2_PACKAGE_DROPBEAR=y\n");
        let after = built("k2", "BR2_PACKAGE_DROPBEAR=y\nBR2_PACKAGE_HTOP=y\n");
        assert_eq!(
            explain(Some(&before), &after),
            vec!["config changed: BR2_PACKAGE_HTOP unset -> y".to_string()]
        );
    }

    #[test]
    fn a_toolchain_change_is_named() {
        let before = built("k1", "BR2_x=y\n");
        let mut after = built("k2", "BR2_x=y\n");
        after.toolchain.insert("host tools".into(), "b".repeat(64));
        assert_eq!(
            explain(Some(&before), &after),
            vec!["toolchain changed: host tools aaaaaaaaaaaa -> bbbbbbbbbbbb".to_string()]
        );
        let mut defaults = built("k3", "BR2_x=y\n");
        defaults.toolchain.insert(
            "defaults.toolchain".into(),
            "BR2_TOOLCHAIN_EXTERNAL=y\n".into(),
        );
        let why = explain(Some(&before), &defaults);
        assert_eq!(why.len(), 1, "{why:?}");
        assert!(
            why[0].starts_with("toolchain changed: defaults.toolchain none -> "),
            "{why:?}"
        );
    }

    #[test]
    fn a_missing_cache_is_named_both_ways() {
        let current = built("k1", "BR2_x=y\n");
        assert_eq!(
            explain(None, &current),
            vec!["cache missing: no earlier build of this output in this store".to_string()]
        );
        let why = explain(Some(&current.clone()), &current);
        assert_eq!(why.len(), 1);
        assert!(
            why[0].starts_with("cache missing: the store had this build, with this key"),
            "{why:?}"
        );
    }

    #[test]
    fn a_source_change_and_host_packages_are_named() {
        let mut before = built("k1", "BR2_x=y\n");
        before.config.insert("goals".into(), "host-a host-b".into());
        let mut after = built("k2", "BR2_x=y\n");
        after.config.insert("goals".into(), "host-a host-c".into());
        after.sources.insert("input.kernel".into(), "d".repeat(64));
        assert_eq!(
            explain(Some(&before), &after),
            vec![
                "config changed: host packages added: host-c".to_string(),
                "config changed: host packages removed: host-b".to_string(),
                "source changed: input.kernel none -> dddddddddddd".to_string(),
            ]
        );
    }

    #[test]
    fn a_forced_clean_build_is_named_first() {
        let before = built("k1", "BR2_x=y\n");
        let after = built("k2", "BR2_x=y\nBR2_y=y\n");
        assert_eq!(
            forced("per-package directories are off", &explain(Some(&before), &after)),
            vec![
                "forced: the dev build's kept directory was emptied: per-package directories are off"
                    .to_string(),
                "config changed: BR2_y unset -> y".to_string(),
            ]
        );
    }

    #[test]
    fn a_key_change_nothing_names_still_says_so() {
        let before = built("k1", "BR2_x=y\n");
        let after = built("k2", "BR2_x=y\n");
        let why = explain(Some(&before), &after);
        assert_eq!(why.len(), 1);
        assert!(why[0].starts_with("key changed:"), "{why:?}");
    }

    #[test]
    fn the_record_reads_back_and_outputs_have_their_own() {
        let dir = tempfile::tempdir().expect("tempdir");
        let current = built("k1", "BR2_x=y\n");
        let path = record_path(dir.path(), "gaia.os.buildroot", "demo.os", &current);
        assert!(read(&path).is_none());
        write(&path, &current).expect("write");
        assert_eq!(read(&path), Some(current.clone()));
        assert_ne!(
            path,
            record_path(dir.path(), "gaia.os.buildroot", "demo.os.kernel", &current)
        );
        assert_ne!(
            path,
            record_path(dir.path(), "gaia.os.buildroot.host", "demo.os", &current)
        );
        let left: Vec<_> = fs::read_dir(path.parent().expect("dir"))
            .expect("dir")
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(left.len(), 1, "no temporary file is left: {left:?}");
    }
}
