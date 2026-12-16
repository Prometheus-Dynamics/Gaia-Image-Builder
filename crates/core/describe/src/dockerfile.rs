//! An image source built from a Dockerfile in the description's own
//! repository: `image = { dockerfile = "docker/build/Dockerfile", context =
//! "docker/build", args = { VERSION = "1" } }`.
//!
//! Both paths are relative to the file that writes them (through `extends`
//! too: a base's stay relative to the base's file). `context` defaults to
//! the Dockerfile's directory. When the source is read:
//!
//! - the Dockerfile must be a file and the context a directory, both inside
//!   the git checkout that holds the description (the nearest directory up
//!   from it with a `.git`), or inside the description's own directory when
//!   no checkout holds it;
//! - every image the Dockerfile starts from (`FROM`, `COPY --from`, `RUN
//!   --mount=from=`) is pinned by digest (`name@sha256:<64 hex>`), or is
//!   `scratch` or an earlier stage. An unpinned one is an error naming the
//!   Dockerfile's line;
//! - the digest of its build inputs is taken: the Dockerfile, every file,
//!   link and directory of the context by its path relative to the context
//!   (a file by its sha256 and whether it is executable, a link by its
//!   target), and the build args. The lock records it (kind `dockerfile`),
//!   so a change to any of them is a change to the lock, and the build is
//!   kept in the store under it. Files outside the context are not inputs.

use crate::Error;
use crate::common::{RelPath, Source, relative};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// `image = { … }` as written.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuildText {
    pub(crate) dockerfile: RelPath,
    pub(crate) context: Option<RelPath>,
    #[serde(default)]
    pub(crate) args: BTreeMap<String, String>,
}

