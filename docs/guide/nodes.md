# Nodes

A node is one kind of build step. A recipe's `[stages]` names nodes by
id, as `recipes/firmware.toml` does with `tar = "gaia.compress.tar"`.
Each `[[connects]]` entry joins a stage output to a stage input, written
`stage.port`, and a parameter's `sets` names the input ports it fills,
such as `compress.level`. A recipe does not give `store` or tool inputs
such as `bwrap`, `curl` or `git`: the host gives `store` to every node,
and fills an input named like one of its pinned tools with that tool's
path. An input that nothing fills is an error.

Each node below lists what it takes (its inputs) and what it gives (its
outputs), by port name. An input written `layers0…` is a fan-in: it takes
any number of edges, on `layers0`, `layers1` and so on, in order; a
recipe's `[[connects]]` with a list in `from` feeds one. A test,
`the_nodes_page_is_the_registry`, checks this page against the nodes
`gaia` has: every node, and each one's inputs and outputs.

## Sources

Fetch or read a source. What a description names as a source is pinned
by the lock ([lock.md](lock.md)); a step's key holds what it read.

### `gaia.source.archive`

Unpacks a stored tar archive (plain, gzip, xz or zstd) into a tree. A
member with an absolute path, a `..` part, or a path through a symlink
is refused. Files are given mode 0644, or 0755 when any execute bit is
set, and directories 0755.

- takes: `store`, `archive`, `strip`
- gives: `tree`

### `gaia.source.download`

Fetches a URL with the `curl` program given, and checks the result
against the locked digest. A download that stops part way resumes on the
next run, and a digest mismatch fails the step and drops the partial
file.

- takes: `store`, `curl`, `url`, `digest`, `kind`, `mirrors`
- gives: `file`

### `gaia.source.git`

Checks out a git commit as a tree without `.git`, or the `subdir` of it
when one is set. Objects are fetched shallowly into a bare repository
shared by the store, and the `local` repositories are tried before the
URL. Submodule paths are left empty, as git leaves them before
`submodule update`.

- takes: `store`, `git`, `url`, `commit`, `subdir`, `local`
- gives: `tree`

### `gaia.source.git-objects`

Gives a commit with its history as a bare repository that holds one ref.
Use it for a build that fetches the commit itself.

- takes: `store`, `git`, `url`, `commit`, `local`
- gives: `repo`

### `gaia.source.input`

Stores one file that the command line gives with `--input name=PATH`, as
a single file in a tree under the given name. The key is the file's
content and name, not its path.

- takes: `store`, `path`, `name`
- gives: `tree`

### `gaia.source.oci`

Pulls a container image by its manifest digest, and gives its root
filesystem as a tree and its config as an artifact. Every manifest,
config and layer must hash to the digest it is given, and credentials
come only from the environment variable the description names.

- takes: `store`, `curl`, `reference`, `digest`, `platform`, `credentials`
- gives: `rootfs`, `config`

### `gaia.source.dockerfile`

Builds an image from a Dockerfile, and gives the same outputs as
`gaia.source.oci`: the root filesystem as a tree, and the config.

- takes: `store`, `podman`, `dockerfile`, `context`, `args`, `digest`
- gives: `rootfs`, `config`

### `gaia.source.patch`

Applies a patch series to a source tree with the `patch` program given,
using `-p1 --fuzz=0`. The order comes from a `series` file, or from the
`*.patch` files in name order when there is none.

- takes: `store`, `patch`, `source`, `paths`, `patches0…`
- gives: `tree`

### `gaia.source.overlay`

Copies the files of a second tree that a keep list names (a path or glob
a line) over a source tree, replacing what is there; the rest of the
second tree is not used. A line that matches no file fails. See
[../bootloader-overlay.md](../bootloader-overlay.md).

- takes: `store`, `source`, `overlay`, `path`, `keep`
- gives: `tree`

### `gaia.source.path`

