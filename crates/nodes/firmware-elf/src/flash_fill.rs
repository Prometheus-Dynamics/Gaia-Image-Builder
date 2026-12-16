//! `gaia.firmware.flash-fill`: data partitions written into a merged
//! Espressif flash image, and the firmware slot cut out of it, with a report
//! of what each part takes of the flash (schema `gaia.flash-fill` v1).
//!
//! The merged image comes from `espflash` (`gaia.firmware.espflash`) given the
//! partition table that `gaia.firmware.partition-plan` compiled: its
//! bootloader, the table, and the firmware at the first app partition, with
//! `0xFF` in between. This step:
//!
//! - checks that the image's table is the plan's, entry for entry;
//! - checks that the image ends inside the firmware's partition
//!   (`app_partition`, or the first app partition), so the image is the
//!   firmware and nothing past it (espflash's `--skip-padding`);
//! - writes each data payload (`data_names` and `data_payloads`, in order) at
//!   the start of the data partition of that name, refusing one larger than its
//!   partition or one over bytes the image already holds;
//! - gives the firmware slot's bytes alone (`app`: what an OTA update writes
//!   to a slot) and the filled image (`image`, ending after its last written
//!   byte, gaps `0xFF`), which must fit the flash.
//!
//! The report (`flash-fill.json`) gives the flash's size, the layout's end
//! (the last partition's end), the firmware's bytes against its slot, each
//! payload's bytes against its partition, the image's bytes, and the bytes
//! used: everything before the firmware's and the payloads' partitions
//! (counted whole), the firmware and the payloads. `flash-fill.txt` is the
//! same in a few lines.

use daedalus::prelude::*;
use daedalus_cpu_author::FanIn;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_types::{Artifact, ArtifactKind, Tree};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::partition_plan::{
    CompiledPartitionEntry, PARTITION_TABLE_BIN_BYTES, PartitionPlanManifest,
};

const NAME: &str = "gaia.firmware.flash-fill";
const RECIPE_VERSION: u32 = 2;
const IMAGE_FILE: &str = "flash.bin";
const APP_FILE: &str = "app.bin";
const REPORT_FILE: &str = "flash-fill.json";
const SUMMARY_FILE: &str = "flash-fill.txt";

/// The report's schema name.
pub const FLASH_FILL_FORMAT: &str = "gaia.flash-fill";
/// The report's schema version.
pub const FLASH_FILL_VERSION: u32 = 1;

/// One part's bytes against its partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilledPart {
    pub partition: String,
    pub offset: u64,
    pub bytes: u64,
    pub partition_bytes: u64,
    pub free_bytes: u64,
}

/// `flash-fill.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FlashFillReport {
    pub format: String,
    pub version: u32,
    pub flash_bytes: u64,
    /// The end of the last partition: what the layout takes of the flash.
    pub layout_bytes: u64,
    /// The bytes before the firmware's partition and the filled ones (the
    /// bootloader, the table and the small partitions there), counted whole.
    pub fixed_bytes: u64,
    pub firmware: FilledPart,
    pub data: Vec<FilledPart>,
    /// The filled image's length.
    pub image_bytes: u64,
    /// `fixed_bytes`, the firmware's and every payload's bytes.
    pub used_bytes: u64,
}

/// What [`fill`] makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filled {
    pub image: Vec<u8>,
    pub app: Vec<u8>,
    pub report: FlashFillReport,
}

/// The table's 32-byte entries, up to the first that is not one.
fn entries(table: &[u8]) -> Vec<&[u8; 32]> {
    table
        .as_chunks::<32>()
        .0
        .iter()
        .take_while(|e| e[..2] == [0xAA, 0x50])
        .collect()
}

