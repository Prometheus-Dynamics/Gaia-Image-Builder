//! `gaia.strip.runtime-libs` on real ELF files, built with the host's C
//! compiler under the toolchain runtimes' names: a root where something links
//! libstdc++ keeps it, one where nothing does loses it, and nothing that is
//! not on a list is touched. Without a C compiler the tests say SKIPPED,
//! unless `GAIA_REQUIRE_TOOLS=1`, when they fail.

use gaia_step::{Ctx, Store};
use gaia_strip::runtime_libs;
use gaia_types::{FileEntry, Tree};
use std::path::{Path, PathBuf};
use std::process::Command;

fn cc() -> Option<String> {
    let found = [
        "/usr/bin/cc",
        "/usr/bin/gcc",
        "/usr/local/bin/cc",
        "/bin/cc",
    ]
    .into_iter()
    .find(|path| Path::new(path).exists());
    if found.is_none() {
        assert!(
            std::env::var_os("GAIA_REQUIRE_TOOLS").is_none(),
            "GAIA_REQUIRE_TOOLS is set, and a C compiler is missing"
        );
        println!("SKIPPED: a C compiler is not installed");
    }
    found.map(str::to_string)
}

fn run(program: &str, args: &[&str]) {
    let status = Command::new(program)
        .args(args)
        .status()
        .unwrap_or_else(|e| panic!("{program}: {e}"));
    assert!(status.success(), "{program} {args:?} failed");
}

/// A shared library `file` (its SONAME `soname`) in the tree's usr/lib, with
/// one function named after `symbol`, linked against `needs` (file names
/// there).
fn library(cc: &str, root: &Path, file: &str, soname: &str, symbol: &str, needs: &[&str]) {
    let lib = root.join("tree/usr/lib");
    std::fs::create_dir_all(&lib).expect("mkdir");
    let src = root.join(format!("{symbol}.c"));
    std::fs::write(&src, format!("int {symbol}(void) {{ return 1; }}\n")).expect("write");
    let lib_str = lib.display().to_string();
    let mut args = vec![
        "-shared".to_string(),
        "-fPIC".into(),
        format!("-Wl,-soname,{soname}"),
        "-Wl,--no-as-needed".into(),
        "-o".into(),
        format!("{lib_str}/{file}"),
        src.display().to_string(),
        format!("-L{lib_str}"),
    ];
    args.extend(needs.iter().map(|need| format!("-l:{need}")));
    run(cc, &args.iter().map(String::as_str).collect::<Vec<_>>());
}

/// A program at usr/bin/`name` linked against `needs`.
fn program(cc: &str, root: &Path, name: &str, needs: &[&str]) {
    let bin = root.join("tree/usr/bin");
    std::fs::create_dir_all(&bin).expect("mkdir");
    let src = root.join(format!("{name}.c"));
    std::fs::write(&src, "int main(void) { return 0; }\n").expect("write");
    let lib_str = root.join("tree/usr/lib").display().to_string();
    let mut args = vec![
        "-Wl,--no-as-needed".to_string(),
        "-o".into(),
        bin.join(name).display().to_string(),
        src.display().to_string(),
        format!("-L{lib_str}"),
    ];
    args.extend(needs.iter().map(|need| format!("-l:{need}")));
    run(cc, &args.iter().map(String::as_str).collect::<Vec<_>>());
}

/// A root as a prebuilt toolchain leaves it: libstdc++ (with its version
/// link and gdb file), libgfortran and libgomp that no program links, a C++
/// binding (libgpiodcxx) that needs libstdc++ and that nothing needs, a
/// libgcc_s nothing links, a plain library nothing links, and a program
/// linked against `app_needs`.
fn root(cc: &str, dir: &Path, app_needs: &[&str]) -> (String, Tree) {
    library(cc, dir, "libstdc++.so.6.0.34", "libstdc++.so.6", "cxx", &[]);
    let lib = dir.join("tree/usr/lib");
    std::os::unix::fs::symlink("libstdc++.so.6.0.34", lib.join("libstdc++.so.6")).expect("link");
    std::fs::write(lib.join("libstdc++.so.6.0.34-gdb.py"), "# gdb\n").expect("write");
    library(
        cc,
        dir,
        "libgfortran.so.5.0.0",
        "libgfortran.so.5",
        "fortran",
        &[],
    );
    std::os::unix::fs::symlink("libgfortran.so.5.0.0", lib.join("libgfortran.so.5")).expect("link");
    library(cc, dir, "libgomp.so.1.0.0", "libgomp.so.1", "gomp", &[]);
    library(
        cc,
        dir,
        "libgpiodcxx.so.2.1.1",
        "libgpiodcxx.so.2",
        "gpiodcxx",
        &["libstdc++.so.6"],
    );
    library(cc, dir, "libgcc_s.so.1", "libgcc_s.so.1", "gcc_s", &[]);
    library(cc, dir, "libplain.so.1", "libplain.so.1", "plain", &[]);
    std::fs::write(lib.join("ld-linux-test.so.1"), "loader\n").expect("write");
    program(cc, dir, "app", app_needs);
    let store_path = dir.join("store");
    let store = Store::open(&store_path).expect("store");
    let entry = |path: &str| FileEntry {
        path: path.into(),
        mode: 0o644,
        uid: 0,
        gid: 0,
        xattrs: Default::default(),
    };
    let tree = Tree {
        object: store.put_tree(&dir.join("tree")).expect("put").into(),
        entries: vec![entry("usr/lib/libgomp.so.1.0.0"), entry("usr/bin/app")],
    };
    (store_path.display().to_string(), tree)
}

