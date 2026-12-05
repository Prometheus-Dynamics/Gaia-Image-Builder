# Gaia `next`: the design

Gaia builds what a device needs in order to run: an OS image, a slot, a
recovery or flasher image, a package for another system's installer, and MCU
firmware. It is general: nothing in it is built for one named product. A
product's facts live in descriptions, which are data.

## Why a rebuild

`dev` is 219k lines (123k code, 96k tests). The largest part is an engine
that schedules, plans, reuses and reports, and all of it is Gaia's own. A
board build is spread thin (Raze is 41 TOML files and 3,678 lines across four
repos, the fan in 6 files, the camera sensor named in 20). Facts are copied by
hand (four `rev` pins under about 60 lines of comments). Shell hooks carry
build logic nothing checks. Two config versions parse; one is used.

## The shape

```
 descriptions (data)            Gaia                       Daedalus
 ------------------    ---------------------      -------------------------
 board     file   -->   reads descriptions  -->    plans the graph, proves it
 component files        builds one graph           valid before anything runs
 product   file         from nodes + recipes       runs steps on parallel lanes
 one lock file                                      retries / stops per step
                        nodes: the build steps     reuses unchanged steps
                        recipes: node groups       progress, cancel, fault record
```

Four parts. Only the first two are Gaia code.

1. **Nodes** (`crates/nodes/*`). Each build step is a Daedalus node with typed
   inputs and outputs: fetch a source, build with a toolchain, run an OS
   provider, make a filesystem, lay out a disk, add verity, sign, check.
2. **The command** (`crates/bins/gaia`). Reads descriptions, builds a
   `GraphDocument`, hands it to Daedalus, prints the result.
3. **Recipes.** Named, parameterized node groups, stored as data. "Slots as
   EROFS files on a data partition, with verity" is a recipe, not a step type.
   A new layout is a new recipe, not a Gaia change.
4. **Descriptions.** A board file, component files, a product file, one lock.

## Descriptions, plainly

- **Board file.** What the hardware is and what it needs to boot: SoC and CPU,
  bootloader and its blobs (with digests), kernel source and config fragments,
  device tree and overlays, firmware files, partition needs, how it is flashed.
  The shipped boards' files are in HeliOS `next` under `devices/boards/`,
  beside their families, components and products (`devices/products/`).
- **Component file.** One piece of software and what it installs: where its
  source is, which builder makes it, the files it puts in the image, the
  service it enables, the users and groups it needs. A library ships nothing
  Gaia-specific (no Gaia files in Lemnos or Orion); its component file lives
  with whoever owns the build config. For the shipped devices that is
  HeliOS: boards, components and products together under `devices/`, and the
  MCU firmware sources under `boards/`. A build's root image is pulled by digest,
  or built from a Dockerfile in the same repository
  ([`docs/dockerfile-images.md`](dockerfile-images.md)). A make build is offline;
  its dependencies come from a `[prefetch]`, the one step with the network,
  its output locked by digest ([`docs/make-builds.md`](make-builds.md)).
- **Product file.** Which components go on which boards, which recipe lays out
  the image, and the size budget. It lives in the product's repo. An app
  product extends a board product and writes only what it adds
  ([`docs/extends.md`](extends.md)).
- **The lock.** Every source resolved to a commit or digest, written by
  `gaia lock`, never by hand. One per product.

## What Daedalus supplies

Read in Daedalus `next`. Gaia does not rebuild any of this.

| Need | Daedalus |
|---|---|
| Stop on first failure | `FailurePolicy::with_fail_fast` |
| Retry a flaky step N times, then stop | per-step `Recovery::Retry { max }` |
| Skip, auto-off, manual off | `Recovery::SkipTick`, `auto_off_after`, `switch_off` |
| Steps in parallel | lanes on a worker pool, priority ordered |
| A long step that doesn't hold a lane | async steps returning pending |
| Progress, cancel, why it failed | progress cells, cancel word, fault record, stderr tail |
| Steps in other processes | process backend, supervised workers |
| Groups and control flow | node groups, if / for-each / until regions |
| Validity before running | the planner |

## Reuse: Gaia is stateless

Gaia keeps no state between runs and needs nothing from Daedalus for reuse.
Give it inputs; it looks at what is already in the content store and makes only
what is missing.

- **Every step has a key**: a hash of its node kind, node version, config and
  its inputs' digests. Source steps take their digest from content (a commit, a
  tree digest, a locked download digest), so keys chain from the sources down.
