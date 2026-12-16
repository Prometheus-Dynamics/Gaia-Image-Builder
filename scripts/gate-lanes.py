#!/usr/bin/env python3
"""What the gate has to test, from what changed since a code tree it passed.

The gate (scripts/gate.sh) asks this before its tests and tells it after a
pass. Nothing here skips a test whose result could have changed:

- The **code tree** is the commit's tree less what no build or test reads:
  `*.md`, `docs/`, `LICENSE` (the same set next.yml's push trigger leaves
  out), and `.github/`: the workflows run the gate, the gate never reads
  them. Its hash names a pass.
- `start`: prints what the gate is about to test, `<HEAD> clean|dirty`.
- `passed <HEAD> clean|dirty`: given what `start` printed, records the
  code tree as passed, under `$GAIA_GATE_RECORDS` (default
  `~/.cache/gaia/gate-passed`), only when the worktree was clean when the
  gate started, is clean now, and HEAD is the one it started at. A dirty
  worktree records nothing: what passed is not a commit. A HEAD that
  moved while the gate ran records nothing and fails the gate: what passed
  is the commit it started at, and the one it ended at was not tested.
- `plan`: prints one line.
  - `none <commit>`: this code tree passed already, at that commit. The
    tests have nothing new to run.
  - `full <why>`: the whole workspace. That is the answer whenever the base
    is unknown (no passed ancestor in the last 200 commits), or anything
    outside a crate's directory changed (Cargo.lock, the toolchain, .cargo/,
    scripts/, examples/, recipes/, a workflow, a top-level file), since
    tests read those.
  - `lanes <base> <package>...`: the packages (`name:bin` for one with no
    library, so no doc tests) whose crate directories
    changed since the passed ancestor `base`, and every workspace package
    that depends on one of them (normal, build or dev dependency), to the
    end of the chain. Their tests, and only theirs, can see the change. A
    change only under a crate's `tests/` is its own: no other package
    builds or reads a crate's integration tests, so its users are not
    added for it.
"""
import hashlib
import json
import os
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
RECORDS = pathlib.Path(
    os.environ.get("GAIA_GATE_RECORDS")
    or pathlib.Path.home() / ".cache" / "gaia" / "gate-passed"
)
WALK = 200


def git(*args, check=True):
    return subprocess.run(
        ["git", *args], cwd=ROOT, capture_output=True, text=True, check=check
    ).stdout


def not_code(path):
    return (
        path.endswith(".md")
        or path.startswith(("docs/", ".github/"))
        or path == "LICENSE"
    )


def code_hash(commit):
    listing = [
        line
        for line in git("ls-tree", "-r", "--full-tree", commit).splitlines()
        if not not_code(line.split("\t", 1)[1])
    ]
    return hashlib.sha256("\n".join(listing).encode()).hexdigest()


def clean():
    return git("status", "--porcelain", "--untracked-files=normal").strip() == ""


def passed_at(digest):
    record = RECORDS / digest
    return record.read_text().strip() if record.is_file() else None


def changed_since(base):
    tracked = git("diff", "--name-only", base).splitlines()
    untracked = git("ls-files", "--others", "--exclude-standard").splitlines()
    return sorted({p for p in tracked + untracked if not not_code(p)})


def packages():
    meta = json.loads(
        subprocess.run(
            ["cargo", "metadata", "--locked", "--format-version", "1"],
            cwd=ROOT, capture_output=True, text=True, check=True,
        ).stdout
    )
    members = set(meta["workspace_members"])
    by_id = {p["id"]: p for p in meta["packages"] if p["id"] in members}
    dirs = {
        str(pathlib.Path(p["manifest_path"]).parent.relative_to(ROOT)): p["name"]
        for p in by_id.values()
    }
    users = {p["name"]: set() for p in by_id.values()}
    libs = {
        p["name"]
        for p in by_id.values()
        if any("lib" in t["kind"] or "proc-macro" in t["kind"] for t in p["targets"])
    }
    for node in meta["resolve"]["nodes"]:
        if node["id"] not in by_id:
            continue
        for dep in node["deps"]:
            if dep["pkg"] in by_id:
                users[by_id[dep["pkg"]]["name"]].add(by_id[node["id"]]["name"])
    return dirs, users, libs


def plan():
    head = git("rev-parse", "HEAD").strip()
    if clean():
        at = passed_at(code_hash(head))
        if at:
            return f"none {at}"
    base = None
    for commit in git("rev-list", f"--max-count={WALK}", "HEAD").split():
        if passed_at(code_hash(commit)):
            base = commit
            break
    if base is None:
        return f"full no passed code tree in the last {WALK} commits"
    try:
        dirs, users, libs = packages()
    except subprocess.CalledProcessError as error:
        return f"full cargo metadata failed: {error.stderr.strip().splitlines()[-1:]}"
    hit, own = set(), set()
    for path in changed_since(base):
        owner = next((d for d in dirs if path.startswith(d + "/")), None)
        if owner is None:
            return f"full {path} is outside every crate"
        if path.startswith(owner + "/tests/"):
            own.add(dirs[owner])
        else:
            hit.add(dirs[owner])
    if not hit and not own:
        return f"none {base}"
    todo, closure = list(hit), hit | own
    while todo:
        for user in users[todo.pop()]:
            if user not in closure:
                closure.add(user)
                todo.append(user)
    # A package with no library has no doc tests: `:bin` says so.
    named = [n if n in libs else f"{n}:bin" for n in sorted(closure)]
    return "lanes " + " ".join([base[:12], *named])


def start():
    head = git("rev-parse", "HEAD").strip()
    return f"{head} {'clean' if clean() else 'dirty'}"


def passed(started, state):
    head = git("rev-parse", "HEAD").strip()
    if state != "clean":
        print("gate: worktree not clean when the gate started; no pass recorded")
    elif head != started:
        sys.exit(
            f"gate failed: HEAD moved from {started[:12]} to {head[:12]} while the gate"
            f" ran; no pass recorded ({head[:12]} was not tested)"
        )
    elif not clean():
        print("gate: worktree not clean; no pass recorded")
    else:
        RECORDS.mkdir(parents=True, exist_ok=True)
        (RECORDS / code_hash(head)).write_text(head + "\n")
        print(f"gate: code tree of {head[:12]} recorded as passed")


def main():
    args = sys.argv[1:]
    if args == ["plan"]:
        print(plan())
    elif args == ["start"]:
        print(start())
    elif len(args) == 3 and args[0] == "passed":
        passed(args[1], args[2])
    else:
        sys.exit("usage: gate-lanes.py plan|start|passed <HEAD> clean|dirty")


main()
