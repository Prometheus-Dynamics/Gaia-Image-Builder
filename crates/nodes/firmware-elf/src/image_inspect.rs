//! `gaia.firmware.image-inspect`: pure-Rust, zero-unsafe deep reverse-inspector
//! for any Espressif `esp-merged` flash binary (schema `gaia.image-inspect` v1).
//!
//! Parses and inspects:
//! - 2nd-stage bootloader (`0x0`, `0x1000`, or `0x2000`): offset, size,
//!   `chip_id`, appended SHA-256 verification status
//! - Partition table (`0x8000`): `0xEB 0xEB` MD5 verification status, every
//!   partition's offset, size, populated `used_bytes` vs `0xFF`-erased
//!   `free_bytes`, utilization %, payload SHA-256 and Castagnoli CRC-32C
//! - App partitions (`0xE9`): `entry_point`, segment count, appended SHA-256,
//!   and `esp_app_desc_t` (`project_name`, `version`, `idf_ver`,
//!   `app_elf_sha256`)
//! - Auto-detected embedded data partition payloads:
//!   - `gcal-v1` (`GCAL` 64-byte fixed-point camera calibration w/ verified CRC-32C)
//!   - `ofw1` (`OFW1` framed firmware header)
//!   - `web-assets` (embedded static HTML/CSS/JS/JSON web bundle blob)
//!   - `clip-fixture` (raw camera/vision clip stream)
//!   - `nvs` / `otadata` / `erased-0xff` / `raw-data`
//!
//! Emits three deterministic, cross-store byte-reproducible artifacts with zero
//! host paths and zero timestamps:
//! - `report`: `image-inspect.json` (`gaia.image-inspect` v1)
//! - `summary`: `image-inspect.md` (Markdown breakdown table)
//! - `svg`: `image-inspect.svg` (standalone dark-mode visual flash-map chart)

use crate::esp_merged::{EspMergedCheckOptions, verify_esp_merged_bytes};
use crate::ota::crc32c;
use crate::verify::EspAppDescriptor;
use daedalus::prelude::*;
use gaia_step::{Ctx, KeyBuilder, Step, StepError, Store};
use gaia_store::Digest;
use gaia_types::{Artifact, ArtifactKind};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const NAME: &str = "gaia.firmware.image-inspect";
const RECIPE_VERSION: u32 = 1;
const REPORT_FILE: &str = "image-inspect.json";
const SUMMARY_FILE: &str = "image-inspect.md";
const SVG_FILE: &str = "image-inspect.svg";

/// Schema identifier of [`ImageInspectReport`].
pub const IMAGE_INSPECT_FORMAT: &str = "gaia.image-inspect";
/// Schema version of [`ImageInspectReport`].
pub const IMAGE_INSPECT_VERSION: u32 = 1;

/// Auto-detected payload metadata inside a populated data partition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedPartitionPayload {
    pub kind: String,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crc32c_verified: Option<bool>,
}

/// Deeply inspected single partition record inside [`ImageInspectReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InspectedPartition {
    pub label: String,
    pub kind: String,
    pub subtype: String,
    pub offset: u64,
    pub offset_hex: String,
    pub size_bytes: u64,
    pub end_offset: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
    /// Utilization `(used / size) * 1000` (tenths of a percent, e.g. `625` = `62.5%`).
    pub utilization_pct_x10: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_crc32c: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_point: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_hash_verified: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_desc: Option<EspAppDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detected_payload: Option<DetectedPartitionPayload>,
}

/// Deterministic reverse-inspection report (`image-inspect.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageInspectReport {
    pub format: String,
    pub version: u32,
    pub verified: bool,
    pub image_size_bytes: u64,
    pub image_sha256: String,
    pub image_crc32c: String,
    pub flash_size_bytes: u64,
    pub bootloader_offset: u64,
    pub bootloader_offset_hex: String,
    pub bootloader_size_bytes: u64,
    pub bootloader_chip_id: u16,
    pub bootloader_hash_verified: bool,
    pub partition_table_offset_hex: String,
    pub partition_table_md5_verified: bool,
    pub partition_count: usize,
    pub populated_partition_count: usize,
    pub total_partition_bytes: u64,
    pub total_used_bytes: u64,
    pub total_free_bytes: u64,
    pub partitions: Vec<InspectedPartition>,
}

fn fmt_crc32c(v: u32) -> String {
    format!("{v:08x}")
}

fn pct_x10(part: u64, total: u64) -> u32 {
    if total == 0 {
        return 0;
    }
    let scaled = (u128::from(part) * 1000 + u128::from(total) / 2) / u128::from(total);
    scaled.min(1000) as u32
}

