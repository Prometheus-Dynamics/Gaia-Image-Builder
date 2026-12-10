//! The lock's text form.

use crate::{DownloadFile, Entry, Hashed, Lock, LockError, VERSION};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fmt::Write as _;

const HEADER: &str = "# Written by `gaia lock`. Do not edit.\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    version: u32,
    #[serde(default)]
    source: BTreeMap<String, Raw>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, tag = "kind", rename_all = "lowercase")]
enum Raw {
    Git {
        url: String,
        #[serde(rename = "ref")]
        reference: String,
        commit: String,
    },
    Download {
        url: String,
        digest: String,
    },
    Image {
        reference: String,
        digest: String,
    },
    Tree {
        path: String,
        digest: String,
    },
    Product {
        path: String,
        digest: String,
    },
    Dockerfile {
        path: String,
        digest: String,
    },
    Fixed {
        inputs: String,
        digest: String,
    },
    Downloads {
        inputs: String,
        files: Vec<RawFile>,
    },
    Promise {
        level: String,
        libs: String,
        #[serde(default)]
        released: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    path: String,
    urls: Vec<String>,
    digest: String,
    hashed: String,
}

pub(crate) fn parse(text: &str) -> Result<Lock, LockError> {
    let file: File = toml::from_str(text).map_err(|error| LockError::Parse(error.to_string()))?;
    if file.version != VERSION {
        return Err(LockError::Parse(format!(
            "lock version {} (this Gaia reads {VERSION})",
            file.version
        )));
    }
    let mut lock = Lock::default();
    for (name, raw) in file.source {
        let entry = match raw {
            Raw::Git {
                url,
                reference,
                commit,
            } => Entry::Git {
                url,
                reference,
                commit,
            },
            Raw::Download { url, digest } => Entry::Download { url, digest },
            Raw::Image { reference, digest } => Entry::Image { reference, digest },
            Raw::Tree { path, digest } => Entry::Tree { path, digest },
            Raw::Product { path, digest } => Entry::Product { path, digest },
            Raw::Dockerfile { path, digest } => Entry::Dockerfile { path, digest },
            Raw::Fixed { inputs, digest } => Entry::Fixed { inputs, digest },
            Raw::Promise {
                level,
                libs,
                released,
            } => Entry::Promise {
                level,
                libs,
                released,
            },
            Raw::Downloads { inputs, files } => Entry::Downloads {
                inputs,
                files: files
                    .into_iter()
                    .map(|f| {
                        let hashed = match f.hashed.as_str() {
                            "hash-file" => Hashed::HashFile,
                            "first-fetch" => Hashed::FirstFetch,
                            other => {
                                return Err(LockError::Parse(format!(
                                    "source {name}: {}: hashed = `{other}`, not hash-file or first-fetch",
                                    f.path
                                )));
                            }
                        };
                        Ok(DownloadFile {
                            path: f.path,
                            urls: f.urls,
                            digest: f.digest,
                            hashed,
                        })
                    })
                    .collect::<Result<_, _>>()?,
            },
        };
        check_resolved(&name, &entry)?;
        lock.entries.insert(name, entry);
    }
    Ok(lock)
}

fn is_sha256_digest(text: &str) -> bool {
    let Some(hex) = text.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn check_resolved(name: &str, entry: &Entry) -> Result<(), LockError> {
    let resolved = entry.resolved();
    let good = match entry {
        Entry::Git { .. } => {
            matches!(resolved.len(), 40 | 64)
                && resolved
                    .bytes()
                    .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
        }
        Entry::Fixed { inputs, .. } => is_sha256_digest(resolved) && is_sha256_digest(inputs),
        Entry::Promise {
            level,
            libs,
            released,
        } => {
            let number = |text: &str| {
                text.parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0 && n.to_string() == text)
            };
            let level_ok = number(level).is_some_and(|level| {
                released
                    .as_deref()
                    .is_none_or(|r| number(r).is_some_and(|r| r <= level))
            });
            let libs_ok = !libs.is_empty()
                && *libs == crate::promise_libs(&libs.split(',').collect::<Vec<_>>())
                && libs.split(',').all(crate::is_promise_name);
            if !(level_ok && libs_ok) {
                return Err(LockError::Parse(format!(
                    "source {name}: a promise is a level (a number from 1), its libraries, sorted, joined by `,`, and the level last released, if one is (at most its level)"
                )));
            }
            true
        }
        Entry::Downloads { files, .. } => {
            for file in files {
                let digest_ok = is_sha256_digest(&file.digest);
                let urls_ok = !file.urls.is_empty()
                    && file
                        .urls
                        .iter()
                        .all(|u| u.starts_with("https://") || u.starts_with("http://"));
                if !digest_ok || !urls_ok || file.path.is_empty() {
                    return Err(LockError::Parse(format!(
                        "source {name}: {}: a file needs a sha256 digest and http(s) urls",
                        file.path
                    )));
                }
            }
            is_sha256_digest(resolved)
        }
        _ => is_sha256_digest(resolved),
    };
    if good {
        Ok(())
    } else {
        Err(LockError::Parse(format!(
            "source {name}: `{resolved}` is not a {}",
            if entry.kind() == "git" {
                "commit (40 or 64 lowercase hex digits)"
            } else {
                "digest (sha256:<64 lowercase hex digits>)"
            }
        )))
    }
}

pub(crate) fn render(lock: &Lock) -> String {
    let estimated_bytes = HEADER.len()
        + 16
        + lock
            .entries
            .values()
            .map(|entry| match entry {
                Entry::Downloads { files, .. } => 160 + files.len() * 220,
                _ => 192,
            })
            .sum::<usize>();
    let mut out = String::with_capacity(estimated_bytes);
    out.push_str(HEADER);
    let _ = writeln!(out, "version = {VERSION}");
    for (name, entry) in &lock.entries {
        out.push_str("\n[source.");
        push_quoted(&mut out, name);
        out.push_str("]\nkind = ");
        push_quoted(&mut out, entry.kind());
        out.push('\n');
        let fields: [(&str, &str); 3] = match entry {
            Entry::Git {
                url,
                reference,
                commit,
            } => [("url", url), ("ref", reference), ("commit", commit)],
            Entry::Download { url, digest } => [("url", url), ("digest", digest), ("", "")],
            Entry::Image { reference, digest } => {
                [("reference", reference), ("digest", digest), ("", "")]
            }
            Entry::Tree { path, digest }
            | Entry::Product { path, digest }
            | Entry::Dockerfile { path, digest } => [("path", path), ("digest", digest), ("", "")],
            Entry::Fixed { inputs, digest } => [("inputs", inputs), ("digest", digest), ("", "")],
            Entry::Promise {
                level,
                libs,
                released,
            } => [
                ("level", level),
                ("libs", libs),
                // Written only once a release is recorded.
                match released {
                    Some(level) => ("released", level.as_str()),
                    None => ("", ""),
                },
            ],
            Entry::Downloads { inputs, files } => {
                out.push_str("inputs = ");
                push_quoted(&mut out, inputs);
                // One file a line, so a change shows as lines in a diff.
                out.push_str("\nfiles = [\n");
                for file in files {
                    out.push_str("  { path = ");
                    push_quoted(&mut out, &file.path);
                    out.push_str(", digest = ");
                    push_quoted(&mut out, &file.digest);
                    out.push_str(", hashed = ");
                    push_quoted(&mut out, file.hashed.as_str());
                    out.push_str(", urls = [");
                    for (i, url) in file.urls.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        push_quoted(&mut out, url);
                    }
                    out.push_str("] },\n");
                }
                out.push_str("]\n");
                continue;
            }
        };
        for (key, value) in fields.iter().filter(|(key, _)| !key.is_empty()) {
            out.push_str(key);
            out.push_str(" = ");
            push_quoted(&mut out, value);
            out.push('\n');
        }
    }
    out
}

/// Appends a TOML basic string directly into `out`.
fn push_quoted(out: &mut String, text: &str) {
    out.push('"');
    if text
        .bytes()
        .all(|b| matches!(b, 0x20..=0x7e) && b != b'"' && b != b'\\')
    {
        out.push_str(text);
        out.push('"');
        return;
    }
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
