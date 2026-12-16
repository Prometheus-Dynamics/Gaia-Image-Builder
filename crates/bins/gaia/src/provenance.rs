//! Where a build came from, kept in its run record (`provenance`): the gaia
//! that ran, the command line as given, the revision of the repository that
//! holds the product, the lock and each `--input` by digest, the flags that
//! feed the build, and the environment variables the graph reads by name.
//! An image's inputs are then read from its record, never reconstructed by
//! hand from logs.
//!
//! Paths and names only: an environment variable the graph reads (a signing
//! key's file, `*_env`) is recorded by its name and whether it was set,
//! never by its value, and an `--input` file by its path and digest.

use crate::args;
use daedalus::layers::graph::{GraphDoc, Lit};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// `gaia --version`: the version and the commit it was built from.
    pub gaia: String,
    /// The command line, word by word, as given.
    pub command: Vec<String>,
    /// The directory it was run in.
    pub cwd: PathBuf,
    /// The git repository that holds the product file; absent when it is in
    /// none (or git is not there to say).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_repo: Option<Repo>,
    /// Extended base products (`extends`), nearest first, each with its
    /// description digest and git checkout HEAD/dirty state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extends: Vec<ExtendedBase>,
    /// The lock the build read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<File>,
    /// `--input NAME=PATH`, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, File>,
    /// `--setting IMAGE.NAME=VALUE`, as given, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
    /// `--git-local URL=PATH`, by URL.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub git_local: BTreeMap<String, PathBuf>,
    /// `--recipes DIR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipes: Option<PathBuf>,
    /// `--tool NAME=PATH`, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tools: BTreeMap<String, String>,
    /// The environment variables the graph names (`*_env` constants: a
    /// signing key's file), each with whether it was set. Never the value.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, bool>,
}

/// A git checkout's state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repo {
    /// Its top directory.
    pub top: PathBuf,
    /// HEAD's commit.
    pub head: String,
    /// A tracked file differs from HEAD.
    pub dirty: bool,
}

/// One extended base product (`extends`) recorded in run provenance: its
/// name, absolute path, description digest, and git checkout state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtendedBase {
    pub name: String,
    pub path: PathBuf,
    pub digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<Repo>,
}

/// A file the build read, by path and digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub path: PathBuf,
    /// `sha256:<hex>`, absent when the file could not be read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
}

impl File {
    fn of(path: &Path) -> Self {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let digest = gaia_store::file_digest(&path)
            .ok()
            .map(|d| format!("sha256:{}", d.hex()));
        File { path, digest }
    }
}

/// The provenance of a build of `options`, whose graph is `doc` and whose
/// extended base products (nearest first) are `bases`.
pub fn of(options: &args::Project, doc: &GraphDoc, bases: &[gaia_describe::Base]) -> Provenance {
    let product = std::path::absolute(&options.product).unwrap_or(options.product.clone());
    let dir = product.parent().unwrap_or(Path::new("."));
    let lock = options
        .lock
        .clone()
        .unwrap_or_else(|| dir.join("gaia.lock"));
    let names = env_names(doc);
    let mut repo_cache: BTreeMap<PathBuf, Repo> = BTreeMap::new();
    let product_repo = repo_cached(dir, &mut repo_cache);
    let extends = bases
        .iter()
        .map(|base| {
            let path = std::path::absolute(&base.file).unwrap_or_else(|_| base.file.clone());
            let base_repo = repo_cached(path.parent().unwrap_or(Path::new(".")), &mut repo_cache);
            ExtendedBase {
                name: base.name.clone(),
                path,
                digest: base.digest.clone(),
                repo: base_repo,
            }
        })
        .collect();
    Provenance {
        gaia: format!(
            "gaia {} ({})",
            env!("CARGO_PKG_VERSION"),
            env!("GAIA_COMMIT")
        ),
        command: std::env::args().collect(),
        cwd: std::env::current_dir().unwrap_or_default(),
        product_repo,
        extends,
        lock: Some(File::of(&lock)),
        inputs: options
            .inputs
            .iter()
            .map(|(name, path)| (name.clone(), File::of(path)))
            .collect(),
        settings: options
            .settings
            .iter()
            .map(|s| format!("{}.{}={}", s.image, s.name, s.value))
            .collect(),
        git_local: options.git_local.iter().cloned().collect(),
        recipes: options.recipes.clone(),
        tools: options.tools.clone(),
        env: names
            .into_iter()
            .map(|name| {
                let set = std::env::var_os(&name).is_some_and(|v| !v.is_empty());
                (name, set)
            })
            .collect(),
    }
}

