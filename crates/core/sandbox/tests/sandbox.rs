//! A tool in the sandbox: what it can write, whether it reaches the
//! network, and whether the same inputs make the same output.
//!
//! The root filesystem here is this host's `/usr` with the usual top-level
//! links, standing in for an image's. Where bubblewrap or user namespaces
//! are missing the tests say SKIPPED, unless `GAIA_REQUIRE_SANDBOX=1`, when
//! they fail.

use gaia_sandbox::{Limits, Sandbox};
use gaia_step::{Ctx, KeyBuilder, Step, StepError, ToolOutput};
use gaia_store::{Digest, Store};
use std::io::Write;
use std::net::TcpListener;
use std::path::{Path, PathBuf};

const BWRAP: &str = "/usr/bin/bwrap";

/// Whether a sandbox can run here.
fn available() -> bool {
    let ok = Path::new(BWRAP).exists()
        && std::process::Command::new(BWRAP)
            .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
            .status()
            .is_ok_and(|s| s.success());
    if !ok {
        assert!(
            std::env::var_os("GAIA_REQUIRE_SANDBOX").is_none(),
            "GAIA_REQUIRE_SANDBOX is set, and no sandbox runs here"
        );
        println!("SKIPPED: no bubblewrap with user namespaces here");
    }
    ok
}

/// A root filesystem: the top-level links of a merged-/usr system and an
/// `etc`, with the host's `/usr` bound in as an input.
fn rootfs(dir: &Path) -> PathBuf {
    let root = dir.join("rootfs");
    std::fs::create_dir_all(root.join("etc")).expect("mkdir");
    for (link, target) in [
        ("bin", "usr/bin"),
        ("lib", "usr/lib"),
        ("lib64", "usr/lib64"),
        ("sbin", "usr/sbin"),
    ] {
        std::os::unix::fs::symlink(target, root.join(link)).expect("symlink");
    }
    std::fs::write(root.join("etc/image-file"), "from the image\n").expect("write");
    root
}

fn sandbox(dir: &Path) -> Sandbox {
    Sandbox::new(BWRAP, rootfs(dir)).input("/usr", "/usr")
}

/// Runs `script` with `/bin/sh` in `sandbox`, in a step of its own.
fn run(store: &Path, sandbox: Sandbox, script: &str) -> Result<(ToolOutput, PathBuf), StepError> {
    let store = Store::open(store).expect("store");
    let cx = Ctx::new();
    let key = sandbox
        .key(KeyBuilder::new("test.sandbox", 1).config("script", script))
        .finish();
    let out = std::sync::Mutex::new(None);
    let made = Step::new(&store, &cx, "test.sandbox", key).look_up_or_make(
        &[("out", Path::new("out"))],
        |work| {
            let dir = work.dir().join("out");
            std::fs::create_dir(&dir).map_err(|e| StepError::body("test", e))?;
            let tool = sandbox
                .output(&dir, "/out")
                .tool("/bin/sh")
                .map_err(|e| StepError::body("test", e))?;
            let output = work.run(&tool.arg("-c").arg(script))?;
            *out.lock().expect("lock") = Some(output);
            Ok(())
        },
    )?;
    let path = store.path(&made.outputs["out"]);
    let output = out.lock().expect("lock").take().expect("ran");
    Ok((output, path))
}

#[test]
fn a_tool_writes_only_its_output() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input");
    std::fs::create_dir(&input).expect("mkdir");
    std::fs::write(input.join("src.txt"), "source\n").expect("write");
    let script = r#"
        for p in /out /tmp / /etc /usr /in /proc/sys/kernel; do
            if touch "$p/written" 2>/dev/null; then echo "writable $p"; else echo "refused $p"; fi
        done
        echo hi > /out/hello
        cat /etc/image-file /in/src.txt > /out/read
        id -u
    "#;
    let (output, out) = run(
        &dir.path().join("store"),
        sandbox(dir.path()).input(&input, "/in"),
        script,
    )
    .expect("runs");
    println!("{}", output.stdout_tail.join("\n"));
    let writable: Vec<_> = output
        .stdout_tail
        .iter()
        .filter(|l| l.starts_with("writable"))
        .collect();
    assert_eq!(writable, ["writable /out", "writable /tmp"]);
    assert_eq!(output.stdout_tail.last().map(String::as_str), Some("0"));
    assert_eq!(
        std::fs::read_to_string(out.join("read")).expect("read"),
        "from the image\nsource\n"
    );
    // The host sees nothing but the output: the input, the image and /tmp
    // (a tmpfs) are untouched.
    assert_eq!(std::fs::read_dir(&input).expect("ls").count(), 1);
    assert!(
        !dir.path().join("rootfs/written").exists()
            && !dir.path().join("rootfs/etc/written").exists()
    );
    assert!(out.join("written").exists() && out.join("hello").exists());
}

