//! `gaia.firmware.espflash`: a firmware ELF packed into a single merged
//! flashable binary image via a pinned `espflash` tool.
//!
//! Calls `espflash save-image --skip-update-check --merge` with the chip and
//! flash parameters stated in the product/board descriptions. Does not
//! reimplement ESP-IDF image headers, segment checksums, bootloaders, or
//! partition tables; `espflash` owns the wire format and its reported version
//! (`espflash --version`) is recorded in the step key.
//!
//! - **Inputs:** a stored `tree` holding the ELF (e.g. `bin/<name>` from a
//!   builder, or a file inside a path source) plus optional custom
//!   `bootloader` binary and `partition_table` CSV inside the same tree.
//! - **Keying:** keyed on `espflash --version`, every chip/flash/budget
//!   setting, the ELF's content digest, and the digests of any named
//!   bootloader and partition-table files.
//! - **Size check:** verifies the merged `.bin` is non-empty, fits within
//!   `flash_size` (when stated), and fits within `max_bytes` (when > 0)
//!   before committing the artifact to the store.

use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store, Tool};
use gaia_store::file_digest;
use gaia_types::{Artifact, ArtifactKind, Tree};
use std::path::{Component, Path, PathBuf};

const NAME: &str = "gaia.firmware.espflash";
/// Bump when the invocation or output format changes.
const RECIPE_VERSION: u32 = 1;
const OUTPUT_FILE: &str = "firmware.bin";

/// Validated `espflash save-image --merge` parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub chip: String,
    pub flash_size: String,
    pub flash_mode: String,
    pub flash_freq: String,
    pub xtal_freq: String,
    pub min_chip_rev: String,
    pub skip_padding: bool,
    pub ignore_app_descriptor: bool,
    pub partition_table_offset: String,
    pub max_bytes: u64,
}

impl Options {
    /// Validates every option token before running `espflash`.
    #[allow(clippy::too_many_arguments)]
    pub fn parse(
        chip: &str,
        flash_size: &str,
        flash_mode: &str,
        flash_freq: &str,
        xtal_freq: &str,
        min_chip_rev: &str,
        skip_padding: bool,
        ignore_app_descriptor: bool,
        partition_table_offset: &str,
        max_bytes: u64,
    ) -> Result<Self, String> {
        let chip = chip.trim();
        if chip.is_empty() {
            return Err("`chip` must be set (for example, `esp32c5` or `esp32s3`)".into());
        }
        check_token("chip", chip)?;
        let flash_size = flash_size.trim();
        if !flash_size.is_empty() && parse_flash_size_bytes(flash_size).is_none() {
            return Err(format!(
                "`flash_size` `{flash_size}` is not a valid flash size (use e.g. `4mb`, `16mb`, `512kb`)"
            ));
        }
        let flash_mode = flash_mode.trim();
        if !flash_mode.is_empty() && !matches!(flash_mode, "qio" | "qout" | "dio" | "dout") {
            return Err(format!(
                "`flash_mode` `{flash_mode}` is not one of qio, qout, dio, dout"
            ));
        }
        let flash_freq = flash_freq.trim();
        if !flash_freq.is_empty() {
            check_freq("flash_freq", flash_freq)?;
        }
        let xtal_freq = xtal_freq.trim();
        if !xtal_freq.is_empty() {
            check_freq("xtal_freq", xtal_freq)?;
        }
        let min_chip_rev = min_chip_rev.trim();
        if !min_chip_rev.is_empty() {
            check_chip_rev(min_chip_rev)?;
        }
        let partition_table_offset = partition_table_offset.trim();
        if !partition_table_offset.is_empty() {
            check_offset(partition_table_offset)?;
        }
        Ok(Self {
            chip: chip.to_string(),
            flash_size: flash_size.to_string(),
            flash_mode: flash_mode.to_string(),
            flash_freq: flash_freq.to_string(),
            xtal_freq: xtal_freq.to_string(),
            min_chip_rev: min_chip_rev.to_string(),
            skip_padding,
            ignore_app_descriptor,
            partition_table_offset: partition_table_offset.to_string(),
            max_bytes,
        })
    }