Copies a local directory into a stored tree, with its modes. The key is
the tree's digest.

- takes: `store`, `path`
- gives: `tree`

### `gaia.source.text`

Stores text that Gaia carries itself, such as a patch or a config
fragment, as one file under the given name in a tree.

- takes: `store`, `text`, `name`
- gives: `tree`

## Builds

Build a component from its source. A component's `[build]` names its
builder; what each one runs in is said below.

### `gaia.build.command`

Runs a declared command in a pinned image, over declared input trees, in
a bubblewrap sandbox with the network off unless declared. Only the
declared outputs under `/out` are kept, and anything else left there
fails the step.

- takes: `store`, `bwrap`, `image`, `inputs`, `command`, `outputs`
- gives: `artifacts`

### `gaia.build.go`

Builds a Go module into static binaries for the target, with
`GOPROXY=off` and `CGO_ENABLED=0`. Each main package the pattern matches
gives `bin/<name>`.

- takes: `store`, `goroot`, `source`, `modules`, `package`, `triple`
- gives: `tree`, `artifacts`

### `gaia.build.java`

Compiles Java sources into a jar, with the dependency jars from `libs`
as the whole class path. The output is `lib/<name>.jar` with the
dependency jars beside it, and the jar is built in a fixed order and
time.

- takes: `store`, `jdk`, `source`, `libs`, `name`, `release`, `main_class`
- gives: `tree`, `jar`

### `gaia.build.make`

Runs a component's own Makefile in its pinned image, sandboxed and
offline. Only what the Makefile puts under `$(OUT)` is kept, and the
`fixed` digest checks the one prefetch build that may use the network.

- takes: `store`, `bwrap`, `root`, `config`, `source`, `dep_names`, `targets`, `env`, `outputs`, `fixed`, `deps0…`
- gives: `tree`, `artifacts`

### `gaia.build.node`

Installs a Node.js package offline with `npm ci` from the lock, then
runs the package's build script when one is named. The outputs are the
package with its built files and production `node_modules`, and its `npm
pack` tarball.

- takes: `store`, `node`, `source`, `cache`, `script`
- gives: `bundle`, `package`

### `gaia.build.python`

Builds a Python project into a wheel and installs it into a tree with
pip, offline, from the locked wheels. The `platform` tag picks which
binary wheels the install takes for a target.

- takes: `store`, `python`, `source`, `wheels`, `platform`, `interpreter`
- gives: `tree`, `artifacts`

### `gaia.build.rust`

Builds a Rust package with cargo, offline, in a sandbox over a pinned
glibc image and a pinned toolchain. Its outputs are the binaries as
`bin/<name>` and the libraries as `lib/<name>`, in one tree.

- takes: `store`, `bwrap`, `root`, `toolchain`, `source`, `vendor`, `package`, `features`, `profile`, `triple`, `cpu`, `cc`, `env`, `tools`, `dev`
- gives: `tree`, `artifacts`

### `gaia.build.rust.part`

Takes one package's directory out of a group build and gives it as a
tree of its own. The tree is the same one a build of that package alone
gives.

- takes: `store`, `group`, `package`
- gives: `tree`, `artifacts`

### `gaia.build.rust.toolchain`

Lays the component files of an official Rust release into one sysroot
tree (`bin/rustc`, `bin/cargo`, `lib/rustlib/<triple>`). The installer's
own files are left out.

- takes: `store`, `rustc`, `cargo`, `std_host`, `std_target`
- gives: `tree`

### `gaia.build.rust.vendor`

Runs `cargo vendor --locked` on the host, with the network, for the
crates that `Cargo.lock` names. The key is that file's digest and
cargo's version, so a source change that leaves `Cargo.lock` alone
fetches nothing.

- takes: `store`, `toolchain`, `source`
- gives: `vendor`

### `gaia.kernel-module`

