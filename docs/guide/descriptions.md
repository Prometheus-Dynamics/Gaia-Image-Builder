# Descriptions

Gaia reads four kinds of description, each a TOML file:

| Kind | Says |
|---|---|
| product | which components go on which boards, the OS each image is built on, and the recipe that lays out each image |
| component | one piece of software: its sources, how it is built and what it puts in the image |
| board | what the hardware is and what it needs to boot |
| family | what several boards share; a board takes it with `extends` |

Every file starts with `version = 1`. A path in a file is relative to
that file, and a value is what is written: there is no interpolation.
A key a kind does not have is an error at its line, naming the keys
there are (or the one meant, when one is close), so a typo never goes
unread.

`gaia validate` tells a file's kind from its keys: `images` makes a
product; `stages` a recipe ([recipes.md](recipes.md)); a board's keys
(`target`, `kernel`, `disk`, ...) make a board, or a family when it has
no `name`; anything else is a component. `--kind` names it instead.

This page writes each kind, beside the files of
[A first image](first-image.md).

<!-- guide: files of first-image.md -->

## Product

```toml file=product.toml
version = 1
name = "hello"
description = "A greeting, as a compressed archive."

[components]
greeting = "components/greeting/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["greeting"]
recipe = "firmware"

[images.settings]
level = 9
```

| Key | Is |
|---|---|
| `name`, `description` | the product's name, and a line on what it is |
| `sources` | sources the product names itself, such as an image's OS tree |
| `components` | the component files it uses, by the names its images use |
| `images` | its images, each a table (below) |
| `extends` | a product it adds to ([../extends.md](../extends.md)) |

Each `[[images]]` table:

| Key | Is |
|---|---|
| `name` | names the image's outputs, `<image>.<output>` |
| `board` | the board file |
| `components` | names from `[components]` that go in the image |
| `data`, `initramfs` | components that fill the data partition, or the initramfs, instead ([../data-partition.md](../data-partition.md)) |
| `os` | the OS it is built on: `provider`, `source` and `fragments` ([../os-config.md](../os-config.md)) |
| `recipe` | the recipe that lays it out ([recipes.md](recipes.md)) |
| `settings` | values for the recipe's parameters |
| `budget` | size caps (`"64M"` for total alone, or `{ total, partitions, components }`); a build over any cap fails |
| `keep_setid` | paths in the root that keep their setuid and setgid bits |
| `removed_accounts` | the OS's users and groups the image takes out, each with the reason |
| `keep_runtime_libs`, `prune_libs` | libraries kept although nothing links them, or removed when nothing does |
| `base_libs` | the libraries the root promises to what is installed onto the image: `{ level, libs, reason, released }` (below) |
| `assembled` | files made of several owners' parts, in order ([../assembled-files.md](../assembled-files.md)) |
| `extra_boot_files` | extra files placed on the generated boot partition (`{ from, to }`, merging over `[boot].extra_files`) |

An image without `os` holds its components' build output alone; with
one, the components are installed into the OS's root.

```console
$ gaia validate product.toml
ok  product  product.toml
```

A key an image does not have:

```toml file=typo/product.toml
version = 1
name = "hello"

[components]
greeting = "../components/greeting/component.toml"

[[images]]
name = "files"
board = "../boards/pc/board.toml"
components = ["greeting"]
recipe = "firmware"
size = "64M"
```

```console fails
$ gaia validate typo/product.toml
gaia: typo/product.toml:12: images[0].size: unknown key; the keys here are name, board, components, data, initramfs, os, recipe, budget, keep_setid, removed_accounts, keep_runtime_libs, base_libs, prune_libs, assembled, extra_boot_files, settings
```

## Component

A component that installs one file of its own into the image, with no
build:

```toml file=components/motd/component.toml
version = 1
name = "motd"
description = "The login message."

[[install]]
from = { file = "motd" }
to = "/etc/motd"
mode = "0644"
```

```text file=components/motd/motd
Built by Gaia.
```

