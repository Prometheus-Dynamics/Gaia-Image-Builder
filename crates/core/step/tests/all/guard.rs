//! A tool cannot write into the store's objects, the step's inputs among
//! them: whatever it tries, the write fails and the object is what its name
//! says. It writes where it could before: the step's output, the store's
//! other directories, a temporary directory.

use gaia_step::{Check, Ctx, KeyBuilder, Step, Store, Tool};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const BWRAP: &str = "/usr/bin/bwrap";

/// Everything a tool might do to its input `$1`, each in turn, and then the
/// writes it is allowed, to `$2` (beside `objects/`) and its own directory.
/// Deeper than the tree's own directory, whose mode alone would stop it.
const TRY: &str = r#"
in=$1 beside=$2
echo changed > "$in/sub/f" && echo "WROTE f"
echo more >> "$in/sub/f" && echo "WROTE f"
true > "$in/sub/f" && echo "TRUNCATED f"
mkdir "$in/sub/dl" && echo "MADE dl"
mkdir "$in/dl" && echo "MADE dl at the top"
rm -f "$in/sub/f" && echo "REMOVED f"
mv "$in/sub/f" "$beside/moved" && echo "MOVED f"
ln -s x "$in/sub/link" && echo "LINKED"
cd "$in/sub" && mkdir dl && echo "MADE dl from inside"
cd "$OLDPWD"
set -e
cat "$in/sub/f" > out
echo beside > "$beside/ok"
rm "$beside/ok"
echo "$TMP"
t=$(mktemp -p "$TMP"); rm "$t"
echo ok >> out
"#;

/// A directory that is not below `/tmp`, where a store is not guarded.
fn tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("tempdir")
}

/// Runs [`TRY`] on a stored tree, by `tool` (a shell, as it is started), and
/// returns what it did that it should not.
fn attempt(tool: Tool) -> Vec<String> {
    let dir = tempdir();
    let store = Store::open(dir.path().join("store")).expect("store");
    let src = dir.path().join("src");
    std::fs::create_dir(dir.path().join("tmp")).expect("mkdir");
    std::fs::create_dir_all(src.join("sub")).expect("mkdir");
    std::fs::write(src.join("sub/f"), "content\n").expect("write");
    let object = store.put_tree(&src).expect("put");
    let input = store.path(&object);
    let cx = Ctx::new();
    let key = KeyBuilder::new("test.guard", 1).finish();
    let mut printed = Vec::new();
    let made = Step::new(&store, &cx, "test.guard", key)
        .look_up_or_make(&[("out", Path::new("out"))], |work| {
            let tool = tool
                .args(["-c", TRY, "sh"])
                .arg(&input)
                .arg(store.root().join("scratch"))
                .env("PATH", "/usr/bin:/bin")
                .env("TMP", dir.path().join("tmp"));
            printed = work.run(&tool)?.stdout_tail;
            Ok(())
        })
        .expect("the allowed writes work");
    assert!(
        store.check(&object, Check::Digest),
        "the input is not what its name says any more; the tool printed {printed:?}"
    );
    // A stored tree's own directory is closed, and the directory this test
    // made is removed with it.
    std::fs::set_permissions(&input, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let out = std::fs::read_to_string(store.path(&made.outputs["out"])).expect("out");
    assert_eq!(out, "content\nok\n");
    printed.retain(|line| line.chars().next().is_some_and(char::is_uppercase));
    printed
}

#[test]
fn a_tool_cannot_write_into_its_input() {
    let none: Vec<String> = Vec::new();
    assert_eq!(attempt(Tool::new("/bin/sh")), none);
}

#[test]
fn a_tool_on_the_hosts_root_under_bwrap_cannot_either() {
    let runs = std::process::Command::new(BWRAP)
        .args(["--dev-bind", "/", "/", "true"])
        .status()
        .is_ok_and(|s| s.success());
    if !runs {
        assert!(
            std::env::var_os("GAIA_REQUIRE_SANDBOX").is_none(),
            "GAIA_REQUIRE_SANDBOX is set, and no sandbox runs here"
        );
        println!("SKIPPED: no bubblewrap with user namespaces here");
        return;
    }
    let none: Vec<String> = Vec::new();
    let bound = Tool::new(BWRAP).args(["--dev-bind", "/", "/", "--", "/bin/sh"]);
    assert_eq!(attempt(bound.host_root()), none);
}

/// With the store below a directory for temporary files (`/tmp`, on a machine
/// whose store is there), a tool makes its own in that directory.
#[test]
fn a_tool_makes_a_temporary_file_where_the_store_is_below() {
    let dir = tempdir();
    let shared = dir.path().join("tmp");
    std::fs::create_dir(&shared).expect("mkdir");
    std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777)).expect("chmod");
    let store = Store::open(shared.join("mine/store")).expect("store");
    let key = KeyBuilder::new("test.guard.tmp", 1).finish();
    Step::new(&store, &Ctx::new(), "test.guard.tmp", key)
        .look_up_or_make(&[("out", Path::new("out"))], |work| {
            let tool = Tool::new("/bin/sh")
                .args(["-c", "mktemp -p \"$1\" > out", "sh"])
                .arg(&shared)
                .env("PATH", "/usr/bin:/bin");
            work.run(&tool).map(|_| ())
        })
        .expect("a temporary file");
}
