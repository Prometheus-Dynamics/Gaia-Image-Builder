//! The control data a package carries: the component description's
//! `[package]` fields, checked, and the control file text opkg and dpkg
//! read.

use daedalus::prelude::Type;
use serde::{Deserialize, Serialize};

/// What a package says about itself, from the component description.
#[derive(Debug, Clone, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:package-control")]
pub struct Control {
    /// The package name: lowercase letters, digits, `+`, `-` and `.`.
    pub package: String,
    pub version: String,
    pub architecture: String,
    pub maintainer: String,
    /// The synopsis on the first line; further lines are the long text.
    pub description: String,
    /// Other packages this one needs, each one name or `name (constraint)`.
    pub depends: Vec<String>,
    /// Files the package carries beside its tree, in order, each with its
    /// bytes: what a format that leads with its own manifest puts first.
    /// The ar formats carry none. Left out when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<Member>,
}

/// A file a package carries beside its tree: its name and its bytes, and
/// the icon rule it must meet when it is an icon.
#[derive(Debug, Clone, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:package-member")]
pub struct Member {
    /// A plain file name: no `/`, not `.` or `..`.
    pub name: String,
    pub bytes: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<Icon>,
}

/// The limits of an icon member: its size in bytes, and a PNG's side in
/// pixels.
#[derive(Debug, Clone, PartialEq, Eq, Type, Serialize, Deserialize)]
#[type_key("gaia:package-icon")]
pub struct Icon {
    pub max_bytes: u64,
    pub max_side: u32,
}

impl Default for Icon {
    fn default() -> Self {
        Icon {
            max_bytes: 64 * 1024,
            max_side: 256,
        }
    }
}

/// Whether `name` may name an icon: a plain file name ([a-z0-9._-], not
/// starting with a dot, 1 to 40 characters) ending in `.svg` or `.png`.
pub fn icon_name_ok(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"._-".contains(&c))
        && (name.ends_with(".svg") || name.ends_with(".png"))
}

/// Checks the icon `name` holding `bytes` against `limits`: its type
/// (`svg` or `png`) or the reason it is refused. Nothing is cleaned: a
/// static, self-contained SVG or a small PNG, or a refusal saying why.
pub fn icon_check(name: &str, bytes: &[u8], limits: &Icon) -> Result<&'static str, String> {
    let refuse = |why: String| Err(format!("the icon {name} is refused: {why}"));
    if !icon_name_ok(name) {
        return refuse("an icon is an .svg or .png file".into());
    }
    if bytes.len() as u64 > limits.max_bytes {
        return refuse(format!(
            "{} bytes, over the {}-byte limit",
            bytes.len(),
            limits.max_bytes
        ));
    }
    if name.ends_with(".png") {
        let (w, h) = png_size(bytes).map_err(|why| format!("the icon {name} is refused: {why}"))?;
        let side = limits.max_side;
        if w == 0 || h == 0 || w > side || h > side {
            return refuse(format!(
                "{w} by {h} pixels; a PNG icon is at most {side} by {side}"
            ));
        }
        Ok("png")
    } else {
        svg_refusal(bytes).map_or(Ok("svg"), refuse)
    }
}

/// A PNG's width and height, from its signature and IHDR chunk, once its
/// chunks are walked to IEND and nothing follows it.
fn png_size(b: &[u8]) -> Result<(u32, u32), &'static str> {
    const NOT: &str = "not a PNG file";
    let be = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
    if b.len() < 33 || &b[..8] != b"\x89PNG\r\n\x1a\n" || be(8) != 13 || &b[12..16] != b"IHDR" {
        return Err(NOT);
    }
    // Each chunk: its length, its type, its data and a CRC.
    let mut at = 8usize;
    loop {
        let Some(head) = b.get(at..at + 8) else {
            return Err(NOT);
        };
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let next = at
            .checked_add(12)
            .and_then(|n| n.checked_add(len))
            .filter(|n| *n <= b.len())
            .ok_or(NOT)?;
        if &head[4..8] == b"IEND" {
            if next != b.len() {
                return Err("data after the PNG's end (IEND)");
            }
            return Ok((be(16), be(20)));
        }
        at = next;
    }
}

