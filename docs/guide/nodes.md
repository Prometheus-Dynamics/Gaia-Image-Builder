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

- takes: `store`, `bwrap`, `root`, `toolchain`, `source`, `vendor`, `package`, `features`, `profile`, `triple`, `cpu`, `cc`, `env`, `tools`, `dev`, `linker`, `icf`, `strip`, `build_std`, `ignore_rust_version`
- gives: `tree`, `artifacts`

### `gaia.build.rust.part`

Takes one package's directory out of a group build and gives it as a
tree of its own. The tree is the same one a build of that package alone
gives.

- takes: `store`, `group`, `package`
- gives: `tree`, `artifacts`

### `gaia.build.rust.sysroot`

Lays the release files a toolchain source names itself (`files`), each
unpacked, into one sysroot tree: every component each file lists, as the
Rust installer would install them. A file two of them give must be the
same bytes.

- takes: `store`, `releases0…`
- gives: `tree`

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
fetches nothing. A toolchain with the standard library's source has that
library's own crates beside it; they are added to the tree, so a build
with `build_std` finds them offline. A git dependency is taken from a
clone on this machine named for its URL (`git_local`) when one has the
commit, and from the URL otherwise
([../git-sources.md](../git-sources.md)).

- takes: `store`, `toolchain`, `source`, `git_local`
- gives: `vendor`

### `gaia.kernel-module`

Builds out-of-tree Kbuild modules against the image's kernel build tree,
with the toolchain that kernel was built with. The modules are placed
under `lib/modules` with a `depmod` index, and a module whose release or
vermagic does not match the kernel fails the step.

- takes: `store`, `source`, `kernel_build`, `toolchain`, `kernel_toolchain`, `kernel_modules`, `names`, `host`, `root`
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

- takes: `store`, `source`, `os`, `seed`, `host`, `downloads`, `root`, `inputs0…`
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

- takes: `store`, `source`, `os`, `plan`, `host`, `downloads`, `root`, `inputs0…`
- gives: `seed`

### `gaia.os.buildroot.host-plan`

Asks Buildroot which host packages a config would build, and the
expanded value of their variables. The `plan` is the input to
`gaia.os.buildroot.host`, so the host tools are keyed on the plan and
not on the whole config.

- takes: `store`, `source`, `os`, `host`, `root`, `inputs0…`
- gives: `plan`

### `gaia.os.buildroot.locked-downloads`

Checks an image's Buildroot downloads against what `gaia lock` recorded,
and fills the download directory from them. A file the config needs that
the lock lacks, or one with another sha256, stops the step before
Buildroot runs.

- takes: `store`, `sources`, `host`, `entry`, `files`, `fetched0…`
- gives: `downloads`

### `gaia.os.buildroot.root`

Makes the root filesystem every Buildroot and kernel module make runs in:
Debian, with a compiler and what Buildroot asks its machine for, at pinned
versions. So the host tools are the same whatever the machine building them
has. It is built with podman, once, and its digest is in the key of each
step that takes it as `root`.

- takes: `store`, `podman`
- gives: `rootfs`

### `gaia.os.buildroot.sources`

Lists every file Buildroot would download for a config, with its place
and the sha256 of its `.hash` line where one exists. The output,
`sources.json`, is what `gaia lock` records for the image.

- takes: `store`, `source`, `os`, `host`, `root`, `inputs0…`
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

### `gaia.tree.pick-file`

Gives one file of a tree as an artifact of its own, its kind the file's
extension: a partition table or a bootloader from a source, for a step
that takes a file. That step keys on the file's content.

- takes: `store`, `tree`, `path`
- gives: `artifact`

### `gaia.tree.place`

Places a component's install entries from its tree at their paths in the
image, with their modes and owners. An entry that names a directory places
it whole: every path in it has the entry's owner and group and keeps its
own mode, and the entry's mode is the directory's. It gives the
component's layer.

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

- takes: `store`, `bwrap`, `root`, `tool`, `program`, `source`, `description`, `description_name`, `payload`, `runs`, `slot`, `size`, `rootfs`, `table`, `key_env`, `key_id`, `pubkey_env`, `product`, `version`, `bundle`, `boot_image`, `keys`, `data_size`, `firmware`, `tool_names`, `build`, `medium`, `extra_files`, `tools0…`
- gives: `image`, `report`, `payload`

### `gaia.generate.tree`

Runs the same tool as `gaia.generate.image`, but the tool writes a
directory, and the step gives it as a tree with no size.

- takes: `store`, `bwrap`, `root`, `tool`, `program`, `source`, `description`, `description_name`, `payload`, `runs`, `slot`, `size`, `rootfs`, `table`, `key_env`, `key_id`, `pubkey_env`, `product`, `version`, `bundle`, `boot_image`, `keys`, `data_size`, `firmware`, `tool_names`, `build`, `medium`, `extra_files`, `tools0…`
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

An image that promises libraries to what is installed onto it
(`base_libs`) gives them as `require`: the step fails when the root lacks
one once it is done, naming it.

- takes: `store`, `tree`, `extra`, `keep`, `require`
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
before anything is written, and the disk is written sparse. MBR (`dos`)
images end at the last placed partition or raw blob (sector-aligned) with
no trailing zero padding, while still validating against the declared
medium size; GPT images keep the full declared size for the backup table.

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
record is appended: the first-flash record a board checks before it
writes. The variable holds a minisign secret key's text or a key file's
path; the file is a minisign secret key or the seed file a slot bundle is
signed with (32 raw bytes or 64 hex digits, mode 0600 or 0400). When
`key_id` is given, a key with another id is refused. The `slot-disk`
recipe gives this step the slot's own key (`sign_key_env`, `sign_key_id`).

- takes: `store`, `image`, `board`, `format`, `key_env`, `key_id`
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

### `gaia.package.signed-archive`