Builds out-of-tree Kbuild modules against the image's kernel build tree,
with the toolchain that kernel was built with. The modules are placed
under `lib/modules` with a `depmod` index, and a module whose release or
vermagic does not match the kernel fails the step.

- takes: `store`, `source`, `kernel_build`, `toolchain`, `kernel_toolchain`, `kernel_modules`, `names`, `host`
- gives: `modules`

## Operating system

Build or import the OS an image is made from. The Buildroot nodes cache
their work by config.

### `gaia.os.buildroot`

Builds a root filesystem and boot files with Buildroot, from a config
made of fragments. The outputs are `rootfs`, the kernel, the device
trees, the bootloader, the modules, the `images/` files and the resolved
`.config`. When the build has a kernel, it also gives `kernel-build` and
`toolchain` for an external module build.

- takes: `store`, `source`, `os`, `seed`, `host`, `downloads`, `inputs0…`
- gives: `rootfs`, `kernel`, `device_trees`, `modules`, `bootloader`, `images`, `config`, `kernel_build`, `toolchain`

### `gaia.os.buildroot.downloads`

Fills the Buildroot download directory from the lock. Each locked file
is copied in at `<package>/<file>` and checked against its digest, and a
file already there with the right digest is kept.

- takes: `store`, `dir`, `files`
- gives: `filled`

### `gaia.os.buildroot.host`

Builds the host tools of a Buildroot config once, so that each Buildroot
build in an image starts with them in place. The output is the `seed`, a
Buildroot `host/` directory with the stamps of the packages built.

- takes: `store`, `source`, `os`, `plan`, `host`, `downloads`, `inputs0…`
- gives: `seed`

### `gaia.os.buildroot.host-plan`

Asks Buildroot which host packages a config would build, and the
expanded value of their variables. The `plan` is the input to
`gaia.os.buildroot.host`, so the host tools are keyed on the plan and
not on the whole config.

- takes: `store`, `source`, `os`, `host`, `inputs0…`
- gives: `plan`

### `gaia.os.buildroot.locked-downloads`

Checks an image's Buildroot downloads against what `gaia lock` recorded,
and fills the download directory from them. A file the config needs that
the lock lacks, or one with another sha256, stops the step before
Buildroot runs.

- takes: `store`, `sources`, `host`, `entry`, `files`, `fetched0…`
- gives: `downloads`

### `gaia.os.buildroot.sources`

Lists every file Buildroot would download for a config, with its place
and the sha256 of its `.hash` line where one exists. The output,
`sources.json`, is what `gaia lock` records for the image.

- takes: `store`, `source`, `os`, `host`, `inputs0…`
- gives: `sources`

### `gaia.os.import`

Reads an existing image (a raw disk, a bare filesystem or a root
filesystem archive) and gives its root filesystem tree, its boot files
tree and an `owners` record. Nothing is mounted and nothing runs inside
the image.

- takes: `store`, `image`, `root_part`, `boot_part`
- gives: `rootfs`, `boot`, `owners`

### `gaia.os.none`

Stands in for an OS when a product has none. It gives an empty root
filesystem, so the image holds only what its components build.

- takes: `store`, `target`
- gives: `rootfs`

## Trees and layers

Place files into the image. A layer is one owner's claim on paths, and a
merge checks that no path has two owners.

### `gaia.tree.accounts`

Adds the users and groups that components need to the base's `passwd`,
`group` and `shadow` files, and gives a layer that replaces those three
files. An id that is not given is the lowest free one from 100 to 999,
and a clash of ids or names is an error.

- takes: `store`, `base`, `users`, `groups`
- gives: `layer`

### `gaia.tree.artifact`

Gives a tree as an artifact of a given kind. It refers to the same
stored object, and no bytes are made.

- takes: `tree`, `kind`
- gives: `artifact`

### `gaia.tree.assemble`

Joins several owners' parts into one file, in a stated order, and gives
a layer that replaces that file. Two rules of one name are refused.

