# Changelog

All notable changes to this workspace should be documented in this file.

The format is based on Keep a Changelog and this project follows Semantic Versioning.

## [Unreleased]

- `gaia clean` removes the Buildroot build records and kept make directories of builds it does not keep. A record (`buildroot-builds/`) goes when none of the kept builds made its output; a kept make directory (`buildroot-resume/`) goes when its output's last attempt is older than the oldest kept build, or when nothing names it. `--dry-run` says what it would remove (`would remove 1 Buildroot build records and 1 kept make directories of builds no longer kept: … MiB`). Until now both only grew.

- `gaia build --until` with a name that is no step says the steps by the names `gaia plan` lists, and the node ids apart, with the closest name: ``the product has no step `hello-b.buid`; did you mean `hello-b.build`? its steps, by the names `gaia plan` lists, are …; a node id takes every step of it: …``. Until now it listed node ids as steps.

- The download pool's note no longer says downloads are copied between two subvolumes of one btrfs file system. Their device numbers differ, but a copy between them is a reflink that shares the blocks; the note now tries one, and speaks only when the copy takes the room twice.

- A Buildroot make on the store's disk resumes after its step fails or is killed. Its output directory is kept beside the store's steps under the step's key (`buildroot-resume/<key>/out`), so only a build of the very same inputs continues it: a killed make has the packages it was in the middle of built again from the start (the interrupted-make rules, now in `gaia_os_buildroot::interrupted`), finished packages are kept, and one that stopped with an error goes on from Buildroot's stamps. The step then says `resumed: …` in its log, and the run summary `resumed build: …`. A make in RAM (the faster place, used when it fits) is not kept, and the next build of the same inputs says `not resumable: built in RAM`. The kept directory of an output's earlier key is removed when the output is built with another (a lock or config change), and the directory is removed when the build succeeds. Both the OS builds and the host tools resume; a dev build keeps its own directory as before.