/// The environment variables the graph's nodes name: each `*_env`
/// constant's value.
fn env_names(doc: &GraphDoc) -> Vec<String> {
    let mut names: Vec<String> = doc
        .graph
        .nodes
        .iter()
        .flat_map(|node| node.consts.iter())
        .filter(|(key, _)| key.ends_with("_env"))
        .filter_map(|(_, value)| match value {
            Lit::Str(name) if !name.is_empty() => Some(name.clone()),
            _ => None,
        })
        .collect();
    names.sort();
    names.dedup();
    names
}

/// The git checkout holding `dir`, if git says there is one. Reuses `cache`
/// (keyed by git top-level path) so multiple extended bases in the same
/// repository do not re-run `git status`.
fn repo_cached(dir: &Path, cache: &mut BTreeMap<PathBuf, Repo>) -> Option<Repo> {
    let git = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
    };
    let rev = git(&["rev-parse", "--show-toplevel", "HEAD"])?;
    let mut lines = rev.lines();
    let top = PathBuf::from(lines.next()?);
    let head = lines.next()?.to_string();
    if let Some(cached) = cache.get(&top) {
        return Some(cached.clone());
    }
    let dirty = !git(&["status", "--porcelain", "--untracked-files=no"])?.is_empty();
    let found = Repo {
        top: top.clone(),
        head,
        dirty,
    };
    cache.insert(top, found.clone());
    Some(found)
}