fn fmt_bytes_short(b: u64) -> String {
    if b >= 1024 * 1024 && b.is_multiple_of(1024 * 1024) {
        format!("{} MiB", b / (1024 * 1024))
    } else if b >= 1024 * 1024 {
        format!("{:.2} MiB", (b as f64) / (1024.0 * 1024.0))
    } else if b >= 1024 && b.is_multiple_of(1024) {
        format!("{} KiB", b / 1024)
    } else if b >= 1024 {
        format!("{:.1} KiB", (b as f64) / 1024.0)
    } else {
        format!("{b} B")
    }
}

fn escape_xml(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn write_file_0644(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

fn resolve_artifact_file(path: &Path) -> Result<std::path::PathBuf, String> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    if !path.is_dir() {
        return Err(format!(
            "artifact path `{}` is not a file or directory",
            path.display()
        ));
    }
    fn walk(dir: &Path, found: &mut Vec<std::path::PathBuf>) -> Result<(), String> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .map_err(|e| format!("reading directory: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("iterating directory: {e}"))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let p = entry.path();
            let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("stat: {e}"))?;
            if meta.file_type().is_symlink() {
                return Err("symlink inside artifact tree is forbidden".into());
            }
            if meta.is_dir() {
                walk(&p, found)?;
            } else if meta.is_file() {
                found.push(p);
            }
        }
        Ok(())
    }
    let mut found = Vec::new();
    walk(path, &mut found)?;
    match found.as_slice() {
        [only] => Ok(only.clone()),
        [] => Err("artifact tree contains no regular file".into()),
        many => Err(format!(
            "artifact tree contains {} regular files (expected exactly 1)",
            many.len()
        )),
    }
}

fn parse_hex_offset(hex: &str) -> u64 {
    let trimmed = hex
        .trim()
        .strip_prefix("0x")
        .or_else(|| hex.trim().strip_prefix("0X"))
        .unwrap_or(hex.trim());
    u64::from_str_radix(trimmed, 16).unwrap_or(0)
}

fn detect_data_payload(
    label: &str,
    subtype: &str,
    window: &[u8],
    used: &[u8],
) -> DetectedPartitionPayload {
    if used.is_empty() {
        return DetectedPartitionPayload {
            kind: "erased-0xff".into(),
            detail: "erased (0xFF)".into(),
            crc32c_verified: None,
        };
    }

    // 1) GCAL v1 fixed-point 64-byte camera calibration record (note: trailing CRC byte might be 0xFF, so check `window[..64]`).
    if window.len() >= 64 && &window[0..4] == b"GCAL" {
        let ver = u16::from_le_bytes([window[4], window[5]]);
        let flags = u16::from_le_bytes([window[6], window[7]]);
        let reserved = u32::from_le_bytes([window[56], window[57], window[58], window[59]]);
        let stored_crc = u32::from_le_bytes([window[60], window[61], window[62], window[63]]);
        let computed_crc = crc32c(&window[..60]);
        let crc_ok = ver == 1 && flags == 0 && reserved == 0 && stored_crc == computed_crc;
        let w = u16::from_le_bytes([window[8], window[9]]);
        let h = u16::from_le_bytes([window[10], window[11]]);
        let tag_um = u32::from_le_bytes([window[48], window[49], window[50], window[51]]);
        return DetectedPartitionPayload {
            kind: "gcal-v1".into(),
            detail: format!(
                "GCAL v{ver} {w}x{h} tag={tag_um}um ({})",
                if crc_ok {
                    "CRC-32C ok"
                } else {
                    "CRC-32C mismatch"
                }
            ),
            crc32c_verified: Some(crc_ok),
        };
    }

    // 2) OFW1 framed payload.
    if used.len() >= 40 && &used[0..4] == b"OFW1" {
        return DetectedPartitionPayload {
            kind: "ofw1".into(),
            detail: format!("OFW1 framed payload ({} B)", used.len()),
            crc32c_verified: None,
        };
    }

    let lower_label = label.to_ascii_lowercase();

    // 3) Embedded web bundle / UTF-8 web assets.
    let utf8_text = std::str::from_utf8(used).ok();
    let looks_web_text = utf8_text.is_some_and(|t| {
        let lt = t.trim_start().to_ascii_lowercase();
        lt.starts_with("<!doctype html")
            || lt.starts_with("<html")
            || lt.starts_with("<svg")
            || lt.starts_with("{\"")
            || lt.starts_with("/*")
            || lt.starts_with("body{")
            || lt.starts_with("console.")
            || lt.starts_with("export ")
            || lt.starts_with("function ")
    });
    if looks_web_text
        || ((lower_label.contains("web") || lower_label.contains("asset") || subtype == "spiffs")
            && utf8_text.is_some())
    {
        return DetectedPartitionPayload {
            kind: "web-assets".into(),
            detail: format!(
                "embedded web assets ({} B UTF-8, CRC-32C {})",
                used.len(),
                fmt_crc32c(crc32c(used))
            ),
            crc32c_verified: None,
        };
    }

    // 4) Vision / camera clip fixture partition.
    if lower_label.contains("clip") || lower_label.contains("frame") || subtype == "0x40" {
        return DetectedPartitionPayload {
            kind: "clip-fixture".into(),
            detail: format!(
                "vision clip stream ({} B, CRC-32C {})",
                used.len(),
                fmt_crc32c(crc32c(used))
            ),
            crc32c_verified: None,
        };
    }

    // 5) NVS active page or generic populated data.
    if subtype == "nvs" && window.len() >= 4 && window[0..4] == [0xFE, 0xFF, 0xFF, 0xFF] {
        return DetectedPartitionPayload {
            kind: "nvs".into(),
            detail: format!("NVS active page ({} B populated)", used.len()),
            crc32c_verified: None,
        };
    }

    DetectedPartitionPayload {
        kind: "raw-data".into(),
        detail: format!(
            "populated data ({} B, CRC-32C {})",
            used.len(),
            fmt_crc32c(crc32c(used))
        ),
        crc32c_verified: None,
    }
}