Packs a tree as one signed file for an installer that checks it before
it unpacks anything: `<name>-<version>-<architecture>.<extension>`, an
uncompressed ustar archive whose members are the control's member files
in order, `payload.tar.zst` (the tree, its first entry `files.sha256`
with the hash of each of its files), `SHA256SUMS` over the members, and
last the 108-byte `LMNSSIG1` Ed25519 record over a message in the
description's `domain`. The key is the raw seed in the file that the
environment variable `key_env` names, and it must be the key `key_id`
names; the step is keyed on the id, never the key. A `lemnos-` domain is
refused.

- takes: `store`, `tree`, `control`, `domain`, `signature`, `extension`, `key_env`, `key_id`
- gives: `package`

### `gaia.verify.signed-archive`

Checks a signed archive as its installer does: the record against the
trusted key (`trusted`, 64 hex digits, or the file `trusted_env` names),
over the control's name and version; every member against `SHA256SUMS`;
every payload file against `files.sha256`; and the file byte for byte
against the archive its members make. It gives the package back only
when all of it holds.

- takes: `store`, `package`, `control`, `domain`, `signature`, `trusted`, `trusted_env`
- gives: `package`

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

### `gaia.copy.package-control`

Copies a package's control data, for a package that is made and then
checked against the same name and version.

- takes: `value`
- gives: `copy`

## Firmware, Policy and Telemetry Gates

Deterministic MCU/firmware packaging, signing, budget/repro analysis, fleet policy aggregation, and telemetry gate/verifier nodes.

### `gaia.check.boot-health-pack`

- takes: `store`, `blob`, `manifest`, `app_image`
- gives: `report`

### `gaia.check.calibration-bundle`

- takes: `store`, `bundle`, `expected_width`, `expected_height`
- gives: `report`

### `gaia.check.clip-bundle`

- takes: `store`, `bundle`, `expected_name`, `expected_fourcc`, `expected_width`, `expected_height`
- gives: `report`

### `gaia.check.elf-repro`

- takes: `store`, `first`, `second`, `ignore_sections`, `ignore_non_loadable`, `fail_on_diff`
- gives: `report`, `summary`

### `gaia.check.elf-strings-audit`

- takes: `store`, `elf`, `forbid_host_paths`, `max_panic_strings`, `max_panic_bytes`, `forbidden_substrings`, `allowlist`, `min_string_len`
- gives: `report`, `summary`

### `gaia.check.esp-merged`

- takes: `store`, `image`, `expected_bootloader_offset`, `expected_chip_id`, `flash_size_bytes`, `require_partition_table_md5`, `require_app_desc`, `require_app_sha256`
- gives: `report`

### `gaia.check.firmware-bundle`

- takes: `store`, `bundle`, `names`, `max_total_flash_bytes`, `max_total_ram_bytes`, `images0…`
- gives: `report`

### `gaia.check.firmware-image`

- takes: `store`, `image`, `format`, `expected_uf2_family_id`
- gives: `report`

### `gaia.check.flash-image-compose`

- takes: `store`, `bundle`, `expected_flash_size_bytes`, `require_ab_ota`
- gives: `report`

### `gaia.check.flash-manifest`

- takes: `store`, `tree`, `manifest`
- gives: `report`

### `gaia.check.fleet-bench`

- takes: `store`, `bench`, `thresholds`
- gives: `report`, `summary`

### `gaia.check.fleet-budget`

- takes: `store`, `product`, `names`, `baseline`, `max_flash_growth_bytes`, `max_ram_growth_bytes`, `max_total_flash_growth_bytes`, `max_total_ram_growth_bytes`, `max_pct_growth`, `reports0…`
- gives: `report`, `summary`

### `gaia.check.fleet-policy`

- takes: `store`, `product`, `required_formats`, `fail_on_policy_violation`, `gates0…`
- gives: `report`, `summary`

### `gaia.check.hardware-proof`

- takes: `store`, `proof`, `release`, `clip_bundle`, `signature`, `trusted`
- gives: `report`

### `gaia.check.mcu-alert-gate`

- takes: `store`, `receipt`, `require_healthy_for_production`, `require_zero_fatal`, `require_zero_critical`, `max_warning_count`, `forbidden_alert_mask`
- gives: `report`

### `gaia.check.mcu-arch-audit-gate`

- takes: `store`, `report`, `require_optimal`, `required_active_monitors`, `required_score_permille`, `required_bus_mode`, `required_flash_mhz`, `required_hot_iram_text_bytes`, `max_total_ext_spills`, `max_abs_heap_delta_bytes`, `max_imbalance_permille`, `max_xip_stall_p99_us`
- gives: `report`

### `gaia.check.mcu-budget-diff`

- takes: `store`, `diff_report`, `max_flash_growth_bytes`, `max_sram_growth_bytes`, `max_psram_growth_bytes`, `forbid_new_bad_symbols`
- gives: `report`

### `gaia.check.mcu-calib-gate`

- takes: `store`, `receipt`, `blob`, `max_reproj_err_milli_px`, `max_fov_deg`, `max_focal_ratio_x100`
- gives: `report`

### `gaia.check.mcu-calib-session-gate`

- takes: `store`, `receipt`, `required_cells_covered`, `required_shots`, `require_all_scales`, `require_all_tilts`, `max_reprojection_rms_mpx`, `max_reprojection_max_mpx`, `require_converged`
- gives: `report`

### `gaia.check.mcu-camera-integrity-gate`

- takes: `store`, `report`, `max_drop_rate_permille`, `max_crc_err_rate_permille`, `max_sof_skip_count`, `max_dma_underrun_count`, `max_jitter_p99_us`, `require_clean_or_degraded`
- gives: `report`

### `gaia.check.mcu-clock-sync-gate`

- takes: `store`, `receipt`, `require_locked`, `max_residual_p99_us`, `max_residual_us`, `max_rtt_p99_us`, `max_abs_drift_ppm_q8`, `max_trigger_skew_us`, `max_triggers_missed`
- gives: `report`

### `gaia.check.mcu-compute-efficiency-gate`

- takes: `store`, `report`, `require_optimal`, `required_active_monitors`, `required_score_permille`, `required_bus_mode`, `required_flash_mhz`, `max_xip_stall_us`, `max_core_util_p99_permille`, `max_imbalance_permille`, `max_barrier_wait_p99_us`
- gives: `report`