fn pruned(
    store: &str,
    tree: &Tree,
    extra: &[(&str, &str)],
    keep: &[(&str, &str)],
) -> Result<(PathBuf, Vec<String>, String), String> {
    pruned_requiring(store, tree, extra, keep, &[])
}

/// [`pruned`], the root promising `require` to what is installed onto it.
fn pruned_requiring(
    store: &str,
    tree: &Tree,
    extra: &[(&str, &str)],
    keep: &[(&str, &str)],
    require: &[&str],
) -> Result<(PathBuf, Vec<String>, String), String> {
    let json = |list: &[(&str, &str)]| {
        let items: Vec<String> = list
            .iter()
            .map(|(lib, reason)| format!("{{\"lib\":\"{lib}\",\"reason\":\"{reason}\"}}"))
            .collect();
        format!("[{}]", items.join(","))
    };
    let (extra, keep) = (json(extra), json(keep));
    let require = (!require.is_empty()).then(|| {
        let items: Vec<String> = require.iter().map(|lib| format!("\"{lib}\"")).collect();
        format!("[{}]", items.join(","))
    });
    let (out, report) = runtime_libs(
        store,
        tree.clone(),
        Some(&extra),
        Some(&keep),
        require.as_ref(),
        &Ctx::new(),
    )
    .map_err(|e| e.to_string())?;
    let opened = Store::open(store).expect("store");
    let dir = out.object.path_in(&opened).expect("in store");
    let text =
        std::fs::read_to_string(report.object.path_in(&opened).expect("in store")).expect("report");
    let entries = out.entries.iter().map(|e| e.path.clone()).collect();
    Ok((dir, entries, text))
}

fn has(dir: &Path, name: &str) -> bool {
    dir.join("usr/lib").join(name).symlink_metadata().is_ok()
}

#[test]
fn a_runtime_nothing_links_is_removed_and_one_something_links_is_kept() {
    let Some(cc) = cc() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = root(&cc, dir.path(), &[]);
    let (out, entries, report) = pruned(&store, &tree, &[], &[]).expect("prunes");
    println!("{report}");
    // Fortran and OpenMP: nothing needs them. Their links go with them, and
    // the entry of a removed file.
    for gone in [
        "libgfortran.so.5.0.0",
        "libgfortran.so.5",
        "libgomp.so.1.0.0",
    ] {
        assert!(!has(&out, gone), "{gone} is still there");
    }
    assert_eq!(entries, ["usr/bin/app"]);
    // libstdc++ stays: an ELF in the root needs it, although no program does.
    for kept in [
        "libstdc++.so.6.0.34",
        "libstdc++.so.6",
        "libstdc++.so.6.0.34-gdb.py",
        "libgpiodcxx.so.2.1.1",
    ] {
        assert!(has(&out, kept), "{kept} is gone");
    }
    assert!(
        report.contains("kept    libstdc++: needed by usr/lib/libgpiodcxx.so.2.1.1\n"),
        "{report}"
    );
    // Not on a list: never touched, linked or not.
    assert!(has(&out, "libgcc_s.so.1") && has(&out, "libplain.so.1"));
    assert!(
        !report.contains("libgcc_s") && !report.contains("libplain"),
        "{report}"
    );
    let size = |name: &str| {
        std::fs::metadata(dir.path().join("tree/usr/lib").join(name))
            .expect("stat")
            .len()
    };
    let fortran = size("libgfortran.so.5.0.0");
    assert!(
        report.contains(&format!(
            "removed libgfortran: a toolchain runtime library; no ELF in the root needs it: {fortran} B in usr/lib/libgfortran.so.5 usr/lib/libgfortran.so.5.0.0\n"
        )),
        "{report}"
    );
    assert!(
        report.ends_with(&format!(
            "saved   {} B in 3 files\n",
            fortran + size("libgomp.so.1.0.0")
        )),
        "{report}"
    );

    // A program that links libstdc++: kept, by its name.
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = root(&cc, dir.path(), &["libstdc++.so.6"]);
    let (out, _, report) = pruned(
        &store,
        &tree,
        &[("libgpiodcxx", "nothing here uses the C++ binding")],
        &[],
    )
    .expect("prunes");
    println!("{report}");
    assert!(has(&out, "libstdc++.so.6.0.34") && has(&out, "libstdc++.so.6"));
    assert!(!has(&out, "libgpiodcxx.so.2.1.1"));
    assert!(
        report.contains("kept    libstdc++: needed by usr/bin/app\n"),
        "{report}"
    );
}