- **Look up or make.** The step kit (A1) asks the store for the key. When the
  entry exists and every artifact it names is present with its digest, the step
  returns those references without running its body. Otherwise it runs, and
  the store records the entry only after the outputs are committed.
- **The store is the whole cache** (B1): content by digest, plus step key ->
  output references. Delete any of it and the next run remakes exactly that.
  There are no run records, no "last build" state, no Gaia reuse engine.
- Daedalus's own in-memory reuse is not used. Daedalus plans, runs, retries,
  stops and reports; checking what already exists is the nodes' job.

Editing one file in a source changes that tree's digest, so exactly the steps
downstream of it make anything.

## Types at the boundary

Gaia's port types are structured `TypeExpr`s with pinned keys (`gaia:artifact`,
`gaia:tree`, `gaia:image`, `gaia:partition`, `gaia:lock-entry`, ...). Nothing at
a port is opaque. Graphs are versioned `GraphDocument`s with `requires` filled
from the registry.

## Rules for every node

- A node reads only its inputs and writes only into its own output directory
  in the content store. No global state, no ambient environment.
- A node that runs a tool runs it in a pinned container image or with a pinned
  toolchain, named in its inputs.
- Failure rule: retries are a policy on the step, never a loop inside a node.
  No step gives up silently; no step switches itself off.
- Outputs are reproducible from inputs: fixed timestamps, sorted archives.
- Lean is the default. A trade-off is a plain knob, not a mode.

## What is not ported

Gaia's scheduler, planner, reuse engine, process supervision and plugin
loading (about 30k lines with tests), config v2, shell hooks as a build
mechanism, hand-written pins, the TUI's own progress model.

## What is ported, as nodes

| Group | Nodes | Read on `dev` |
|---|---|---|
| Sources | git, path, archive, download, OCI | `crates/providers/source` |
| Builders | rust, command, java, node, python, go | `crates/providers/artifact` |
| OS providers | Buildroot, imported image, none | `crates/providers/image` |
| Assembly | file tree, ext4, EROFS, vfat, UBI, partition table, disk, initramfs, compress, strip | `crates/core/exec`, `crates/core/formats` |
| Integrity | verity, sign, verify | `crates/core/formats`, `crates/core/exec` |
| Checks | image structure, modules and firmware, kernel config, device tree, size budget | `crates/core/exec/src/operations/image_check`, `crates/core/validate` |
| Reports | sizes, contents, provenance | `crates/core/report` |

MCU firmware is built the same way, with nodes of its own: no OS
(`os = "none"`), a target that is not Linux, and an output that is a `.bin`,
`.hex` or `.uf2`. The firmware nodes check the ELF (target, float ABI,
forbidden symbols, flash and RAM budgets), pack the image (`gaia.firmware.*`,
espflash for a merged ESP image), bundle it for OTA, and gather a product's
boards into a fleet manifest, a flash manifest and a release tree; the report
nodes hold a release to its policy gates. The recipes are `esp-flash*`,
`mcu-firmware*`, `ota-bundle*`, `clip-bundle` and `firmware-fleet*`.

## Scheduling: a step with slack yields the processor

A Buildroot build that had slack beside the critical path in an earlier run
(`gaia_step::slack`, judged by when its join happens) runs its make on a job
fifo of its own, at Gaia's own niceness plus a step (`jobs::NICE_STEP`, about
5 : 1 measured). The builds on the path keep the main fifo whole. Scheduling
only: no output or key changes, and `GAIA_NO_YIELD=1` turns it off.

A step learns only from runs that tell about it alone: its slack and its
unyielded join from runs in which nothing yielded, its yielded join from runs
in which it alone yielded. Of the steps that meet at one join, at most one
yields in a run (the one with the most slack in the last clean run), and the
others say whom they were passed over for. A step comparing joins also names both
runs' step CPU, and says when the yielded run took more than 10% more: the
point where yielding would be spending more of the machine, not using it
better.

Measured: cold builds of one image at 26 jobs on a 32-processor box under
other work (load 55 to 80), the join being the end of the later of the kernel
and the root filesystem, from their common start. Outputs identical in every
pair.