### `gaia.check.mcu-core-balance-gate`

- takes: `store`, `report`, `max_imbalance_p99_permille`, `required_parallel_efficiency_permille`, `max_starved_peer_frames`, `max_saturated_frames`
- gives: `report`

### `gaia.check.mcu-display-health-gate`

- takes: `store`, `report`, `max_underrun_count`, `max_vsync_timeout_count`, `max_vsync_wait_p99_us`, `max_redraw_p99_us`, `required_refresh_fps_x10`, `require_smooth_or_tearing_risk`
- gives: `report`

### `gaia.check.mcu-display-subsystem-gate`

- takes: `store`, `report`, `require_clean`, `required_active_monitors`, `required_score_permille`, `max_total_underruns`, `max_total_tear_events`, `max_commit_or_wait_p99_us`, `required_spi_overlap_permille`
- gives: `report`

### `gaia.check.mcu-dma-contention-gate`

- takes: `store`, `report`, `max_bus_util_p99_permille`, `max_stall_p99_us`, `max_stall_max_us`, `require_zero_underruns`, `require_zero_timeouts`
- gives: `report`

### `gaia.check.mcu-exposure-gate`

- takes: `store`, `report`, `max_exposure_p99_us`, `max_exposure_max_us`, `max_budget_exceeded_frames`, `max_clipped_frames`, `require_zero_fault_frames`
- gives: `report`

### `gaia.check.mcu-fleet-beacons-gate`

- takes: `store`, `report`, `required_online_nodes`, `required_fleet_health_score_permille`, `max_worst_loop_max_us`, `max_worst_det_max_us`, `require_zero_critical_nodes`
- gives: `report`

### `gaia.check.mcu-fleet-executive-gate`

- takes: `store`, `report`, `required_ready_nodes`, `required_fleet_score_permille`, `max_degraded_nodes`, `require_zero_blocked_nodes`, `max_stale_nodes`, `max_worst_latency_us`
- gives: `report`

### `gaia.check.mcu-fleet-manifest`

- takes: `store`, `manifest`, `max_frame_us`, `max_det_us`
- gives: `report`

### `gaia.check.mcu-fleet-peers-gate`

- takes: `store`, `receipt`, `required_online_peers`, `max_degraded_peers`, `require_coordinator`, `max_rtt_p99_us`, `max_rtt_max_us`, `max_temp_c_x10`
- gives: `report`

### `gaia.check.mcu-frame-budget-gate`

- takes: `store`, `receipt`, `max_detect_us`, `max_total_us`, `max_overrun_permille`, `require_healthy_camera`, `require_zero_active_faults`, `max_recovery_attempts`
- gives: `report`

### `gaia.check.mcu-frame-pacer-gate`

- takes: `store`, `receipt`, `required_on_time_permille`, `max_severe_slip_frames`, `max_vsync_timeout_count`, `max_underrun_count`, `max_frame_period_max_us`
- gives: `report`

### `gaia.check.mcu-full-fleet-health-gate`

- takes: `store`, `report`, `required_fleet_full_score_permille`, `required_total_nodes`, `required_union_active_domains`, `max_degraded_nodes`, `require_zero_faulted_nodes`, `max_stale_nodes`, `max_total_fleet_faults`
- gives: `report`

### `gaia.check.mcu-full-node-health-gate`

- takes: `store`, `report`, `required_full_score_permille`, `required_active_domains`, `required_domain_score_permille`, `max_degraded_count`, `require_zero_faulted_count`, `max_total_faults`
- gives: `report`

### `gaia.check.mcu-health-rollup-gate`

- takes: `store`, `report`, `required_health_score_permille`, `max_degraded_count`, `require_zero_critical`, `required_active_subsystems`
- gives: `report`

### `gaia.check.mcu-image-pack`

- takes: `store`, `bundle`, `max_total_flash_bytes`, `max_sram_bytes`, `max_psram_bytes`, `required_symbol_profiles`
- gives: `report`

### `gaia.check.mcu-latency-gate`

- takes: `store`, `latency_report`, `max_frame_us`, `p99_frame_us`, `max_det_us`, `max_spike_ratio_x100`
- gives: `report`

### `gaia.check.mcu-link-health-gate`

- takes: `store`, `receipt`, `max_rtt_us`, `max_loss_permille`, `require_zero_crc_errors`, `require_burst_ok`
- gives: `report`

### `gaia.check.mcu-max-latency-sla-gate`

- takes: `store`, `report`, `required_compliance_permille`, `max_breach_count`, `max_consecutive_breach_streak`, `require_no_chronic_breach`
- gives: `report`

### `gaia.check.mcu-media-receipt-gate`

- takes: `store`, `report`, `required_media_score_permille`, `required_active_stages`, `max_degraded_count`, `require_zero_critical_count`, `max_worst_total_max_us`, `max_total_crc_errors`, `max_total_underruns`
- gives: `report`

### `gaia.check.mcu-memory-headroom-gate`

- takes: `store`, `receipt`, `max_sram_util_permille`, `max_psram_util_permille`, `max_stack_util_permille`, `max_heap_frag_permille`, `require_zero_oom_events`
- gives: `report`

### `gaia.check.mcu-node-executive-gate`

- takes: `store`, `report`, `required_executive_score_permille`, `required_active_domains`, `max_degraded_domains`, `require_zero_blocked_domains`, `max_worst_latency_us`, `max_total_fault_events`
- gives: `report`

### `gaia.check.mcu-nvram-health-gate`

- takes: `store`, `receipt`, `require_zero_corrupt`, `require_zero_wdt_starves`, `require_zero_thermal_critical`, `require_zero_ota_rollbacks`, `max_camera_fault_events`, `max_link_failover_events`
- gives: `report`

### `gaia.check.mcu-ops-health-gate`

- takes: `store`, `report`, `required_ops_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_critical_count`, `max_throttle_level`, `max_total_brownouts`, `max_total_net_conflicts`
- gives: `report`

### `gaia.check.mcu-optics-gate`