#[test]
fn the_network_is_off_unless_declared() {
    if !available() {
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut stream = stream;
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nhello\n",
            );
        }
    });
    let script = format!(
        "cat /proc/net/dev | tail -n +3 | cut -d: -f1 | tr -d ' ' | tr '\\n' ' '; echo; \
         if curl -s --max-time 5 http://127.0.0.1:{port}/ >/dev/null; then echo reached; else echo unreachable; fi"
    );
    let dir = tempfile::tempdir().expect("tempdir");
    let (off, _) = run(&dir.path().join("store"), sandbox(dir.path()), &script).expect("runs");
    println!("network off: {:?}", off.stdout_tail);
    assert_eq!(off.stdout_tail, ["lo ", "unreachable"]);
    let other = tempfile::tempdir().expect("tempdir");
    let (on, _) = run(
        &other.path().join("store"),
        sandbox(other.path()).network(true),
        &script,
    )
    .expect("runs");
    println!("network declared: {:?}", on.stdout_tail);
    assert_eq!(on.stdout_tail.last().map(String::as_str), Some("reached"));
}

#[test]
fn the_same_inputs_give_the_same_output() {
    if !available() {
        return;
    }
    let script = "sha256sum /etc/image-file > /out/sums; date +%s > /tmp/now; ls / > /out/top";
    let digest = |dir: &Path| -> Digest {
        let (_, out) = run(&dir.join("store"), sandbox(dir), script).expect("runs");
        gaia_store::tree_digest(&out).expect("digest")
    };
    let (one, two) = (
        tempfile::tempdir().expect("t"),
        tempfile::tempdir().expect("t"),
    );
    let (a, b) = (digest(one.path()), digest(two.path()));
    println!("two runs in two stores: {a} and {b}");
    assert_eq!(a, b);
}

#[test]
fn host_limits_apply_and_are_in_the_key() {
    if !available() {
        return;
    }
    let cpu = std::fs::read_to_string("/proc/self/status")
        .expect("status")
        .lines()
        .find_map(|l| l.strip_prefix("Cpus_allowed_list:"))
        .map(|l| l.trim().split([',', '-']).next().unwrap_or("0").to_string())
        .expect("cpus");
    let limits = Limits {
        cpus: Some((cpu.clone(), PathBuf::from("/usr/bin/taskset"))),
        jobs: Some(3),
    };
    let dir = tempfile::tempdir().expect("tempdir");
    let script =
        "grep Cpus_allowed_list /proc/self/status | tr -d '\\t'; echo \"$MAKEFLAGS $GAIA_JOBS\"";
    let base = sandbox(dir.path());
    let (output, _) = run(
        &dir.path().join("store"),
        base.clone().limits(limits.clone()),
        script,
    )
    .expect("runs");
    println!("limits: {:?}", output.stdout_tail);
    assert_eq!(
        output.stdout_tail,
        [format!("Cpus_allowed_list:{cpu}"), "-j3 3".to_string()]
    );
    let key = |sandbox: Sandbox| sandbox.key(KeyBuilder::new("k", 1)).finish();
    assert_ne!(key(base.clone()), key(base.clone().limits(limits)));
    assert_ne!(key(base.clone()), key(base.clone().network(true)));
    assert_ne!(key(base.clone()), key(base.clone().input("/x", "/in")));
}

/// The CPU a tool spends in the sandbox, and in the processes it waits for,
/// is in its step's record, as it is for a tool run outside one.
#[test]
fn a_sandboxed_tools_cpu_time_is_recorded() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let store = dir.path().join("store");
    let spin = "i=0; while [ $i -lt 300000 ]; do i=$((i+1)); done";
    let script = format!("({spin}); touch /out/done");
    run(&store, sandbox(dir.path()), &script).expect("runs");
    let store = Store::open(&store).expect("store");
    let records = gaia_step::step_records(&gaia_step::logs_dir(&store));
    let cpu_ns = records.last().expect("a record").report.cpu_ns;
    // The same loop on the host, on this machine: what it costs here, not
    // a figure from another machine's speed.
    let host_ns = host_cpu_ns(spin);
    println!(
        "the spinning tool's CPU: {} ms; the same loop on the host: {} ms",
        cpu_ns / 1_000_000,
        host_ns / 1_000_000
    );
    assert!(host_ns >= 20_000_000, "the loop spins: {host_ns} ns");
    assert!(
        cpu_ns >= host_ns / 2,
        "the sandboxed loop's CPU is recorded: {cpu_ns} ns against {host_ns} ns on the host"
    );
}