/// Why an SVG is refused, or `None`. The check is on the text, case
/// ignored: anything that runs, loads from elsewhere or embeds another kind
/// of content is refused; a reference inside the file (`#id`) is fine.
fn svg_refusal(bytes: &[u8]) -> Option<String> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Some("an SVG icon is UTF-8 text".into());
    };
    let t = text.to_ascii_lowercase();
    if !t.contains("<svg") {
        return Some("not an SVG file (no <svg> element)".into());
    }
    for (needle, why) in [
        ("<script", "it holds a script"),
        ("javascript:", "it holds a script (javascript:)"),
        (
            "<foreignobject",
            "it embeds foreign content (foreignObject)",
        ),
        ("<iframe", "it embeds foreign content (iframe)"),
        ("<embed", "it embeds foreign content (embed)"),
        ("<object", "it embeds foreign content (object)"),
        (
            "<!doctype",
            "it has a DOCTYPE, which can load from elsewhere",
        ),
        (
            "<!entity",
            "it declares an entity, which can load from elsewhere",
        ),
        ("<?xml-stylesheet", "it loads a stylesheet from elsewhere"),
        ("@import", "it imports a stylesheet"),
        ("data:", "it embeds content as a data: URL"),
    ] {
        if t.contains(needle) {
            return Some(why.into());
        }
    }
    // An event handler attribute: `on<letters>=` after whitespace.
    let b = t.as_bytes();
    for (i, w) in t.match_indices("on") {
        let before = i.checked_sub(1).map(|j| b[j]);
        if !before.is_some_and(|c| c.is_ascii_whitespace()) {
            continue;
        }
        let rest = &t[i + w.len()..];
        let letters = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
        if letters > 0 && rest[letters..].trim_start().starts_with('=') {
            return Some(format!("it has an event handler (on{})", &rest[..letters]));
        }
    }
    // A reference is to something inside the file (`#id`) or refused:
    // href, xlink:href, src and url().
    for key in ["href", "src"] {
        for (i, _) in t.match_indices(key) {
            let rest = t[i + key.len()..].trim_start();
            let Some(rest) = rest.strip_prefix('=') else {
                continue;
            };
            let value = rest.trim_start().trim_start_matches(['"', '\'']);
            if !value.starts_with('#') {
                return Some(format!("it refers outside itself ({key})"));
            }
        }
    }
    for (i, _) in t.match_indices("url(") {
        let value = t[i + 4..].trim_start().trim_start_matches(['"', '\'']);
        if !value.starts_with('#') {
            return Some("it refers outside itself (url())".into());
        }
    }
    None
}

/// Whether `name` is a plain file name a package can carry as a member.
pub fn member_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 100
        && !name.contains(['/', '\\', '\0', '\n'])
}

impl Control {
    /// Why these fields cannot make a package, or `Ok` when they can.
    pub fn check(&self) -> Result<(), String> {
        let name = &self.package;
        let legal = name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '-' | '.'));
        if name.is_empty() || !legal || !name.starts_with(|c: char| c.is_ascii_alphanumeric()) {
            return Err(format!("package name {name:?} is not a legal package name"));
        }
        for (field, value) in [
            ("version", &self.version),
            ("architecture", &self.architecture),
            ("maintainer", &self.maintainer),
        ] {
            if value.trim().is_empty() || value.contains('\n') {
                return Err(format!("{field} must be one non-empty line"));
            }
        }
        if self.description.trim().is_empty() {
            return Err("description must not be empty".into());
        }
        if let Some(dep) = self
            .depends
            .iter()
            .find(|d| d.trim().is_empty() || d.contains('\n'))
        {
            return Err(format!("dependency {dep:?} must be one non-empty line"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for member in &self.members {
            if !member_name_ok(&member.name) {
                return Err(format!(
                    "member {:?} must be a plain file name of at most 100 bytes",
                    member.name
                ));
            }
            if !seen.insert(member.name.as_str()) {
                return Err(format!("member {:?} is named twice", member.name));
            }
            if let Some(limits) = &member.icon {
                icon_check(&member.name, &member.bytes, limits)?;
            }
        }
        Ok(())
    }

    /// The control file: fields in the order opkg and dpkg write them,
    /// `Installed-Size` (KiB, rounded up) after the maintainer, the
    /// description last.
    pub fn text(&self, installed_bytes: u64) -> String {
        let mut out = String::new();
        field(&mut out, "Package", &self.package);
        field(&mut out, "Version", &self.version);
        field(&mut out, "Architecture", &self.architecture);
        field(&mut out, "Maintainer", &self.maintainer);
        field(
            &mut out,
            "Installed-Size",
            &installed_bytes.div_ceil(1024).to_string(),
        );
        if !self.depends.is_empty() {
            field(&mut out, "Depends", &self.depends.join(", "));
        }
        let mut lines = self.description.trim_end().split('\n');
        field(
            &mut out,
            "Description",
            lines.next().unwrap_or_default().trim_end(),
        );
        for line in lines {
            let line = line.trim_end();
            if line.trim().is_empty() {
                out.push_str(" .\n");
            } else {
                out.push(' ');
                out.push_str(line);
                out.push('\n');
            }
        }
        out
    }
}

fn field(out: &mut String, name: &str, value: &str) {
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push('\n');
}