- takes: `store`, `receipt`, `sharpness_floor_x100`, `max_highlight_clip_permille`, `awb_gain_floor_q8`, `awb_gain_ceiling_q8`, `require_peaked`, `require_awb_settled`
- gives: `report`

### `gaia.check.mcu-ota-rollout-gate`

- takes: `store`, `receipt`, `require_confirmed`, `require_zero_rollbacks`, `max_boot_attempts`
- gives: `report`

### `gaia.check.mcu-peripherals-health-gate`

- takes: `store`, `report`, `required_peripherals_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_faulted_count`, `max_motion_blur_risk_permille`, `max_total_i2c_errors`, `max_worst_touch_p99_us`
- gives: `report`

### `gaia.check.mcu-power-rails-gate`

- takes: `store`, `receipt`, `max_poe_utilization_permille`, `require_zero_faulted_rails`, `require_zero_brownouts`
- gives: `report`

### `gaia.check.mcu-quad-stability-gate`

- takes: `store`, `receipt`, `max_jitter_px`, `max_skew_pct`, `max_pose_flips`, `max_drift_events`
- gives: `report`

### `gaia.check.mcu-relay-link-gate`

- takes: `store`, `report`, `max_crc_err_rate_permille`, `max_drop_rate_permille`, `max_stale_sinks`, `max_tx_p99_us`, `require_healthy_or_lossy`
- gives: `report`

### `gaia.check.mcu-reliability-gate`

- takes: `store`, `report`, `required_reliability_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_faulted_count`, `max_wear_permille`, `max_total_rollbacks`, `max_total_unexpected_resets`
- gives: `report`

### `gaia.check.mcu-stage-profiler-gate`

- takes: `store`, `receipt`, `max_total_p99_us`, `max_total_max_us`, `max_spike_count`, `max_unaccounted_us`
- gives: `report`

### `gaia.check.mcu-thermal-power-gate`

- takes: `store`, `receipt`, `max_temp_c_x10`, `max_power_mw`, `max_throttle_permille`, `require_zero_critical_entries`, `required_soak_duration_ms`
- gives: `report`

### `gaia.check.mcu-vision-budget-gate`

- takes: `store`, `report`, `max_overrun_rate_permille`, `max_loop_utilization_permille`, `max_total_p99_us`, `max_total_max_us`, `require_on_budget_or_tight`
- gives: `report`

### `gaia.check.mcu-vision-compliance-gate`

- takes: `store`, `report`, `required_vision_score_permille`, `required_active_checks`, `max_warn_count`, `require_zero_fail_count`
- gives: `report`

### `gaia.check.mcu-vision-pacing-gate`

- takes: `store`, `report`, `require_locked`, `required_active_monitors`, `required_headroom_us`, `max_loop_us`, `max_det_us`, `max_spike_frame_count`, `forbid_back_off`
- gives: `report`

### `gaia.check.mcu-watchdog-gate`

- takes: `store`, `receipt`, `require_zero_starvations`, `require_zero_hung_critical`, `max_critical_utilization_permille`, `required_soak_duration_ms`
- gives: `report`

### `gaia.check.mcu-work-scheduler-gate`

- takes: `store`, `report`, `max_deadline_overrides`, `max_deferral_p99_frames`, `max_deferral_max_frames`, `max_job_ewma_cost_us`
- gives: `report`

### `gaia.check.memory-budget`

- takes: `store`, `elf`, `regions_json`
- gives: `report`, `summary`, `svg`

### `gaia.check.nvs-pack`

- takes: `store`, `nvs_bin`, `manifest`, `calib_dmca_bin`, `boot_dmbh_bin`
- gives: `report`

### `gaia.check.ota-apply-verify`

- takes: `store`, `receipt`, `base_image`, `delta_patch`, `expected_image`, `delta_manifest`
- gives: `report`

### `gaia.check.ota-bundle`

- takes: `store`, `bundle`, `expected_board`, `expected_target_triple`
- gives: `report`

### `gaia.check.ota-delta`

- takes: `store`, `base`, `delta`, `expected_target`
- gives: `report`

### `gaia.check.ota-manifest`

- takes: `store`, `tree`, `manifest`
- gives: `report`

### `gaia.check.ota-sector-diff`

- takes: `store`, `bundle`, `base`, `target`
- gives: `report`

### `gaia.check.ota-verify-chain`

- takes: `store`, `base_image`, `delta`, `target_image`, `target_manifest`, `base_version`, `target_version`, `require_version_bump`
- gives: `report`, `summary`

### `gaia.check.partition-plan`

- takes: `store`, `plan`, `expected_flash_size_bytes`
- gives: `report`

### `gaia.check.partition-table`

- takes: `store`, `bundle`, `expected_flash_size_bytes`, `require_ab_ota`
- gives: `report`

### `gaia.check.release-merkle-seal`

- takes: `store`, `seal`, `names`, `artifacts0…`
- gives: `report`

### `gaia.check.release-verify`

- takes: `store`, `release`, `signature`, `trusted`
- gives: `report`

### `gaia.check.sbom`

- takes: `store`, `sbom`, `elf`, `source`, `lockfile_path`, `forbid_git_sources`, `require_registry_checksums`, `require_symbol_audit_pass`
- gives: `report`

### `gaia.check.stack-budget`

- takes: `store`, `elf`, `max_function_stack_bytes`, `warn_function_stack_bytes`, `require_section`, `top_n`
- gives: `report`, `summary`, `svg`

### `gaia.check.symbol-audit`

- takes: `store`, `elf`, `profiles`, `forbidden_prefixes`, `forbidden_exact`, `allowlist`
- gives: `report`, `summary`

### `gaia.check.web-bundle`

- takes: `store`, `bundle`, `max_total_bytes`
- gives: `report`

### `gaia.firmware.bloat-diff`

- takes: `store`, `baseline`, `candidate`, `max_flash_growth_bytes`, `max_ram_growth_bytes`, `fail_on_regression`, `top_n`
- gives: `report`, `summary`, `svg`

### `gaia.firmware.boot-health-pack`

- takes: `store`, `app_image`, `initial_slot`, `max_boot_attempts`, `stable_frames_required`
- gives: `blob`, `report`, `summary`

