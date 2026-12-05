//! Tests for `gaia.size.diff` and `gaia_size::diff`: section and symbol
//! deltas, top growing/shrinking ordering, flash/RAM regression caps, store
//! caching, reproducibility across fresh stores, and schema validation.

use gaia_size::{
    CrateSummary, DIFF_FORMAT, DIFF_VERSION, ElfDiffReport, ElfReport, MetricDelta,
    SectionCategory, SectionSummary, SymbolSummary, check_regression, diff_reports,
    render_diff_text, size_diff,
};
use gaia_step::{Ctx, logs_dir, step_records};
use gaia_store::Store;
use gaia_types::{Artifact, ArtifactKind};

#[allow(clippy::too_many_arguments)]
fn sample_report(
    elf: &str,
    sha_digit: char,
    text: u64,
    rodata: u64,
    data: u64,
    bss: u64,
    sections: Vec<SectionSummary>,
    top_symbols: Vec<SymbolSummary>,
) -> ElfReport {
    ElfReport {
        format: gaia_size::elf::FORMAT.into(),
        version: gaia_size::elf::VERSION,
        elf: elf.into(),
        elf_sha256: std::iter::repeat_n(sha_digit, 64).collect(),
        elf_bytes: text + rodata + data + 1024,
        class: "elf32".into(),
        endian: "little".into(),
        machine: 243,
        isa: None,
        float_abi: None,
        text_bytes: text,
        rodata_bytes: rodata,
        data_bytes: data,
        bss_bytes: bss,
        flash_bytes: text + rodata + data,
        ram_bytes: data + bss,
        ram_excluded: Vec::new(),
        sections,
        top_symbols,
        crates: Vec::new(),
    }
}

fn store_report(store: &Store, report: &ElfReport) -> Artifact {
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("elf-size.json");
    std::fs::write(&file, serde_json::to_vec_pretty(report).expect("json")).expect("write");
    Artifact {
        kind: ArtifactKind::parse("report"),
        object: store.put_file(&file).expect("put_file").into(),
    }
}

fn baseline_and_current() -> (ElfReport, ElfReport) {
    let base = sample_report(
        "bin/app",
        'a',
        10_000,
        4_000,
        512,
        8_192,
        vec![
            SectionSummary {
                name: ".text".into(),
                category: SectionCategory::Text,
                addr: 0x1000,
                size: 10_000,
            },
            SectionSummary {
                name: ".rodata".into(),
                category: SectionCategory::Rodata,
                addr: 0x4000,
                size: 4_000,
            },
            SectionSummary {
                name: ".data".into(),
                category: SectionCategory::Data,
                addr: 0x2000_0000,
                size: 512,
            },
            SectionSummary {
                name: ".bss".into(),
                category: SectionCategory::Bss,
                addr: 0x2000_0200,
                size: 8_192,
            },
            SectionSummary {
                name: ".legacy".into(),
                category: SectionCategory::Rodata,
                addr: 0x6000,
                size: 256,
            },
        ],
        vec![
            SymbolSummary {
                name: "render_frame".into(),
                section: ".text".into(),
                category: SectionCategory::Text,
                size: 3_000,
            },
            SymbolSummary {
                name: "OLD_TABLE".into(),
                section: ".rodata".into(),
                category: SectionCategory::Rodata,
                size: 1_024,
            },
            SymbolSummary {
                name: "RING_BUF".into(),
                section: ".bss".into(),
                category: SectionCategory::Bss,
                size: 4_096,
            },
            SymbolSummary {
                name: "unchanged_fn".into(),
                section: ".text".into(),
                category: SectionCategory::Text,
                size: 500,
            },
        ],
    );

    let cur = sample_report(
        "bin/app",
        'b',
        11_500,
        3_600,
        768,
        7_168,
        vec![
            SectionSummary {
                name: ".text".into(),
                category: SectionCategory::Text,
                addr: 0x1000,
                size: 11_500,
            },
            SectionSummary {
                name: ".rodata".into(),
                category: SectionCategory::Rodata,
                addr: 0x4000,
                size: 3_600,
            },
            SectionSummary {
                name: ".data".into(),
                category: SectionCategory::Data,
                addr: 0x2000_0000,
                size: 768,
            },
            SectionSummary {
                name: ".bss".into(),
                category: SectionCategory::Bss,
                addr: 0x2000_0300,
                size: 7_168,
            },
            SectionSummary {
                name: ".new_tbl".into(),
                category: SectionCategory::Rodata,
                addr: 0x7000,
                size: 640,
            },
        ],
        vec![
            SymbolSummary {
                name: "render_frame".into(),
                section: ".text".into(),
                category: SectionCategory::Text,
                size: 4_200,
            },
            SymbolSummary {
                name: "NEW_CACHE".into(),
                section: ".data".into(),
                category: SectionCategory::Data,
                size: 256,
            },
            SymbolSummary {
                name: "RING_BUF".into(),
                section: ".bss".into(),
                category: SectionCategory::Bss,
                size: 3_072,
            },
            SymbolSummary {
                name: "unchanged_fn".into(),
                section: ".text".into(),
                category: SectionCategory::Text,
                size: 500,
            },
        ],
    );

    (base, cur)
}