/// Fills `base` (a merged image) with `payloads` (partition name, bytes) by
/// the plan `plan` and its compiled table `table`. `flash_bytes` is the
/// flash's size; 0 takes the plan's.
pub fn fill(
    base: &[u8],
    plan: &PartitionPlanManifest,
    table: &[u8],
    app_partition: &str,
    payloads: &[(String, Vec<u8>)],
    flash_bytes: u64,
) -> Result<Filled, String> {
    let flash_bytes = if flash_bytes == 0 {
        plan.flash_size_bytes
    } else {
        flash_bytes
    };
    let layout_bytes = plan
        .partitions
        .iter()
        .map(|p| p.end_offset)
        .max()
        .unwrap_or(0);
    if layout_bytes > flash_bytes {
        return Err(format!(
            "the partitions end at {layout_bytes} bytes, past the flash's {flash_bytes}"
        ));
    }
    let at = usize::try_from(plan.table_offset).map_err(|_| "a table offset too large")?;
    let in_image = base
        .get(at..at + PARTITION_TABLE_BIN_BYTES)
        .ok_or_else(|| format!("the image ends before its partition table at {at:#x}"))?;
    if entries(in_image) != entries(table) {
        return Err(format!(
            "the image's partition table at {at:#x} is not the plan's: the image was packed with another table"
        ));
    }
    let wanted = app_partition.trim();
    let app: &CompiledPartitionEntry = plan
        .partitions
        .iter()
        .find(|p| p.kind_id == 0 && (wanted.is_empty() || p.name == wanted))
        .ok_or_else(|| match wanted {
            "" => "the plan has no app partition".to_string(),
            name => format!("the plan has no app partition `{name}`"),
        })?;
    let len = base.len() as u64;
    if len <= app.offset {
        return Err(format!(
            "the image ends at {len} bytes, before the firmware's partition `{}` at {:#x}",
            app.name, app.offset
        ));
    }
    if len > app.end_offset {
        return Err(format!(
            "the image runs to {len} bytes, past the end of the firmware's partition `{}` ({}): the firmware is larger than its slot, or the image was padded (pack it with skip_padding)",
            app.name, app.end_offset
        ));
    }
    let app_bytes = base[app.offset as usize..].to_vec();
    let mut image = base.to_vec();
    let mut data = Vec::with_capacity(payloads.len());
    for (name, bytes) in payloads {
        if data.iter().any(|d: &FilledPart| &d.partition == name) {
            return Err(format!("partition `{name}` is given two payloads"));
        }
        let part = plan
            .partitions
            .iter()
            .find(|p| &p.name == name)
            .ok_or_else(|| format!("the plan has no partition `{name}`"))?;
        if part.kind_id != 1 {
            return Err(format!("partition `{name}` is not a data partition"));
        }
        let size = bytes.len() as u64;
        if size > part.size_bytes {
            return Err(format!(
                "the payload for `{name}` is {size} bytes, and its partition holds {}",
                part.size_bytes
            ));
        }
        let (start, end) = (part.offset as usize, (part.offset + size) as usize);
        if image.len() > start
            && image[start..end.min(image.len())]
                .iter()
                .any(|&b| b != 0xFF)
        {
            return Err(format!(
                "partition `{name}` at {start:#x} already holds bytes in the image"
            ));
        }
        if image.len() < end {
            image.resize(end, 0xFF);
        }
        image[start..end].copy_from_slice(bytes);
        data.push(FilledPart {
            partition: name.clone(),
            offset: part.offset,
            bytes: size,
            partition_bytes: part.size_bytes,
            free_bytes: part.size_bytes - size,
        });
    }
    let image_bytes = image.len() as u64;
    if image_bytes > flash_bytes {
        return Err(format!(
            "the image is {image_bytes} bytes, past the flash's {flash_bytes}"
        ));
    }
    // What lies before the firmware and the payloads: the bootloader, the
    // table and the small partitions there (nvs, otadata, ...), counted whole.
    let fixed_bytes = data.iter().map(|d| d.offset).fold(app.offset, u64::min);
    let firmware_bytes = app_bytes.len() as u64;
    let used_bytes = fixed_bytes + firmware_bytes + data.iter().map(|d| d.bytes).sum::<u64>();
    let report = FlashFillReport {
        format: FLASH_FILL_FORMAT.into(),
        version: FLASH_FILL_VERSION,
        flash_bytes,
        layout_bytes,
        fixed_bytes,
        firmware: FilledPart {
            partition: app.name.clone(),
            offset: app.offset,
            bytes: firmware_bytes,
            partition_bytes: app.size_bytes,
            free_bytes: app.size_bytes - firmware_bytes,
        },
        data,
        image_bytes,
        used_bytes,
    };
    Ok(Filled {
        image,
        app: app_bytes,
        report,
    })
}

fn percent(part: u64, whole: u64) -> String {
    if whole == 0 {
        return "-".into();
    }
    format!("{:.1}%", part as f64 * 100.0 / whole as f64)
}

/// `flash-fill.txt`: the report in a few lines.
pub fn render_summary(r: &FlashFillReport) -> String {
    let mut out = String::new();
    let line = |out: &mut String, what: &str, name: &str, used: u64, of: u64| {
        let _ = writeln!(
            out,
            "{what:<9} {name:<12} {used:>10} of {of:>10} bytes  {}",
            percent(used, of)
        );
    };
    line(
        &mut out,
        "firmware",
        &r.firmware.partition,
        r.firmware.bytes,
        r.firmware.partition_bytes,
    );
    for d in &r.data {
        line(&mut out, "data", &d.partition, d.bytes, d.partition_bytes);
    }
    line(&mut out, "fixed", "", r.fixed_bytes, r.flash_bytes);
    line(&mut out, "used", "", r.used_bytes, r.flash_bytes);
    line(&mut out, "layout", "", r.layout_bytes, r.flash_bytes);
    line(&mut out, "image", "", r.image_bytes, r.flash_bytes);
    out
}