- A Buildroot step that builds from nothing says why, in its log and in the run's summary (`clean build: rock-5c-demo.os: config changed: BR2_PACKAGE_HTOP unset -> y`). It compares what it is made from with the last build of the same output in the same store (`buildroot-builds/` in the store, written after each step that ends with its outputs) and names each reason: `config changed` (an option's value, a fragment, or the host tools' packages added and removed), `toolchain changed` (the host tools a build starts from, the toolchain defaults, the make), `source changed` (the Buildroot source, Gaia's patches, an input tree, an override), `cache missing` (no earlier build of the output, or the same key with its outputs gone), and `forced` (a dev build that empties its kept directory, with dev's reason). The reason is also the step's `clean-build` detail in the run record. The `gaia.os.buildroot.rebuild-reason` node, which no graph used, is gone; the comparison is the step's own (`gaia_os_buildroot::rebuild`).

  **Upgrade step:** none: no key changes. The first build of each output after this has no record to compare with, and says `cache missing: no earlier build of this output in this store`.

- Two steps of one build that put the same Buildroot download into a download pool on another file system at once no longer fail with `the download pool …: No such file or directory`. The copy went through a temporary name made of the process id alone, so the host plan's and the sources' pool passes, running side by side, removed each other's copy before it was linked; each copy now has a name of its own.

- `GAIA_BUILDROOT_PATCHES=off` is refused for a real Buildroot source. It builds the source with none of Gaia's patches, and until now any build could set it: the key changed, but nothing said so in the build log or in `gaia show`. It is now for a stand-in Buildroot in a test only (a source whose Makefile sets no `BR2_VERSION`); a real source with it fails the patch step with `GAIA_BUILDROOT_PATCHES=off is for a stand-in Buildroot in a test, and this source is Buildroot 2026.02.3: unset GAIA_BUILDROOT_PATCHES to build it with the patches made for it`.

- Gaia's own Buildroot patches are made for named Buildroot versions, and none is left out quietly. Each patch names the versions it is made for (2026.02.3 and 2026.08; 0005, Rust 1.99.0, and 0006, the LLVM and Rust kernel, only 2026.08), and the source's version is the `BR2_VERSION` its Makefile exports. A patch made for the version that does not apply fails the build, naming the patch, the version and the files `patch` refused; until now it was left out with a warning and the build went on. A patch not made for the version is not applied and not named. A build that sets an option such a patch adds fails before Buildroot runs: a board with `[kernel] toolchain = "llvm"` on 2026.02.3 now stops with ``board.kernel: `BR2_LINUX_KERNEL_LLVM=y` sets BR2_LINUX_KERNEL_LLVM, which Gaia's Buildroot patch 0006-… adds; that patch is made for Buildroot 2026.08, and this source is Buildroot 2026.02.3``, instead of a config line Buildroot dropped. A Buildroot version no patch is made for fails, saying to add it to each patch's versions in `crates/nodes/os-buildroot/src/patches.rs` after checking it applies.

  **Upgrade step:** a product on Buildroot 2026.02.3 rebuilds its Buildroot steps once (their keys no longer name the two patches it never had); what it makes is unchanged. A product on another Buildroot version fails until that version is added to the patches.

- `gaia validate` reads recipes. A file with `stages` is a recipe (`--kind recipe` says so), read as planning reads it: its keys, and that every port it names is a stage's. Until now a recipe was taken for a component and refused with a component's keys (`connects: unknown key; the keys here are version, name, description, sources, build, …`). A recipe's unknown key is now said as a description's is: ``recipe firmware: connect: unknown key; did you mean `connects`?``.

- CI builds each example product to its bootloader (`.github/workflows/examples-build.yml`): on a push to `next` that touches the examples, the recipes, the Buildroot node or the planner, every Monday, and on demand. One job per example; only Buildroot's download directory is cached, keyed on the product's `gaia.lock`. `luckfox-aura-bench` passes only when it stops with its documented bootloader message, and a product with a `gaia.lock` that the workflow does not build fails it.

- A path source is the same under any umask. `gaia.source.path` stores a directory with the modes git keeps (directories 0755, files 0755 when any execute bit is set, else 0644), and `gaia lock` records that tree's digest, so a checkout made under umask 002 locks and builds as one made under 022. An `[[install]]` with no `mode` from such a source gets 0644 or 0755, as from git.

  **Upgrade step:** a lock whose `kind = "tree"` entry was written from a directory holding other modes (a 0664 or 0600 file, a 0700 directory) no longer matches: `gaia lock --check` names it. Run `gaia lock <product.toml>` once and commit the lock. The path-source steps run once more; where their files were 0644/0755 already, every step after them is found in the store.

- `gaia lock --check` hashes each directory (`path`) source and fails when its files or their permission bits are not the ones it was locked with: `changed since locked: <name> (<locked digest> -> <digest now>)`. Until now an edited directory passed the check. It still reaches no network.

  **Upgrade step:** a product whose lock holds an old digest for a directory now fails `gaia lock --check`. Run `gaia lock <product.toml>` and commit the lock.

- An image's `budget` is checked. `gaia plan` puts a `gaia.size.budget` step on the image's image output (the recipe's one output of type `gaia:image`; of several, the one no stage takes: an SD image's disk, not the slot inside it), and a build whose image is over the budget fails, naming its size, the budget and the largest contributors (partitions, and components by the files they own in the root). Until now the key was read and checked by nothing. A budget on an image with no `os`, or with a recipe that gives no such image, is refused by `images[n].budget`.

  **Upgrade step:** a product whose image is over its `budget` now fails to build. Raise the budget, or make the image smaller.

- A guide, [docs/guide/](docs/guide/README.md): a first image from nothing, the lock, each of `gaia`'s commands, the four kinds of description with every key, writing a recipe, and every node a recipe can name. The nodes page is checked against the nodes `gaia` has, with each one's inputs and outputs (`the_nodes_page_is_the_registry`). Every file and command on its pages is run by a test (`guide::every_guide_page_runs`), which checks each command's exit status and the lines the page shows it printing, so the guide shows what Gaia prints.

- `gaia plan` refuses what a component states and its place in an image would drop without a word, naming the image, the component and the key:
  - in an image with no `os`, a component's `install[n]`, `users`, `groups`, `services`, `requires.kernel_contract`, `[generate]` or kernel-module build (only its build output reaches the recipe);
  - a data component's same keys (a data component gives its build output alone);
  - an initramfs component's `requires.kernel_contract` (checked only for the components under `components`).

  **Upgrade step:** a product that `gaia plan` now refuses was missing those files from its output. Give the image an `os`, or move the entries to a component that one takes.

- A bootloader's USB sign of life: `usb_sign_of_life = true` in a board's or family's `[bootloader]` table puts U-Boot's console on a USB CDC ACM gadget as well as the serial port, so a board with no serial cable shows up on the host as a ttyACM once it reaches U-Boot. Gaia adds three U-Boot patches, so the boot never waits on a host, a host that stops reading costs at most one 100 ms wait, and the gadget stops before the OS starts. It also adds a config fragment. The patches are written for U-Boot v2026.10, and `gaia plan` refuses another pin. Unset, U-Boot is built as before. See [docs/usb-sign-of-life.md](docs/usb-sign-of-life.md).
- `gaia.source.text`: a file Gaia carries, stored as a one-file tree.

- Every file Buildroot downloads is in the lock. `gaia lock` records each image's Buildroot downloads as `<image>.os.downloads`: each file's path under the download directory, every http(s) place Buildroot gives for it (upstream first, then sources.buildroot.net), its sha256, and where the sha256 came from (`hash-file` for a Buildroot `.hash` line, `first-fetch` for a file no line names, which `gaia lock` fetched once and hashed). A build fetches each file by its digest, trying the places in order, checks Buildroot's list for the config against the lock before Buildroot runs, and gives Buildroot no site to fetch from. See [docs/buildroot-downloads.md](docs/buildroot-downloads.md).

  **Upgrade step:** run `gaia lock <product.toml>` once for each product with a Buildroot image, then commit its `gaia.lock`. It takes about 30 s per image and needs no network, except for `first-fetch` files. Until then `gaia plan` and `gaia build` stop with `<image>.os.downloads is not in the lock; run \`gaia lock <product.toml>\``.