#[test]
fn computes_exact_metric_section_and_symbol_deltas() {
    let (base, cur) = baseline_and_current();
    let diff = diff_reports(&base, &cur, 10);

    assert_eq!(diff.format, DIFF_FORMAT);
    assert_eq!(diff.version, DIFF_VERSION);
    assert_eq!(
        diff.text,
        MetricDelta {
            baseline: 10_000,
            current: 11_500,
            delta: 1_500
        }
    );
    assert_eq!(
        diff.rodata,
        MetricDelta {
            baseline: 4_000,
            current: 3_600,
            delta: -400
        }
    );
    assert_eq!(
        diff.data,
        MetricDelta {
            baseline: 512,
            current: 768,
            delta: 256
        }
    );
    assert_eq!(
        diff.bss,
        MetricDelta {
            baseline: 8_192,
            current: 7_168,
            delta: -1_024
        }
    );
    // flash: (10000+4000+512)=14512 -> (11500+3600+768)=15868 => +1356
    assert_eq!(
        diff.flash,
        MetricDelta {
            baseline: 14_512,
            current: 15_868,
            delta: 1_356
        }
    );
    // ram: (512+8192)=8704 -> (768+7168)=7936 => -768
    assert_eq!(
        diff.ram,
        MetricDelta {
            baseline: 8_704,
            current: 7_936,
            delta: -768
        }
    );

    // Sections sorted by |delta| desc: .text (+1500), .bss (-1024), .new_tbl (+640), .rodata (-400), .data (+256), .legacy (-256)
    let sec_names: Vec<(&str, i64)> = diff
        .sections
        .iter()
        .map(|s| (s.name.as_str(), s.delta))
        .collect();
    assert_eq!(
        sec_names,
        vec![
            (".text", 1_500),
            (".bss", -1_024),
            (".new_tbl", 640),
            (".rodata", -400),
            (".data", 256),
            (".legacy", -256),
        ]
    );

    // Growing symbols: render_frame (+1200), NEW_CACHE (+256); unchanged_fn excluded.
    assert_eq!(diff.top_growing.len(), 2);
    assert_eq!(diff.top_growing[0].name, "render_frame");
    assert_eq!(diff.top_growing[0].delta, 1_200);
    assert_eq!(diff.top_growing[1].name, "NEW_CACHE");
    assert_eq!(diff.top_growing[1].delta, 256);

    // Shrinking symbols: OLD_TABLE (-1024) and RING_BUF (-1024), tie-broken by name asc.
    assert_eq!(diff.top_shrinking.len(), 2);
    assert_eq!(diff.top_shrinking[0].name, "OLD_TABLE");
    assert_eq!(diff.top_shrinking[0].delta, -1_024);
    assert_eq!(diff.top_shrinking[1].name, "RING_BUF");
    assert_eq!(diff.top_shrinking[1].delta, -1_024);

    // top_symbols truncation respected.
    let truncated = diff_reports(&base, &cur, 1);
    assert_eq!(truncated.top_growing.len(), 1);
    assert_eq!(truncated.top_shrinking.len(), 1);

    let txt = render_diff_text(&diff);
    assert!(txt.contains("flash"), "{txt}");
    assert!(txt.contains("+1356"), "{txt}");
    assert!(txt.contains("-768"), "{txt}");
    assert!(txt.contains("render_frame"), "{txt}");
    assert!(txt.contains("OLD_TABLE"), "{txt}");
}

#[test]
fn regression_caps_enforce_zero_positive_and_disabled_thresholds() {
    let (base, cur) = baseline_and_current();
    // flash delta = +1356, ram delta = -768
    let diff = diff_reports(&base, &cur, 5);

    // Negative caps disable both checks.
    assert!(check_regression(&diff, -1, -1).is_ok());
    // Exact inclusive cap on flash passes; ram shrank so 0 passes.
    assert!(check_regression(&diff, 1_356, 0).is_ok());
    // 1 byte tighter on flash fails and names the top growing symbol.
    let err = check_regression(&diff, 1_355, 0).expect_err("flash cap exceeded");
    assert!(err.contains("flash grew by +1356 B"), "{err}");
    assert!(err.contains("render_frame (+1200 B in .text)"), "{err}");
    // Strict zero-regression on flash fails.
    assert!(check_regression(&diff, 0, -1).is_err());

    // Identical reports pass strict zero-regression on both flash and RAM.
    let same = diff_reports(&base, &base, 5);
    assert!(check_regression(&same, 0, 0).is_ok());
    let txt = render_diff_text(&same);
    assert!(txt.contains("(none)"), "{txt}");

    // Reverse diff: flash shrank (-1356), ram grew (+768).
    let rev = diff_reports(&cur, &base, 5);
    assert!(check_regression(&rev, 0, 768).is_ok());
    let ram_err = check_regression(&rev, 0, 767).expect_err("ram cap exceeded");
    assert!(ram_err.contains("ram grew by +768 B"), "{ram_err}");
}