### `gaia.firmware.calibration-bundle`

- takes: `store`, `spec`
- gives: `bundle`, `bin`, `manifest`, `const_rs`

### `gaia.firmware.changelog`

- takes: `store`, `baseline_matrix`, `candidate_matrix`, `release_tag`, `bloat_diff`, `baseline_sbom`, `candidate_sbom`, `bench_compare`, `policy_report`
- gives: `report`, `summary`

### `gaia.firmware.clip-bundle`

- takes: `store`, `frames`, `name`, `width`, `height`, `fourcc`, `frame_count`, `fps_x10`
- gives: `bundle`, `manifest`

### `gaia.firmware.elf-image`

- takes: `store`, `tree`, `elf`, `pad_byte`, `max_bytes`, `uf2_family_id`
- gives: `bin`, `hex`, `uf2`, `srec`

### `gaia.firmware.elf-strings-audit`

- takes: `store`, `elf`, `forbid_host_paths`, `max_panic_strings`, `max_panic_bytes`, `forbidden_substrings`, `allowlist`, `min_string_len`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.firmware.espflash`

`table` is a partition table another step made (`gaia.firmware.partition-plan`'s
`bin` or `csv`, or a file of a source by `gaia.tree.pick-file`), in place of
`partition_table`, a path in the tree. `bootloader_bin` is a bootloader the
same way, in place of `bootloader`. Each is keyed on its content.

- takes: `store`, `espflash`, `tree`, `elf`, `chip`, `flash_size`, `flash_mode`, `flash_freq`, `xtal_freq`, `min_chip_rev`, `skip_padding`, `ignore_app_descriptor`, `bootloader`, `bootloader_bin`, `partition_table`, `table`, `partition_table_offset`, `max_bytes`
- gives: `image`

### `gaia.firmware.flash-fill`

Writes data payloads (`data_names`, in order with `data_payloads`) into
their partitions of a merged image espflash packed with the plan's table,
refusing one larger than its partition or over bytes the image holds, and
cuts out the firmware's slot (`app`, what an OTA update writes). `report`
(`gaia.flash-fill` v1) and `summary` give the firmware, each payload, the
bytes before them, the bytes used, the layout's end and the image against
the flash.

- takes: `store`, `image`, `plan`, `app_partition`, `data_names`, `flash_size_bytes`, `data_payloads0…`
- gives: `image`, `app`, `report`, `summary`

### `gaia.firmware.flash-image-compose`

- takes: `store`, `profile`, `bootloader`, `bootloader_offset`, `partition_table`, `table_offset`, `app`, `app_partition`, `data_names`, `flash_size_bytes`, `pad_to_flash_size`, `data_payloads0…`
- gives: `bundle`, `image`, `manifest`, `summary`

### `gaia.firmware.flash-manifest`

- takes: `store`, `bundle`, `names`, `hints`, `images0…`
- gives: `manifest`

### `gaia.firmware.image-compose`

- takes: `store`, `bootloader`, `bootloader_offset`, `partition_table`, `app`, `app_partition`, `data_names`, `flash_size_bytes`, `pad_to_flash_size`, `data_payloads0…`
- gives: `image`, `manifest`

### `gaia.firmware.image-inspect`

- takes: `store`, `image`, `flash_size_bytes`
- gives: `report`, `summary`, `svg`

### `gaia.firmware.mcu-image-pack`

- takes: `store`, `profile`, `elf`, `web_bundle`, `web_mode`, `total_flash_budget_bytes`, `app_flash_budget_bytes`, `web_flash_budget_bytes`, `sram_budget_bytes`, `psram_budget_bytes`, `symbol_profiles`, `fail_on_violation`
- gives: `bundle`, `manifest`, `summary`

### `gaia.firmware.memory-budget`

- takes: `store`, `elf`, `regions_json`, `fail_on_violation`
- gives: `report`, `summary`, `svg`

### `gaia.firmware.nvs-pack`

- takes: `store`, `calib_dmca_bin`, `kv_manifest`, `partition_size_bytes`, `boot_dmbh_bin`
- gives: `bin`, `report`, `summary`

### `gaia.firmware.ota-apply-verify`

- takes: `store`, `base_image`, `delta_patch`, `expected_image`, `delta_manifest`
- gives: `report`, `summary`

### `gaia.firmware.ota-bundle`

- takes: `store`, `image`, `board`, `target_triple`, `firmware_version`, `chunk_size`
- gives: `bundle`, `manifest`

### `gaia.firmware.ota-delta`

- takes: `store`, `base`, `target`, `block_size`
- gives: `delta`, `manifest`

### `gaia.firmware.ota-header`

- takes: `store`, `image`, `target_id`, `hw_rev_min`, `hw_rev_max`, `firmware_version`, `location`
- gives: `image`, `header`

### `gaia.firmware.ota-manifest`

- takes: `store`, `bundle`, `names`, `default_version`, `default_chunk_size`, `hints`, `images0…`
- gives: `manifest`

### `gaia.firmware.ota-sector-diff`

- takes: `store`, `base`, `target`, `sector_size`
- gives: `bundle`, `patch`, `manifest`, `summary`

### `gaia.firmware.ota-verify-chain`

- takes: `store`, `base_image`, `delta`, `target_image`, `target_manifest`, `base_version`, `target_version`, `require_version_bump`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.firmware.partition-plan`

- takes: `store`, `spec`, `flash_size_bytes`, `table_offset`
- gives: `plan`, `bin`, `csv`, `manifest`

### `gaia.firmware.partition-table`

- takes: `store`, `profile`, `spec`, `flash_size_bytes`, `table_offset`
- gives: `bundle`, `bin`, `manifest`, `summary`

### `gaia.firmware.proof-archive-ingest`

- takes: `store`, `archive`, `product`, `strict_manifest`
- gives: `hardware_proof`, `soak_summary`, `bench_rows`

### `gaia.firmware.proof-ingest`

- takes: `store`, `bundle`, `subdir`, `product`, `strict_manifest`
- gives: `hardware_proof`, `soak_summary`, `bench_rows`

### `gaia.firmware.release-merkle-seal`

