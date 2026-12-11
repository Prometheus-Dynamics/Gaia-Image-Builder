# The lock

A product's descriptions say where each source comes from: a directory, a
git repository and a reference, a URL. The lock, `gaia.lock` beside the
product, says exactly what that was: for each source, the commit, the
digest or the tree digest that a build reads. `gaia build` and `gaia plan`
read the lock and never resolve a source themselves, so two builds of the
same descriptions and the same lock read the same sources.

Commit the lock with the product, and change it only with `gaia lock`.

## What a source is locked to

Each source is locked by its name: `<component>.<source>` for a
component's `[sources]`, `<product>.<source>` for the product's own.

| Source | Written as | Locked to |
|---|---|---|
| a directory | `path = "src"` | its tree digest |
| a git repository | `git = URL`, `ref = REF` | the commit `REF` names |
| a download | `download = URL` | the file's digest |
| a container image | `image = REFERENCE` | its manifest digest |
| a Dockerfile | `image = { dockerfile = ... }` | the digest of its build inputs |
| a Rust release | `rust = VERSION`, `targets = [...]` | each release file's digest |
| an image's `base_libs` | `[images.base_libs]` | its level, libraries and the level last released (`base-libs.<image>`) |

A `ref` that is a full commit, and an image named by its digest, can only lock
to what they name. An entry that has another, after a wrong merge or an edit by
hand, is refused by `gaia build` and `gaia lock --check`, and `gaia lock` sets it
right.

A component with a source of each common kind:

```toml file=components/server/component.toml
version = 1
name = "server"

[sources.src]
git = "https://example.org/server.git"
ref = "v1.2.0"

[sources.data]
download = "https://example.org/data-1.0.tar.gz"

[sources.config]
path = "config"
```

```console
$ gaia validate components/server/component.toml
ok  component  components/server/component.toml
```

Locking that one reaches the network, so this page locks only a
directory. The rest of the page uses one product of one component:

```toml file=components/site/component.toml
version = 1
name = "site"

[sources.html]
path = "html"
```

```html file=components/site/html/index.html
<p>Hello.</p>
```

```toml file=boards/pc/board.toml
version = 1
name = "pc"

[target]
arch = "x86_64"
os = "linux"
```

```toml file=product.toml
version = 1
name = "site"

[components]
site = "components/site/component.toml"

[[images]]
name = "files"
board = "boards/pc/board.toml"
components = ["site"]
recipe = "firmware"
```

## Write it

`gaia lock` resolves every source the product names and writes the lock.
Each line says what changed: `+` a source added, `~` one locked to
something new, `-` one the descriptions no longer name.

```console
$ gaia lock product.toml
+ site.html  tree  sha256:…
wrote ./gaia.lock
$ gaia lock product.toml
./gaia.lock is up to date
```

The lock is a TOML file, one table per source:

```toml expect=gaia.lock
# Written by `gaia lock`. Do not edit.
version = 1

[source."site.html"]
kind = "tree"
path = "components/site/html"
digest = "sha256:…"
```

## Check it

`gaia lock --check` writes nothing and reaches no network: it compares
the lock with the descriptions, and hashes each directory source, which is
on this machine. It fails (exit 1) when a source is not in the lock, when
the lock holds one nothing uses, when a source is locked as something
other than what the descriptions now say, or when a directory's files are
not the ones it was locked with. It is quick, so it suits a review or a CI
step: it passes only when `gaia lock` would change nothing a build reads
from this machine. A git source, a download or an image is not asked
again; `--update` moves one on.

```console
$ gaia lock product.toml --check
./gaia.lock matches the descriptions
```

A source added to the component and not locked:

```toml file=components/site/component.toml
version = 1
name = "site"

[sources.html]
path = "html"

[sources.assets]
path = "assets"
```

```text file=components/site/assets/.keep
```

```console fails
$ gaia lock product.toml --check
gaia: the lock does not match the descriptions; run `gaia lock`
  not in the lock: site.assets
```

```console
$ gaia lock product.toml
+ site.assets  tree  sha256:…
wrote ./gaia.lock
```

A source pointed somewhere else is "locked for something else" until it
is locked again:

```toml file=components/site/component.toml
version = 1
name = "site"

[sources.html]
path = "html"

[sources.assets]
path = "html"
```

```console fails
$ gaia lock product.toml --check
gaia: the lock does not match the descriptions; run `gaia lock`
  locked for something else: site.assets
```

And one taken out is "in the lock but used by nothing":

```toml file=components/site/component.toml
version = 1
name = "site"

[sources.html]
path = "html"
```

```console fails
$ gaia lock product.toml --check
gaia: the lock does not match the descriptions; run `gaia lock`
  in the lock but used by nothing: site.assets
```

```console
$ gaia lock product.toml
- site.assets
wrote ./gaia.lock
```

## Move a source on

`gaia lock` keeps what is already locked, as long as the descriptions
still name it the same way: a git source stays at its commit, and a
download at its digest, even when the branch or tag has moved on since.
`--update SOURCE` resolves that one source again and leaves the others as
they are; it is repeatable.

A directory is hashed again on every `gaia lock`, so a changed directory
needs no `--update`. Its digest covers each file's bytes and, as git
does, whether it is executable: a checkout made under another umask is
the same directory, and a file made executable is a change. Until it is
locked again, `--check` names it:

```text file=components/site/html/index.html
<p>Hello again.</p>
```

```console fails
$ gaia lock product.toml --check
gaia: the lock does not match the descriptions; run `gaia lock`
  changed since locked: site.html (sha256:… -> sha256:…)
```

```console
$ gaia lock product.toml
~ site.html  sha256:… -> sha256:…
wrote ./gaia.lock
```

A name the descriptions do not have is refused (exit 2), with the names
they do have:

```console fails
$ gaia lock product.toml --update site.css
gaia: no source `site.css`; the descriptions name: site.html
```

## What a build reads

A build reads a git source, a download or an image as the lock pins it,
fetching it into the store if it is not there yet. It reads a directory
as it is when the build runs: an edit shows up in the next build at once;
`gaia lock --check` fails until `gaia lock` records the directory's new
digest. A build with no lock at all is refused.

`gaia lock --help` lists the rest: `--lock FILE` for a lock elsewhere,
`--tool` for the `git` and `curl` it runs, `--git-local` for a clone on
this machine to fetch from first.