#[test]
fn node_caches_reproduces_across_stores_and_validates_inputs() {
    let work = tempfile::tempdir().expect("tempdir");
    let store_a_path = work.path().join("a/store");
    let store_b_path = work.path().join("b/store");
    let store_a = Store::open(&store_a_path).expect("store a");
    let store_b = Store::open(&store_b_path).expect("store b");
    let (base, cur) = baseline_and_current();

    let base_a = store_report(&store_a, &base);
    let cur_a = store_report(&store_a, &cur);
    let base_b = store_report(&store_b, &base);
    let cur_b = store_report(&store_b, &cur);

    let sa = store_a_path.display().to_string();
    let sb = store_b_path.display().to_string();

    let (d1, s1) = size_diff(&sa, base_a.clone(), cur_a.clone(), -1, -1, 10, &Ctx::new())
        .expect("size_diff run 1");
    let (d2, s2) = size_diff(&sa, base_a.clone(), cur_a.clone(), -1, -1, 10, &Ctx::new())
        .expect("size_diff run 2");
    assert_eq!(d1.object, d2.object);
    assert_eq!(s1.object, s2.object);

    // Fresh store produces byte-identical JSON and text outputs.
    let (db, sb_art) = size_diff(&sb, base_b, cur_b, -1, -1, 10, &Ctx::new()).expect("store b");
    assert_eq!(d1.object, db.object);
    assert_eq!(s1.object, sb_art.object);

    let parsed: ElfDiffReport = serde_json::from_slice(
        &std::fs::read(d1.object.path_in(&store_a).expect("in store")).expect("read"),
    )
    .expect("json");
    assert_eq!(parsed.flash.delta, 1_356);
    assert_eq!(parsed.ram.delta, -768);

    let text =
        std::fs::read_to_string(s1.object.path_in(&store_a).expect("in store")).expect("read text");
    assert!(
        !text.contains(&work.path().display().to_string()),
        "no host path in summary"
    );

    let records = step_records(&logs_dir(&store_a));
    let made: Vec<bool> = records.iter().map(|r| r.made).collect();
    assert_eq!(made, [true, false]);

    // Regression gate failure returns Err.
    let gate_err =
        size_diff(&sa, base_a.clone(), cur_a, 100, -1, 10, &Ctx::new()).expect_err("over cap");
    assert!(
        gate_err.to_string().contains("flash grew by +1356 B"),
        "{gate_err}"
    );

    // Non-`gaia.elf-size` JSON is refused.
    let bad_file = work.path().join("bad.json");
    std::fs::write(&bad_file, r#"{"format":"other","version":1}"#).expect("write");
    let bad = Artifact {
        kind: ArtifactKind::parse("report"),
        object: store_a.put_file(&bad_file).expect("put").into(),
    };
    assert!(size_diff(&sa, bad, base_a, -1, -1, 10, &Ctx::new()).is_err());
}

#[test]
fn diffs_per_crate_attribution_and_names_growing_crates_on_regression() {
    let (mut base, mut cur) = baseline_and_current();
    base.crates = vec![
        CrateSummary {
            name: "my_hal".into(),
            flash_bytes: 8_000,
            ram_bytes: 2_048,
            symbol_count: 10,
        },
        CrateSummary {
            name: "core".into(),
            flash_bytes: 6_512,
            ram_bytes: 0,
            symbol_count: 12,
        },
    ];
    cur.crates = vec![
        CrateSummary {
            name: "my_hal".into(),
            flash_bytes: 9_800,
            ram_bytes: 2_048,
            symbol_count: 14,
        },
        CrateSummary {
            name: "core".into(),
            flash_bytes: 6_068,
            ram_bytes: 0,
            symbol_count: 11,
        },
    ];

    let diff = diff_reports(&base, &cur, 5);
    assert_eq!(diff.crates.len(), 2);
    assert_eq!(diff.crates[0].name, "my_hal");
    assert_eq!(diff.crates[0].flash.delta, 1_800);
    assert_eq!(diff.crates[0].symbol_count.delta, 4);
    assert_eq!(diff.crates[1].name, "core");
    assert_eq!(diff.crates[1].flash.delta, -444);

    let txt = render_diff_text(&diff);
    assert!(
        txt.contains("crate deltas:") && txt.contains("my_hal") && txt.contains("+1800"),
        "{txt}"
    );

    let err = check_regression(&diff, 500, 0).expect_err("over flash cap");
    assert!(
        err.contains("top growing crates: my_hal (+1800 B flash, 0 B ram)"),
        "{err}"
    );
}