- takes: `store`, `release_version`, `git_rev`, `names`, `artifacts0…`
- gives: `report`, `summary`

### `gaia.firmware.sbom`

- takes: `store`, `product`, `firmware_version`, `source`, `lockfile_path`, `elf`, `target_triple`, `chip`, `flash_manifest`, `symbol_audit`
- gives: `sbom`, `summary`

### `gaia.firmware.section-map`

- takes: `store`, `tree`, `elf`, `top_symbols`
- gives: `report`, `summary`

### `gaia.firmware.soak-summary`

- takes: `store`, `capture`, `subdir`, `min_soak_duration_ms`, `max_heartbeat_gap_ms`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.firmware.stack-budget`

- takes: `store`, `elf`, `max_function_stack_bytes`, `warn_function_stack_bytes`, `require_section`, `top_n`, `fail_on_violation`
- gives: `report`, `summary`, `svg`

### `gaia.firmware.symbol-audit`

- takes: `store`, `elf`, `profiles`, `forbidden_prefixes`, `forbidden_exact`, `allowlist`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.firmware.web-bundle`

- takes: `store`, `assets`, `subdir`, `max_total_bytes`, `prefer_gzip`, `spa_fallback`
- gives: `bundle`, `assets_bin`, `manifest`, `index_rs`

### `gaia.firmware.web-partition`

A checked web bundle as a flash partition's contents
(`gaia.web-partition` v1): a 64-byte header (`GAIAWEB1`, the entry count,
the body's length and SHA-256, the SPA fallback's index), then a table of
32-byte entries sorted by route (route, MIME type, data offset and length,
CRC-32C, gzip and immutable flags), the strings, and the files. A firmware
serves from it without being built with it.

- takes: `store`, `bundle`
- gives: `image`

### `gaia.report.bench-compare`

- takes: `store`, `product`, `baseline`, `candidate`, `baseline_label`, `candidate_label`, `board_specs`, `max_p99_regression_pct`, `max_fps_drop_pct`
- gives: `report`, `summary`, `chart`

### `gaia.report.bench-trend`

- takes: `store`, `product`, `labels`, `max_p99_regression_pct`, `max_fps_drop_pct`, `snapshots0…`
- gives: `report`, `summary`

### `gaia.report.cargo-sbom`

- takes: `store`, `tree`, `lockfile`
- gives: `sbom`, `summary`

### `gaia.report.firmware`

- takes: `store`, `elf_report`, `image`, `target_triple`, `chip`, `flash_size`, `flash_mode`, `flash_freq`, `xtal_freq`
- gives: `manifest`

### `gaia.report.firmware-bundle`

- takes: `store`, `product`, `names`, `manifests0…`
- gives: `bundle`, `summary`

### `gaia.report.firmware-release`

- takes: `store`, `bundle`, `summary`, `verify`, `names`, `sbom`, `flash_manifest`, `ota_manifest`, `section_map`, `clip_bundle_manifest`, `elf_repro`, `web_bundle_manifest`, `image_inspect`, `image_inspect_svg`, `bloat_diff`, `bloat_diff_svg`, `symbol_audit`, `firmware_sbom`, `memory_budget`, `memory_budget_svg`, `stack_budget`, `stack_budget_svg`, `elf_strings_audit`, `images0…`
- gives: `release`, `sha256sums`

### `gaia.report.fleet-html`

- takes: `store`, `fleet_matrix`, `policy_report`, `hardware_proof`, `bench_compare`, `bench_compare_svg`, `soak_summary`, `sha256sums`, `target_reports0…`
- gives: `html`

### `gaia.report.fleet-matrix`

- takes: `store`, `release`, `fleet_budget`, `bench_trend`, `target_caps`, `section_maps0…`
- gives: `report`, `summary`

### `gaia.report.hardware-proof`

- takes: `store`, `product`, `flash_manifest`, `bench_report`, `clip_manifest`, `elf_repro`, `anomaly_report`, `soak_summary`, `fail_on_violation`
- gives: `report`, `summary`, `html`

### `gaia.report.mcu-alert-gate`

- takes: `store`, `alerts_json`, `product`, `require_healthy_for_production`, `require_zero_fatal`, `require_zero_critical`, `max_warning_count`, `forbidden_alert_mask`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-arch-audit-gate`

- takes: `store`, `product`, `arch_audit`, `require_optimal`, `required_active_monitors`, `required_score_permille`, `required_bus_mode`, `required_flash_mhz`, `required_hot_iram_text_bytes`, `max_total_ext_spills`, `max_abs_heap_delta_bytes`, `max_imbalance_permille`, `max_xip_stall_p99_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-budget-diff`

- takes: `store`, `baseline`, `candidate`
- gives: `report`, `summary`

### `gaia.report.mcu-calib-gate`

- takes: `store`, `calibration_json`, `max_reproj_err_milli_px`, `max_fov_deg`, `max_focal_ratio_x100`
- gives: `report`, `summary`, `blob`

### `gaia.report.mcu-calib-session-gate`

- takes: `store`, `calib_session_json`, `product`, `required_cells_covered`, `required_shots`, `require_all_scales`, `require_all_tilts`, `max_reprojection_rms_mpx`, `max_reprojection_max_mpx`, `require_converged`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-camera-integrity-gate`

- takes: `store`, `product`, `telemetry`, `max_drop_rate_permille`, `max_crc_err_rate_permille`, `max_sof_skip_count`, `max_dma_underrun_count`, `max_jitter_p99_us`, `require_clean_or_degraded`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-clock-sync-gate`

- takes: `store`, `clock_sync_json`, `product`, `require_locked`, `max_residual_p99_us`, `max_residual_us`, `max_rtt_p99_us`, `max_abs_drift_ppm_q8`, `max_trigger_skew_us`, `max_triggers_missed`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-compute-efficiency-gate`

- takes: `store`, `product`, `compute_efficiency`, `require_optimal`, `required_active_monitors`, `required_score_permille`, `required_bus_mode`, `required_flash_mhz`, `max_xip_stall_us`, `max_core_util_p99_permille`, `max_imbalance_permille`, `max_barrier_wait_p99_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-core-balance-gate`

