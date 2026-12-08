//! Repeatable release-mode benchmarks for Gaia's hot paths.
//!
//! Run with `scripts/bench.sh` or:
//! `cargo test --release --locked -p gaia --test all perf_ -- --ignored --nocapture --test-threads=1`
//!
//! Every benchmark prints its exact output digest so optimizations can be
//! verified bit-for-bit deterministic against the baseline.

use gaia_lock::{DownloadFile, Entry, Hashed, Lock};
use gaia_step::{Ctx, KeyBuilder};
use gaia_store::{Check, Digest, Store, file_digest, source_tree_digest, tree_digest};
use gaia_types::{Artifact, ArtifactKind, FileEntry, Image, ImageKind, Layer, Size, Tree};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn median(mut samples: Vec<Duration>) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1_000.0
}

fn mib_per_s(bytes: usize, d: Duration) -> f64 {
    (bytes as f64 / (1024.0 * 1024.0)) / d.as_secs_f64()
}

/// Deterministic pseudo-random bytes (xorshift64*) with no external RNG dep.
fn fill_pattern(buf: &mut [u8], mut seed: u64) {
    for chunk in buf.chunks_mut(8) {
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        let word = seed.wrapping_mul(0x2545_f491_4f6c_dd1d).to_le_bytes();
        chunk.copy_from_slice(&word[..chunk.len()]);
    }
}

/// Creates a deterministic nested directory tree with `files` regular files
/// (`bytes_per_file` each) and `files / 10` symlinks across 30 subdirectories.
fn make_tree(root: &Path, files: usize, bytes_per_file: usize, seed: u64) -> usize {
    let mut total_bytes = 0usize;
    let mut buf = vec![0u8; bytes_per_file];
    for dir_i in 0..30 {
        let sub = root.join(format!("usr/lib/pkg-{dir_i:02}/sub"));
        fs::create_dir_all(&sub).expect("mkdir");
    }
    for i in 0..files {
        let dir_i = i % 30;
        let path = root.join(format!("usr/lib/pkg-{dir_i:02}/sub/file-{i:04}.dat"));
        fill_pattern(&mut buf, seed.wrapping_add(i as u64).wrapping_mul(0x9e37));
        fs::write(&path, &buf).expect("write");
        let mode = if i % 7 == 0 { 0o755 } else { 0o644 };
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("chmod");
        total_bytes += bytes_per_file;
        if i % 10 == 0 {
            let link = root.join(format!("usr/lib/pkg-{dir_i:02}/sub/link-{i:04}"));
            symlink(format!("file-{i:04}.dat"), &link).expect("symlink");
        }
    }
    total_bytes
}

