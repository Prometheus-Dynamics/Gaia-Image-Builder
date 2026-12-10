# Recipes

A recipe lays out an image: the steps that turn what the image is made of
(its components' build, its OS's root and boot files) into its outputs, an
archive, a filesystem or a disk. A product's image names its recipe by
name; Gaia's code holds none, and reads them from the recipes directory
(`recipes/` beside the product, or `--recipes DIR`).

This page writes a recipe of its own for the project
[A first image](first-image.md) builds.

<!-- guide: files of first-image.md -->

## A recipe file

`recipes/gzipped.toml` makes the build tree into a gzip-compressed tar:

```toml file=recipes/gzipped.toml
version = 1
name = "gzipped"
description = "The built tree as a sorted tar, gzip-compressed."

# Each stage is a step: its name in this recipe, and the node it runs.
[stages]
tar = "gaia.compress.tar"
gzip = "gaia.compress.gzip"

# An edge from one stage's output to another's input, as `stage.port`.
[[connects]]
from = "tar.archive"
to = "gzip.artifact"

# What the recipe takes, and the stage inputs each feeds.
[inputs]
build = ["tar.tree"]

# What the recipe gives: the image's outputs, by name.
[outputs]
archive = "gzip.compressed"

# A value a product may set, and the stage inputs it sets.
[parameters.level]
type = "int"
default = 6
description = "gzip level, 1 to 9."
sets = ["gzip.level"]
```

| Key | Is |
|---|---|
| `version` | the format's version, 1 |
| `name` | what a product's `recipe` names it by |
| `description` | one line on what it makes |
| `stages` | stage name = node id ([nodes.md](nodes.md) lists them all) |
| `connects` | edges, `from = "stage.output"`, `to = "stage.input"` |
| `inputs` | the recipe's inputs, each a list of stage inputs it feeds |
| `outputs` | the image's outputs, each one stage's output |
| `parameters` | values a product sets: `type`, `default`, `description`, `sets` |
| `consts` | fixed values on stage inputs, `"stage.input" = value` |

A parameter's `type` is `bool`, `int`, `float`, `string`, `strings` (a
list of strings) or `file`. One with no `default` must be given by the
product.

A `file` parameter is a file the image names, fed to the stage inputs it
sets as an artifact: a partition table or a bootloader that lives in a
source rather than in a build's output. The image gives it as
`{ source = "<source>", path = "<path>" }`, a file in one of the product's
sources or in a source of a component of the image (`<component>.<source>`),
or as `{ file = "<path>" }`, beside the product:

```toml
[images.settings]
partition_table_file = { source = "esp32-c5-lcd-147.src", path = "partitions-ab.csv" }
```

The step it feeds keys on the file's content, so a changed file is a new
build. A path is relative and stays inside its source; `gaia validate`
refuses one that leaves it, a source the image does not have, and a file
that a directory on this machine does not hold. A `file` parameter has no
default: left unset, the inputs it sets stay unconnected, which they must
allow.
One written with `sets = []` sets no stage: it is a value the
descriptions read with `@setting:<name>@`, such as a package's version
([descriptions.md](descriptions.md)).

A `connects` entry whose `from` is a list feeds a fan-in input in order:
`to = "merge.layers"` takes them on `layers0`, `layers1` and so on.

## What a recipe takes

Gaia fills a recipe's inputs by their names:

| Input | Is |
|---|---|
| `build` | with an `os`, the root filesystem with every component installed; without, the image's one built component |
| `installed` | without an `os`, every component's `[[install]]` entries placed into one tree (a component with none gives its build output): what a package of several components carries |
| `system` | the root without `/boot` (the same tree without an `os`) |
| `kernel`, `device-trees`, `bootloader`, `kernel-build`, `os` | the OS's boot files and its kernel build; only for an image with an `os` |
| `data` | the image's `data` components |
| `initramfs` | the image's `initramfs` components |
| `generated` | what the image's one component with a `[generate]` made |

An input the recipe takes that the image has nothing for is refused by
`gaia plan`, naming it; so is something the image names that the recipe
takes nowhere.

## Use it

The product names the recipe, and sets its parameter in the image's
`settings`:

```toml file=product.toml
version = 1
name = "hello"

[components]
greeting = "components/greeting/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["greeting"]
recipe = "gzipped"

[images.settings]
level = 9
```

`gaia plan` shows its stages, as `<image>::<stage>`, and its output:

```console
$ gaia lock product.toml
…
$ gaia plan product.toml --tool python=/usr/bin/python3
…
  files::gzip  gaia.compress.gzip  recipes/gzipped.toml
  files::tar  gaia.compress.tar  recipes/gzipped.toml
…
  files::tar.archive -> files::gzip.artifact
…
outputs:
  files.archive  gaia:artifact
```

```console
$ gaia build product.toml --tool python=/usr/bin/python3
…
[5/5] made … gaia.compress.gzip
files.archive  /…/store/objects/file/…
…
```

`gaia validate` reads a recipe on its own (a file with `stages` is one;
`--kind recipe` says so), checking its keys and that every port it names
is a stage's:

```console
$ gaia validate recipes/gzipped.toml
ok  recipe  recipes/gzipped.toml
```

Which node each stage is, and whether it has the ports named, is checked
when a product that uses the recipe is planned, as below.

## Mistakes it refuses

A key a recipe does not have, with the one meant (written outside
`recipes/`: planning reads every recipe there, so one that does not read
stops every plan):

```toml file=typo/recipe.toml
version = 1
name = "typo"

[stages]
tar = "gaia.compress.tar"

[input]
build = ["tar.tree"]
```

```console fails
$ gaia validate typo/recipe.toml
gaia: typo/recipe.toml:7: recipe typo: input: unknown key; did you mean `inputs`?
```

A setting the recipe has no parameter for, or one of the wrong type:

```toml file=bad-setting.toml
version = 1
name = "hello"

[components]
greeting = "components/greeting/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["greeting"]
recipe = "gzipped"

[images.settings]
level = "high"
```

```console fails
$ gaia plan bad-setting.toml --tool python=/usr/bin/python3
gaia: bad-setting.toml: parameters.level: recipe gzipped: wants an int, got the string "high"
```

An edge to an input the node does not have, here a misspelt one, leaves
the input it meant with nothing to give it, and `gaia plan` names that
input (an edge to a wrong name with every input given is refused as
well, naming the name):

```toml file=recipes/miswired.toml
version = 1
name = "miswired"

[stages]
tar = "gaia.compress.tar"
gzip = "gaia.compress.gzip"

[[connects]]
from = "tar.archive"
to = "gzip.artifcat"

[inputs]
build = ["tar.tree"]

[outputs]
archive = "gzip.compressed"
```

```toml file=miswired.toml
version = 1
name = "hello"

[components]
greeting = "components/greeting/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["greeting"]
recipe = "miswired"
```

```console fails
$ gaia plan miswired.toml --tool python=/usr/bin/python3
gaia: recipes/miswired.toml: step files::gzip (gaia.compress.gzip) needs its input `artifact`, and nothing gives it: a setting, a source or a tool of that name
```
