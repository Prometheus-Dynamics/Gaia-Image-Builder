# Working on Gaia

Gaia builds every image in the system from descriptions: OS images, slots, recovery and flasher
images, packages for other installers, and MCU firmware (merged images, OTA bundles, fleet
releases). Each build step is a node run by Daedalus. `next` is the live branch. Read
[`docs/design.md`](docs/design.md) first: it is the design everything here builds.

## Who owns what

- **Gaia** owns the builder and the general recipes: the `gaia` command, the nodes, the core
  crates, `recipes/`, the description format and its validation, the lock, the guide, and
  `examples/` (boards and products that are not shipped products).
- **HeliOS** owns the devices: the board, family, component and product files for every shipped
  image and flasher are in HeliOS `next` under `devices/`, and the MCU firmware sources under
  `boards/`. Gaia reads them and never edits them. Something a device recipe needs from Gaia is a
  general node or recipe here; it comes in through the coordinator.
- **Atlas** checks and flashes what Gaia builds. **Lemnos** owns the on-board slot switch.

## If you are picking this up

1. Read [`docs/design.md`](docs/design.md) and [`TODO.md`](TODO.md) (the open rows are at the top).
2. The guide, [`docs/guide/`](docs/guide/README.md), has a first image, the lock, each command,
   every key of the descriptions, writing a recipe, and every node. Its pages are run by tests.
3. `docs/prs/` holds the briefs the first build-out was planned with. They are a record.

## The descriptions

Read the docs named here before changing any of it; they are the reference, not this summary.

- A product is `product.toml`: its components, its `[[images]]` (board, components, recipe, OS
  fragments, settings) and its `gaia.lock`, written only by `gaia lock`. Boards are `board.toml`,
  and a board may extend a `family.toml`. Components are `component.toml`. Working examples are
  under `examples/` (boards, components, packages, products).
- `extends`: an app product names a board product, usually from a git submodule, and writes only
  what it adds. The base is recorded in the app's lock ([`docs/extends.md`](docs/extends.md)).
- A build's `root` image is pulled by digest, or built from a Dockerfile in the description's own
  repository: `image = { dockerfile = …, context = …, args = { … } }`. Every `FROM` must be pinned
  by digest. The lock records the digest of the build inputs (kind `dockerfile`), and the image
  is built once, with podman, in a store of its own
  ([`docs/dockerfile-images.md`](docs/dockerfile-images.md)).
- A component's `builder` is `rust`, `make`, `go`, `java`, `node`, `python`, `command` or
  `kernel-module` (`builders()` in `crates/bins/gaia/src/project.rs`). A make build runs its
  Makefile in the root image, sandboxed and offline, with `$(SRC)`, `$(DEPS)/<name>` and
  `$(OUT)`. It takes `env`, which cannot set SRC, DEPS, OUT or PATH, and `outputs`, paths that
  must exist under `$(OUT)`.
- `[prefetch]` is the one step with the network. It is a make build whose output is locked by
  digest (lock kind `fixed`). `gaia lock` runs it to record it, `--check` compares only its
  description, and a build whose prefetch makes another tree fails with both digests. The build
  takes the result at `/deps/prefetch` and stays offline
  ([`docs/make-builds.md`](docs/make-builds.md)).
- A git source's commit may come from this machine: `git = "../clone"` (a path, relative to the
  declaring file), or a clone named for a remote URL with `--git-local URL=PATH` or the user
  config's `[git.local]`, asked before the remote. The lock records only the commit and the URL as
  described. A Rust build's vendor step takes a crate's git dependencies from the same clones,
  which is how a private one is vendored ([`docs/git-sources.md`](docs/git-sources.md)).
- A Rust build's toolchain is the component's `[sources.toolchain]`: an official release
  (`rust`, `targets`), or the release files of one that is not (`rust`, `files`), such as a
  chip vendor's. A target with no prebuilt standard library is built with `build_std`
  ([`docs/guide/descriptions.md`](docs/guide/descriptions.md)).