impl BuildText {
    /// The source, its context the Dockerfile's directory when not written.
    /// Its digest is taken when its file is read ([`check`]).
    pub(crate) fn into_source(self) -> Source {
        let context = self.context.unwrap_or_else(|| {
            let dir = self
                .dockerfile
                .path()
                .parent()
                .filter(|dir| !dir.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            RelPath(dir.to_path_buf())
        });
        Source::Dockerfile {
            dockerfile: self.dockerfile,
            context,
            args: self.args,
            digest: String::new(),
        }
    }
}

/// Checks each Dockerfile source of `file`, its paths resolved, and takes
/// the digest of its build inputs.
pub(crate) fn check(file: &Path, sources: &mut BTreeMap<String, Source>) -> Result<(), Error> {
    for (name, source) in sources.iter_mut() {
        let Source::Dockerfile {
            dockerfile,
            context,
            args,
            digest,
        } = source
        else {
            continue;
        };
        let key = format!("sources.{name}.image");
        let dir = file.parent().unwrap_or(Path::new(""));
        let shown = |path: &Path| relative(path, dir);
        let (dockerfile, context) = (dockerfile.path(), context.path());
        if !dockerfile.is_file() {
            return Err(Error::new(
                file,
                format!("{key}.dockerfile"),
                format!("{} is not a file", shown(dockerfile)),
            ));
        }
        if !context.is_dir() {
            return Err(Error::new(
                file,
                format!("{key}.context"),
                format!("{} is not a directory", shown(context)),
            ));
        }
        let root = checkout(dir);
        for (field, path) in [("dockerfile", dockerfile), ("context", context)] {
            let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            if !real.starts_with(&root) {
                return Err(Error::new(
                    file,
                    format!("{key}.{field}"),
                    format!(
                        "{} is outside {}, the {} that holds this file: a build reads only its own repository's files",
                        shown(path),
                        root.display(),
                        if root.join(".git").exists() {
                            "checkout"
                        } else {
                            "directory"
                        }
                    ),
                ));
            }
        }
        let text = std::fs::read_to_string(dockerfile).map_err(|error| {
            Error::new(
                file,
                format!("{key}.dockerfile"),
                format!("cannot read {}: {error}", shown(dockerfile)),
            )
        })?;
        if let Some((line, problem)) = unpinned(&text) {
            return Err(Error::new(
                file,
                format!("{key}.dockerfile"),
                format!("{}:{line}: {problem}", shown(dockerfile)),
            ));
        }
        for arg in args.keys() {
            let good = !arg.is_empty()
                && arg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.');
            if !good {
                return Err(Error::new(
                    file,
                    format!("{key}.args.{arg}"),
                    format!("`{arg}` is not a build argument's name"),
                ));
            }
        }
        *digest = inputs_digest(dockerfile, context, args)
            .map_err(|error| Error::new(file, &key, error))?;
    }
    Ok(())
}

/// The git checkout that holds `dir`: the nearest directory up from it with
/// a `.git` (a submodule's is a file); `dir` itself when none does.
fn checkout(dir: &Path) -> PathBuf {
    let dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    dir.ancestors()
        .find(|up| up.join(".git").exists())
        .unwrap_or(&dir)
        .to_path_buf()
}

/// The first image the Dockerfile `text` starts from that is not pinned by
/// digest: its line (1-based, where its instruction starts) and what is
/// wrong.
pub fn unpinned(text: &str) -> Option<(usize, String)> {
    let mut stages: Vec<String> = Vec::new();
    for (line, instruction) in instructions(text) {
        let mut words = instruction.split_whitespace();
        let Some(command) = words.next() else {
            continue;
        };
        let words: Vec<&str> = words.collect();
        let command = command.to_ascii_uppercase();
        match command.as_str() {
            "FROM" => {
                let mut rest = words.iter().filter(|word| !word.starts_with("--"));
                let Some(image) = rest.next() else {
                    return Some((line, "FROM names no image".into()));
                };
                if let Some(problem) = not_pinned("FROM", image, &stages, false) {
                    return Some((line, problem));
                }
                if rest
                    .next()
                    .is_some_and(|word| word.eq_ignore_ascii_case("as"))
                    && let Some(stage) = rest.next()
                {
                    stages.push(stage.to_ascii_lowercase());
                }
            }
            "COPY" | "ADD" | "RUN" => {
                for flag in words.iter().take_while(|word| word.starts_with("--")) {
                    let from = flag
                        .strip_prefix("--from=")
                        .map(str::to_string)
                        .or_else(|| {
                            flag.strip_prefix("--mount=").and_then(|mount| {
                                mount
                                    .split(',')
                                    .find_map(|part| part.strip_prefix("from="))
                                    .map(str::to_string)
                            })
                        });
                    if let Some(from) = from
                        && let Some(problem) =
                            not_pinned(&format!("{command} --from"), &from, &stages, true)
                    {
                        return Some((line, problem));
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Why `image`, named by `what`, is not pinned; `None` when it is.
fn not_pinned(what: &str, image: &str, stages: &[String], index: bool) -> Option<String> {
    if image.contains('$') {
        return Some(format!(
            "`{what} {image}` takes a variable; write the image itself, pinned by digest (`name@sha256:<digest>`)"
        ));
    }
    let lower = image.to_ascii_lowercase();
    if lower == "scratch"
        || stages.contains(&lower)
        || (index && !image.is_empty() && image.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let pinned = image.split_once('@').is_some_and(|(_, digest)| {
        digest.strip_prefix("sha256:").is_some_and(|hex| {
            hex.len() == 64
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
    });
    if pinned {
        None
    } else {
        Some(format!(
            "`{what} {image}` is not pinned by digest; write `{}@sha256:<digest>`, so that every build starts from the same image",
            image.split('@').next().unwrap_or(image)
        ))
    }
}

/// The Dockerfile's instructions, each with the line it starts on: comment
/// and blank lines dropped, a line ending in `\` joined to the next.
fn instructions(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut open: Option<(usize, String)> = None;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || (trimmed.is_empty() && open.is_none()) {
            continue;
        }
        let (start, mut joined) = open.take().unwrap_or((index + 1, String::new()));
        match trimmed.strip_suffix('\\') {
            Some(body) => {
                joined.push_str(body);
                joined.push(' ');
                open = Some((start, joined));
            }
            None => {
                joined.push_str(trimmed);
                out.push((start, joined));
            }
        }
    }
    out.extend(open);
    out
}

/// `sha256:<hex>` over the build inputs: see the module.
fn inputs_digest(
    dockerfile: &Path,
    context: &Path,
    args: &BTreeMap<String, String>,
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hasher.update(b"gaia dockerfile inputs 1\n");
    let bytes = std::fs::read(dockerfile)
        .map_err(|error| format!("cannot read {}: {error}", dockerfile.display()))?;
    hasher.update(
        format!(
            "dockerfile\0{}\0{}\n",
            relative(dockerfile, context),
            hex(&Sha256::digest(&bytes))
        )
        .as_bytes(),
    );
    let mut entries = Vec::new();
    walk(context, Path::new(""), &mut entries)?;
    entries.sort();
    for entry in entries {
        hasher.update(entry.as_bytes());
    }
    for (name, value) in args {
        hasher.update(format!("arg\0{name}\0{value}\n").as_bytes());
    }
    Ok(format!("sha256:{}", hex(&hasher.finalize())))
}

/// One line per entry under `dir/under`, as [`inputs_digest`] hashes them.
fn walk(dir: &Path, under: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let here = dir.join(under);
    let read = std::fs::read_dir(&here).map_err(|e| format!("{}: {e}", here.display()))?;
    for entry in read {
        let entry = entry.map_err(|e| format!("{}: {e}", here.display()))?;
        let path = under.join(entry.file_name());
        let full = dir.join(&path);
        let meta =
            std::fs::symlink_metadata(&full).map_err(|e| format!("{}: {e}", full.display()))?;
        let name = path.display();
        if meta.file_type().is_symlink() {
            let target =
                std::fs::read_link(&full).map_err(|e| format!("{}: {e}", full.display()))?;
            out.push(format!("link\0{name}\0{}\n", target.display()));
        } else if meta.is_dir() {
            out.push(format!("dir\0{name}\n"));
            walk(dir, &path, out)?;
        } else if meta.is_file() {
            let bytes = std::fs::read(&full).map_err(|e| format!("{}: {e}", full.display()))?;
            let executable = if meta.permissions().mode() & 0o111 != 0 {
                "x"
            } else {
                "-"
            };
            out.push(format!(
                "file\0{name}\0{executable}\0{}\n",
                hex(&Sha256::digest(&bytes))
            ));
        } else {
            return Err(format!(
                "{} is not a file, a directory or a link: a build context holds only those",
                full.display()
            ));
        }
    }
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