- takes: `store`, `base`, `path`, `order`, `rule_key`, `parts0…`
- gives: `layer`

### `gaia.tree.by-role`

Fills a boot directory from a layout that the program reading it owns.
The layout is read from that program's source at the locked commit, and
each file is placed by its role (`kernel`, `device-tree`, `cmdline`).

- takes: `store`, `layout`, `layout_path`, `firmware`, `by_role`, `generated`
- gives: `tree`

### `gaia.tree.file`

Adds one image as a file at a path in a tree, owned by root with mode
0644. A path the tree already has is an error, and nothing is replaced.

- takes: `store`, `tree`, `file`, `path`
- gives: `tree`

### `gaia.tree.layer`

Gives a whole tree as one owner's layer, with every path in it claimed
by that owner. Nothing is copied, so it makes nothing in the store.

- takes: `owner`, `tree`
- gives: `layer`

### `gaia.tree.links`

Gives a layer of symbolic links owned by `owner`, from a JSON list of
`[path, target]` pairs. A target does not have to exist in the image.

- takes: `store`, `owner`, `links`
- gives: `layer`

### `gaia.tree.merge`

Merges layers in order into one tree, and gives an `owners` record with
an owner for every path. Two layers that claim one path are an error,
unless the later one says it replaces that path.

- takes: `store`, `layers0…`
- gives: `tree`, `owners`

### `gaia.tree.pick`

Gives one file of a tree alone, as a tree at the same path. A step that
reads one file keys only on that file, so it does not run again when
other files change.

- takes: `store`, `tree`, `path`
- gives: `tree`

### `gaia.tree.place`

Places a component's install entries from its tree at their paths in the
image, with their modes and owners. It gives the component's layer.

- takes: `store`, `owner`, `from`, `placements`
- gives: `layer`

### `gaia.tree.role`

Adds one file under its role's name to a tree. The file comes from an
artifact, or from the file at `path` inside a tree, and a role the tree
already has is an error.

- takes: `store`, `tree`, `from`, `path`, `role`
- gives: `tree`

### `gaia.tree.select`

Adds declared files from a build's output (`path`, or `path=to` to
rename) to a tree, at the paths a firmware reads them from.

- takes: `store`, `tree`, `from`, `files`
- gives: `tree`

### `gaia.tree.services`

Gives a layer of the links that `systemctl enable` would make, for the
units that components enable. It reads each unit's `[Install]` section
in the tree the other layers merge into.

- takes: `store`, `units`, `users`, `groups`, `layers0…`
- gives: `layer`

### `gaia.tree.text`

Adds a text file to a tree, written byte for byte from a setting. An
empty text, or a path the tree already has, is an error.

- takes: `store`, `tree`, `path`, `text`
- gives: `tree`

### `gaia.tree.under`

Puts an artifact's files under a directory in the image, and gives them
as a layer owned by `owner`. For example, a kernel's modules go under
`/lib/modules`.

- takes: `store`, `owner`, `from`, `prefix`
- gives: `layer`

## Generated files

Files written from a board's description, rather than from a build.

### `gaia.cmdline`

Writes a slot's kernel command line as one line, from the board's base
words, the generated words, the image's additions and the slot's words.
The `@roothash@` placeholder in the slot's words is filled with the
dm-verity root hash of the slot's image.

- takes: `store`, `base`, `generated`, `words_path`, `slot_path`, `slot`, `extra`, `table`, `limit`
- gives: `cmdline`

### `gaia.devicetree.overlay`

Compiles a device tree overlay that a generator wrote, and applies it to
the base tree the image ships. The applied result is discarded; the step
also checks that the markers the generator states are in the compiled
overlay, and fails if any check fails.

- takes: `store`, `tools`, `contract`, `contract_path`, `source`, `source_path`, `stated_path`, `base`, `base_name`
- gives: `overlay`

### `gaia.generate`