#[test]
fn a_library_the_product_names_goes_first_and_what_only_it_needed_after() {
    let Some(cc) = cc() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = root(&cc, dir.path(), &[]);
    let (out, _, report) = pruned(
        &store,
        &tree,
        &[(
            "libgpiodcxx",
            "Buildroot builds the C++ binding whenever the toolchain has C++",
        )],
        &[("libgomp", "the camera plugin loads it by name")],
    )
    .expect("prunes");
    println!("{report}");
    for gone in [
        "libgpiodcxx.so.2.1.1",
        "libstdc++.so.6.0.34",
        "libstdc++.so.6",
        "libstdc++.so.6.0.34-gdb.py",
        "libgfortran.so.5.0.0",
    ] {
        assert!(!has(&out, gone), "{gone} is still there");
    }
    assert!(has(&out, "libgomp.so.1.0.0"), "kept by name");
    assert!(
        report.contains(
            "removed libgpiodcxx: named by the product: Buildroot builds the C++ binding whenever the toolchain has C++; no ELF in the root needs it: "
        ),
        "{report}"
    );
    assert!(
        report.contains(
            "removed libstdc++: a toolchain runtime library; no ELF in the root needs it (round 2: only removed libraries needed it): "
        ),
        "{report}"
    );
    assert!(
        report.contains(
            "kept    libgomp: the product keeps it: the camera plugin loads it by name\n"
        ),
        "{report}"
    );
}

#[test]
fn a_list_that_names_what_is_not_there_or_not_allowed_fails_by_name() {
    let Some(cc) = cc() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = root(&cc, dir.path(), &[]);
    for (extra, keep, says) in [
        (
            vec![("libnothere", "x")],
            vec![],
            "extra libnothere: the root has no libnothere.so*; remove it from the list",
        ),
        (
            vec![],
            vec![("libquadmath", "x")],
            "keep libquadmath: the root has no libquadmath.so*; remove it from the list",
        ),
        (
            vec![],
            vec![("libplain", "x")],
            "keep libplain: not a toolchain runtime library this step removes",
        ),
        (
            vec![("libgcc_s", "x")],
            vec![],
            "extra libgcc_s: libgcc_s is loaded by name at run time",
        ),
        (
            vec![("libgomp", "x")],
            vec![],
            "extra libgomp: libgomp is a toolchain runtime library, removed already",
        ),
    ] {
        let error = pruned(&store, &tree, &extra, &keep).expect_err(says);
        assert!(error.contains(says), "{says}: {error}");
    }
}