/// Deeply reverse-inspects an `esp-merged` flash binary byte slice into an
/// [`ImageInspectReport`].
pub fn inspect_esp_merged_bytes(
    bytes: &[u8],
    flash_size_bytes: u64,
) -> Result<ImageInspectReport, String> {
    if bytes.is_empty() {
        return Err("image is empty".into());
    }
    let image_sha256 = Digest::of_bytes(bytes).hex();
    let image_crc32c = fmt_crc32c(crc32c(bytes));

    let verified = verify_esp_merged_bytes(
        bytes,
        &image_sha256,
        EspMergedCheckOptions {
            expected_bootloader_offset: None,
            expected_chip_id: None,
            flash_size_bytes: (flash_size_bytes > 0).then_some(flash_size_bytes),
            require_partition_table_md5: false,
            require_app_desc: false,
            require_app_sha256: false,
        },
    )?;

    let boot_offset = parse_hex_offset(&verified.bootloader_offset_hex);
    let app_map: BTreeMap<&str, &_> = verified
        .apps
        .iter()
        .map(|a| (a.label.as_str(), a))
        .collect();

    let mut highest_end = bytes.len() as u64;
    let mut total_partition_bytes = 0u64;
    let mut total_used_bytes = 0u64;
    let mut populated_partition_count = 0usize;
    let mut partitions = Vec::with_capacity(verified.partitions.len());

    for p in &verified.partitions {
        let end = p.offset.saturating_add(p.size);
        highest_end = highest_end.max(end);
        total_partition_bytes = total_partition_bytes.saturating_add(p.size);

        let start_usize = usize::try_from(p.offset).unwrap_or(bytes.len());
        let end_usize = usize::try_from(end).unwrap_or(bytes.len()).min(bytes.len());
        let window = if start_usize < end_usize {
            &bytes[start_usize..end_usize]
        } else {
            &[]
        };

        if let Some(app) = app_map.get(p.label.as_str()) {
            let used = app.used_bytes.min(p.size);
            let free = p.size.saturating_sub(used);
            let used_slice = window.get(..used as usize).unwrap_or(window);
            if used > 0 {
                populated_partition_count += 1;
            }
            total_used_bytes = total_used_bytes.saturating_add(used);
            let detected = app.app_desc.as_ref().map(|d| DetectedPartitionPayload {
                kind: "esp-app".into(),
                detail: format!(
                    "{} v{}{}",
                    d.project_name,
                    d.version,
                    d.idf_ver
                        .as_deref()
                        .map(|i| format!(" ({i})"))
                        .unwrap_or_default()
                ),
                crc32c_verified: None,
            });
            partitions.push(InspectedPartition {
                label: p.label.clone(),
                kind: p.kind.clone(),
                subtype: p.subtype.clone(),
                offset: p.offset,
                offset_hex: format!("{:#x}", p.offset),
                size_bytes: p.size,
                end_offset: end,
                used_bytes: used,
                free_bytes: free,
                utilization_pct_x10: pct_x10(used, p.size),
                payload_sha256: (!used_slice.is_empty())
                    .then(|| Digest::of_bytes(used_slice).hex()),
                payload_crc32c: (!used_slice.is_empty()).then(|| fmt_crc32c(crc32c(used_slice))),
                entry_point: Some(app.entry_point.clone()),
                app_hash_verified: Some(app.hash_verified),
                app_desc: app.app_desc.clone(),
                detected_payload: detected,
            });
        } else {
            // Strip trailing 0xFF erased bytes to measure populated bytes.
            let mut used_len = window
                .iter()
                .rposition(|&b| b != 0xFF)
                .map_or(0, |last| last + 1);
            // If GCAL v1 record is present and its trailing CRC byte happened to be 0xFF, keep exact 64 B.
            if window.len() >= 64 && &window[0..4] == b"GCAL" && used_len > 0 && used_len < 64 {
                used_len = 64;
            }
            let used_slice = &window[..used_len];
            let used = used_len as u64;
            let free = p.size.saturating_sub(used);
            if used > 0 {
                populated_partition_count += 1;
            }
            total_used_bytes = total_used_bytes.saturating_add(used);
            let detected = detect_data_payload(&p.label, &p.subtype, window, used_slice);
            partitions.push(InspectedPartition {
                label: p.label.clone(),
                kind: p.kind.clone(),
                subtype: p.subtype.clone(),
                offset: p.offset,
                offset_hex: format!("{:#x}", p.offset),
                size_bytes: p.size,
                end_offset: end,
                used_bytes: used,
                free_bytes: free,
                utilization_pct_x10: pct_x10(used, p.size),
                payload_sha256: (!used_slice.is_empty())
                    .then(|| Digest::of_bytes(used_slice).hex()),
                payload_crc32c: (!used_slice.is_empty()).then(|| fmt_crc32c(crc32c(used_slice))),
                entry_point: None,
                app_hash_verified: None,
                app_desc: None,
                detected_payload: Some(detected),
            });
        }
    }

    let eff_flash = if flash_size_bytes > 0 {
        flash_size_bytes
    } else {
        highest_end
    };

    Ok(ImageInspectReport {
        format: IMAGE_INSPECT_FORMAT.into(),
        version: IMAGE_INSPECT_VERSION,
        verified: verified.verified,
        image_size_bytes: bytes.len() as u64,
        image_sha256,
        image_crc32c,
        flash_size_bytes: eff_flash,
        bootloader_offset: boot_offset,
        bootloader_offset_hex: verified.bootloader_offset_hex,
        bootloader_size_bytes: verified.bootloader_size_bytes,
        bootloader_chip_id: verified.bootloader_chip_id,
        bootloader_hash_verified: verified.bootloader_hash_verified,
        partition_table_offset_hex: verified.partition_table_offset_hex,
        partition_table_md5_verified: verified.partition_table_md5_verified,
        partition_count: partitions.len(),
        populated_partition_count,
        total_partition_bytes,
        total_used_bytes,
        total_free_bytes: total_partition_bytes.saturating_sub(total_used_bytes),
        partitions,
    })
}