Runs a pinned tool once on the board's description, and gives the files
it writes under `@out@` as a tree. The tool runs in the build sandbox
with no network, and each declared output must be there when it ends.

- takes: `store`, `bwrap`, `root`, `tool`, `program`, `source`, `description`, `description_name`, `args`, `outputs`, `slot`, `build`, `medium`
- gives: `tree`

### `gaia.generate.image`

Runs a tool on the board's description and a payload tree, to write one
image file. The tool can run up to three times (an optional `fit` check,
the write, and an optional `verify`), and what it prints is kept as the
`report`. A signing key named by `key_env` signs the file in this step
and never enters the sandbox.

- takes: `store`, `bwrap`, `root`, `tool`, `program`, `source`, `description`, `description_name`, `payload`, `runs`, `slot`, `size`, `rootfs`, `table`, `key_env`, `key_id`, `pubkey_env`, `product`, `version`, `bundle`, `boot_image`, `keys`, `data_size`, `firmware`, `tool_names`, `build`, `medium`, `tools0…`
- gives: `image`, `report`, `payload`

### `gaia.generate.tree`

Runs the same tool as `gaia.generate.image`, but the tool writes a
directory, and the step gives it as a tree with no size.

- takes: `store`, `bwrap`, `root`, `tool`, `program`, `source`, `description`, `description_name`, `payload`, `runs`, `slot`, `size`, `rootfs`, `table`, `key_env`, `key_id`, `pubkey_env`, `product`, `version`, `bundle`, `boot_image`, `keys`, `data_size`, `firmware`, `tool_names`, `build`, `medium`, `tools0…`
- gives: `tree`, `report`, `payload`

## Stripping

Remove code and libraries that an image does not use.

### `gaia.strip.elf`

Strips the ELF files of a tree with the strip tool the graph names.
Executables and shared objects get `--strip-unneeded`, and relocatable
objects get `--strip-debug`.

- takes: `store`, `strip_tool`, `tree`
- gives: `tree`

### `gaia.strip.unused-libs`

Reports the `lib*.so*` libraries in a tree that no program needs, and
the names that are missing from the tree. It changes nothing.

- takes: `store`, `tree`
- gives: `report`

### `gaia.strip.prune-libs`

Gives the tree without the libraries that no program in it needs, and
without the symbolic links that led to them.

- takes: `store`, `tree`
- gives: `tree`

### `gaia.strip.runtime-libs`

Gives a root without the toolchain runtime libraries that no ELF file
needs. The list is fixed, plus the libraries a product names, and the
step gives a report of what it removed and what it kept. The native
libraries inside each `.jar` count as ELF files when they are built for
the root's architecture, and the report names the jar and member that
keep a library (`needed by opt/app/app.jar!linux/arm64/libjni.so`).

- takes: `store`, `tree`, `extra`, `keep`
- gives: `tree`, `report`

## Checks, budgets and reports

Checks fail the build when they find a problem. Each check gives back
the tree it was given, so a graph runs it before whatever uses the
image.

### `gaia.check.binaries`

Checks that every dynamically linked file's interpreter and libraries
are in the image. Each problem is named when the check fails.

- takes: `store`, `tree`
- gives: `tree`

### `gaia.check.device-tree`

Checks that the device tree nodes that a board names exist in the
image's device tree blobs.

- takes: `store`, `tree`, `requirements`
- gives: `tree`

### `gaia.check.kernel-config`

Checks that the kernel configuration options that a board needs are set
as the board needs them.

- takes: `store`, `tree`, `requirements`
- gives: `tree`

### `gaia.check.modules`

Checks that the kernel modules and firmware files that a board needs are
in the image.

- takes: `store`, `tree`, `requirements`
- gives: `tree`

### `gaia.check.units`

Checks that no service unit in the image has a start limit.

- takes: `store`, `tree`, `requirements`
- gives: `tree`