/// A zip of `members`, stored: the shape of a jar.
fn jar(members: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let (mut out, mut central) = (Vec::new(), Vec::new());
    let le16 = |n: usize| (n as u16).to_le_bytes();
    let le32 = |n: usize| (n as u32).to_le_bytes();
    for (name, data) in members {
        let offset = out.len();
        out.extend(0x0403_4b50u32.to_le_bytes());
        out.extend([20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend(le32(data.len()));
        out.extend(le32(data.len()));
        out.extend(le16(name.len()));
        out.extend([0, 0]);
        out.extend(name.as_bytes());
        out.extend(data);
        central.extend(0x0201_4b50u32.to_le_bytes());
        central.extend([20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend(le32(data.len()));
        central.extend(le32(data.len()));
        central.extend(le16(name.len()));
        central.extend([0; 12]);
        central.extend(le32(offset));
        central.extend(name.as_bytes());
    }
    let at = out.len();
    out.extend(&central);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend(le16(members.len()));
    out.extend(le16(members.len()));
    out.extend(le32(central.len()));
    out.extend(le32(at));
    out.extend([0, 0]);
    out
}

#[test]
fn a_jars_native_for_the_roots_architecture_keeps_what_it_needs() {
    let Some(cc) = cc() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    // The natives, built apart: one for the root's architecture that needs
    // libstdc++, one for another architecture that needs libgfortran.
    let natives = dir.path().join("natives");
    library(
        &cc,
        &natives,
        "libstdc++.so.6",
        "libstdc++.so.6",
        "cxx",
        &[],
    );
    library(
        &cc,
        &natives,
        "libgfortran.so.5",
        "libgfortran.so.5",
        "fortran",
        &[],
    );
    library(
        &cc,
        &natives,
        "libjni.so",
        "libjni.so",
        "jni",
        &["libstdc++.so.6"],
    );
    library(
        &cc,
        &natives,
        "libforeign.so",
        "libforeign.so",
        "foreign",
        &["libgfortran.so.5"],
    );
    let read = |name: &str| std::fs::read(natives.join("tree/usr/lib").join(name)).expect("read");
    let mut foreign = read("libforeign.so");
    let machine = u16::from_le_bytes([foreign[18], foreign[19]]);
    let other: u16 = if machine == 183 { 62 } else { 183 };
    foreign[18..20].copy_from_slice(&other.to_le_bytes());
    let app = dir.path().join("tree/opt/app");
    std::fs::create_dir_all(&app).expect("mkdir");
    std::fs::write(
        app.join("app.jar"),
        jar(&[
            ("org/app/Main.class", b"\xca\xfe\xba\xbe".to_vec()),
            ("linux/host/libjni.so", read("libjni.so")),
            ("linux/other/libforeign.so", foreign),
        ]),
    )
    .expect("jar");
    let (store, tree) = root(&cc, dir.path(), &[]);
    let extra = [("libgpiodcxx", "nothing here uses the C++ binding")];
    let (out, _, report) = pruned(&store, &tree, &extra, &[]).expect("prunes");
    println!("{report}");
    // Without the jar only the C++ binding needed libstdc++; the jar's
    // native keeps it, named by jar and member.
    assert!(has(&out, "libstdc++.so.6.0.34") && has(&out, "libstdc++.so.6"));
    assert!(
        report.contains("kept    libstdc++: needed by opt/app/app.jar!linux/host/libjni.so\n"),
        "{report}"
    );
    // A native for another architecture is never loaded here.
    assert!(!has(&out, "libgfortran.so.5.0.0"), "{report}");

    // A jar that cannot be read keeps every listed library, and says why.
    let dir = tempfile::tempdir().expect("tempdir");
    let app = dir.path().join("tree/opt/app");
    std::fs::create_dir_all(&app).expect("mkdir");
    std::fs::write(app.join("broken.jar"), b"not a zip").expect("jar");
    let (store, tree) = root(&cc, dir.path(), &[]);
    let (out, _, report) = pruned(&store, &tree, &[], &[]).expect("prunes");
    println!("{report}");
    assert!(has(&out, "libgfortran.so.5.0.0") && has(&out, "libgomp.so.1.0.0"));
    assert!(
        report.contains(
            "kept    libgfortran: needed by opt/app/broken.jar (a jar that could not be read: not a zip: no end of central directory)\n"
        ),
        "{report}"
    );
}

/// A promise: each promised library must be in the root when the step is
/// done. A promised runtime library stays when it is kept (the plan keeps
/// each one an image promises); one the root lacks, or one removed, fails
/// the step by its name.
#[test]
fn a_promised_library_the_root_lacks_fails_the_step() {
    let Some(cc) = cc() else {
        return;
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let (store, tree) = root(&cc, dir.path(), &[]);
    // Nothing links libstdc++ or libgfortran; kept, libstdc++ stays.
    let (out, _, report) = pruned_requiring(
        &store,
        &tree,
        &[],
        &[("libstdc++", "promised at base_libs level 1: add-ons")],
        &["ld-linux-test", "libplain", "libstdc++"],
    )
    .expect("the promise holds");
    println!("{report}");
    assert!(has(&out, "libstdc++.so.6.0.34") && has(&out, "libplain.so.1"));

    // Not in the root at all.
    let err = pruned_requiring(
        &store,
        &tree,
        &[],
        &[],
        &["ld-linux-other", "libplain", "libz"],
    )
    .expect_err("libz is missing");
    assert!(
        err.contains("the root has no ld-linux-other.so*, libz.so*"),
        "{err}"
    );
    assert!(!err.contains("libplain.so*"), "{err}");

    // Removed as unused, because nothing kept it.
    let err = pruned_requiring(&store, &tree, &[], &[], &["libgfortran"])
        .expect_err("libgfortran is removed");
    assert!(err.contains("the root has no libgfortran.so*"), "{err}");
}