/// Renders [`ImageInspectReport`] as deterministic Markdown.
pub fn render_image_inspect_markdown(report: &ImageInspectReport) -> String {
    let mut out = String::with_capacity(2048);
    let _ = writeln!(out, "# Espressif Merged Flash Image Inspection\n");
    let _ = writeln!(
        out,
        "- **Image:** {} (`{}` | CRC-32C `{}`)",
        fmt_bytes_short(report.image_size_bytes),
        &report.image_sha256[..12.min(report.image_sha256.len())],
        report.image_crc32c
    );
    let _ = writeln!(
        out,
        "- **Flash Capacity:** {} | **Bootloader:** `{}` ({} B, chip_id={}, sha256={}) | **Partition Table:** `{}` (MD5={})",
        fmt_bytes_short(report.flash_size_bytes),
        report.bootloader_offset_hex,
        report.bootloader_size_bytes,
        report.bootloader_chip_id,
        if report.bootloader_hash_verified {
            "ok"
        } else {
            "none"
        },
        report.partition_table_offset_hex,
        if report.partition_table_md5_verified {
            "ok"
        } else {
            "absent"
        }
    );
    let _ = writeln!(
        out,
        "- **Partitions:** {} total ({} populated) | **Used:** {} / {} ({} free)\n",
        report.partition_count,
        report.populated_partition_count,
        fmt_bytes_short(report.total_used_bytes),
        fmt_bytes_short(report.total_partition_bytes),
        fmt_bytes_short(report.total_free_bytes)
    );

    out.push_str("| Partition | Type/SubType | Offset | Size (B) | Used (B) | Free (B) | Util % | Payload / App Descriptor |\n");
    out.push_str("| --- | --- | --- | ---: | ---: | ---: | ---: | --- |\n");
    for p in &report.partitions {
        let note = p
            .detected_payload
            .as_ref()
            .map(|d| format!("`{}`: {}", d.kind, d.detail))
            .unwrap_or_else(|| "-".into());
        let _ = writeln!(
            out,
            "| `{}` | `{}/{}` | `{}` | {} | {} | {} | {}.{}% | {} |",
            p.label,
            p.kind,
            p.subtype,
            p.offset_hex,
            p.size_bytes,
            p.used_bytes,
            p.free_bytes,
            p.utilization_pct_x10 / 10,
            p.utilization_pct_x10 % 10,
            note
        );
    }

    let apps: Vec<&InspectedPartition> = report
        .partitions
        .iter()
        .filter(|p| p.app_desc.is_some())
        .collect();
    if !apps.is_empty() {
        out.push_str("\n## Embedded `esp_app_desc_t` Metadata\n\n");
        out.push_str("| Partition | Project | Version | IDF | Entry | App ELF SHA-256 |\n");
        out.push_str("| --- | --- | --- | --- | --- | --- |\n");
        for a in apps {
            if let Some(d) = &a.app_desc {
                let elf_sha = d
                    .app_elf_sha256
                    .as_deref()
                    .map(|s| &s[..12.min(s.len())])
                    .unwrap_or("-");
                let _ = writeln!(
                    out,
                    "| `{}` | `{}` | `{}` | `{}` | `{}` | `{}` |",
                    a.label,
                    d.project_name,
                    d.version,
                    d.idf_ver.as_deref().unwrap_or("-"),
                    a.entry_point.as_deref().unwrap_or("-"),
                    elf_sha
                );
            }
        }
    }

    out
}