| pair | yield | interleaved | join off | join on | change |
|---|---|---|---|---|---|
| 1 | nice 19 | yes | 648 s | 432 s | 216 s earlier |
| 2 | nice 19 | no | 668 s | 846 s | 178 s later |
| 3 | nice 19 | no | 668 s | 768 s | 100 s later (first try learned from a run where another step yielded) |
| 4 | +7 | yes | 540 s | 477 s | 63 s earlier |
| 5 | +7 | yes | 707 s | 410 s | 297 s earlier |

Every interleaved pair moved the join earlier; both later ones ran at nice 19
against an earlier run's history, one of them from the contaminated history
the clean-run rule now refuses.

Niceness orders work inside one cgroup. Under systemd each unit has the cpu
controller, so other units see Gaia's unit as a whole whatever niceness its
processes have, and the step only orders Gaia's own builds. Run from a
terminal, Gaia shares its scope with the shell and whatever else runs there,
and the step orders Gaia's work against theirs too. Where niceness is ignored
(autogroups under cgroup v1, or a cgroup without the cpu controller), a build
asked to yield shares the main fifo and says why.

Measured, works, not needed: cgroup weights in place of niceness. Inside a
`systemd-run --user` unit (systemd 259, with or without `Delegate=yes`) Gaia
can make two leaf cgroups, move itself into one, enable `+cpu +io`, and weigh
them 100 : 20; two busy groups on two processors got 7.8 against 1.3 CPU-s.
Only a delegated unit is systemd's promise not to reshape that subtree, and a
terminal's scope must not be reshaped. `io.weight` takes effect only with
BFQ or a configured iocost, so not on an mq-deadline disk without root.
Niceness gives the same ratio inside Gaia's unit with none of that, so
weights wait for a case that needs them (I/O weights on a BFQ disk, say).

## Order of work

- **A. Proof.** Three real steps as nodes, run by Daedalus in parallel, a
  forced failure that stops the build, a flaky step that retries, and a second
  run that makes nothing.
- **B. Model.** Content store, port types, the lock, descriptions.
- **C. Sources and builders.**
- **D. OS providers**, Buildroot first.
- **E. Assembly, integrity, checks, reports.**
- **F. Recipes, the graph builder, the command.**
- **G. Boards.** Each compared file by file with the image `dev` builds.
- **H. Finish.** CI, docs, the lock committed. Replacing `dev` is the user's call.

## Outside blocks

Marked here, not requested from those repos.

| Id | Item | Stops |
|---|---|---|
| X2 | HeliOS owns the device descriptions. HeliOS `next` holds them as Gaia files under `devices/` (boards, families, components, products) and the MCU firmware sources under `boards/` | nothing in Gaia |
| X3 | Orion I4 ships systemd units only, no Gaia files (Lemnos `next` already has none) | G1 only |
| X4 | Orion recovery build (G6, done on Orion `next`) is what the Raze recovery image packs | G1 only |
| X5 | Daedalus `next` stays buildable at the locked commit | everything; locked by commit |
| X6 | Daedalus: per-step Recovery (Retry{max}, SkipTick) settable from a loaded graph; today LoadedHost::load sets Recovery::Fail for every step | retries in builds; A2's retry proof |
| X7 | Daedalus: the CPU backend decodes list and struct literals as constants (`FromLiteral` for `Vec<T>`, `Option<T>` and `#[derive(Type)]` structs from `Literal::List`/`Struct`); today only scalars (literal.rs; setup.rs:132). HeliOS graphs edited in a UI need the same | list and struct node inputs set from descriptions: tree.place placements, tree.accounts users/groups, tree.services units, verify's trusted keys, os.none's target, build.command's inputs/outputs; build.rust `features` goes back from text to a list. Interim until then: a struct value from the descriptions (package.ipk/deb's `control`, from a component's `[package]`; gaia.disk's `layout`, from the board's `[disk]` and `[[partitions]]`) is a typed host input that `gaia build` feeds (`HostInput` in gaia-graph, listed by `gaia plan` under "host inputs"), keyed by the consuming step on the whole value; when X7 lands each becomes a graph constant, so a saved GraphDocument is complete on its own. No text conversion. A list of values made by other nodes (a disk's partitions) is not a constant: it is a Daedalus fan-in (`FanIn<T>`, one per CPU node), so it waits on nothing |
| X8 | Daedalus: group expansion copies node metadata (such as `daedalus.node.fusion`) to the group's stages | recipes as real groups; until then F2 lays a recipe out inline, its stages labelled `<image>::<stage>` |