#[test]
#[ignore = "benchmark; run via scripts/bench.sh"]
fn perf_store_and_lock() {
    let tmp = tempfile::tempdir().expect("tempdir");

    // 1. file_digest: 64 MiB file
    let file_size = 64 * 1024 * 1024;
    let big_file = tmp.path().join("big.bin");
    {
        let mut f = File::create(&big_file).expect("create");
        let mut chunk = vec![0u8; 1024 * 1024];
        for i in 0..64u64 {
            fill_pattern(&mut chunk, 0x1234_5678 + i);
            f.write_all(&chunk).expect("write");
        }
    }
    let mut samples = Vec::new();
    let mut big_digest = Digest::of_bytes(b"");
    for _ in 0..5 {
        let t0 = Instant::now();
        big_digest = file_digest(&big_file).expect("file_digest");
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH file_digest_64mib: {:.2} ms ({:.1} MiB/s) digest={big_digest}",
        ms(d),
        mib_per_s(file_size, d)
    );

    // 2. tree_digest & source_tree_digest: 1,500 files (~15 MiB) + 150 symlinks
    let tree_dir = tmp.path().join("tree");
    let tree_bytes = make_tree(&tree_dir, 1_500, 10 * 1024, 0xabcd);
    let mut samples = Vec::new();
    let mut t_digest = Digest::of_bytes(b"");
    for _ in 0..5 {
        let t0 = Instant::now();
        t_digest = tree_digest(&tree_dir).expect("tree_digest");
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH tree_digest_1500f: {:.2} ms ({:.1} MiB/s) digest={t_digest}",
        ms(d),
        mib_per_s(tree_bytes, d)
    );

    let mut samples = Vec::new();
    let mut s_digest = Digest::of_bytes(b"");
    for _ in 0..5 {
        let t0 = Instant::now();
        s_digest = source_tree_digest(&tree_dir).expect("source_tree_digest");
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH source_tree_digest_1500f: {:.2} ms ({:.1} MiB/s) digest={s_digest}",
        ms(d),
        mib_per_s(tree_bytes, d)
    );

    // 3. Store::check(Check::Digest) warm verified-state check on 1,500-file tree
    let store = Store::open(tmp.path().join("store")).expect("store");
    let obj = store.put_tree(&tree_dir).expect("put_tree");
    assert!(store.check(&obj, Check::Digest));
    let mut samples = Vec::new();
    for _ in 0..5 {
        let t0 = Instant::now();
        assert!(store.check(&obj, Check::Digest));
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH store_check_verified_1500f: {:.2} ms digest={}",
        ms(d),
        obj.digest
    );

    // 4. Store::path + Digest::to_string (200,000 iterations)
    let mut samples = Vec::new();
    let mut acc = 0usize;
    for _ in 0..5 {
        let t0 = Instant::now();
        for _ in 0..200_000 {
            let p = store.path(&obj);
            acc = acc.wrapping_add(p.as_os_str().len());
            acc = acc.wrapping_add(obj.digest.to_string().len());
        }
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!("BENCH store_path_display_200k: {:.2} ms acc={acc}", ms(d));

    // 5. Lock::render + Lock::parse (50 sources + 500 download files)
    let mut lock = Lock::default();
    let sample_digest = big_digest.to_string();
    for i in 0..50 {
        lock.insert(
            &format!("component-{i:02}.src"),
            Entry::Git {
                url: format!("https://example.invalid/org/repo-{i:02}.git"),
                reference: format!("v1.{i}.0"),
                commit: big_digest.hex()[..40].to_string(),
            },
        );
    }
    let files: Vec<DownloadFile> = (0..500)
        .map(|i| DownloadFile {
            path: format!("pkg-{i:03}/archive-{i:03}.tar.xz"),
            urls: vec![
                format!("https://mirror-a.invalid/dl/pkg-{i:03}/archive-{i:03}.tar.xz"),
                format!("https://mirror-b.invalid/dl/pkg-{i:03}/archive-{i:03}.tar.xz"),
            ],
            digest: sample_digest.clone(),
            hashed: if i % 2 == 0 {
                Hashed::HashFile
            } else {
                Hashed::FirstFetch
            },
        })
        .collect();
    lock.insert(
        "buildroot.downloads",
        Entry::Downloads {
            inputs: sample_digest,
            files,
        },
    );
    let mut render_samples = Vec::new();
    let mut parse_samples = Vec::new();
    let mut rendered = String::new();
    for _ in 0..5 {
        let t0 = Instant::now();
        rendered = lock.render();
        render_samples.push(t0.elapsed());
        let t1 = Instant::now();
        let parsed = Lock::parse(&rendered).expect("parse");
        parse_samples.push(t1.elapsed());
        assert_eq!(parsed, lock);
    }
    let render_digest = Digest::of_bytes(rendered.as_bytes());
    println!(
        "BENCH lock_render_550: {:.2} ms digest={render_digest}",
        ms(median(render_samples))
    );
    println!("BENCH lock_parse_550: {:.2} ms", ms(median(parse_samples)));
}

#[test]
#[ignore = "benchmark; run via scripts/bench.sh"]
fn perf_plan_step_recipe() {
    let root = repo_root();
    let recipes_dir = root.join("recipes");

    // 1. Recipes::load_dir (all 30 recipes x 25 iterations)
    let mut samples = Vec::new();
    let mut count = 0usize;
    for _ in 0..5 {
        let t0 = Instant::now();
        for _ in 0..25 {
            let loaded = gaia_recipe::Recipes::load_dir(&recipes_dir).expect("recipes");
            count = loaded.by_name.len();
        }
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH recipes_load_dir_x25: {:.2} ms ({:.2} ms/load, {count} recipes)",
        ms(d),
        ms(d) / 25.0
    );

    // 2. KeyBuilder::finish (20,000 keys with 20 configs + 8 inputs)
    let digests: Vec<Digest> = (0..8u8).map(|i| Digest::of_bytes(&[i; 32])).collect();
    let mut samples = Vec::new();
    let mut last_key = None;
    for _ in 0..5 {
        let t0 = Instant::now();
        for iter in 0..20_000u32 {
            let mut kb = KeyBuilder::new("gaia.bench.step", 1);
            for c in 0..20u32 {
                kb = kb.config(
                    match c % 4 {
                        0 => "alpha",
                        1 => "beta",
                        2 => "gamma",
                        _ => "delta",
                    },
                    format!("val-{iter}-{c}"),
                );
            }
            for (i, dig) in digests.iter().enumerate() {
                kb = kb.input(
                    match i {
                        0 => "in0",
                        1 => "in1",
                        2 => "in2",
                        3 => "in3",
                        4 => "in4",
                        5 => "in5",
                        6 => "in6",
                        _ => "in7",
                    },
                    *dig,
                );
            }
            last_key = Some(kb.finish());
        }
        samples.push(t0.elapsed());
    }
    let d = median(samples);
    println!(
        "BENCH key_builder_20k: {:.2} ms ({:.1} us/key) last={:?}",
        ms(d),
        d.as_secs_f64() * 1e6 / 20_000.0,
        last_key.expect("key")
    );

    // 3. End-to-end `gaia plan` across all 6 locked example products
    let gaia_bin = env!("CARGO_BIN_EXE_gaia");
    let products = [
        "examples/products/cm5-libcamera/product.toml",
        "examples/products/k230d-ai-cam/product.toml",
        "examples/products/k230d-zero/product.toml",
        "examples/products/luckfox-aura-bench/product.toml",
        "examples/products/rock-5c-demo/product.toml",
        "examples/products/zero-3e-demo/product.toml",
    ];
    let tmp = tempfile::tempdir().expect("tempdir");
    let store_dir = tmp.path().join("store");
    let mut samples = Vec::new();
    let mut plan_hash = Digest::of_bytes(b"");
    for _ in 0..5 {
        let t0 = Instant::now();
        let mut combined = Vec::new();
        for product in &products {
            let out = Command::new(gaia_bin)
                .arg("plan")
                .arg(root.join(product))
                .arg("--recipes")
                .arg(&recipes_dir)
                .arg("--store")
                .arg(&store_dir)
                .output()
                .expect("gaia plan");
            assert!(
                out.status.success(),
                "gaia plan {product} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            combined.extend_from_slice(&out.stdout);
        }
        samples.push(t0.elapsed());
        plan_hash = Digest::of_bytes(&combined);
    }
    let d = median(samples);
    println!(
        "BENCH gaia_plan_6_products: {:.2} ms ({:.2} ms/product) digest={plan_hash}",
        ms(d),
        ms(d) / products.len() as f64
    );
}

#[test]
#[ignore = "benchmark; run via scripts/bench.sh"]
fn perf_compress_tree_flash() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let tree_dir = tmp.path().join("src-tree");
    let tree_bytes = make_tree(&tree_dir, 600, 20 * 1024, 0xfeed);

    // 1. gaia.compress.tar on 600-file / 12 MiB stored tree
    let mut tar_samples = Vec::new();
    let mut tar_digest = Digest::of_bytes(b"");
    let mut tar_path = PathBuf::new();
    let mut tar_size = 0usize;
    for run in 0..3 {
        let store_path = tmp.path().join(format!("store-tar-{run}"));
        let store = Store::open(&store_path).expect("store");
        let obj = store.put_tree(&tree_dir).expect("put_tree");
        let tree = Tree {
            object: obj.into(),
            entries: vec![FileEntry {
                path: "usr/lib/pkg-00/sub/file-0000.dat".into(),
                mode: 0o755,
                uid: 0,
                gid: 0,
                xattrs: BTreeMap::new(),
            }],
        };
        let cx = Ctx::new();
        let t0 = Instant::now();
        let archive =
            gaia_compress::tar_tree(store_path.to_str().expect("utf8"), tree, &cx).expect("tar");
        tar_samples.push(t0.elapsed());
        let aref = archive.object.object_ref().expect("ref");
        tar_digest = aref.digest;
        tar_path = store.path(&aref);
        tar_size = fs::metadata(&tar_path).expect("meta").len() as usize;
    }
    let d = median(tar_samples);
    println!(
        "BENCH tar_tree_600f_12mib: {:.2} ms ({:.1} MiB/s) digest={tar_digest}",
        ms(d),
        mib_per_s(tree_bytes, d)
    );

    // 2. gaia.compress.zstd (level 3, 2 threads) on the 12 MiB tar
    let mut zstd_samples = Vec::new();
    let mut zstd_digest = Digest::of_bytes(b"");
    for run in 0..3 {
        let store_path = tmp.path().join(format!("store-zstd-{run}"));
        let store = Store::open(&store_path).expect("store");
        let obj = store.put_file(&tar_path).expect("put_file");
        let art = Artifact {
            kind: ArtifactKind::Archive,
            object: obj.into(),
        };
        let cx = Ctx::new();
        let t0 = Instant::now();
        let out = gaia_compress::compress_zstd(store_path.to_str().expect("utf8"), art, 3, 2, &cx)
            .expect("zstd");
        zstd_samples.push(t0.elapsed());
        zstd_digest = out.object.object_ref().expect("ref").digest;
    }
    let d = median(zstd_samples);
    println!(
        "BENCH compress_zstd_12mib: {:.2} ms ({:.1} MiB/s) digest={zstd_digest}",
        ms(d),
        mib_per_s(tar_size, d)
    );

    // 3. gaia.tree.merge on 3 layers x 400 files
    let layer_dirs: Vec<PathBuf> = (0..3)
        .map(|l| {
            let dir = tmp.path().join(format!("layer-{l}"));
            for i in 0..400 {
                let sub = dir.join(format!("usr/share/l{l}/d{:02}", i % 20));
                fs::create_dir_all(&sub).expect("mkdir");
                let mut data = [0u8; 2048];
                fill_pattern(&mut data, (l as u64) * 1000 + i as u64);
                fs::write(sub.join(format!("f-{i:03}.bin")), data).expect("write");
            }
            dir
        })
        .collect();
    let mut merge_samples = Vec::new();
    let mut merge_digests = (Digest::of_bytes(b""), Digest::of_bytes(b""));
    for run in 0..3 {
        let store_path = tmp.path().join(format!("store-merge-{run}"));
        let store = Store::open(&store_path).expect("store");
        let layers: Vec<Layer> = layer_dirs
            .iter()
            .enumerate()
            .map(|(l, dir)| {
                let obj = store.put_tree(dir).expect("put_tree");
                Layer {
                    owner: format!("layer-{l}"),
                    tree: Tree {
                        object: obj.into(),
                        entries: Vec::new(),
                    },
                    replaces: Vec::new(),
                }
            })
            .collect();
        let cx = Ctx::new();
        let t0 = Instant::now();
        let (merged, owners) =
            gaia_tree::merge_layers(store_path.to_str().expect("utf8"), &layers, &cx)
                .expect("merge");
        merge_samples.push(t0.elapsed());
        merge_digests = (
            merged.object.object_ref().expect("tree").digest,
            owners.object.object_ref().expect("owners").digest,
        );
    }
    let d = median(merge_samples);
    println!(
        "BENCH tree_merge_3x400f: {:.2} ms tree={} owners={}",
        ms(d),
        merge_digests.0,
        merge_digests.1
    );

    // 4. gaia.flash.image (signed, 192 MiB image: 64 MiB zero block + 64 MiB data block + 64 MiB hole)
    let img_path = tmp.path().join("disk.img");
    {
        let mut f = File::create(&img_path).expect("create");
        // Block 0 (0..64 MiB): explicit zeros written to disk (exercises zero-scan)
        let zeros = vec![0u8; 1024 * 1024];
        for _ in 0..64 {
            f.write_all(&zeros).expect("zeros");
        }
        // Block 1 (64..128 MiB): non-zero header + repeating compressible data (fast LZMA2)
        let mut line = vec![0u8; 1024 * 1024];
        for chunk in line.chunks_mut(64) {
            chunk.copy_from_slice(
                b"gaia-bench-image-block-data-0123456789abcdef0123456789abcdef0123",
            );
        }
        for _ in 0..64 {
            f.write_all(&line).expect("data");
        }
        // Block 2 (128..192 MiB): sparse hole
        f.set_len(192 * 1024 * 1024).expect("set_len");
    }
    let key_env = std::env::var("GAIA_BENCH_FLASH_KEY")
        .ok()
        .map(|_| "GAIA_BENCH_FLASH_KEY".to_string());
    let mut flash_samples = Vec::new();
    let mut flash_digest = Digest::of_bytes(b"");
    for run in 0..3 {
        let store_path = tmp.path().join(format!("store-flash-{run}"));
        let store = Store::open(&store_path).expect("store");
        let obj = store.put_file(&img_path).expect("put_file");
        let image = Image {
            kind: ImageKind::Disk,
            object: obj.into(),
            size: Size::mib(192),
            partitions: Vec::new(),
        };
        let cx = Ctx::new();
        let t0 = Instant::now();
        let out = gaia_flash_image::flash_image(
            store_path.to_str().expect("utf8"),
            image,
            "bench-board",
            "disk",
            key_env.as_ref(),
            None,
            &cx,
        )
        .expect("flash_image");
        flash_samples.push(t0.elapsed());
        flash_digest = out.object.object_ref().expect("ref").digest;
    }
    let d = median(flash_samples);
    println!(
        "BENCH flash_image_192mib: {:.2} ms ({:.1} MiB/s) digest={flash_digest}",
        ms(d),
        mib_per_s(192 * 1024 * 1024, d)
    );
}