/// Renders [`ImageInspectReport`] as a standalone dark-mode visual flash-map
/// SVG (`image-inspect.svg`, zero external fonts, zero timestamps, zero host paths).
pub fn render_image_inspect_svg(report: &ImageInspectReport) -> String {
    let width = 960u32;
    let map_x = 24.0f64;
    let map_w = 912.0f64;
    let row_h = 34u32;
    let header_h = 148u32;
    let footer_h = 28u32;
    let height = header_h + (report.partitions.len() as u32) * row_h + footer_h;

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">"
    );
    out.push_str("<style>text{font-family:ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;fill:#e6edf3}.muted{fill:#8b949e;font-size:11px}.title{font-size:15px;font-weight:700}.lbl{font-size:11.5px;font-weight:600}.val{font-size:11px;fill:#c9d1d9}</style>\n");
    let _ = writeln!(
        out,
        "<rect width=\"{width}\" height=\"{height}\" rx=\"10\" fill=\"#0d1117\" stroke=\"#30363d\"/>"
    );

    // Header
    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"30\" class=\"title\">Gaia Espressif Flash Map (chip_id={}, flash={}, MD5={})</text>",
        report.bootloader_chip_id,
        escape_xml(&fmt_bytes_short(report.flash_size_bytes)),
        if report.partition_table_md5_verified {
            "OK"
        } else {
            "NONE"
        }
    );
    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"48\" class=\"muted\">image={} sha256={} | bootloader={} ({} B) | table={} | {}/{} partitions populated</text>",
        escape_xml(&fmt_bytes_short(report.image_size_bytes)),
        escape_xml(&report.image_sha256[..12.min(report.image_sha256.len())]),
        escape_xml(&report.bootloader_offset_hex),
        report.bootloader_size_bytes,
        escape_xml(&report.partition_table_offset_hex),
        report.populated_partition_count,
        report.partition_count
    );

    // Legend
    let legend = [
        (24, "#58a6ff", "Bootloader"),
        (132, "#a371f7", "Part Table"),
        (242, "#3fb950", "App (used)"),
        (356, "#f0883e", "Data (used)"),
        (476, "#21262d", "Erased 0xFF"),
    ];
    for (lx, color, name) in legend {
        let _ = writeln!(
            out,
            "<rect x=\"{lx}\" y=\"60\" width=\"10\" height=\"10\" rx=\"2\" fill=\"{color}\" stroke=\"#30363d\"/>"
        );
        let _ = writeln!(
            out,
            "<text x=\"{}\" y=\"69\" class=\"muted\">{name}</text>",
            lx + 15
        );
    }

    // Proportional Flash Map Bar (0x0 .. flash_size_bytes)
    let bar_y = 82.0f64;
    let bar_h = 26.0f64;
    let _ = writeln!(
        out,
        "<rect x=\"{map_x:.1}\" y=\"{bar_y:.1}\" width=\"{map_w:.1}\" height=\"{bar_h:.1}\" rx=\"4\" fill=\"#21262d\" stroke=\"#30363d\"/>"
    );
    let flash_f = report.flash_size_bytes.max(1) as f64;
    let to_x = |off: u64| map_x + ((off as f64) / flash_f) * map_w;
    let to_w = |sz: u64| (((sz as f64) / flash_f) * map_w).max(2.0);

    // Bootloader block
    let _ = writeln!(
        out,
        "<rect x=\"{:.1}\" y=\"{bar_y:.1}\" width=\"{:.1}\" height=\"{bar_h:.1}\" fill=\"#58a6ff\"/>",
        to_x(report.bootloader_offset),
        to_w(report.bootloader_size_bytes)
    );
    // Partition table block at 0x8000
    let pt_off = parse_hex_offset(&report.partition_table_offset_hex);
    let _ = writeln!(
        out,
        "<rect x=\"{:.1}\" y=\"{bar_y:.1}\" width=\"{:.1}\" height=\"{bar_h:.1}\" fill=\"#a371f7\"/>",
        to_x(pt_off),
        to_w(0x1000)
    );
    // Each partition's allocated + used slice on the proportional map
    for p in &report.partitions {
        let px = to_x(p.offset);
        let pw = to_w(p.size_bytes);
        let base_col = if p.kind == "app" {
            "#1b3b24"
        } else {
            "#3b2814"
        };
        let used_col = if p.kind == "app" {
            "#3fb950"
        } else {
            "#f0883e"
        };
        let _ = writeln!(
            out,
            "<rect x=\"{px:.1}\" y=\"{bar_y:.1}\" width=\"{pw:.1}\" height=\"{bar_h:.1}\" fill=\"{base_col}\" stroke=\"#30363d\" stroke-width=\"0.6\"/>"
        );
        if p.used_bytes > 0 {
            let uw = (((p.used_bytes as f64) / flash_f) * map_w).max(2.0).min(pw);
            let _ = writeln!(
                out,
                "<rect x=\"{px:.1}\" y=\"{bar_y:.1}\" width=\"{uw:.1}\" height=\"{bar_h:.1}\" fill=\"{used_col}\"/>"
            );
        }
    }
    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"124\" class=\"muted\">0x0</text><text x=\"876\" y=\"124\" class=\"muted\">{:#x}</text>",
        report.flash_size_bytes
    );

    // Per-partition utilization rows
    let bar_col_x = 300.0f64;
    let bar_col_w = 220.0f64;
    for (idx, p) in report.partitions.iter().enumerate() {
        let y = header_h + (idx as u32) * row_h;
        let fill_col = if p.kind == "app" {
            "#3fb950"
        } else {
            "#f0883e"
        };
        let used_w = if p.used_bytes == 0 || p.size_bytes == 0 {
            0.0
        } else {
            (((p.used_bytes as f64) / (p.size_bytes as f64)) * bar_col_w).clamp(2.0, bar_col_w)
        };
        let _ = writeln!(
            out,
            "<text x=\"24\" y=\"{}\" class=\"lbl\">{}</text>",
            y + 16,
            escape_xml(&p.label)
        );
        let _ = writeln!(
            out,
            "<text x=\"148\" y=\"{}\" class=\"muted\">{} ({})</text>",
            y + 16,
            escape_xml(&p.offset_hex),
            escape_xml(&fmt_bytes_short(p.size_bytes))
        );
        let _ = writeln!(
            out,
            "<rect x=\"{bar_col_x:.1}\" y=\"{}\" width=\"{bar_col_w:.1}\" height=\"14\" rx=\"3\" fill=\"#21262d\" stroke=\"#30363d\"/>",
            y + 5
        );
        if used_w > 0.0 {
            let _ = writeln!(
                out,
                "<rect x=\"{bar_col_x:.1}\" y=\"{}\" width=\"{used_w:.1}\" height=\"14\" rx=\"3\" fill=\"{fill_col}\"/>",
                y + 5
            );
        }
        let badge = p
            .detected_payload
            .as_ref()
            .map(|d| format!("[{}] {}", d.kind, d.detail))
            .unwrap_or_else(|| "erased".into());
        let badge_trunc: String = badge.chars().take(48).collect();
        let _ = writeln!(
            out,
            "<text x=\"532\" y=\"{}\" class=\"val\">{}.{}% ({} / {}) {}</text>",
            y + 16,
            p.utilization_pct_x10 / 10,
            p.utilization_pct_x10 % 10,
            escape_xml(&fmt_bytes_short(p.used_bytes)),
            escape_xml(&fmt_bytes_short(p.size_bytes)),
            escape_xml(&badge_trunc)
        );
    }

    let _ = writeln!(
        out,
        "<text x=\"24\" y=\"{}\" class=\"muted\">Generated deterministically by gaia.firmware.image-inspect — zero host paths, zero timestamps</text>",
        height - 10
    );
    out.push_str("</svg>\n");
    out
}

