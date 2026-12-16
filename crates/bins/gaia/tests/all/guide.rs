//! The guide's examples, run: every page of `docs/guide/` is a project of
//! its own, built up and run in the order the page gives.
//!
//! - A fenced block whose info string names a file (```` ```toml
//!   file=product.toml ````, any language) writes that file into the
//!   project, replacing what was there.
//! - A ```` ```console ```` block runs each `$ gaia …` line in the project
//!   (the `gaia` built here, the store in the project's `store/`). The lines
//!   after a command until the next are what it prints: each must be in its
//!   output, in that order within its stream (stdout or stderr, which a
//!   terminal interleaves), with runs of spaces counted as one; a `…` in a
//!   line stands for any text within that line, and a line `…` alone for
//!   any lines. The command must succeed, or, with ```` ```console fails
//!   ````, fail.
//! - A block whose info string has `expect=<path>` is what that file of the
//!   project holds now: its lines, in order, as a command's are matched.
//! - Every other block is prose and is not run.
//! - A line `<!-- guide: files of <page> -->` starts the project with the
//!   files that page writes (its `file=` blocks, in order, none of its
//!   commands), for a page that goes on from another's project; the page
//!   says so in its text.
//!
//! Gaia's own `recipes/` is in every project, as a product beside a copy of
//! the repository has it. A page's commands are the only ones run: a line
//! that is not `$ gaia …` in a console block is an error, so the guide
//! never shows a command the test does not run.

use std::path::{Path, PathBuf};
use std::process::Command;

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

/// One fenced block: its info string and its text.
struct Block {
    info: String,
    text: String,
    line: usize,
}

fn blocks(page: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut open: Option<(String, usize, String)> = None;
    for (n, line) in page.lines().enumerate() {
        let fence = line.trim_start().starts_with("```");
        match (&mut open, fence) {
            (None, true) => {
                let info = line.trim_start().trim_start_matches('`').trim().to_string();
                open = Some((info, n + 1, String::new()));
            }
            (Some(_), true) => {
                let (info, at, text) = open.take().expect("open");
                out.push(Block {
                    info,
                    text,
                    line: at,
                });
            }
            (Some((_, _, text)), false) => {
                text.push_str(line);
                text.push('\n');
            }
            (None, false) => {}
        }
    }
    assert!(open.is_none(), "a block is never closed");
    out
}

/// `text` with each run of spaces as one.
fn squeezed(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if !(c == ' ' && out.ends_with(' ')) {
            out.push(c);
        }
    }
    out.trim_end().to_string()
}

/// Whether `line` matches `want`, where `…` stands for any text.
fn matches(line: &str, want: &str) -> bool {
    let parts: Vec<&str> = want.split('…').collect();
    let mut rest = line;
    for (n, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if n == 0 && !rest.starts_with(part) {
            return false;
        }
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    parts.last().is_some_and(|last| last.is_empty()) || rest.is_empty()
}

/// Each `$ gaia …` line with the lines it prints.
fn commands(text: &str, page: &str, at: usize) -> Vec<(Vec<String>, Vec<String>)> {
    let mut out: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for line in text.lines() {
        if let Some(command) = line.strip_prefix("$ ") {
            let args = shell_words(command);
            assert_eq!(
                args.first().map(String::as_str),
                Some("gaia"),
                "{page}:{at}: `{command}` is not a gaia command; the guide runs only gaia"
            );
            out.push((args[1..].to_vec(), Vec::new()));
        } else {
            let (_, wants) = out
                .last_mut()
                .unwrap_or_else(|| panic!("{page}:{at}: output before any `$ gaia` line"));
            wants.push(squeezed(line));
        }
    }
    out
}

/// A command line's words: split on spaces, with '…' and "…" quoting.
fn shell_words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                any = true;
            }
            (None, ' ') => {
                if any || !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
                any = false;
            }
            (None, c) => word.push(c),
        }
    }
    if any || !word.is_empty() {
        words.push(word);
    }
    words
}