    /// Capacity in bytes implied by `flash_size`, when set.
    pub fn flash_size_bytes(&self) -> Option<u64> {
        if self.flash_size.is_empty() {
            None
        } else {
            parse_flash_size_bytes(&self.flash_size)
        }
    }

    /// Arguments to `espflash` for `save-image --merge`.
    pub fn args(
        &self,
        elf: &Path,
        out: &Path,
        bootloader: Option<&Path>,
        partition_table: Option<&Path>,
    ) -> Vec<String> {
        let mut args = vec![
            "save-image".to_string(),
            "--skip-update-check".into(),
            "--chip".into(),
            self.chip.clone(),
            "--merge".into(),
        ];
        if !self.flash_size.is_empty() {
            args.extend(["--flash-size".into(), self.flash_size.clone()]);
        }
        if !self.flash_mode.is_empty() {
            args.extend(["--flash-mode".into(), self.flash_mode.clone()]);
        }
        if !self.flash_freq.is_empty() {
            args.extend(["--flash-freq".into(), self.flash_freq.clone()]);
        }
        if !self.xtal_freq.is_empty() {
            args.extend(["--xtal-freq".into(), self.xtal_freq.clone()]);
        }
        if !self.min_chip_rev.is_empty() {
            args.extend(["--min-chip-rev".into(), self.min_chip_rev.clone()]);
        }
        if self.skip_padding {
            args.push("--skip-padding".into());
        }
        if self.ignore_app_descriptor {
            args.push("--ignore-app-descriptor".into());
        }
        if let Some(path) = bootloader {
            args.extend(["--bootloader".into(), path.display().to_string()]);
        }
        if let Some(path) = partition_table {
            args.extend(["--partition-table".into(), path.display().to_string()]);
        }
        if !self.partition_table_offset.is_empty() {
            args.extend([
                "--partition-table-offset".into(),
                self.partition_table_offset.clone(),
            ]);
        }
        args.push(elf.display().to_string());
        args.push(out.display().to_string());
        args
    }
}

