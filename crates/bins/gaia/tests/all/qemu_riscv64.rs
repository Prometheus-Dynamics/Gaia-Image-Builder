//! `scripts/qemu-riscv64-virt.sh`: the riscv64 QEMU tier's command line and
//! its refusals, read from `--print` and the exit codes. No guest is booted
//! here. Without qemu-system-riscv64 or its OpenSBI firmware the checks that
//! need them return early.

use std::path::{Path, PathBuf};
use std::process::Command;

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/qemu-riscv64-virt.sh")
}

fn run(args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(script()).args(args).output().expect("runs");
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn qemu_here() -> bool {
    let found = Command::new("sh")
        .args(["-c", "command -v qemu-system-riscv64"])
        .output()
        .is_ok_and(|out| out.status.success());
    found && Path::new("/usr/share/qemu/opensbi-riscv64-generic-fw_dynamic.bin").exists()
}

/// A wrong call is exit 2 with its reason, before any tool is looked for.
#[test]
fn a_wrong_call_is_refused() {
    let (code, _, err) = run(&[]);
    assert_eq!(code, Some(2));
    assert!(err.contains("usage:"), "{err}");
    let (code, _, err) = run(&["--kernel", "k", "--root", "r", "--initramfs", "i"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("--root and --initramfs: one of them"), "{err}");
    let (code, _, err) = run(&["--kernel", "k", "--no-such"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("usage:"), "{err}");
}

/// The CPU has the vector extension the K230 family's userspace is built
/// for, unless another is asked for; `--root` wants a root filesystem tree.
#[test]
fn the_cpu_has_the_vector_extension_unless_another_is_named() {
    if !qemu_here() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = dir.path().join("Image");
    std::fs::write(&kernel, b"not a kernel").expect("write");
    let kernel = kernel.to_str().expect("utf-8");
    let (code, out, err) = run(&["--kernel", kernel, "--print"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.starts_with("qemu-system-riscv64 -M virt -cpu rv64\\,v=true\\,vlen=128 -m 256M "),
        "{out}"
    );
    assert!(!out.contains("-initrd"), "{out}");
    let (code, out, _) = run(&["--kernel", kernel, "--cpu", "rv64", "--print"]);
    assert_eq!(code, Some(0));
    assert!(out.contains(" -cpu rv64 -m 256M "), "{out}");

    // A root tree: it has /sbin/init, and the command names it.
    let root = dir.path().join("root");
    std::fs::create_dir_all(&root).expect("mkdir");
    let root_arg = root.to_str().expect("utf-8");
    let (code, _, err) = run(&["--kernel", kernel, "--root", root_arg, "--print"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("has no /sbin/init"), "{err}");
    std::fs::create_dir_all(root.join("sbin")).expect("mkdir");
    std::fs::write(root.join("sbin/init"), b"").expect("write");
    let (code, out, err) = run(&["--kernel", kernel, "--root", root_arg, "--print"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(
        out.contains("-initrd") && out.contains("initramfs\\ of\\ "),
        "{out}"
    );
    let (code, _, err) = run(&["--kernel", "/no/such/Image", "--print"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("no kernel: /no/such/Image"), "{err}");
}

/// Packing a riscv64 `--root` tree produces byte-identical newc cpio archives
/// and deterministic SHA-256 provenance across separate directories and runs,
/// and refuses `--pack-initramfs` without `--root`.
#[test]
fn root_initramfs_packing_is_byte_reproducible_and_records_sha256_provenance() {
    let dir = tempfile::tempdir().expect("tempdir");
    let kernel = dir.path().join("Image");
    let bios = dir.path().join("opensbi.bin");
    std::fs::write(&kernel, b"riscv64-kernel-fixture").expect("write kernel");
    std::fs::write(&bios, b"opensbi-firmware-fixture").expect("write bios");

    let run_with_bios = |args: &[&str]| {
        let out = Command::new(script())
            .env("QEMU_RISCV64_BIOS", &bios)
            .args(args)
            .output()
            .expect("runs");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };

    // Fail-closed: --pack-initramfs without --root is exit 2.
    let (code, _, err) = run_with_bios(&[
        "--kernel",
        kernel.to_str().expect("utf-8"),
        "--pack-initramfs",
        dir.path().join("nope.cpio").to_str().expect("utf-8"),
    ]);
    assert_eq!(code, Some(2));
    assert!(err.contains("--pack-initramfs requires --root"), "{err}");

    // Two separate root trees with identical content in different host dirs
    // must pack into byte-identical initramfs.cpio and provenance records.
    let make_root = |name: &str| {
        let r = dir.path().join(name);
        std::fs::create_dir_all(r.join("sbin")).expect("mkdir sbin");
        std::fs::create_dir_all(r.join("etc")).expect("mkdir etc");
        std::fs::write(r.join("sbin/init"), b"#!/bin/sh\necho ok\n").expect("write init");
        std::fs::write(r.join("etc/release"), b"generic-riscv64\n").expect("write rel");
        r
    };
    let root_a = make_root("tree-alpha");
    let root_b = make_root("tree-beta");
    // Give the two trees distinct mtimes so reproducibility does not depend on
    // both landing in the same wall-clock second.
    for (root, stamp) in [(&root_a, "@1700000000"), (&root_b, "@1700000123")] {
        let status = Command::new("find")
            .arg(root)
            .args(["-exec", "touch", "-h", "-d", stamp, "{}", "+"])
            .status()
            .expect("touch mtimes");
        assert!(status.success(), "touch mtimes failed");
    }
    let cpio_a = dir.path().join("a.cpio");
    let cpio_b = dir.path().join("b.cpio");
    let rec_a = dir.path().join("a.prov");
    let rec_b = dir.path().join("b.prov");

    for (root, cpio, rec) in [(&root_a, &cpio_a, &rec_a), (&root_b, &cpio_b, &rec_b)] {
        let (code, _, err) = run_with_bios(&[
            "--kernel",
            kernel.to_str().expect("utf-8"),
            "--root",
            root.to_str().expect("utf-8"),
            "--pack-initramfs",
            cpio.to_str().expect("utf-8"),
            "--record",
            rec.to_str().expect("utf-8"),
        ]);
        assert_eq!(code, Some(0), "{err}");
    }

    let bytes_a = std::fs::read(&cpio_a).expect("read a");
    let bytes_b = std::fs::read(&cpio_b).expect("read b");
    assert!(!bytes_a.is_empty());
    assert_eq!(
        bytes_a, bytes_b,
        "packed riscv64 initramfs must be byte-reproducible"
    );

    let prov_a = std::fs::read_to_string(&rec_a).expect("read rec a");
    let prov_b = std::fs::read_to_string(&rec_b).expect("read rec b");
    assert_eq!(prov_a, prov_b, "SHA-256 provenance must be byte-identical");
    assert!(
        prov_a.contains("machine virt cpu rv64,v=true,vlen=128 memory 256M smp 2"),
        "{prov_a}"
    );
    assert!(prov_a.contains("kernel sha256 "), "{prov_a}");
    assert!(prov_a.contains("bios sha256 "), "{prov_a}");
    assert!(prov_a.contains("initramfs sha256 "), "{prov_a}");
}