### `gaia.size.budget`

Checks the image's total size, and each partition and component that a
budget names, against the budget. An image over budget fails the step
and the failure names each item over its limit; the image is given back
unchanged.

- takes: `store`, `image`, `tree`, `owners`, `budget`
- gives: `image`

### `gaia.report.build`

Writes `report.json` for one image: its layers, where each file came
from, the locked sources that each owner was built from, and the change
in size and content against a previous report. The output is an artifact
of kind `report`, sorted and free of host paths, and URL credentials and
secret-looking names are masked.

- takes: `store`, `name`, `image`, `lock`, `previous`, `layers0…`
- gives: `report`

## Filesystems and disks

Turn a tree into a filesystem image, a disk, or a flash image. Owners
and modes come from the tree's entries.

### `gaia.fs.erofs`

Writes a stored tree as an EROFS image with `mkfs.erofs`, from a sorted
tar that carries owners and modes. The block size is 4096 bytes, and
setuid and setgid bits are cleared except on the `keep_setid` paths.

- takes: `store`, `mkfs_erofs`, `tools`, `tree`, `compression`, `level`, `cluster`, `dictsize`, `fragments`, `ztailpacking`, `dedupe`, `keep_setid`, `kernel`
- gives: `image`

### `gaia.fs.ext4`

Writes a stored tree as an ext4 image with `mke2fs -d`, then sets owners
and modes with `debugfs`. The size is fixed, or computed from the
content, or with `fit` the smallest whole-MiB size that holds the tree
plus the margin.

- takes: `store`, `mke2fs`, `debugfs`, `tree`, `size`, `margin`, `label`, `journal`, `inode_ratio`, `features`, `journal_size`, `fit`, `max`, `inode_ratio_for`
- gives: `image`

### `gaia.fs.ubi`

Writes volumes as a UBI image for raw NAND flash. The volume table is in
PEBs 0 and 1, and each volume's data follows, and every byte is fixed by
the inputs.

- takes: `store`, `id`, `flash`, `volumes0…`
- gives: `image`

### `gaia.fs.vfat`

Writes a stored tree as a FAT image with `mformat` and `mcopy`, for boot
partitions. File times are set to the FAT epoch, and the key is the
content digest alone, so an owner change does not remake the image.

- takes: `store`, `mformat`, `mcopy`, `tree`, `size`, `fat_size`
- gives: `image`

### `gaia.verity`

Appends a dm-verity hash tree to a filesystem image that has no
superblock. It gives `image`, the data followed by the tree, and
`table`, a text file with the root hash, salt, sizes and the dm-verity
table line for `device`.

- takes: `store`, `image`, `device`
- gives: `image`, `table`

### `gaia.disk`

Writes one disk image from a partition table (GPT or MBR), its
partitions, and its raw blobs at fixed offsets. The layout is checked
before anything is written, and the disk is written sparse.

- takes: `store`, `id`, `layout`, `blobs`, `bootloader`, `partitions0…`
- gives: `image`

### `gaia.disk.blob`

Takes one file of a tree, such as the OS bootloader output, and gives it
as a raw blob to be written `offset` bytes from the start of the disk.

- takes: `store`, `from`, `path`, `name`, `offset`
- gives: `blob`

### `gaia.disk.blobs`

Collects the raw blobs that are fed to it into one list for `gaia.disk`.

- takes: `blobs0…`
- gives: `list`

### `gaia.disk.partition`

Makes one partition for `gaia.disk`, holding either the `content` or the
`file` given. A `size` or `offset` of 0 is left to the layout.

- takes: `name`, `role`, `table_type`, `bootable`, `offset`, `size`, `content`, `file`
- gives: `partition`

### `gaia.uboot.env`

Writes a U-Boot environment from `vars`, a text of `name=value` lines,
as an environment of `size` bytes. It is written `copies` times in a
row, for boards that keep two copies in one partition.

