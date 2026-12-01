//! The `gaia lock` command line, shared by the `gaia-lock` binary and
//! `gaia lock`.
//!
//! `<product.toml> [--lock FILE] [--update SOURCE]... [--check]
//! [--tool NAME=PATH]... [--store DIR]`
//!
//! Exit status: 0 done (or, with `--check`, the lock matches), 1 a source
//! did not resolve (or the lock doesn't match), 2 the command line or a
//! description is wrong.

use crate::{Options, Recorder, Tools, describe, lock_path, lock_recording, no_recorder, wants};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const HELP: &str = "\
gaia lock: resolve every source a product names and write its lock

usage: gaia lock <product.toml> [--lock FILE] [--update SOURCE]... [--check]
                 [--tool NAME=PATH]... [--store DIR] [--git-local URL=PATH]...

  --lock FILE       the lock (default: gaia.lock next to the product)
  --update SOURCE   resolve SOURCE again (a name such as `kernel.src`)
  --check           write nothing and run nothing; exit 1 unless the lock
                    matches the descriptions and each directory source
                    still holds the files it was locked with
  --tool NAME=PATH  a program: git and curl resolve sources; the others
                    (bwrap, podman, ...) run a prefetch to record it
                    (default: found on PATH)
  --store DIR       the store a prefetch runs in (default: as gaia build)
  --git-local URL=PATH
                    a clone on this machine holding commits of URL, which a
                    prefetch's git sources are fetched from before the remote
                    (as gaia build); never recorded in the lock
";

/// Runs the command on `words` (the words after `lock`). An error is the
/// exit status and the message.
pub fn run(words: &[String]) -> Result<(), (u8, String)> {
    run_with(words, &no_recorder)
}

/// [`run`], recording each prefetch that needs it with `recorder`.
pub fn run_with(words: &[String], recorder: Recorder<'_>) -> Result<(), (u8, String)> {
    let usage = |m: String| (2u8, m);
    let mut others: BTreeMap<String, String> = BTreeMap::new();
    let mut store = None;
    let mut git_local: Vec<(String, String)> = Vec::new();
    let mut product = None;
    let mut lock_file = None;
    let mut update = Vec::new();
    let mut check = false;
    let mut git = None;
    let mut curl = None;
    let mut words = words.iter().cloned();
    while let Some(word) = words.next() {
        let mut value = |flag: &str| {
            words
                .next()
                .filter(|v| !v.starts_with("--"))
                .ok_or_else(|| usage(format!("{flag} needs a value")))
        };
        match word.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return Ok(());
            }
            "--lock" => lock_file = Some(PathBuf::from(value("--lock")?)),
            "--update" => update.push(value("--update")?),
            "--check" => check = true,
            "--store" => store = Some(PathBuf::from(value("--store")?)),
            "--git-local" => {
                let pair = value("--git-local")?;
                match pair.rsplit_once('=') {
                    Some((url, path)) if !url.is_empty() && !path.is_empty() => {
                        git_local.push((url.to_string(), path.to_string()));
                    }
                    _ => {
                        return Err(usage(format!("--git-local takes URL=PATH, not `{pair}`")));
                    }
                }
            }
            "--tool" => {
                let pair = value("--tool")?;
                match pair.split_once('=') {
                    Some(("git", path)) if !path.is_empty() => git = Some(PathBuf::from(path)),
                    Some(("curl", path)) if !path.is_empty() => curl = Some(PathBuf::from(path)),
                    Some((name, path)) if !name.is_empty() && !path.is_empty() => {
                        others.insert(name.to_string(), path.to_string());
                    }
                    _ => {
                        return Err(usage(format!("--tool takes NAME=PATH, not `{pair}`")));
                    }
                }
            }
            flag if flag.starts_with('-') => return Err(usage(format!("unknown flag `{flag}`"))),
            _ if product.is_some() => return Err(usage(format!("`{word}`: one product only"))),
            _ => product = Some(PathBuf::from(word)),
        }
    }
    let product = product.ok_or_else(|| usage("give a product.toml; see --help".into()))?;
    if check && !update.is_empty() {
        return Err(usage("--check writes nothing; drop --update".into()));
    }
    let scratch = std::env::temp_dir().join(format!("gaia-lock-{}", std::process::id()));
    let options = Options {
        product,
        lock: lock_file,
        update,
        tools: Tools {
            git: git
                .or_else(|| on_path("git"))
                .unwrap_or_else(|| "git".into()),
            curl: curl
                .or_else(|| on_path("curl"))
                .unwrap_or_else(|| "curl".into()),
        },
        scratch: scratch.clone(),
    };
    let path = lock_path(&options);
    // Alone with the lock for the whole run; `--check` only reads it. The
    // note names the run by its product and what it updates, nothing more.
    let _guard = if check {
        gaia_lock::guard::read(&path)
    } else {
        let mut command = format!("gaia lock {}", options.product.display());
        for name in &options.update {
            command.push_str(&format!(" --update {name}"));
        }
        gaia_lock::guard::write(&path, &command)
    }
    .map_err(|e| (1, e))?;

    let wanted = wants(&options.product).map_err(usage)?;
    if let Some(name) = options
        .update
        .iter()
        .find(|name| !wanted.iter().any(|(n, _)| n == *name))
    {
        let names: Vec<&str> = wanted.iter().map(|(n, _)| n.as_str()).collect();
        return Err(usage(format!(
            "no source `{name}`; the descriptions name: {}",
            names.join(", ")
        )));
    }

    if check {
        let lock = gaia_lock::Lock::read(&path).map_err(|e| (1, e.to_string()))?;
        let trees = crate::changed_trees(&lock, &wanted, &options.product).map_err(|e| (1, e))?;
        let mut text = match lock.check(wanted.iter().map(|(n, w)| (n.as_str(), w))) {
            Ok(()) if trees.is_empty() => {
                println!("{} matches the descriptions", path.display());
                return Ok(());
            }
            Ok(()) => "the lock does not match the descriptions; run `gaia lock`".to_string(),
            Err(e) => e.to_string(),
        };
        for (name, locked, now) in &trees {
            text.push_str(&format!(
                "\n  changed since locked: {name} ({locked} -> {now})"
            ));
        }
        return Err((1, text));
    }

    std::fs::create_dir_all(&scratch).map_err(|e| (1, format!("{}: {e}", scratch.display())))?;
    let mut tools = others;
    tools.insert("git".into(), options.tools.git.display().to_string());
    tools.insert("curl".into(), options.tools.curl.display().to_string());
    let result = lock_recording(&options, recorder, &tools, store.as_deref(), &git_local);
    let _ = std::fs::remove_dir_all(&scratch);
    let (lock, changes) = result.map_err(|e| (1, e))?;
    for line in describe(&changes) {
        println!("{line}");
    }
    if changes.is_empty() && path.exists() {
        println!("{} is up to date", path.display());
    } else {
        lock.write(&path).map_err(|e| (1, e.to_string()))?;
        println!("wrote {}", path.display());
    }
    Ok(())
}

fn on_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|path| path.is_file())
}
