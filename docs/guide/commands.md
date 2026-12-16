# The command

`gaia` is one program with a command for each job. This page runs each
one on the project [A first image](first-image.md) builds: the same
component, board and product, with Gaia's recipes beside them.

<!-- guide: files of first-image.md -->

`gaia --help` lists them all, with every flag; this page shows what each
does and what it prints.

| Command | Does |
|---|---|
| `gaia validate` | reads description and recipe files and checks them, planning nothing |
| `gaia lock` | pins every source a product names in `gaia.lock` ([lock.md](lock.md)) |
| `gaia plan` | shows what a build would do, running nothing |
| `gaia build` | runs the plan, keeping each step's result in the store |
| `gaia show` | says where an output is and what made it |
| `gaia sizes` | the sizes of a build's outputs |
| `gaia clean` | removes from the store what recent builds did not use |
| `gaia store verify` | checks every object in the store against its digest |

An error names the file, and the line and key where it has them.

## gaia validate

`gaia validate` reads each file and checks it against its kind, which it
tells from the file's keys (`--kind` names it instead):

```console
$ gaia validate product.toml boards/pc/board.toml
ok  product  product.toml
ok  board  boards/pc/board.toml
```

A key a description does not have is an error at its line, with the key
it is likely to be:

```toml file=boards/typo/board.toml
version = 1
name = "typo"

[target]
arhc = "x86_64"
os = "linux"
```

```console fails
$ gaia validate boards/typo/board.toml
gaia: boards/typo/board.toml:5: target.arhc: unknown key; did you mean `target.arch`?
```

## gaia plan and gaia build

Both take the product, read its lock and its recipes, and find the tools
the steps need. `gaia plan` prints the plan; `gaia build` runs it.

```console
$ gaia lock product.toml
…
$ gaia build product.toml --tool python=/usr/bin/python3
…
[5/5] made … gaia.compress.zstd
files.firmware  /…/store/objects/file/…
…
```

The flags both take:

- `--tool NAME=PATH` gives a step a program by its input name. A known
  tool is otherwise looked up on `PATH`.
- `--store DIR` is the content store, where every step's result is kept
  (by default `$GAIA_STORE`, else `~/.cache/gaia/store`).
- `--recipes DIR` is where the recipes are (by default `recipes/` beside
  the product).
- `--setting IMAGE.NAME=VALUE` sets a parameter of an image's recipe
  that the product leaves unset.
- `--input NAME=PATH` gives a component a file it installs as
  `{ input = NAME }`, such as a developer's key, which is never
  committed.

A setting is a recipe parameter. The `firmware` recipe has `level`, the
zstd level; a build with another level makes the last step again, and
finds the rest in the store:

```console
$ gaia build product.toml --tool python=/usr/bin/python3 --setting files.level=3
[1/5] hit … gaia.source.path
[2/5] hit … gaia.source.path
[3/5] hit … gaia.build.python
[4/5] hit … gaia.compress.tar
[5/5] made … gaia.compress.zstd
…
```

A parameter the recipe does not have, or an image the product does not
have, is refused before anything runs, with the names there are:

```console fails
$ gaia plan product.toml --tool python=/usr/bin/python3 --setting files.speed=3
gaia: --setting files.speed=3: recipe firmware declares no parameter `speed`; its parameters are level, threads
```

```console fails
$ gaia plan product.toml --tool python=/usr/bin/python3 --setting kiosk.level=3
gaia: --setting kiosk.level=3: product.toml has no image `kiosk`; its images are files
```

`gaia build` also takes:

- `--jobs N`, the build's whole job budget (by default `GAIA_JOBS`, else
  the processors this process may run on). At most N steps run at once,
  and the compilers those steps start share one pool of N jobs: each
  cargo, each Buildroot or kernel-module make and what they start takes
  its jobs from the pool, so five components built at once run N
  compilers between them, not N each. A make in a `make` or `command`
  build runs its one job, as it always has; a cargo it starts takes the
  pool. A Go build is told the jobs free when it starts.
- `--until STEP`, which builds what a step needs and that step, and
  stops: `files::tar` here is the recipe's `tar` stage of the image
  `files`.

```console
$ gaia build product.toml --tool python=/usr/bin/python3 --until files::tar
…
critical path: gaia.source.path … -> gaia.build.python … -> gaia.compress.tar …
…
```

Each build ends with the slowest steps, the critical path and where its
record is: a JSON file in the `runs/` directory beside the store, which
`gaia show` and `gaia sizes` read. They read the latest build, and a
build that stopped early has none of the outputs, so build the product
whole again before them:

```console
$ gaia build product.toml --tool python=/usr/bin/python3
…
files.firmware  /…/store/objects/file/…
…
```

## gaia show

`gaia show <image>.<output>` reads the latest build's record, and says
where the output is, its size, the step that made it and every step it
was made from. It says where the build came from too, as its record
keeps it: the gaia that ran, the command line, the revision of the git
repository holding the product (and `dirty` when a tracked file differed
from it), the lock and each `--input` by digest, the `--setting`,
`--git-local`, `--recipes` and `--tool` flags, and the environment
variables the graph reads (a signing key's file) by name and whether
they were set, never their values:

```console
$ gaia show files.firmware
files.firmware  gaia:artifact
object  file:sha256:…
path  /…/store/objects/file/…
build  /…/runs/….json (…/product.toml)
gaia  gaia … (…)
command  … build product.toml …
product repo …
lock  /…/gaia.lock sha256:…
tool  python=/usr/bin/python3
size  … bytes
step  gaia.compress.zstd …
from:
  greeting.build  gaia.build.python  components/greeting/component.toml
…
```

## gaia sizes

`gaia sizes` gives the sizes of the latest build's outputs, or of the
build whose record it is given; `--json` prints the same as JSON.

```console
$ gaia sizes
run  /…/runs/….json
product  /…/product.toml (done)
output files.firmware  …
```

With `--image`, it reads the partitions of a disk image file instead, and
with `--rootfs`, the directories of an EROFS root.

## gaia clean

The store keeps every step's result. `gaia clean` removes what the newest
builds (`--keep N`, by default 3) did not use, and `--dry-run` says what
it would remove, removing nothing:

```console
$ gaia clean --dry-run --keep 1
kept 1 builds: … entries, … objects
would remove … entries, … objects, …
$ gaia clean --keep 1
kept 1 builds: … entries, … objects
removed … entries, … objects, …
```

The work directories of a build's steps are not kept for this: each build
removes its own when it ends, with those of builds that were killed.

## gaia store verify

`gaia store verify` reads every object in the store and checks it against
its digest. An object that does not match (a disk error, a file changed
by hand) is named, and the command exits with status 2; `--fix` removes
each one, so the next build makes it again.

```console
$ gaia store verify
checked … objects: … verified, 0 do not match
```