- takes: `store`, `telemetry`, `product`, `max_imbalance_p99_permille`, `required_parallel_efficiency_permille`, `max_starved_peer_frames`, `max_saturated_frames`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-display-health-gate`

- takes: `store`, `telemetry`, `product`, `max_underrun_count`, `max_vsync_timeout_count`, `max_vsync_wait_p99_us`, `max_redraw_p99_us`, `required_refresh_fps_x10`, `require_smooth_or_tearing_risk`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-display-subsystem-gate`

- takes: `store`, `product`, `display_subsystem`, `require_clean`, `required_active_monitors`, `required_score_permille`, `max_total_underruns`, `max_total_tear_events`, `max_commit_or_wait_p99_us`, `required_spi_overlap_permille`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-dma-contention-gate`

- takes: `store`, `telemetry`, `product`, `max_bus_util_p99_permille`, `max_stall_p99_us`, `max_stall_max_us`, `require_zero_underruns`, `require_zero_timeouts`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-exposure-gate`

- takes: `store`, `telemetry`, `product`, `max_exposure_p99_us`, `max_exposure_max_us`, `max_budget_exceeded_frames`, `max_clipped_frames`, `require_zero_fault_frames`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-fleet-beacons-gate`

- takes: `store`, `telemetry`, `product`, `required_online_nodes`, `required_fleet_health_score_permille`, `max_worst_loop_max_us`, `max_worst_det_max_us`, `require_zero_critical_nodes`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-fleet-executive-gate`

- takes: `store`, `product`, `telemetry`, `required_ready_nodes`, `required_fleet_score_permille`, `max_degraded_nodes`, `require_zero_blocked_nodes`, `max_stale_nodes`, `max_worst_latency_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-fleet-manifest`

- takes: `store`, `product`, `release_version`, `git_rev`, `targets`, `max_frame_us`, `max_det_us`, `fail_on_violation`, `artifacts0…`
- gives: `report`, `summary`

### `gaia.report.mcu-fleet-peers-gate`

- takes: `store`, `fleet_peers_json`, `product`, `required_online_peers`, `max_degraded_peers`, `require_coordinator`, `max_rtt_p99_us`, `max_rtt_max_us`, `max_temp_c_x10`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-frame-budget-gate`

- takes: `store`, `frame_budget_json`, `product`, `max_detect_us`, `max_total_us`, `max_overrun_permille`, `require_healthy_camera`, `require_zero_active_faults`, `max_recovery_attempts`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-frame-pacer-gate`

- takes: `store`, `frame_pacer_json`, `product`, `required_on_time_permille`, `max_severe_slip_frames`, `max_vsync_timeout_count`, `max_underrun_count`, `max_frame_period_max_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-full-fleet-health-gate`

- takes: `store`, `product`, `full_fleet_health`, `required_fleet_full_score_permille`, `required_total_nodes`, `required_union_active_domains`, `max_degraded_nodes`, `require_zero_faulted_nodes`, `max_stale_nodes`, `max_total_fleet_faults`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-full-node-health-gate`

- takes: `store`, `product`, `full_node_health`, `required_full_score_permille`, `required_active_domains`, `required_domain_score_permille`, `max_degraded_count`, `require_zero_faulted_count`, `max_total_faults`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-health-rollup-gate`

- takes: `store`, `telemetry`, `product`, `required_health_score_permille`, `max_degraded_count`, `require_zero_critical`, `required_active_subsystems`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-latency-gate`

- takes: `store`, `product`, `metrics_report`, `max_frame_us`, `p99_frame_us`, `max_det_us`, `max_spike_ratio_x100`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-link-health-gate`

- takes: `store`, `link_health_json`, `product`, `max_rtt_us`, `max_loss_permille`, `require_zero_crc_errors`, `require_burst_ok`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-max-latency-sla-gate`

- takes: `store`, `telemetry`, `product`, `required_compliance_permille`, `max_breach_count`, `max_consecutive_breach_streak`, `require_no_chronic_breach`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-media-receipt-gate`

- takes: `store`, `telemetry`, `product`, `required_media_score_permille`, `required_active_stages`, `max_degraded_count`, `require_zero_critical_count`, `max_worst_total_max_us`, `max_total_crc_errors`, `max_total_underruns`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-memory-headroom-gate`

- takes: `store`, `memory_headroom_json`, `product`, `max_sram_util_permille`, `max_psram_util_permille`, `max_stack_util_permille`, `max_heap_frag_permille`, `require_zero_oom_events`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-node-executive-gate`

- takes: `store`, `product`, `telemetry`, `required_executive_score_permille`, `required_active_domains`, `max_degraded_domains`, `require_zero_blocked_domains`, `max_worst_latency_us`, `max_total_fault_events`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-nvram-health-gate`

- takes: `store`, `nvram_health_json`, `product`, `require_zero_corrupt`, `require_zero_wdt_starves`, `require_zero_thermal_critical`, `require_zero_ota_rollbacks`, `max_camera_fault_events`, `max_link_failover_events`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-ops-health-gate`

- takes: `store`, `product`, `ops_health`, `required_ops_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_critical_count`, `max_throttle_level`, `max_total_brownouts`, `max_total_net_conflicts`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-optics-gate`

- takes: `store`, `optics_json`, `product`, `sharpness_floor_x100`, `max_highlight_clip_permille`, `awb_gain_floor_q8`, `awb_gain_ceiling_q8`, `require_peaked`, `require_awb_settled`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-ota-rollout-gate`

- takes: `store`, `ota_rollout_json`, `product`, `require_confirmed`, `require_zero_rollbacks`, `max_boot_attempts`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-peripherals-health-gate`

- takes: `store`, `product`, `peripherals_health`, `required_peripherals_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_faulted_count`, `max_motion_blur_risk_permille`, `max_total_i2c_errors`, `max_worst_touch_p99_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-power-rails-gate`

- takes: `store`, `power_rails_json`, `product`, `max_poe_utilization_permille`, `require_zero_faulted_rails`, `require_zero_brownouts`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-quad-stability-gate`