/// The lines `gaia show` prints.
pub fn lines(p: &Provenance) -> Vec<String> {
    let mut lines = vec![format!("gaia    {}", p.gaia)];
    lines.push(format!("command {}", p.command.join(" ")));
    lines.push(format!("cwd     {}", p.cwd.display()));
    match &p.product_repo {
        Some(repo) => lines.push(format!(
            "product repo {} at {}{}",
            repo.top.display(),
            repo.head,
            if repo.dirty {
                " (dirty: tracked files changed)"
            } else {
                ""
            }
        )),
        None => lines.push("product repo none (not in a git checkout)".into()),
    }
    for base in &p.extends {
        match &base.repo {
            Some(repo) => lines.push(format!(
                "extends {} {} {} (repo {} at {}{})",
                base.name,
                base.path.display(),
                base.digest,
                repo.top.display(),
                repo.head,
                if repo.dirty {
                    " (dirty: tracked files changed)"
                } else {
                    ""
                }
            )),
            None => lines.push(format!(
                "extends {} {} {}",
                base.name,
                base.path.display(),
                base.digest
            )),
        }
    }
    let file = |f: &File| {
        format!(
            "{} {}",
            f.path.display(),
            f.digest.as_deref().unwrap_or("(unread)")
        )
    };
    if let Some(lock) = &p.lock {
        lines.push(format!("lock    {}", file(lock)));
    }
    for (name, f) in &p.inputs {
        lines.push(format!("input   {name} {}", file(f)));
    }
    for setting in &p.settings {
        lines.push(format!("setting {setting}"));
    }
    for (url, path) in &p.git_local {
        lines.push(format!("git-local {url}={}", path.display()));
    }
    if let Some(recipes) = &p.recipes {
        lines.push(format!("recipes {}", recipes.display()));
    }
    for (name, path) in &p.tools {
        lines.push(format!("tool    {name}={path}"));
    }
    for (name, set) in &p.env {
        lines.push(format!(
            "env     {name} {}",
            if *set { "set" } else { "unset" }
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn doc(consts: serde_json::Value) -> GraphDoc {
        serde_json::from_value(serde_json::json!({
            "format": "daedalus.graph", "schema_version": 1, "requires": [],
            "graph": {"nodes": [
                {"id": "host", "kind": "host_bridge"},
                {"id": "gaia.generate.image", "label": "p::bundle", "consts": consts}
            ], "edges": []}
        }))
        .expect("doc")
    }

    #[test]
    fn a_key_variable_is_named_never_valued() {
        let dir = tempfile::tempdir().expect("tempdir");
        let product = dir.path().join("product.toml");
        std::fs::write(&product, "version = 1\n").expect("product");
        std::fs::write(dir.path().join("gaia.lock"), "version = 1\n").expect("lock");
        let input = dir.path().join("meta.json");
        std::fs::write(&input, "{}").expect("input");
        let options = args::Project {
            product,
            inputs: [("meta".to_string(), input.clone())].into(),
            settings: vec![args::Setting {
                image: "img".into(),
                name: "version".into(),
                value: "1.0".into(),
            }],
            git_local: vec![("https://x/y.git".into(), PathBuf::from("/m/y.git"))],
            ..Default::default()
        };
        // A variable whose name no test environment sets.
        let name = "GAIA_PROVENANCE_TEST_KEY_NEVER_SET";
        let p = of(
            &options,
            &doc(
                serde_json::json!({"key_env": {"type": "str", "value": name}, "pubkey_env": {"type": "str", "value": ""}}),
            ),
            &[],
        );
        assert_eq!(p.env, BTreeMap::from([(name.to_string(), false)]));
        assert_eq!(p.settings, ["img.version=1.0"]);
        assert_eq!(
            p.inputs["meta"].digest.as_deref(),
            Some("sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a")
        );
        assert!(p.lock.as_ref().is_some_and(|l| l.digest.is_some()));
        assert!(p.gaia.starts_with("gaia "), "{}", p.gaia);
        assert!(p.product_repo.is_none(), "a temp dir is in no checkout");
        let text = serde_json::to_string(&p).expect("json");
        let back: Provenance = serde_json::from_str(&text).expect("parse");
        assert_eq!(back, p);
        let shown = lines(&p).join("\n");
        for want in [
            "setting img.version=1.0",
            "git-local https://x/y.git=/m/y.git",
            "env     GAIA_PROVENANCE_TEST_KEY_NEVER_SET unset",
            "product repo none",
        ] {
            assert!(shown.contains(want), "no `{want}` in:\n{shown}");
        }
    }

    #[test]
    fn extended_base_products_record_digest_and_git_repo_state() {
        let dir = tempfile::tempdir().expect("tempdir");
        let app_dir = dir.path().join("app");
        let base_dir = dir.path().join("base");
        std::fs::create_dir_all(&app_dir).expect("mkdir app");
        std::fs::create_dir_all(&base_dir).expect("mkdir base");
        std::fs::write(app_dir.join("product.toml"), "version = 1\n").expect("app");
        std::fs::write(app_dir.join("gaia.lock"), "version = 1\n").expect("lock");
        let base_file = base_dir.join("product.toml");
        std::fs::write(&base_file, "version = 1\n").expect("base");

        // Initialize a real git repo in base_dir so provenance captures HEAD + dirty state.
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&base_dir)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "test@example.org"]);
        git(&["config", "user.name", "Test"]);
        git(&["add", "product.toml"]);
        git(&["commit", "-q", "-m", "base"]);
        let head = String::from_utf8(
            Command::new("git")
                .arg("-C")
                .arg(&base_dir)
                .args(["rev-parse", "HEAD"])
                .output()
                .expect("rev-parse")
                .stdout,
        )
        .expect("utf8")
        .trim()
        .to_string();

        let options = args::Project {
            product: app_dir.join("product.toml"),
            ..Default::default()
        };
        let bases = vec![gaia_describe::Base {
            name: "board-base".into(),
            file: base_file.clone(),
            digest: "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                .into(),
        }];
        let clean = of(&options, &doc(serde_json::json!({})), &bases);
        assert_eq!(clean.extends.len(), 1);
        assert_eq!(clean.extends[0].name, "board-base");
        let clean_repo = clean.extends[0].repo.as_ref().expect("base repo");
        assert_eq!(clean_repo.head, head);
        assert!(!clean_repo.dirty);
        let shown_clean = lines(&clean).join("\n");
        assert!(
            shown_clean.contains("extends board-base ")
                && shown_clean.contains(&format!("at {head})")),
            "{shown_clean}"
        );

        // Dirty a tracked file in base_dir and verify dirty flag flips true.
        std::fs::write(&base_file, "version = 1\n# edited\n").expect("dirty");
        let dirty = of(&options, &doc(serde_json::json!({})), &bases);
        assert!(dirty.extends[0].repo.as_ref().expect("repo").dirty);
        let shown_dirty = lines(&dirty).join("\n");
        assert!(
            shown_dirty.contains("(dirty: tracked files changed)"),
            "{shown_dirty}"
        );
    }
}
