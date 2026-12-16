//! The icon rule of a package member: a static, self-contained SVG or a
//! small PNG, each refusal in words that say why. Nothing is cleaned.

use gaia_types::{Icon, icon_check};

const PLAIN: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16"><defs><linearGradient id="g"/></defs><circle cx="8" cy="8" r="6" fill="url(#g)"/><use href="#g"/></svg>"##;

fn png(w: u32, h: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend_from_slice(&w.to_be_bytes());
    b.extend_from_slice(&h.to_be_bytes());
    b.extend_from_slice(&[8, 6, 0, 0, 0]);
    // The IHDR's CRC (not checked), then IEND: the end of the file.
    b.extend_from_slice(&[0; 4]);
    b.extend_from_slice(b"\0\0\0\0IEND\xaeB`\x82");
    b
}

#[test]
fn a_plain_svg_and_a_small_png_are_taken() {
    let rule = Icon::default();
    assert_eq!(icon_check("icon.svg", PLAIN.as_bytes(), &rule), Ok("svg"));
    assert_eq!(icon_check("icon-dark.png", &png(256, 64), &rule), Ok("png"));
    // The limits are the member's: a larger PNG under a larger side.
    let large = Icon {
        max_bytes: 1 << 20,
        max_side: 512,
    };
    assert_eq!(icon_check("icon.png", &png(512, 512), &large), Ok("png"));
}

#[test]
fn each_refusal_says_why() {
    let rule = Icon::default();
    let svg = |body: &str| PLAIN.replace("</svg>", &format!("{body}</svg>"));
    let cases: Vec<(&str, Vec<u8>, &str)> = vec![
        ("icon.gif", b"GIF89a".to_vec(), ".svg or .png"),
        ("../icon.svg", PLAIN.as_bytes().to_vec(), ".svg or .png"),
        ("Icon.svg", PLAIN.as_bytes().to_vec(), ".svg or .png"),
        (
            "icon.svg",
            vec![b' '; 65537],
            "65537 bytes, over the 65536-byte limit",
        ),
        (
            "icon.png",
            png(257, 16),
            "257 by 16 pixels; a PNG icon is at most 256 by 256",
        ),
        ("icon.png", png(0, 16), "0 by 16 pixels"),
        (
            "icon.png",
            b"not a png at all, really".to_vec(),
            "not a PNG file",
        ),
        ("icon.svg", vec![0xff, 0xfe], "UTF-8"),
        ("icon.svg", b"<html/>".to_vec(), "no <svg> element"),
        (
            "icon.svg",
            svg("<script>alert(1)</script>").into_bytes(),
            "it holds a script",
        ),
        (
            "icon.svg",
            svg(r#"<a href="javascript:x()"/>"#).into_bytes(),
            "javascript:",
        ),
        (
            "icon.svg",
            svg(r#"<rect onclick="x()"/>"#).into_bytes(),
            "event handler (onclick)",
        ),
        (
            "icon.svg",
            svg("<foreignObject><div/></foreignObject>").into_bytes(),
            "foreignObject",
        ),
        ("icon.svg", svg("<iframe/>").into_bytes(), "(iframe)"),
        ("icon.svg", svg("<embed/>").into_bytes(), "(embed)"),
        ("icon.svg", svg("<object/>").into_bytes(), "(object)"),
        (
            "icon.svg",
            svg(r#"<image href="https://example.com/a.png"/>"#).into_bytes(),
            "refers outside itself (href)",
        ),
        (
            "icon.svg",
            svg(r#"<use xlink:href="other.svg#a"/>"#).into_bytes(),
            "refers outside itself (href)",
        ),
        (
            "icon.svg",
            svg(r#"<img src="a.png"/>"#).into_bytes(),
            "refers outside itself (src)",
        ),
        (
            "icon.svg",
            svg(r#"<rect fill="url(https://x/y)"/>"#).into_bytes(),
            "(url())",
        ),
        (
            "icon.svg",
            svg(r#"<image href="data:image/png;base64,AAAA"/>"#).into_bytes(),
            "data: URL",
        ),
        (
            "icon.svg",
            format!("<!DOCTYPE svg [<!ENTITY x SYSTEM \"file:///etc/passwd\">]>{PLAIN}")
                .into_bytes(),
            "DOCTYPE",
        ),
        (
            "icon.svg",
            format!("<!ENTITY x 'y'>{PLAIN}").into_bytes(),
            "declares an entity",
        ),
        (
            "icon.svg",
            format!("<?xml-stylesheet href=\"#s\"?>{PLAIN}").into_bytes(),
            "loads a stylesheet",
        ),
        (
            "icon.svg",
            svg("<style>@import 'https://x/y.css';</style>").into_bytes(),
            "imports",
        ),
    ];
    for (name, bytes, want) in cases {
        let err = icon_check(name, &bytes, &rule).expect_err(name);
        assert!(
            err.starts_with(&format!("the icon {name} is refused: ")),
            "{err}"
        );
        assert!(err.contains(want), "{name}: {err} (wanted {want:?})");
    }
}

/// The shared corpus (`tests/icons`): each file has the hash and gets the
/// verdict its line in `VERDICTS` says, and every file there has a line.
/// The installer's copy of the rule runs the same files to the same
/// verdicts, so a file one side accepts and the other refuses fails both.
#[test]
fn the_shared_corpus_gets_its_verdicts() {
    use sha2::{Digest as _, Sha256};
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/icons");
    let verdicts = std::fs::read_to_string(dir.join("VERDICTS")).expect("VERDICTS");
    let mut listed = std::collections::BTreeSet::new();
    for line in verdicts.lines().filter(|l| !l.starts_with('#')) {
        let fields: Vec<&str> = line.split('\t').collect();
        let [name, sha, verdict, words] = fields[..] else {
            panic!("a line is name, sha256, verdict and words, by tabs: {line:?}");
        };
        let bytes = std::fs::read(dir.join(name)).expect(name);
        let hex: String = Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(hex, sha, "{name}: not the file the corpus names");
        match (icon_check(name, &bytes, &Icon::default()), verdict) {
            (Ok(kind), "svg" | "png") => assert_eq!(kind, verdict, "{name}"),
            (Err(why), "refused") => {
                assert!(why.contains(words), "{name}: {why} (wanted {words:?})")
            }
            (got, want) => panic!("{name}: {got:?}, the corpus says {want}"),
        }
        listed.insert(name.to_string());
    }
    for entry in std::fs::read_dir(&dir).expect("dir") {
        let name = entry
            .expect("entry")
            .file_name()
            .into_string()
            .expect("utf-8");
        assert!(
            name == "VERDICTS" || listed.contains(&name),
            "{name} has no verdict"
        );
    }
    assert_eq!(listed.len(), 13);
}