- takes: `store`, `product`, `stability_json`, `max_jitter_px`, `max_skew_pct`, `max_pose_flips`, `max_drift_events`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-relay-link-gate`

- takes: `store`, `product`, `telemetry`, `max_crc_err_rate_permille`, `max_drop_rate_permille`, `max_stale_sinks`, `max_tx_p99_us`, `require_healthy_or_lossy`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-reliability-gate`

- takes: `store`, `product`, `reliability`, `required_reliability_score_permille`, `required_active_monitors`, `max_degraded_count`, `require_zero_faulted_count`, `max_wear_permille`, `max_total_rollbacks`, `max_total_unexpected_resets`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-stage-profiler-gate`

- takes: `store`, `stage_profiler_json`, `product`, `max_total_p99_us`, `max_total_max_us`, `max_spike_count`, `max_unaccounted_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-thermal-power-gate`

- takes: `store`, `thermal_power_json`, `product`, `max_temp_c_x10`, `max_power_mw`, `max_throttle_permille`, `require_zero_critical_entries`, `required_soak_duration_ms`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-vision-budget-gate`

- takes: `store`, `telemetry`, `product`, `max_overrun_rate_permille`, `max_loop_utilization_permille`, `max_total_p99_us`, `max_total_max_us`, `require_on_budget_or_tight`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-vision-compliance-gate`

- takes: `store`, `telemetry`, `product`, `required_vision_score_permille`, `required_active_checks`, `max_warn_count`, `require_zero_fail_count`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-vision-pacing-gate`

- takes: `store`, `product`, `vision_pacing`, `require_locked`, `required_active_monitors`, `required_headroom_us`, `max_loop_us`, `max_det_us`, `max_spike_frame_count`, `forbid_back_off`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-watchdog-gate`

- takes: `store`, `watchdog_json`, `product`, `require_zero_starvations`, `require_zero_hung_critical`, `max_critical_utilization_permille`, `required_soak_duration_ms`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.mcu-work-scheduler-gate`

- takes: `store`, `telemetry`, `product`, `max_deadline_overrides`, `max_deferral_p99_frames`, `max_deferral_max_frames`, `max_job_ewma_cost_us`, `fail_on_violation`
- gives: `report`, `summary`

### `gaia.report.release-diff`

- takes: `store`, `baseline`, `current`
- gives: `diff`, `summary`, `deltas`

### `gaia.report.release-html`

- takes: `store`, `release`, `policy_report`, `fleet_budget`, `section_map`, `bench_trend`, `clip_bundle_manifest`, `elf_repro`, `bench_compare_svg`, `hardware_proof`, `soak_summary`, `web_bundle_manifest`, `image_inspect`, `image_inspect_svg`, `bloat_diff`, `bloat_diff_svg`, `symbol_audit`, `partition_table`, `mcu_image_pack`, `flash_image_compose`, `ota_sector_diff`, `mcu_budget_diff`, `mcu_latency_gate`, `ota_apply_verify`, `mcu_calib_gate`, `nvs_pack`, `mcu_fleet_manifest`, `release_merkle_seal`, `mcu_quad_stability_gate`, `boot_health_pack`, `mcu_link_health_gate`, `mcu_optics_gate`, `mcu_clock_sync_gate`, `mcu_frame_budget_gate`, `mcu_ota_rollout_gate`, `mcu_watchdog_gate`, `mcu_thermal_power_gate`, `mcu_nvram_health_gate`, `mcu_alert_gate`, `mcu_calib_session_gate`, `mcu_power_rails_gate`, `mcu_fleet_peers_gate`, `mcu_stage_profiler_gate`, `mcu_frame_pacer_gate`, `mcu_memory_headroom_gate`, `mcu_exposure_gate`, `mcu_max_latency_sla_gate`, `mcu_core_balance_gate`, `mcu_dma_contention_gate`, `mcu_health_rollup_gate`, `mcu_work_scheduler_gate`, `mcu_fleet_beacons_gate`, `mcu_vision_compliance_gate`, `mcu_vision_budget_gate`, `mcu_camera_integrity_gate`, `mcu_relay_link_gate`, `mcu_display_health_gate`, `mcu_media_receipt_gate`, `mcu_node_executive_gate`, `mcu_fleet_executive_gate`, `mcu_ops_health_gate`, `mcu_reliability_gate`, `mcu_peripherals_health_gate`, `mcu_full_node_health_gate`, `mcu_full_fleet_health_gate`, `mcu_vision_pacing_gate`, `mcu_compute_efficiency_gate`, `mcu_display_subsystem_gate`, `mcu_arch_audit_gate`
- gives: `html`

### `gaia.report.sbom-diff`

- takes: `store`, `baseline`, `current`, `fail_on_new_git_deps`, `fail_on_added_crates`
- gives: `diff`, `summary`

### `gaia.size.diff`

- takes: `store`, `baseline`, `current`, `max_flash_regression_bytes`, `max_ram_regression_bytes`, `top_symbols`
- gives: `diff`, `summary`

### `gaia.size.elf`

A firmware ELF's flash and static RAM, by its sections' flags: static RAM
is the writable sections (`data` with file bytes, `bss` without). Where a
linker script marks writable a section that takes no RAM (a placeholder
that reserves addresses, or the stack, which is the RAM left over),
`ram_exclude` names it: comma or space separated section names, a name or
a prefix ending in `*`. Such a section is left out of static RAM and of
the `max_ram_bytes` check, and the report lists it as `ram_excluded`.

- takes: `store`, `tree`, `elf`, `target_triple`, `expected_float_abi`, `forbid_symbols`, `section_caps`, `max_flash_bytes`, `max_ram_bytes`, `ram_exclude`, `top_symbols`
- gives: `report`, `summary`

### `gaia.size.fleet-diff`

- takes: `store`, `baseline`, `current`, `max_total_flash_regression_bytes`, `max_total_ram_regression_bytes`, `max_image_flash_regression_bytes`
- gives: `diff`, `summary`

### `gaia.verify.key`

- takes: `store`, `artifact`, `signature`, `trusted`
- gives: `artifact`
