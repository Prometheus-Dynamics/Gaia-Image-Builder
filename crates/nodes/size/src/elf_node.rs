//! `gaia.size.elf`: bare-metal ELF section & symbol size checker/reporter.
//!
//! Reads an ELF file from a stored `tree`, computes deterministic `.text`,
//! `.rodata`, `.data`, and `.bss` totals (`flash_bytes`, `ram_bytes`) plus the
//! top-N largest symbols, enforces optional `max_flash_bytes` and
//! `max_ram_bytes` budgets, and emits both `elf-size.json` (`report`) and
//! `elf-size.txt` (`summary`).

use crate::elf::{
    analyze_excluding, check_budget, check_float_abi, check_forbidden_symbols, check_section_caps,
    check_target, parse_forbid_patterns, parse_ram_exclude, parse_section_caps, render_text,
};
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::{Component, Path, PathBuf};

const NAME: &str = "gaia.size.elf";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "elf-size.json";
const SUMMARY_FILE: &str = "elf-size.txt";

fn plain_relative(rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    let plain = !rel.is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(path.to_path_buf())
    } else {
        Err(format!(
            "`elf` `{rel}` must be a plain relative path inside the input tree"
        ))
    }
}

/// Resolves the ELF file inside `root`: explicit relative path `elf`, or (when
/// empty) the single regular file under `bin/` or `root`.
pub fn resolve_elf(root: &Path, elf: &str) -> Result<(String, PathBuf), String> {
    let elf = elf.trim();
    if !elf.is_empty() {
        let rel = plain_relative(elf)?;
        let full = root.join(&rel);
        if !full.is_file() {
            return Err(format!(
                "`elf` `{elf}` is not a file in the input tree ({})",
                root.display()
            ));
        }
        return Ok((rel.to_string_lossy().into_owned(), full));
    }
    let bin_dir = root.join("bin");
    let (search_dir, prefix) = if bin_dir.is_dir() {
        (bin_dir, "bin/")
    } else {
        (root.to_path_buf(), "")
    };
    let mut found = Vec::new();
    let entries = std::fs::read_dir(&search_dir)
        .map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
        if entry.path().is_file() {
            found.push(format!("{prefix}{}", entry.file_name().to_string_lossy()));
        }
    }
    found.sort();
    match found.as_slice() {
        [only] => Ok((only.clone(), root.join(only))),
        [] => Err(format!(
            "no ELF file found in {} (set `elf` to its path inside the tree)",
            search_dir.display()
        )),
        many => Err(format!(
            "multiple files in {} ({}): set `elf` to choose one",
            search_dir.display(),
            many.join(", ")
        )),
    }
}

/// Checks an ELF file's target architecture (`target_triple`), float ABI
/// (`expected_float_abi`), forbidden symbols (`forbid_symbols`), per-section
/// memory-bank caps (`section_caps`), and flash/static-RAM budgets, and emits
/// JSON + text size reports.
#[node(
    id = "gaia.size.elf",
    inputs(
        store,
        tree,
        elf,
        target_triple,
        expected_float_abi,
        forbid_symbols,
        section_caps,
        max_flash_bytes,
        max_ram_bytes,
        ram_exclude,
        top_symbols
    ),
    outputs(report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn size_elf(
    store: &str,
    tree: Tree,
    elf: &str,
    target_triple: &str,
    expected_float_abi: &str,
    forbid_symbols: &str,
    section_caps: &str,
    max_flash_bytes: u64,
    max_ram_bytes: u64,
    ram_exclude: &str,
    top_symbols: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let tree_dir = tree
        .object
        .path_in(&store)
        .ok_or_else(|| fail("input tree is not in the store".into()))?;
    let (elf_rel, elf_path) = resolve_elf(&tree_dir, elf).map_err(fail)?;
    let digest = file_digest(&elf_path).map_err(|e| fail(format!("elf `{elf_rel}`: {e}")))?;
    let top_n = usize::try_from(top_symbols).unwrap_or(usize::MAX);
    let triple = target_triple.trim();
    let float_abi = expected_float_abi.trim().to_ascii_lowercase();
    let forbidden = parse_forbid_patterns(forbid_symbols);
    let caps = parse_section_caps(section_caps).map_err(fail)?;
    let out_of_ram = parse_ram_exclude(ram_exclude);

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("elf", &elf_rel)
        .config("max_flash_bytes", max_flash_bytes.to_string())
        .config("max_ram_bytes", max_ram_bytes.to_string())
        .config("top_symbols", top_symbols.to_string())
        .input("elf", digest);
    if !triple.is_empty() {
        key = key.config("target_triple", triple);
    }
    if !float_abi.is_empty() {
        key = key.config("expected_float_abi", &float_abi);
    }
    if !forbidden.is_empty() {
        key = key.config("forbid_symbols", forbidden.join(","));
    }
    if !out_of_ram.is_empty() {
        key = key.config("ram_exclude", out_of_ram.join(","));
    }
    if !caps.is_empty() {
        let canonical: Vec<String> = caps
            .iter()
            .map(|c| format!("{}={}", c.pattern, c.max_bytes))
            .collect();
        key = key.config("section_caps", canonical.join(","));
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let bytes =
                std::fs::read(&elf_path).map_err(|e| fail(format!("reading `{elf_rel}`: {e}")))?;
            let report = analyze_excluding(&elf_rel, &digest.hex(), &bytes, top_n, &out_of_ram)
                .map_err(fail)?;
            check_target(&report, triple).map_err(fail)?;
            check_float_abi(&report, &float_abi).map_err(fail)?;
            check_forbidden_symbols(&elf_rel, &bytes, &forbidden).map_err(fail)?;
            check_section_caps(&elf_rel, &report, &bytes, &caps).map_err(fail)?;
            check_budget(&report, max_flash_bytes, max_ram_bytes).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing report: {e}")))?;
            std::fs::write(work.dir().join(REPORT_FILE), json)
                .map_err(|e| fail(format!("writing {REPORT_FILE}: {e}")))?;
            let text = render_text(&report);
            std::fs::write(work.dir().join(SUMMARY_FILE), text)
                .map_err(|e| fail(format!("writing {SUMMARY_FILE}: {e}")))
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("text"),
            object: made.outputs["summary"].into(),
        },
    ))
}