/// Parses an `espflash` flash-size string (`256kb`, `4mb`, `16mb`, ...) into
/// bytes.
pub fn parse_flash_size_bytes(text: &str) -> Option<u64> {
    let (digits, unit) = if let Some(d) = text.strip_suffix("kb") {
        (d, 1024u64)
    } else {
        (text.strip_suffix("mb")?, 1024u64 * 1024)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u64 = digits.parse().ok()?;
    if n == 0 {
        return None;
    }
    n.checked_mul(unit)
}

fn check_token(field: &str, value: &str) -> Result<(), String> {
    let ok = !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{field}` `{value}` must contain only lowercase ASCII letters and digits"
        ))
    }
}

fn check_freq(field: &str, value: &str) -> Result<(), String> {
    let Some(digits) = value.strip_suffix("mhz") else {
        return Err(format!(
            "`{field}` `{value}` must be a frequency in MHz (for example, `40mhz` or `80mhz`)"
        ));
    };
    let ok = !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.parse::<u32>().is_ok_and(|n| n > 0);
    if ok {
        Ok(())
    } else {
        Err(format!(
            "`{field}` `{value}` must be a positive frequency in MHz"
        ))
    }
}

fn check_chip_rev(value: &str) -> Result<(), String> {
    let Some((major, minor)) = value.split_once('.') else {
        return Err(format!(
            "`min_chip_rev` `{value}` must be in `major.minor` format (for example, `0.0` or `3.0`)"
        ));
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if digits(major) && digits(minor) {
        Ok(())
    } else {
        Err(format!(
            "`min_chip_rev` `{value}` must be in `major.minor` format"
        ))
    }
}

fn check_offset(value: &str) -> Result<(), String> {
    let parsed = if let Some(hex) = value
        .strip_prefix("0x")
        .or_else(|| value.strip_prefix("0X"))
    {
        !hex.is_empty() && u64::from_str_radix(hex, 16).is_ok()
    } else {
        !value.is_empty() && value.parse::<u64>().is_ok()
    };
    if parsed {
        Ok(())
    } else {
        Err(format!(
            "`partition_table_offset` `{value}` must be a decimal or `0x`-prefixed hex address"
        ))
    }
}

/// Validates a plain relative path inside a stored tree (no leading `/`, no `.` or `..`).
fn plain_relative(field: &str, rel: &str) -> Result<PathBuf, String> {
    let path = Path::new(rel);
    let plain = !rel.is_empty()
        && path
            .components()
            .all(|part| matches!(part, Component::Normal(_)));
    if plain {
        Ok(path.to_path_buf())
    } else {
        Err(format!(
            "`{field}` `{rel}` must be a plain relative path inside the input tree"
        ))
    }
}

/// Resolves the ELF file inside `root`: either the explicit relative path
/// `elf`, or (when empty) the single regular file under `bin/` or `root`.
pub fn resolve_elf(root: &Path, elf: &str) -> Result<(String, PathBuf), String> {
    let elf = elf.trim();
    if !elf.is_empty() {
        let rel = plain_relative("elf", elf)?;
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
    let mut found: Vec<String> = Vec::new();
    let entries = std::fs::read_dir(&search_dir)
        .map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("reading {}: {e}", search_dir.display()))?;
        let path = entry.path();
        if path.is_file() {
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

/// Resolves an optional file (`bootloader` or `partition_table`) inside `root`.
fn resolve_optional_file(
    root: &Path,
    field: &str,
    rel: &str,
) -> Result<Option<(String, PathBuf)>, String> {
    let rel = rel.trim();
    if rel.is_empty() {
        return Ok(None);
    }
    let path = plain_relative(field, rel)?;
    let full = root.join(&path);
    if !full.is_file() {
        return Err(format!(
            "`{field}` `{rel}` is not a file in the input tree ({})",
            root.display()
        ));
    }
    Ok(Some((path.to_string_lossy().into_owned(), full)))
}

/// Checks the generated merged image size against `flash_size` and `max_bytes`.
pub fn check_size(
    actual: u64,
    flash_size_bytes: Option<u64>,
    max_bytes: u64,
) -> Result<(), String> {
    if actual == 0 {
        return Err("espflash produced an empty image".into());
    }
    if let Some(cap) = flash_size_bytes
        && actual > cap
    {
        return Err(format!(
            "merged image is {actual} bytes, over flash_size ({cap} bytes) by {} bytes",
            actual - cap
        ));
    }
    if max_bytes > 0 && actual > max_bytes {
        return Err(format!(
            "merged image is {actual} bytes, over max_bytes ({max_bytes} bytes) by {} bytes",
            actual - max_bytes
        ));
    }
    Ok(())
}

fn tool_version(espflash: &str) -> Result<String, String> {
    let out = std::process::Command::new(espflash)
        .arg("--version")
        .env_clear()
        .output()
        .map_err(|e| format!("{espflash} --version: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{espflash} --version exited {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if text.is_empty() {
        return Err(format!("{espflash} --version printed no version"));
    }
    Ok(text)
}

/// Packs an ELF from `tree` into a single merged flashable `.bin` artifact
/// using the pinned `espflash` tool.
#[node(
    id = "gaia.firmware.espflash",
    inputs(
        store,
        espflash,
        tree,
        elf,
        chip,
        flash_size,
        flash_mode,
        flash_freq,
        xtal_freq,
        min_chip_rev,
        skip_padding,
        ignore_app_descriptor,
        bootloader,
        bootloader_bin,
        partition_table,
        table,
        partition_table_offset,
        max_bytes
    ),
    outputs(image)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_espflash(
    store: &str,
    espflash: &str,
    tree: Tree,
    elf: &str,
    chip: &str,
    flash_size: &str,
    flash_mode: &str,
    flash_freq: &str,
    xtal_freq: &str,
    min_chip_rev: &str,
    skip_padding: bool,
    ignore_app_descriptor: bool,
    bootloader: &str,
    bootloader_bin: Option<&Artifact>,
    partition_table: &str,
    table: Option<&Artifact>,
    partition_table_offset: &str,
    max_bytes: u64,
    cx: &Ctx,
) -> Result<Artifact, StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let options = Options::parse(
        chip,
        flash_size,
        flash_mode,
        flash_freq,
        xtal_freq,
        min_chip_rev,
        skip_padding,
        ignore_app_descriptor,
        partition_table_offset,
        max_bytes,
    )
    .map_err(fail)?;
    let tree_dir = tree
        .object
        .path_in(&store)
        .ok_or_else(|| fail("input tree is not in the store".into()))?;
    let (elf_rel, elf_path) = resolve_elf(&tree_dir, elf).map_err(fail)?;
    let mut bootloader_file =
        resolve_optional_file(&tree_dir, "bootloader", bootloader).map_err(fail)?;
    // A bootloader from elsewhere than the tree (a file of a source).
    if let Some(bin) = bootloader_bin {
        if bootloader_file.is_some() {
            return Err(fail(
                "both `bootloader` (a path in the tree) and `bootloader_bin` (an artifact) name a bootloader: give one".into(),
            ));
        }
        let object = bin
            .object
            .object_ref()
            .ok_or_else(|| fail("the `bootloader_bin` artifact is not in the store".into()))?;
        bootloader_file = Some(("@bootloader".to_string(), store.path(&object)));
    }
    let mut partition_table_file =
        resolve_optional_file(&tree_dir, "partition_table", partition_table).map_err(fail)?;
    // A table made by another step (`gaia.firmware.partition-plan`'s `bin`
    // or `csv`): espflash reads either form from its path.
    if let Some(table) = table {
        if partition_table_file.is_some() {
            return Err(fail(
                "both `partition_table` (a path in the tree) and `table` (an artifact) name a partition table: give one".into(),
            ));
        }
        let object = table
            .object
            .object_ref()
            .ok_or_else(|| fail("the `table` artifact is not in the store".into()))?;
        partition_table_file = Some(("@table".to_string(), store.path(&object)));
    }

    let version = tool_version(espflash).map_err(fail)?;
    let elf_digest = file_digest(&elf_path).map_err(|e| fail(format!("elf `{elf_rel}`: {e}")))?;

    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("espflash", &version)
        .config("elf", &elf_rel)
        .config("chip", &options.chip)
        .config("flash_size", &options.flash_size)
        .config("flash_mode", &options.flash_mode)
        .config("flash_freq", &options.flash_freq)
        .config("xtal_freq", &options.xtal_freq)
        .config("min_chip_rev", &options.min_chip_rev)
        .config("skip_padding", if options.skip_padding { "1" } else { "0" })
        .config(
            "ignore_app_descriptor",
            if options.ignore_app_descriptor {
                "1"
            } else {
                "0"
            },
        )
        .config("partition_table_offset", &options.partition_table_offset)
        .config("max_bytes", options.max_bytes.to_string())
        .input("elf", elf_digest);

    if let Some((rel, path)) = &bootloader_file {
        let digest = file_digest(path).map_err(|e| fail(format!("bootloader `{rel}`: {e}")))?;
        key = key.config("bootloader", rel).input("bootloader", digest);
    }
    if let Some((rel, path)) = &partition_table_file {
        let digest =
            file_digest(path).map_err(|e| fail(format!("partition_table `{rel}`: {e}")))?;
        key = key
            .config("partition_table", rel)
            .input("partition_table", digest);
    }

    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[("image", Path::new(OUTPUT_FILE))],
        |work| {
            let out = work.dir().join(OUTPUT_FILE);
            let args = options.args(
                &elf_path,
                &out,
                bootloader_file.as_ref().map(|(_, p)| p.as_path()),
                partition_table_file.as_ref().map(|(_, p)| p.as_path()),
            );
            let tool = Tool::new(espflash)
                .args(&args)
                .env("SOURCE_DATE_EPOCH", "0")
                .env("TZ", "UTC");
            work.run(&tool)?;
            let meta = std::fs::metadata(&out)
                .map_err(|e| fail(format!("espflash did not write {OUTPUT_FILE}: {e}")))?;
            check_size(meta.len(), options.flash_size_bytes(), options.max_bytes).map_err(fail)
        },
    )?;

    Ok(Artifact {
        kind: ArtifactKind::parse("bin"),
        object: made.outputs["image"].into(),
    })
}

/// The node, for a registry.
pub const NODES: [&NodeRecord; 1] = [&FIRMWARE_ESPFLASH_NODE];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_validate_and_build_args() {
        let opts = Options::parse(
            "esp32c5", "4mb", "dio", "40mhz", "48mhz", "0.0", true, false, "0x8000", 4_194_304,
        )
        .expect("valid options");
        assert_eq!(opts.flash_size_bytes(), Some(4 * 1024 * 1024));
        let args = opts.args(
            Path::new("/in/app"),
            Path::new("/out/firmware.bin"),
            Some(Path::new("/in/boot.bin")),
            Some(Path::new("/in/partitions.csv")),
        );
        assert_eq!(
            args,
            [
                "save-image",
                "--skip-update-check",
                "--chip",
                "esp32c5",
                "--merge",
                "--flash-size",
                "4mb",
                "--flash-mode",
                "dio",
                "--flash-freq",
                "40mhz",
                "--xtal-freq",
                "48mhz",
                "--min-chip-rev",
                "0.0",
                "--skip-padding",
                "--bootloader",
                "/in/boot.bin",
                "--partition-table",
                "/in/partitions.csv",
                "--partition-table-offset",
                "0x8000",
                "/in/app",
                "/out/firmware.bin",
            ]
        );
    }

    #[test]
    fn invalid_options_are_refused() {
        assert!(Options::parse("", "", "", "", "", "", true, false, "", 0).is_err());
        assert!(Options::parse("--bad", "", "", "", "", "", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "4gb", "", "", "", "", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "", "octal", "", "", "", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "", "", "40", "", "", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "", "", "", "0mhz", "", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "", "", "", "", "v1", true, false, "", 0).is_err());
        assert!(Options::parse("esp32c5", "", "", "", "", "", true, false, "nope", 0).is_err());
    }

    #[test]
    fn flash_size_bytes_parses_kb_and_mb() {
        assert_eq!(parse_flash_size_bytes("256kb"), Some(256 * 1024));
        assert_eq!(parse_flash_size_bytes("4mb"), Some(4 * 1024 * 1024));
        assert_eq!(parse_flash_size_bytes("16mb"), Some(16 * 1024 * 1024));
        assert_eq!(parse_flash_size_bytes("0mb"), None);
        assert_eq!(parse_flash_size_bytes("4m"), None);
    }

    #[test]
    fn check_size_enforces_flash_size_and_max_bytes() {
        assert!(check_size(0, Some(4096), 0).is_err());
        assert!(check_size(4096, Some(4096), 4096).is_ok());
        let err = check_size(5000, Some(4096), 0).expect_err("over flash_size");
        assert!(err.contains("flash_size"), "{err}");
        let err = check_size(3000, Some(4096), 2048).expect_err("over max_bytes");
        assert!(err.contains("max_bytes"), "{err}");
    }

    #[test]
    fn resolve_elf_handles_explicit_auto_and_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir_all(dir.path().join("bin")).expect("mkdir");
        std::fs::write(dir.path().join("bin/demo"), b"elf").expect("write");

        let (rel, _) = resolve_elf(dir.path(), "").expect("auto-picks single bin/");
        assert_eq!(rel, "bin/demo");

        let (rel, _) = resolve_elf(dir.path(), "bin/demo").expect("explicit path");
        assert_eq!(rel, "bin/demo");

        assert!(resolve_elf(dir.path(), "../escape").is_err());
        assert!(resolve_elf(dir.path(), "/etc/passwd").is_err());
        assert!(resolve_elf(dir.path(), "bin/missing").is_err());

        std::fs::write(dir.path().join("bin/other"), b"elf2").expect("write");
        let err = resolve_elf(dir.path(), "").expect_err("ambiguous");
        assert!(err.contains("multiple files"), "{err}");
    }
}
