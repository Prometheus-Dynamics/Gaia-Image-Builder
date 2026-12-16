//! The user's own configuration, never in a repository:
//! `$XDG_CONFIG_HOME/gaia/config.toml`, else `~/.config/gaia/config.toml`.
//! A missing file is an empty configuration.
//!
//! ```toml
//! [git.local]
//! # Clones on this machine that may hold a remote's commits, tried in
//! # order before the remote. A relative path is from this file.
//! "https://github.com/example/app.git" = "/src/app"
//! "https://github.com/example/lib.git" = ["/src/lib", "../mirrors/lib"]
//! ```
//!
//! `--git-local URL=PATH` adds a clone before the file's. Neither is ever
//! in the lock or a step's key: the commit is the same from anywhere.

use crate::Stop;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The configuration file's path, from the environment.
pub fn path() -> Option<PathBuf> {
    let env = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    env("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|dir| dir.join("gaia").join("config.toml"))
}

/// The local clones for each remote URL: `flags` (`--git-local`, relative
/// to the current directory) first, then the file's `[git.local]`.
pub fn git_local(
    flags: &[(String, PathBuf)],
    file: Option<&Path>,
) -> Result<BTreeMap<String, Vec<PathBuf>>, Stop> {
    let mut local: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for (url, path) in flags {
        let path = std::path::absolute(path).unwrap_or_else(|_| path.clone());
        local.entry(url.clone()).or_default().push(path);
    }
    let Some(file) = file.filter(|file| file.exists()) else {
        return Ok(local);
    };
    let error = |key: &str, why: String| Stop::usage(format!("{}: {key}: {why}", file.display()));
    let text = std::fs::read_to_string(file).map_err(|e| error("", e.to_string()))?;
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| {
        Stop::usage(format!("{}: {}", file.display(), e.message()))
    })?;
    let dir = file.parent().unwrap_or(Path::new("."));
    for (key, value) in &table {
        if key != "git" {
            return Err(error(key, "unknown key; the keys here are git".into()));
        }
        let toml::Value::Table(git) = value else {
            return Err(error(key, "is a table: [git.local]".into()));
        };
        for (key, value) in git {
            if key != "local" {
                return Err(error(
                    &format!("git.{key}"),
                    "unknown key; the keys here are local".into(),
                ));
            }
            let toml::Value::Table(urls) = value else {
                return Err(error("git.local", "is a table of URL = path".into()));
            };
            for (url, paths) in urls {
                let at = format!("git.local.\"{url}\"");
                let paths: Vec<&toml::Value> = match paths {
                    toml::Value::Array(list) => list.iter().collect(),
                    other => vec![other],
                };
                for path in paths {
                    let path = path
                        .as_str()
                        .filter(|p| !p.is_empty())
                        .ok_or_else(|| error(&at, "is a path or a list of paths".into()))?;
                    local
                        .entry(url.clone())
                        .or_default()
                        .push(normal(&dir.join(path)));
                }
            }
        }
    }
    Ok(local)
}

/// `path` absolute, without `.` and `name/..` pairs.
fn normal(path: &Path) -> PathBuf {
    use std::path::Component;
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_come_first_then_the_file_with_paths_from_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("config.toml");
        std::fs::write(
            &file,
            "[git.local]\n\"https://h/a.git\" = \"../a\"\n\"https://h/b.git\" = [\"/b1\", \"/b2\"]\n",
        )
        .expect("write");
        let local = git_local(
            &[("https://h/a.git".into(), PathBuf::from("/flag/a"))],
            Some(&file),
        )
        .expect("reads");
        let up = dir.path().parent().expect("parent").join("a");
        assert_eq!(local["https://h/a.git"], [PathBuf::from("/flag/a"), up]);
        assert_eq!(
            local["https://h/b.git"],
            [PathBuf::from("/b1"), PathBuf::from("/b2")]
        );
        assert!(
            git_local(&[], Some(&dir.path().join("none.toml")))
                .expect("none")
                .is_empty()
        );

        std::fs::write(&file, "[git.remote]\nx = 1\n").expect("write");
        let error = git_local(&[], Some(&file)).expect_err("unknown").message;
        assert!(error.contains("git.remote: unknown key"), "{error}");
        std::fs::write(&file, "[git.local]\n\"u\" = 3\n").expect("write");
        let error = git_local(&[], Some(&file)).expect_err("not a path").message;
        assert!(error.contains("git.local.\"u\": is a path"), "{error}");
    }
}