/// The user and system CPU of `script` run by the host's `sh`, as bash's
/// `time` reports it.
fn host_cpu_ns(script: &str) -> u64 {
    let out = std::process::Command::new("bash")
        .args([
            "-c",
            &format!("TIMEFORMAT='%3U %3S'; time sh -c '{script}'"),
        ])
        .output()
        .expect("bash");
    let text = String::from_utf8_lossy(&out.stderr);
    // Each is seconds with three decimals: summed in milliseconds.
    let ms: u64 = text
        .split_whitespace()
        .map(|s| s.replace('.', "").parse::<u64>().expect("seconds"))
        .sum();
    ms * 1_000_000
}

/// The host processes whose command line holds `marker`.
///
/// Only this user's `sleep` processes are read: reading a process's
/// `cmdline` takes that process's memory-map lock, and another process on
/// the host can hold it for seconds (a model server here held it for up to
/// 34 s, and this case took 29 s). The owner (a stat of `/proc/<pid>`) and
/// `comm` take no such lock.
fn holding(marker: &str) -> Vec<String> {
    use std::os::unix::fs::MetadataExt;
    let uid = std::fs::metadata("/proc/self").expect("/proc/self").uid();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").expect("/proc").flatten() {
        if !entry
            .metadata()
            .is_ok_and(|meta| meta.is_dir() && meta.uid() == uid)
        {
            continue;
        }
        let comm = std::fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
        if comm.trim_end() != "sleep" {
            continue;
        }
        let cmdline = std::fs::read(entry.path().join("cmdline")).unwrap_or_default();
        if String::from_utf8_lossy(&cmdline).contains(marker) {
            found.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    found
}

/// A tool stopped as Gaia stops one (a cancel or a refused line: SIGKILL to
/// the bubblewrap's process group) ends at once with everything it started,
/// though it is its namespace's first process with no handler for any
/// signal (a shell), and a child of it is still running.
#[test]
fn a_stopped_sandboxed_tool_ends_with_everything_it_started() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Store::open(dir.path().join("store")).expect("store");
    let cx = Ctx::new();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("time")
        .subsec_nanos();
    // Sleep lengths no other process has, to find them from the host.
    let (child, own) = (format!("600.{nanos:09}"), format!("601.{nanos:09}"));
    let script = format!("sleep {child} & echo started; sleep {own}");
    let key = KeyBuilder::new("test.stop", 1)
        .config("script", &script)
        .finish();
    let sandbox = sandbox(dir.path());
    let started = std::time::Instant::now();
    let error = Step::new(&store, &cx, "test.stop", key)
        .look_up_or_make(&[("out", Path::new("out"))], |work| {
            let tool = sandbox
                .tool("/bin/sh")
                .map_err(|e| StepError::body("test", e))?
                .arg("-c")
                .arg(&script)
                .refuse_line("started", "stopped by the test");
            work.run(&tool).map(|_| ())
        })
        .expect_err("stopped");
    let stopped = started.elapsed();
    println!("stopped after {stopped:?}: {error}");
    assert!(error.to_string().contains("stopped by the test"), "{error}");
    assert!(stopped < std::time::Duration::from_secs(10), "{stopped:?}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let left = [holding(&child), holding(&own)].concat();
        if left.is_empty() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "left running in the sandbox: {left:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// The most recipes that ran at once in a log of `start` and `end` lines.
fn most_running(log: &str) -> usize {
    let (mut running, mut most) = (0usize, 0usize);
    for line in log.lines() {
        if line.starts_with("start") {
            running += 1;
            most = most.max(running);
        } else if line.starts_with("end") {
            running = running.saturating_sub(1);
        }
    }
    most
}

/// The tools of several steps share one pool of jobs. Four steps at once,
/// each a make of eight recipes that takes its jobs from the pool it was
/// given in its sandbox, run three recipes between them when the pool has
/// three jobs, never eight each; and more than one, so the pool is what
/// they run by. A step's tool without the pool's name in `MAKEFLAGS` runs
/// its one job, as it did before there was a pool.
#[test]
fn the_tools_of_several_steps_share_one_pool_of_jobs() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let input = dir.path().join("input");
    let log = dir.path().join("log");
    for made in [&input, &log] {
        std::fs::create_dir(made).expect("mkdir");
    }
    std::fs::write(
        input.join("Makefile"),
        "all: t1 t2 t3 t4 t5 t6 t7 t8\nt%:\n\t@echo start $@ >> /out/log/log; sleep 0.3; echo end $@ >> /out/log/log\n",
    )
    .expect("the Makefile");
    let pool = std::sync::Arc::new(gaia_step::jobs::Pool::new(3).expect("a pool"));
    let base = sandbox(dir.path())
        .input(&input, "/in")
        .bind(&log, "/out/log")
        .pool(std::sync::Arc::clone(&pool));
    let store = dir.path().join("store");
    std::thread::scope(|scope| {
        for step in 0..4 {
            let (base, store) = (base.clone(), store.clone());
            scope.spawn(move || {
                // The pool's jobserver, given to the make as a make gives
                // it to a make it starts.
                let script = format!(
                    ": step {step}; MAKEFLAGS=\"$CARGO_MAKEFLAGS\" make --no-print-directory -f /in/Makefile"
                );
                let (output, _) = run(&store, base, &script).expect("the make runs");
                assert!(
                    !output.stderr_tail.iter().any(|l| l.contains("jobserver")),
                    "{:?}",
                    output.stderr_tail
                );
            });
        }
    });
    let lines = std::fs::read_to_string(log.join("log")).expect("the log");
    assert_eq!(
        lines.lines().count(),
        4 * 8 * 2,
        "every recipe ran: {lines}"
    );
    let most = most_running(&lines);
    println!("four makes of eight recipes in a pool of three: {most} at once");
    assert!(most <= 3, "{most} recipes at once in a pool of three");
    assert!(
        most > 1,
        "{most} recipe at once: the makes did not take the pool"
    );
    assert_eq!(pool.free(), 3, "every job was given back");

    // A make that is not told of the pool runs one recipe at a time.
    std::fs::remove_file(log.join("log")).expect("rm");
    run(&store, base, "make --no-print-directory -f /in/Makefile").expect("the make runs");
    let lines = std::fs::read_to_string(log.join("log")).expect("the log");
    assert_eq!(most_running(&lines), 1, "{lines}");
    assert_eq!(pool.free(), 3);
}

/// Which pool a tool is given is not in the step's key, and with a job
/// limit the tool is told a count and given no pool.
#[test]
fn the_pool_is_not_in_the_key_and_a_limit_is_a_count() {
    if !available() {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let pool = std::sync::Arc::new(gaia_step::jobs::Pool::new(3).expect("a pool"));
    let base = sandbox(dir.path());
    let key = |sandbox: Sandbox| sandbox.key(KeyBuilder::new("k", 1)).finish();
    assert_eq!(key(base.clone()), key(base.clone().pool(pool.clone())));
    let limits = Limits {
        cpus: None,
        jobs: Some(4),
    };
    let script = "echo \"${MAKEFLAGS:-none} ${GAIA_JOBS:-none} ${CARGO_MAKEFLAGS:-none}\"";
    let (output, _) = run(
        &dir.path().join("store"),
        base.clone().pool(pool.clone()).limits(limits.clone()),
        script,
    )
    .expect("runs");
    assert_eq!(output.stdout_tail, ["-j4 4 none"]);
    // Told fewer for this run: the jobs its step holds. The key is the
    // limit's.
    let told = base
        .clone()
        .pool(pool.clone())
        .limits(limits.clone())
        .told(2);
    assert_eq!(key(told.clone()), key(base.clone().limits(limits)));
    let (output, _) = run(&dir.path().join("store2"), told, script).expect("runs");
    assert_eq!(output.stdout_tail, ["-j2 2 none"]);
    // With the pool and no limit: the jobserver, for a cargo.
    let (output, _) = run(&dir.path().join("store3"), base.pool(pool), script).expect("runs");
    let line = output.stdout_tail.join("");
    assert!(line.starts_with("none none -j --jobserver-fds="), "{line}");
}