/// Runs one page: its files written and its commands run, in order.
fn run_page(page: &Path) {
    let name = page
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    let text = std::fs::read_to_string(page).expect("page");
    let dir = tempfile::tempdir().expect("tempdir");
    super::os::copy_dir(&repo().join("recipes"), &dir.path().join("recipes"));
    for line in text.lines() {
        let Some(from) = line
            .strip_prefix("<!-- guide: files of ")
            .and_then(|rest| rest.strip_suffix(" -->"))
        else {
            continue;
        };
        let other = std::fs::read_to_string(page.with_file_name(from))
            .unwrap_or_else(|e| panic!("{name}: {from}: {e}"));
        for block in blocks(&other) {
            if let Some(file) = block
                .info
                .split_whitespace()
                .find_map(|w| w.strip_prefix("file="))
            {
                let path = dir.path().join(file);
                std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                std::fs::write(&path, &block.text).expect("write");
            }
        }
    }
    for block in blocks(&text) {
        let mut words = block.info.split_whitespace();
        let language = words.next().unwrap_or_default();
        let file = block
            .info
            .split_whitespace()
            .find_map(|w| w.strip_prefix("file="));
        if let Some(file) = file {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, &block.text).expect("write");
            continue;
        }
        if let Some(file) = block
            .info
            .split_whitespace()
            .find_map(|w| w.strip_prefix("expect="))
        {
            let held = std::fs::read_to_string(dir.path().join(file))
                .unwrap_or_else(|e| panic!("{name}:{}: {file}: {e}", block.line));
            let lines: Vec<String> = held.lines().map(squeezed).collect();
            let mut from = 0;
            for want in block.text.lines().map(squeezed) {
                if want == "…" || want.is_empty() {
                    continue;
                }
                let at = lines[from..]
                    .iter()
                    .position(|line| matches(line, &want))
                    .unwrap_or_else(|| {
                        panic!("{name}:{}: {file} has no line {want:?} where the page shows it\n{held}", block.line)
                    });
                from += at + 1;
            }
            continue;
        }
        if language != "console" {
            continue;
        }
        let fails = words.any(|w| w == "fails");
        for (args, wants) in commands(&block.text, &name, block.line) {
            let out = Command::new(env!("CARGO_BIN_EXE_gaia"))
                .args(&args)
                .current_dir(dir.path())
                .env("GAIA_STORE", dir.path().join("store"))
                .env_remove("XDG_CACHE_HOME")
                .env_remove("GAIA_CPUS")
                .env_remove("GAIA_BUILDROOT_DL")
                .output()
                .expect("runs");
            let printed = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            println!("$ gaia {}\n{printed}", args.join(" "));
            assert_eq!(
                out.status.success(),
                !fails,
                "{name}:{}: `gaia {}` {}\n{printed}",
                block.line,
                args.join(" "),
                if fails { "passed" } else { "failed" }
            );
            // A terminal interleaves the two streams; each keeps its own
            // order, so a line is looked for after the last one found in
            // the same stream.
            let streams: [Vec<String>; 2] = [&out.stdout, &out.stderr].map(|bytes| {
                String::from_utf8_lossy(bytes)
                    .lines()
                    .map(squeezed)
                    .collect()
            });
            let mut from = [0usize; 2];
            for want in &wants {
                if want == "…" || want.is_empty() {
                    continue;
                }
                let found = (0..2).find_map(|s| {
                    streams[s][from[s]..]
                        .iter()
                        .position(|line| matches(line, want))
                        .map(|at| (s, at))
                });
                let Some((s, at)) = found else {
                    panic!(
                        "{name}:{}: `gaia {}` printed no line {want:?} after the lines matched before it\n{printed}",
                        block.line,
                        args.join(" ")
                    );
                };
                from[s] += at + 1;
            }
        }
    }
}

#[test]
fn every_guide_page_runs() {
    let mut pages: Vec<PathBuf> = std::fs::read_dir(repo().join("docs/guide"))
        .expect("docs/guide")
        .map(|e| e.expect("entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    pages.sort();
    assert!(!pages.is_empty());
    for page in &pages {
        run_page(page);
    }
}

/// Every relative link of a guide page names a file that is there.
#[test]
fn every_guide_link_is_there() {
    let guide = repo().join("docs/guide");
    for entry in std::fs::read_dir(&guide).expect("docs/guide") {
        let page = entry.expect("entry").path();
        if page.extension().is_none_or(|e| e != "md") {
            continue;
        }
        let text = std::fs::read_to_string(&page).expect("page");
        for (at, _) in text.match_indices("](") {
            let rest = &text[at + 2..];
            let target = &rest[..rest.find(')').expect("a closed link")];
            let file = target.split('#').next().unwrap_or_default();
            if file.is_empty() || file.contains("://") {
                continue;
            }
            assert!(
                guide.join(file).exists(),
                "{}: links {target}, which is not there",
                page.display()
            );
        }
    }
}

#[test]
fn a_wildcard_line_matches_what_it_says() {
    assert!(matches(
        "files.firmware /x/store/objects/file/cc/cc43",
        "files.firmware /…/store/objects/file/…"
    ));
    assert!(!matches("files.firmware", "files.data …"));
    assert!(matches(
        &squeezed("ok  product  product.toml"),
        "ok product product.toml"
    ));
    assert!(!matches(
        "ok product product.toml extra",
        "ok product product.toml"
    ));
    assert_eq!(
        shell_words("gaia plan product.toml --setting 'a.b=x y'"),
        ["gaia", "plan", "product.toml", "--setting", "a.b=x y"]
    );
}
