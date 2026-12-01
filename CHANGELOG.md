# Changelog

All notable changes to this workspace should be documented in this file.

The format is based on Keep a Changelog and this project follows Semantic Versioning.

## [Unreleased]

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
