# An app product on a board product

A board product describes a whole image for one board: its components,
images, settings and OS fragments. An app image is that image plus an app.
The app product names the board product with `extends` and writes only
what it adds. It does not copy the board product's tables, so it cannot
drift from them.

## The layout

The board product's repository is a git submodule of the app's:

```
app/
  product.toml          extends the board product
  gaia.lock             the app's lock, the base recorded in it
  components/app/component.toml
  atlas/                the submodule
    products/board-base/product.toml
    boards/...  components/...
```

## The app's product file

```toml
version = 1
extends = "atlas/products/board-base/product.toml"
name = "app"                       # replaces the base's name

[components]
app = "components/app/component.toml"

[[images]]
name = "system"                    # an image of the base: this adds to it
components = ["app"]
os = { fragments = ["os/app.fragment"] }

[images.settings]
id = "app"                         # replaces the base's id
sign_key_env = "APP_SIGN_KEY"

[[images]]
name = "app-data"                  # no image of the base: a new image
board = "atlas/boards/x/board.toml"
data = ["app"]
recipe = "data-ext4"
```

Each path is relative to the file it is written in. `extends` is relative
to the app's file, and every path in the board product stays relative to
the board product's own file. The base may extend a product in turn.

## What the app may write

- `name` and `description` replace the base's.
- `[sources]` and `[components]` add names. A name the base already has
  is an error that names both files. Rename one of them.
- An `[[images]]` entry with the name of a base image adds to that image:
  - `components`, `data`, `initramfs` and the other lists are appended
    after the base's lists;
  - `os.fragments` and `os.externals` are applied after the base's;
  - `budget` merges with the base's: `total` replaces when given, and
    `partitions` and `components` keys merge and override one by one;
  - each `[images.settings]` key replaces the base's key, and the other
    keys stay.
  - `board`, `recipe`, `os.provider` and `os.source` belong to the base.
    Writing any of them here is an error.
- An entry with any other name is a new image, written in full: `board`,
  `recipe`, and `os.provider` and `os.source` when it has an OS. A
  misspelt image name therefore fails as a new image without a board.

Gaia then checks the merged product as one product: every component an
image names must exist, image names must be unique, and so on. An error in
a line the app wrote names the app's file and its key.

## The lock

`gaia lock` and `gaia validate` follow the chain. The lock records each
base as `extends.<the base's name>`:

```toml
[source."extends.board-base"]
kind = "product"
path = "atlas/products/board-base/product.toml"
digest = "sha256:…"
```

The digest covers the base's description files: its product file, the
product files it extends, and each component, board, family and OS
fragment file it names. Each file is hashed together with its path
relative to the base's product file. The digest therefore changes when
the submodule moves to a commit that changes any of them, and
`gaia lock --check` fails until the app runs `gaia lock` again. The diff
of `gaia.lock` shows the change. A component's own sources (git, download,
image) keep their own lock entries, as before. Each `gaia build` also records
every extended base's description digest and git `HEAD` (and dirty flag) in
the run provenance shown by `gaia show`.

## Errors

Each error names the app's file and the key. A missing base (an
uninitialised submodule, say), a cycle, and a component in both files:

```
product.toml: extends: `atlas/products/board-base/product.toml` is not a file (…): the product this one extends is missing
product.toml: extends: the products extend each other in a cycle: …/a/product.toml extends …/b/product.toml extends …/a/product.toml
product.toml: components.c: `c` is in the components of …/atlas/products/board-base/product.toml too, which this product extends; give one of them another name
```