- takes: `store`, `id`, `vars`, `size`, `redundant`, `copies`
- gives: `artifact`

### `gaia.initramfs`

Writes a stored tree as an uncompressed newc cpio archive, the format
the kernel unpacks as its initramfs. Every timestamp is 0, and the
archive holds exactly the paths of the tree.

- takes: `store`, `tree`
- gives: `archive`

## Boot images

Wrap a bootloader file or write a first-flash file in the format a
board's ROM or flasher reads.

### `gaia.firmware.k230`

Wraps one file of the OS's bootloader output in the image that a K230
ROM, SPL or U-Boot reads. The `kind` selects `k230-first-stage`,
`k230-u-boot` or `opensbi-uimage`, and the output is read back and
checked before it is written.

- takes: `store`, `from`, `path`, `kind`
- gives: `wrapped`

### `gaia.flash.image`

Writes the first-flash file that a board accepts: a raw disk image as
one xz stream, with the board's limits checked after writing. When
`key_env` names a key, a second xz stream holding an Ed25519 signature
record is appended.

- takes: `store`, `image`, `board`, `format`, `key_env`
- gives: `file`

## Compression, packages and signing

Compress, package and sign artifacts. Compression output does not depend
on the number of threads.

### `gaia.compress.tar`

Writes a stored tree as a tar with members sorted by path, every
timestamp 0 and numeric owners, so the bytes are the same on every host.

- takes: `store`, `tree`
- gives: `archive`

### `gaia.compress.gzip`

Compresses one artifact with gzip, on one thread. The level is part of
the key, and the result's kind is the input's kind with `+gzip` added.

- takes: `store`, `artifact`, `level`
- gives: `compressed`

### `gaia.compress.xz`

Compresses one artifact with xz, using the multithreaded encoder. The
result's kind is the input's kind with `+xz` added.

- takes: `store`, `artifact`, `level`, `threads`
- gives: `compressed`

### `gaia.compress.zstd`

Compresses one artifact with zstd, and the level is part of the key. The
result's kind is the input's kind with `+zstd` added.

- takes: `store`, `artifact`, `level`, `threads`
- gives: `compressed`

### `gaia.package.deb`

Packs a tree as a Debian `.deb`, an ar archive with the control data and
the tree as data. Owners and modes come from the tree's entries.

- takes: `store`, `tree`, `control`
- gives: `package`

### `gaia.package.ipk`

Packs a tree as an opkg `.ipk`, an ar archive with the control data and
the tree as data. The data has no root entry.

- takes: `store`, `tree`, `control`
- gives: `package`

### `gaia.package.oci`

Writes a tree as an OCI image archive, with one uncompressed layer and
the config's entrypoint and architecture. The archive loads with `podman
load`.

- takes: `store`, `tree`, `reference`, `architecture`, `entrypoint`
- gives: `archive`

### `gaia.sign`

Signs an artifact with the secret key that the environment variable
`key_env` names, in minisign's format. The key is read in memory only,
is checked against the named public key, and is never stored.

- takes: `store`, `artifact`, `public_key`, `key_env`
- gives: `signature`

### `gaia.verify`

Checks a minisign signature over an artifact against a list of trusted
public keys. It gives the artifact back only when the signature holds.

- takes: `store`, `artifact`, `signature`, `trusted`
- gives: `artifact`

## Copies

Copies are inserted by the planner when one output feeds more than one
input that takes it by value. A copy shares the stored object and does
not copy its content.

### `gaia.copy.artifact`

Copies an artifact value. The copy refers to the same stored object and
kind.

- takes: `value`
- gives: `copy`

### `gaia.copy.image`

Copies an image value. The copy refers to the same stored object, with
the same size and partitions.

- takes: `value`
- gives: `copy`

### `gaia.copy.tree`

Copies a tree value. The copy refers to the same stored tree and
entries.

- takes: `value`
- gives: `copy`