| Key | Is |
|---|---|
| `name`, `description` | the component's name, and a line on what it is |
| `sources` | its sources, by name (below); the lock pins each as `<component>.<source>` |
| `build` | how it is built: `builder`, `source`, `settings`, `env`, `outputs` |
| `prefetch` | the one step that may reach the network, its output locked by digest ([../make-builds.md](../make-builds.md)) |
| `install` | files and directories put into the image (below) |
| `fragments` | its parts of a file several owners share ([../assembled-files.md](../assembled-files.md)) |
| `services` | services enabled in the image |
| `users`, `groups` | accounts it needs in the image |
| `package` | what it says about itself as a `.deb` or `.ipk` |
| `requires` | what it needs of the image it is in, such as kernel options |
| `generate` | files a tool of its own writes from the board's description |

A source is one of:

| Keys | Is |
|---|---|
| `path` | a directory beside the file |
| `git`, `ref` | a git repository at a branch, tag or commit; `subdir` takes one directory of it ([../git-sources.md](../git-sources.md)) |
| `download` | a file at a URL |
| `image`, `platform` | a container image, by reference ([../dockerfile-images.md](../dockerfile-images.md)) |
| `rust`, `targets` | an official Rust release, with the standard library of each target |
| `rust`, `files` | a Rust toolchain that is not an official release, by its release files (below) |

`gaia lock` resolves each to what it is now (a digest, a commit) and
pins it ([lock.md](lock.md)).

A vendor's Rust (Espressif's, for its Xtensa chips, which the official
releases have no compiler for) is a `toolchain` source that names its
release files, each a tar archive in the Rust installer's form:

```toml
[sources.toolchain]
rust = "1.97.0.0"
files = [
  "https://github.com/esp-rs/rust-build/releases/download/v1.97.0.0/rust-1.97.0.0-{host}.tar.xz",
  "https://github.com/esp-rs/rust-build/releases/download/v1.97.0.0/rust-src-1.97.0.0.tar.xz",
]
```

`{host}` is the build machine's triple. The files are the whole
toolchain, laid into one sysroot, and the lock pins each as
`<component>.toolchain.file0`, `file1`, in their order. `targets` is not
written: a target none of the files has a standard library for is built
with the build's `build_std = "core,alloc"`, which needs the file with the
library's source (`rust-src`). A linker the toolchain does not bring is a
`[sources.tools]` download, on the build's `PATH`, with the build's
`linker = "none"` to leave the target's own linker name.

A build's `env` (a make or Rust build's, and a Rust build's
`settings.env`) may take its values from the images the component is built
for. `@setting:<name>@` in a value is that image's setting `<name>`: what
the product sets, or `--setting` gives, else the recipe's default. A
firmware compiled with its release version reads it from the same setting
its OTA manifest records:

```toml
[build]
builder = "rust"
source = "src"
env = { HELIOS_VERSION = "@setting:firmware_version@" }
```

The value is in the build step's `env` input, so in its key: a new version
is a new build. A component is built once per board, so the images that
build it for a board give one value; two that differ are refused, naming
both. An image whose recipe has no such parameter does not take part, and
a token no image gives a value is refused at its key (`build.env.<KEY>`).
`@source-rev:<source>@` is a git source's locked commit
([../git-sources.md](../git-sources.md)).

A `[package]`'s `version` takes the same token, from the image that makes
the package, so a package's version moves with the build that made it
and an installer sees a new build as new:

```toml
[package]
version = "@setting:version@"
```

The image's recipe must have the parameter and the image (or the
recipe's default) must give it; else the plan is refused. A recipe whose
stages take no such value declares it with `sets = []`
([recipes.md](recipes.md)). Each of `depends` takes it too, so a package
can name the range of an interface it was built for
(`"board-api (>= @setting:board_api@)"`).

`members` names files beside the component file that a package format
leading with its own manifest carries ahead of the tree, in order, each
by its file name. A path alone is text: its `@setting:<name>@` tokens are
expanded, and the package's step keys on the result. A table is a file
carried byte for byte; with `icon = true` it is checked as an icon, a
static, self-contained `.svg` (nothing that runs, loads from elsewhere or
embeds other content; `#id` references are fine) or a `.png` of at most
`max_side` pixels a side (256) with nothing after its end, either at most
`max_bytes` (65536). An
icon that breaks the rule is refused when the image is planned, at its
key, saying why. The signed archive (`recipes/signed-archive.toml`) takes
members; the `.ipk` and `.deb` refuse them:

```toml
[package]
version = "@setting:version@"
architecture = "aarch64"
maintainer = "Example <dev@example.invalid>"
members = ["addon.toml", "page.toml", { file = "icon.svg", icon = true }]
```

An image's `base_libs` is what its root promises to what is installed
onto the image later, such as add-ons that link the root's C++ runtime:

```toml
[images.base_libs]
level = 1
libs = ["libc", "libm", "libstdc++", "libatomic"]
reason = "add-ons link these from the root"
```

A name is a library's (`lib` and its stem) or the dynamic loader's
(`ld-` and its stem, `ld-linux-aarch64`). A promised toolchain runtime
library is kept as if in
`keep_runtime_libs`, and the build fails when the root lacks a promised
library. The lock records the promise (kind `promise`, named
`base-libs.<image>`). Until a release the list changes freely. When one
is cut, `released = <level>` names the level it shipped, and from then a
library may leave only with a new `level`: `gaia validate`,
`gaia lock --check` and `gaia lock` refuse a smaller list at a released
level, by name, and a `released` lower than the lock's, or none. A product that makes an add-on
(`signed-archive`) extends none: it names its own board and components.

An `[[install]]` entry's `from` is a path in the build's output, or
`{ file = ... }` beside the component file, or `{ source = ..., path = ... }`
in a source, or `{ input = ... }`, a file the command line gives with
`--input NAME=PATH`. `to` is an absolute path in the image; `mode`,
`owner` and `group` are optional.

`from` may be a directory. It is then placed whole at `to`, with
everything in it, so a build whose file names change (a web UI's
`assets/app-3f9a1c.js`) is installed without naming them:

```toml
[[install]]
from = "dist-web"
to = "/usr/share/ui"
```

`owner` and `group` are then those of every path in the directory, and
`mode` is the directory's own: what is in it keeps the mode it has.
Another entry may put a file into that directory; a path the directory
already holds is an error.

```console
$ gaia validate components/motd/component.toml
ok  component  components/motd/component.toml
```

```toml file=typo/motd.toml
version = 1
name = "motd"

[[install]]
from = { file = "motd" }
dest = "/etc/motd"
```

```console fails
$ gaia validate typo/motd.toml
gaia: typo/motd.toml:6: install[0].dest: unknown key; the keys here are from, to, mode, owner, group
```

## Board and family

A family holds what its boards share, and has no `name`; a board takes
it with `extends`, and may set any key again:

```toml file=boards/x86/family.toml
version = 1

[target]
arch = "x86_64"
os = "linux"
```

```toml file=boards/x86/mini/board.toml
version = 1
extends = "../family.toml"
name = "x86-mini"
description = "A small x86_64 machine."
```

| Key | Is |
|---|---|
| `name`, `description` | the board's name, and a line on what it is |
| `extends` | the family file it takes |
| `target` | `arch`, `cpu` and `os`: what the code is built for |
| `sources` | the kernel's and bootloader's trees, by name |
| `kernel` | how the kernel is configured: its source, defconfig and fragments |
| `bootloader` | the bootloader, and where it is written; `overlay` lays files of a second source over its source ([../bootloader-overlay.md](../bootloader-overlay.md)) |
| `firmware` | files installed as the board needs them, such as radio firmware |
| `partitions` | partitions the board needs whatever the layout, such as the bootloader's raw area |
| `disk` | the disk image's partition table, for a board written as one disk |
| `flash` | the flash part, for a board that boots from raw flash |
| `boot` | how the board's own firmware starts a system |
| `descriptions` | files that describe the board to other programs, by name |

```console
$ gaia validate boards/x86/family.toml boards/x86/mini/board.toml
ok  family  boards/x86/family.toml
ok  board  boards/x86/mini/board.toml
```

```toml file=typo/board.toml
version = 1
name = "typo"

[target]
arch = "x86_64"
os = "linux"
cpu_count = 4
```

```console fails
$ gaia validate typo/board.toml
gaia: typo/board.toml:7: target.cpu_count: unknown key; the keys here are arch, cpu, os, triple
```