/// Deep pure-Rust reverse-inspector node for any Espressif `esp-merged` flash
/// `.bin`, emitting `report` (`image-inspect.json`), `summary`
/// (`image-inspect.md`), and dark-mode `svg` (`image-inspect.svg`).
#[node(
    id = "gaia.firmware.image-inspect",
    inputs(store, image, flash_size_bytes),
    outputs(report, summary, svg)
)]
pub fn firmware_image_inspect(
    store: &str,
    image: Artifact,
    flash_size_bytes: u64,
    cx: &Ctx,
) -> Result<(Artifact, Artifact, Artifact), StepError> {
    let store = Store::open(store).map_err(StepError::store(NAME))?;
    let fail = |msg: String| StepError::body(NAME, msg);
    let img_obj = image
        .object
        .object_ref()
        .ok_or_else(|| fail("`image` artifact is not in the store".into()))?;

    let key = KeyBuilder::new(NAME, RECIPE_VERSION)
        .config("flash_size_bytes", flash_size_bytes.to_string())
        .input("image", img_obj.digest)
        .finish();

    let made = Step::new(&store, cx, NAME, key).look_up_or_make(
        &[
            ("report", Path::new(REPORT_FILE)),
            ("summary", Path::new(SUMMARY_FILE)),
            ("svg", Path::new(SVG_FILE)),
        ],
        |work| {
            let img_path = resolve_artifact_file(&store.path(&img_obj)).map_err(fail)?;
            let bytes =
                std::fs::read(&img_path).map_err(|e| fail(format!("reading image: {e}")))?;
            let report = inspect_esp_merged_bytes(&bytes, flash_size_bytes).map_err(fail)?;
            let json = serde_json::to_vec_pretty(&report)
                .map_err(|e| fail(format!("serializing {REPORT_FILE}: {e}")))?;
            let md = render_image_inspect_markdown(&report);
            let svg = render_image_inspect_svg(&report);
            write_file_0644(&work.dir().join(REPORT_FILE), &json).map_err(fail)?;
            write_file_0644(&work.dir().join(SUMMARY_FILE), md.as_bytes()).map_err(fail)?;
            write_file_0644(&work.dir().join(SVG_FILE), svg.as_bytes()).map_err(fail)
        },
    )?;

    Ok((
        Artifact {
            kind: ArtifactKind::parse("report"),
            object: made.outputs["report"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("markdown"),
            object: made.outputs["summary"].into(),
        },
        Artifact {
            kind: ArtifactKind::parse("svg"),
            object: made.outputs["svg"].into(),
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image_compose::{ImageComposeInputs, compose_esp_merged_image};
    use crate::partition_plan::{compile_partition_plan, parse_partition_specs};

    fn make_esp_img(chip_id: u16, entry: u32, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0xE9u8, 1, 0x02, 0x20];
        out.extend_from_slice(&entry.to_le_bytes());
        let mut ext = [0u8; 16];
        ext[4..6].copy_from_slice(&chip_id.to_le_bytes());
        ext[15] = 1;
        out.extend_from_slice(&ext);
        out.extend_from_slice(&0x3FC9_0000u32.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        let xor = payload.iter().fold(0xEFu8, |acc, &b| acc ^ b);
        while (out.len() + 1) % 16 != 0 {
            out.push(0);
        }
        out.push(xor);
        let d = Digest::of_bytes(&out);
        out.extend_from_slice(d.as_bytes());
        out
    }

    fn make_app_desc(project: &str, version: &str, idf: &str) -> Vec<u8> {
        let mut desc = vec![0u8; 256];
        desc[0..4].copy_from_slice(&0xABCD_5432u32.to_le_bytes());
        desc[4..8].copy_from_slice(&1u32.to_le_bytes());
        let put = |dst: &mut [u8], s: &str| {
            let b = s.as_bytes();
            let n = b.len().min(dst.len() - 1);
            dst[..n].copy_from_slice(&b[..n]);
        };
        put(&mut desc[16..48], version);
        put(&mut desc[48..80], project);
        put(&mut desc[112..144], idf);
        desc[144..176].fill(0xAB);
        desc
    }

    fn make_gcal_v1(width: u16, height: u16, tag_um: u32) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..4].copy_from_slice(b"GCAL");
        b[4..6].copy_from_slice(&1u16.to_le_bytes());
        b[8..10].copy_from_slice(&width.to_le_bytes());
        b[10..12].copy_from_slice(&height.to_le_bytes());
        b[12..16].copy_from_slice(&(500i32 << 16).to_le_bytes());
        b[16..20].copy_from_slice(&(500i32 << 16).to_le_bytes());
        b[20..24].copy_from_slice(&(320i32 << 16).to_le_bytes());
        b[24..28].copy_from_slice(&(240i32 << 16).to_le_bytes());
        b[48..52].copy_from_slice(&tag_um.to_le_bytes());
        let c = crc32c(&b[..60]);
        b[60..64].copy_from_slice(&c.to_le_bytes());
        b
    }

    #[test]
    fn inspects_composed_esp_merged_detects_gcal_web_clip_and_renders_dark_svg_reproducibly() {
        let spec = r#"[
          {"name":"nvs",          "type":"data", "subtype":"nvs",    "offset":"0x9000", "size":"24K"},
          {"name":"otadata",      "type":"data", "subtype":"ota",    "size":"8K"},
          {"name":"ota_0",        "type":"app",  "subtype":"ota_0",  "size":"64K"},
          {"name":"web_assets",   "type":"data", "subtype":"spiffs", "size":"16K"},
          {"name":"clip_fixture", "type":"data", "subtype":"0x40",   "size":"16K"},
          {"name":"calibration",  "type":"data", "subtype":"0x41",   "size":"4K"}
        ]"#;
        let flash_size = 512 * 1024u64;
        let (_, pt_bin, _) =
            compile_partition_plan(&parse_partition_specs(spec).expect("spec"), flash_size, 0)
                .expect("plan");

        let boot = make_esp_img(9, 0x4038_0000, &[0x55; 64]);
        let app = make_esp_img(9, 0x4200_0020, &make_app_desc("edge-cam", "2.1.0", "v5.3"));
        let web = b"<!doctype html><html><body>MCU</body></html>".to_vec();
        let clip = vec![0x77u8; 4096];
        let cal = make_gcal_v1(640, 480, 165_100);

        let mut data = BTreeMap::new();
        data.insert("web_assets".into(), web.as_slice());
        data.insert("clip_fixture".into(), clip.as_slice());
        data.insert("calibration".into(), cal.as_slice());
        let (merged, _, _) = compose_esp_merged_image(&ImageComposeInputs {
            bootloader: &boot,
            bootloader_offset: 0x0,
            partition_table: &pt_bin,
            app: &app,
            app_partition: "ota_0",
            data_payloads: data,
            flash_size_bytes: flash_size,
            pad_to_flash_size: false,
        })
        .expect("compose");

        let work = tempfile::tempdir().expect("tempdir");
        let img_p = work.path().join("merged.bin");
        std::fs::write(&img_p, &merged).expect("w merged");

        let sa_path = work.path().join("a/store");
        let sb_path = work.path().join("b/store");
        let store_a = Store::open(&sa_path).expect("a");
        let store_b = Store::open(&sb_path).expect("b");
        let sa = sa_path.display().to_string();
        let sb = sb_path.display().to_string();

        let art_a = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_a.put_file(&img_p).expect("put a").into(),
        };
        let art_b = Artifact {
            kind: ArtifactKind::parse("bin"),
            object: store_b.put_file(&img_p).expect("put b").into(),
        };

        let (rep_a, md_a, svg_a) =
            firmware_image_inspect(&sa, art_a, flash_size, &Ctx::new()).expect("inspect a");
        let (rep_b, md_b, svg_b) =
            firmware_image_inspect(&sb, art_b, flash_size, &Ctx::new()).expect("inspect b");
        assert_eq!(rep_a.object, rep_b.object);
        assert_eq!(md_a.object, md_b.object);
        assert_eq!(svg_a.object, svg_b.object);

        let parsed: ImageInspectReport = serde_json::from_slice(
            &std::fs::read(rep_a.object.path_in(&store_a).expect("rep")).expect("read rep"),
        )
        .expect("parse rep");
        assert_eq!(parsed.format, IMAGE_INSPECT_FORMAT);
        assert_eq!(parsed.version, IMAGE_INSPECT_VERSION);
        assert!(parsed.verified);
        assert!(parsed.partition_table_md5_verified);
        assert_eq!(parsed.bootloader_chip_id, 9);
        assert_eq!(parsed.partition_count, 6);
        assert_eq!(parsed.populated_partition_count, 4);

        let find = |lbl: &str| {
            parsed
                .partitions
                .iter()
                .find(|p| p.label == lbl)
                .unwrap_or_else(|| panic!("missing partition {lbl}"))
        };
        assert_eq!(
            find("ota_0")
                .app_desc
                .as_ref()
                .map(|d| d.project_name.as_str()),
            Some("edge-cam")
        );
        assert_eq!(
            find("web_assets")
                .detected_payload
                .as_ref()
                .map(|d| d.kind.as_str()),
            Some("web-assets")
        );
        assert_eq!(
            find("clip_fixture")
                .detected_payload
                .as_ref()
                .map(|d| d.kind.as_str()),
            Some("clip-fixture")
        );
        let cal_det = find("calibration")
            .detected_payload
            .as_ref()
            .expect("cal det");
        assert_eq!(cal_det.kind, "gcal-v1");
        assert_eq!(cal_det.crc32c_verified, Some(true));
        assert!(cal_det.detail.contains("640x480"));
        assert_eq!(
            find("nvs")
                .detected_payload
                .as_ref()
                .map(|d| d.kind.as_str()),
            Some("erased-0xff")
        );

        let md = std::fs::read_to_string(md_a.object.path_in(&store_a).expect("md")).expect("md");
        assert!(
            md.contains("Espressif Merged Flash Image Inspection"),
            "{md}"
        );
        assert!(md.contains("`edge-cam`"), "{md}");
        assert!(md.contains("`gcal-v1`"), "{md}");
        assert!(md.contains("`web-assets`"), "{md}");
        assert!(md.contains("`clip-fixture`"), "{md}");
        assert!(!md.contains(&work.path().display().to_string()));

        let svg =
            std::fs::read_to_string(svg_a.object.path_in(&store_a).expect("svg")).expect("svg");
        assert!(svg.starts_with("<svg "));
        assert!(svg.contains("#0d1117"));
        assert!(svg.contains("Gaia Espressif Flash Map"));
        assert!(svg.contains("gcal-v1"));
        assert!(!svg.contains(&work.path().display().to_string()));
    }
}
