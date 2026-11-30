# A first image

This page builds a small image from nothing: one component, one board, one
product. It needs no network: the component's source is a directory beside
it, and the build uses only the machine's `python3` (with `pip` and
`setuptools`) and Gaia itself. Every command on this page is run by the
guide's test, `crates/bins/gaia/tests/all/guide.rs`, against the files
shown, so what it prints is what Gaia prints.

The project starts with Gaia's own recipes in `recipes/`, as a copy of
the repository has them: `gaia plan` and `gaia build` read the recipes
next to the product unless `--recipes` says otherwise.

## The component

A component is one piece of software and what goes into the image from
it. This one is a Python package, built into a wheel and installed into a
tree:

```toml file=components/greeting/component.toml
version = 1
name = "greeting"

# Where its files come from. `path` is a directory beside this file; the
# lock records its digest.
[sources.src]
path = "src"

# Wheels the build may install from instead of the network: none here.
[sources.wheels]
path = "wheels"

# How it is built: the python builder, on the source `src`.
[build]
builder = "python"
source = "src"

[build.settings]
platform = ""
interpreter = "/usr/bin/python3"
```

The package itself:

```toml file=components/greeting/src/pyproject.toml
[build-system]
requires = ["setuptools"]
build-backend = "setuptools.build_meta"

[project]
name = "greeting"
version = "0.1.0"
```

```python file=components/greeting/src/greeting/__init__.py
GREETING = "Hello from Gaia."
```

```text file=components/greeting/wheels/.keep
```

## The board

A board says what the image runs on. This one is a plain x86_64 Linux
machine, with no disk layout: the image here is an archive, not a disk.

```toml file=boards/pc/board.toml
version = 1
name = "pc"

[target]
arch = "x86_64"
os = "linux"
```

## The product

A product names its components and its images. Each image has a board,
the components that go on it, and a recipe that lays it out. `firmware` is
one of Gaia's recipes: the built tree as a sorted tar archive, compressed
with zstd.

```toml file=product.toml
version = 1
name = "hello"

[components]
greeting = "components/greeting/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["greeting"]
recipe = "firmware"
```

This image has no `os`: what reaches the recipe is the component's build
output alone. An image with an OS takes the OS's root filesystem with the
components' files installed into it.

## Check the files

`gaia validate` reads each file and checks it against its kind, without
planning anything:

```console
$ gaia validate product.toml components/greeting/component.toml boards/pc/board.toml
ok  product  product.toml
ok  component  components/greeting/component.toml
ok  board  boards/pc/board.toml
```

## Lock the sources

Every source a build reads is pinned in `gaia.lock`, beside the product.
`gaia lock` writes it; here it records each directory's digest:

```console
$ gaia lock product.toml
+ greeting.src  tree  sha256:…
+ greeting.wheels  tree  sha256:…
wrote ./gaia.lock
$ gaia lock product.toml --check
./gaia.lock matches the descriptions
```

Commit the lock with the product. See [lock.md](lock.md).

## Plan

`gaia plan` shows what a build would do, without doing it: the tools it
found, every step and how the steps connect, and the outputs. The python
builder needs a `python` tool; `--tool` names it.

```console
$ gaia plan product.toml --tool python=/usr/bin/python3
product product.toml
…
tool    python = /usr/bin/python3
…
graph: 5 nodes, 5 edges
  greeting.build  gaia.build.python  components/greeting/component.toml
  greeting.src  gaia.source.path  components/greeting/component.toml
  greeting.wheels  gaia.source.path  components/greeting/component.toml
  files::compress  gaia.compress.zstd  recipes/firmware.toml
  files::tar  gaia.compress.tar  recipes/firmware.toml
…
edges:
  greeting.src.tree -> greeting.build.source
  greeting.wheels.tree -> greeting.build.wheels
  files::tar.archive -> files::compress.artifact
  greeting.build.tree -> files::tar.tree
  files::compress.compressed -> host.files.firmware
…
outputs:
  files.firmware  gaia:artifact
```

Each step is a node: `gaia.source.path` stores a directory, the python
builder builds the package, and the recipe's two stages (`files::tar`,
`files::compress`) make the archive, as `recipes/firmware.toml` lays them
out.

## Build

`gaia build` runs the plan. Each step's result is kept in the store, by a
key made of everything it reads; a step whose key is already there is not
run again.

```console
$ gaia build product.toml --tool python=/usr/bin/python3
…
[3/5] made … gaia.build.python
…
files.firmware  /…/store/objects/file/…
…
done in …
```

A second build finds every step in the store:

```console
$ gaia build product.toml --tool python=/usr/bin/python3
[1/5] hit … gaia.source.path
[2/5] hit … gaia.source.path
[3/5] hit … gaia.build.python
[4/5] hit … gaia.compress.tar
[5/5] hit … gaia.compress.zstd
files.firmware  /…/store/objects/file/…
```

## Find the output

`gaia show` names an image's output, `<image>.<output>`, and says where it
is, how big it is and what made it:

```console
$ gaia show files.firmware
files.firmware  gaia:artifact
object  file:sha256:…
path  /…/store/objects/file/…
…
from:
  greeting.build  gaia.build.python  components/greeting/component.toml
```

## Change something

Change the package and build again: the steps that read it run, and the
rest are found in the store.

```python file=components/greeting/src/greeting/__init__.py
GREETING = "Hello again."
```

A path source is read as it is when the build runs, so the build takes the
change without a lock step. Only the steps downstream of `greeting.src`
are made again; `greeting.wheels` is unchanged and found in the store:

```console
$ gaia build product.toml --tool python=/usr/bin/python3
…
[…] made … gaia.source.path
…
[3/5] made … gaia.build.python
…
```

The lock still holds the directory's old digest, and `gaia lock --check`
says so:

```console fails
$ gaia lock product.toml --check
gaia: the lock does not match the descriptions; run `gaia lock`
  changed since locked: greeting.src (sha256:… -> sha256:…)
```

`gaia lock` records the new one, and says what changed:

```console
$ gaia lock product.toml
~ greeting.src  sha256:… -> sha256:…
wrote ./gaia.lock
$ gaia lock product.toml --check
./gaia.lock matches the descriptions
```

See [lock.md](lock.md).