fn write_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

/// Fills a merged image's data partitions and cuts out its firmware slot (see
/// the module's documentation).
#[node(
    id = "gaia.firmware.flash-fill",
    inputs(
        store,
        image,
        plan,
        app_partition,
        data_names,
        data_payloads,
        flash_size_bytes
    ),
    outputs(image, app, report, summary)
)]
#[allow(clippy::too_many_arguments)]
pub fn firmware_flash_fill(
    store: &str,
    image: Artifact,
    plan: Tree,
    app_partition: &str,
    data_names: &str,
    data_payloads: FanIn<'_, Artifact>,
    flash_size_bytes: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let base = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` is not in the store".into()))?;
    let plan_obj = plan
        .object
        .object_ref()
        .ok_or_else(|| fail("`plan` is not in the store".into()))?;
    let names: Vec<String> = data_names
        .split([',', ' '])
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .collect();
    let payloads: Vec<Artifact> = data_payloads.iter().map(|a| (*a).clone()).collect();
    if names.len() != payloads.len() {
        return Err(fail(format!(
            "`data_names` names {} partition(s), and {} payload(s) are given",
            names.len(),
            payloads.len()
        )));
    }
    let mut key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("app_partition", app_partition.trim())
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .input("image", base.digest)
        .input("plan", plan_obj.digest);
    let mut objects = Vec::with_capacity(payloads.len());
    for (i, (name, artifact)) in names.iter().zip(&payloads).enumerate() {
        let obj = artifact
            .object
            .object_ref()
            .ok_or_else(|| fail(format!("the payload for `{name}` is not in the store")))?;
        key = key
            .config(&format!("data.{i}.partition"), name)
            .input(&format!("data.{i}"), obj.digest);
        objects.push(obj);
    }
    let made = Step::new(&store, cx, NAME, key.finish()).look_up_or_make(
        &[
            ("image", Path::new(IMAGE_FILE)),
            ("app", Path::new(APP_FILE)),
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
        ],
        |work| {
            let read = |path: &Path, what: &str| {
                std::fs::read(path).map_err(|e| fail(format!("{what}: {e}")))
            };
            let plan_dir = store.path(&plan_obj);
            let manifest: PartitionPlanManifest = serde_json::from_slice(&read(
                &plan_dir.join("partition-plan.json"),
                "partition-plan.json",
            )?)
            .map_err(|e| fail(format!("partition-plan.json: {e}")))?;
            let table = read(&plan_dir.join(&manifest.bin_file), &manifest.bin_file)?;
            let base_bytes = read(&store.path(&base), "the image")?;
            let mut data = Vec::with_capacity(objects.len());
            for (name, obj) in names.iter().zip(&objects) {
                data.push((name.clone(), read(&store.path(obj), name)?));
            }
            let filled = fill(
                &base_bytes,
                &manifest,
                &table,
                app_partition,
                &data,
                flash_size_bytes,
            )
            .map_err(fail)?;
            let json = serde_json::to_vec_pretty(&filled.report)
                .map_err(|e| fail(format!("{REPORT_FILE}: {e}")))?;
            let dir = work.dir();
            write_0644(&dir.join(IMAGE_FILE), &filled.image).map_err(fail)?;
            write_0644(&dir.join(APP_FILE), &filled.app).map_err(fail)?;
            write_0644(&dir.join(REPORT_FILE), &json).map_err(fail)?;
            write_0644(
                &dir.join(SUMMARY_FILE),
                render_summary(&filled.report).as_bytes(),
            )
            .map_err(fail)
        },
    )?;
    let artifact = |name: &str, kind: &str| Artifact {
        kind: ArtifactKind::parse(kind),
        object: made.outputs[name].into(),
    };
    Ok((
        artifact("image", "bin"),
        artifact("app", "bin"),
        artifact("report", "report"),
        artifact("summary", "text"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::partition_plan::{compile_partition_plan, parse_partition_specs};

    const SPEC: &str = "nvs, data, nvs, 0x9000, 0x6000,\notadata, data, ota, 0xf000, 0x2000,\nui, data, 0x80, 0x20000, 0x30000,\nota_0, app, ota_0, 0x50000, 0x50000,\nota_1, app, ota_1, 0xa0000, 0x50000,\n";
    const FLASH: u64 = 0x100000;

    fn plan(spec: &str) -> (PartitionPlanManifest, Vec<u8>) {
        let specs = parse_partition_specs(spec).expect("spec");
        let (manifest, bin, _) = compile_partition_plan(&specs, FLASH, 0x8000).expect("plan");
        (manifest, bin)
    }

    /// What espflash makes: a bootloader, the table at 0x8000, `0xFF`
    /// between, and the firmware at `ota_0`, ending after it.
    fn merged(table: &[u8], app: &[u8]) -> Vec<u8> {
        let mut out = vec![0xFF; 0x50000];
        out[..4].copy_from_slice(&[0xE9, 3, 2, 0]);
        out[0x8000..0x8000 + table.len()].copy_from_slice(table);
        out.extend_from_slice(app);
        out
    }

    #[test]
    fn the_ui_goes_in_its_partition_and_the_slot_is_cut_out() {
        let (manifest, table) = plan(SPEC);
        let app: Vec<u8> = (0..5000u32).map(|i| (i % 251) as u8).collect();
        let ui = vec![0x5A; 3000];
        let filled = fill(
            &merged(&table, &app),
            &manifest,
            &table,
            "",
            &[("ui".into(), ui.clone())],
            FLASH,
        )
        .expect("filled");
        assert_eq!(filled.app, app);
        assert_eq!(&filled.image[0x20000..0x20000 + 3000], &ui[..]);
        assert!(
            filled.image[0x20000 + 3000..0x50000]
                .iter()
                .all(|&b| b == 0xFF)
        );
        assert_eq!(&filled.image[0x50000..], &app[..]);
        let r = &filled.report;
        assert_eq!(
            (r.firmware.partition.as_str(), r.firmware.bytes),
            ("ota_0", 5000)
        );
        assert_eq!(r.firmware.free_bytes, 0x50000 - 5000);
        assert_eq!(
            (r.data[0].bytes, r.data[0].partition_bytes),
            (3000, 0x30000)
        );
        assert_eq!(r.fixed_bytes, 0x20000, "everything before the UI");
        assert_eq!(r.used_bytes, 0x20000 + 5000 + 3000);
        assert_eq!(r.layout_bytes, 0xF0000);
        assert_eq!(r.image_bytes, 0x50000 + 5000);
        let summary = render_summary(r);
        assert!(summary.contains("firmware  ota_0"), "{summary}");
        assert!(summary.contains("data      ui"), "{summary}");
    }

    #[test]
    fn what_does_not_fit_or_does_not_match_is_refused_by_name() {
        let (manifest, table) = plan(SPEC);
        let app = vec![1u8; 100];
        let base = merged(&table, &app);
        let run = |base: &[u8], app_partition: &str, payloads: &[(String, Vec<u8>)], flash: u64| {
            fill(base, &manifest, &table, app_partition, payloads, flash).expect_err("refused")
        };
        let ui = |n: usize| vec![("ui".to_string(), vec![7u8; n])];

        let e = run(&base, "", &ui(0x30001), FLASH);
        assert!(e.contains("payload for `ui` is 196609 bytes"), "{e}");
        let e = run(&base, "", &[("web".into(), vec![1])], FLASH);
        assert!(e.contains("no partition `web`"), "{e}");
        let e = run(&base, "", &[("ota_1".into(), vec![1])], FLASH);
        assert!(e.contains("not a data partition"), "{e}");
        let e = run(&base, "ota_1", &[], FLASH);
        assert!(e.contains("before the firmware's partition `ota_1`"), "{e}");
        let e = run(&base, "nvs", &[], FLASH);
        assert!(e.contains("no app partition `nvs`"), "{e}");
        let e = run(&base, "", &[], 0x80000);
        assert!(e.contains("past the flash's 524288"), "{e}");

        // A firmware larger than its slot, or an image padded past it.
        let mut padded = base.clone();
        padded.resize(0xA0001, 0xFF);
        let e = run(&padded, "", &[], FLASH);
        assert!(
            e.contains("past the end of the firmware's partition `ota_0`"),
            "{e}"
        );

        // Packed with another table.
        let (_, other) = plan(&SPEC.replace("0x30000", "0x20000"));
        let e = run(&merged(&other, &app), "", &[], FLASH);
        assert!(e.contains("not the plan's"), "{e}");

        // Bytes already where the UI goes.
        let mut held = base.clone();
        held[0x20010] = 0;
        let e = run(&held, "", &ui(32), FLASH);
        assert!(e.contains("already holds bytes"), "{e}");

        let e = run(&base, "", &[ui(1)[0].clone(), ui(1)[0].clone()], FLASH);
        assert!(e.contains("two payloads"), "{e}");
    }
}