- MCU firmware is an image like any other: a board with `os = "none"`, a component that is a
  firmware ELF (built by the `rust` builder or taken prebuilt from a source tree), and a firmware
  recipe (`esp-flash*`, `mcu-firmware*`, `ota-bundle*`). A `firmware-fleet*` image gathers the
  images before it in the product into one release tree.

## Landing a change

- Work lands on `next` directly: fast-forward push, no PRs, no force. No version bumps and no
  tags: releases are the user's.
- A local pass is what lands a change. Run what the change touches: `scripts/check.sh` runs the
  gate's steps for the crates a change touches and every crate that depends on them;
  `scripts/gate.sh` selects lanes the same way (`scripts/gate-lanes.py`) and runs everything for
  a change outside the crates (Cargo.lock, the toolchain, scripts, examples, recipes, workflows).
  When that is more than the change needs, run the tests it does need and say which. A docs-only
  or licence-only commit needs no run.
- A red is read and given a named cause before anything is run again. Never rerun in hope.
- GitHub CI is not waited on while developing. It matters for a release.
- A full image build is the costliest proof here. Use one only where the claim is about the whole
  image; a change to one step is shown on that step, with the rest taken from the store.
- `Cargo.lock` is committed: Gaia ships a program, and what is built at a commit is what was
  tested. When a change edits a `Cargo.toml`, run `cargo metadata --format-version 1 > /dev/null`
  and commit the lock with it; that updates only what the manifests changed. The gate stops on a
  lock that does not match. Don't run `cargo update` inside a feature change.
- The Daedalus pin moves in a change of its own: every manifest that names it, the lock, and
  what the new Daedalus makes necessary.
- Add a crate by creating its directory under `crates/<folder>/`. Name it `gaia-<directory>`.
  Inherit shared dependencies with `workspace = true`.
- One cargo target directory per worktree (`scripts/gate-target.sh` refuses a shared one). Heavy
  work runs at nice 10 (`scripts/nice.sh`), with the target, stores and scratch under
  `/mnt/nvme-wd/gaia/`, never on the disk the repositories are on and never in `/tmp`.

## Rules

- Gaia is general. Nothing is built for one named product when it can be built generally. A
  name belongs in code where it is what makes the thing work (a SoC's image format, the chip a
  flash tool is told); a product's own facts live in its descriptions. The gate keeps the
  product names in `scripts/product-names` out of the crates' sources, the recipes and the
  scripts.
- Every build step is a Daedalus node. Gaia has no scheduler, no reuse engine, no retry loop and no
  process supervisor of its own. If Daedalus lacks something, say so; don't build it here.
- A node reads only its inputs and writes only into its own output directory in the content store.
  Tools run pinned: a container image or toolchain named in the node's inputs.
- Port types are structured `TypeExpr`s with pinned keys. Nothing at a port is opaque.
- No shell hooks as a build mechanism. A command step is a node with declared inputs and outputs.
- Outputs are reproducible: fixed timestamps, sorted archives, no host paths inside outputs.
- A node that links a format or encoder library puts that library's version in its step key: pinned `=x.y.z`, or the runtime-reported version; a test checks the key equals it.
- A change to what a step makes moves that step's key (its version, or a config value the key
  takes), so no store gives the old output for the new step.
- Failure rule: never give up, backoff capped at 5 to 10 s, no default auto-off, an easy manual off,
  auto-off only as a configured policy. Retries are a step policy, never a loop inside a node.
- Lean is the default. A trade-off is a plain knob, not a mode or a profile.
- One OS image per product. A slot bundle is a part inside that image, never a second download.
- Boards and devices you can't reach are marked `untested on board`. Don't hold work back for one.
- Never claim something works without having run it. Report failures with their output.
- Never push tags. Never force-push. Don't estimate how long anything will take: describe size by
  scope and risk.
- Gaia is GPL-2.0-or-later. Third-party and vendored files keep their own licence.

## Board runs

A board run needs a board slot from the coordinator. Boards are flashed only through Atlas, with
an image Atlas has checked; Gaia never writes to a board itself. A run reports what booted and
what was compared, and timings count only from the board itself.
