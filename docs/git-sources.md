# Git sources from this machine

A git source is a commit. The lock records it by its full hash. Gaia
fetches that one commit and checks out its tree, and the step's key is the
commit (and `subdir`), never where the commit came from. A commit may
therefore come from a repository on this machine as well as from its
remote. The lock and the outputs are the same either way.

## A repository named by path

```toml
[sources.src]
git = "../photonvision"          # or "/abs/path", or "file:///abs/path"
ref = "port-head"                # a branch, a tag or a full commit
```

- A `git` that starts with `/`, `./` or `../`, or is a `file://` URL, is a
  repository on this machine. A relative one is relative to the file that
  writes it (through `extends` too).
- `gaia lock` asks that repository for `ref` and records the commit. The
  lock writes the URL relative to the lock (`url = "./photonvision"`), as
  it writes a path source, so it holds no path of this checkout.
- The build fetches the commit from that repository.

## Local clones of a remote

A description keeps its real URL. This machine can name clones that may
hold the remote's commits, and Gaia asks them first:

```bash
gaia build product.toml --git-local https://github.com/org/photonvision.git=/src/photonvision
```

or, for every run, in the user's own configuration (never in a
repository), `$XDG_CONFIG_HOME/gaia/config.toml` or
`~/.config/gaia/config.toml`:

```toml
[git.local]
"https://github.com/org/photonvision.git" = "/src/photonvision"
"https://github.com/org/lib.git" = ["/src/lib", "../mirrors/lib"]   # relative to this file
```

- The URL is the source's URL as the lock records it.
- `--git-local` is taken by `gaia plan`, `gaia build` and `gaia lock` (for
  a prefetch it runs). The flags come first, in the order given, then the
  file's entries, then the remote.
- Neither the flag nor the file is ever in the lock or in a step's key.
- `gaia lock` resolves a branch or tag on the remote, as before. Write the
  full commit as `ref` for a commit that only a local clone has: the lock
  then asks nothing, and the build finds the commit in the clone.

## A Rust build's git dependencies

A crate may depend on another repository by git, and `Cargo.lock` records
the commit. A Rust build's vendor step fetches it with the toolchain's
cargo, with no credentials: a repository its URL does not give that way (a
private one) is given by a clone on this machine, named for the URL exactly
as `Cargo.lock` writes it:

```bash
gaia build product.toml --git-local https://github.com/org/private-lib.git=/src/private-lib
```

- The step takes the commit from the first clone named for the URL that
  has every commit `Cargo.lock` records for it, and from the URL when none
  has. It uses this machine's git, without the user's configuration and
  without a prompt.
- The vendored tree is the crates at the commits `Cargo.lock` records,
  wherever they came from. The clones are not in the step's key, and the
  build after it is offline as always.

## A commit found nowhere

The build fails naming the source (its step), the commit and each place it
asked, in order, with what each said:

```
app.src: https://github.com/org/photonvision.git: cannot fetch commit de9e…
from any of the 2 places asked:
  /src/photonvision: <what git said>
  https://github.com/org/photonvision.git: <what git said>
```

## A source's commit: `GAIA_SOURCE_REV_<NAME>`

A build gets a git source as a tree, with no `.git`, so it cannot ask git
which commit it is. A make or Rust build has each git source's locked
commit, the 40 hex digits the lock records, in its environment:

- `GAIA_SOURCE_REV_<NAME>`, where `<NAME>` is the source's name upper-cased
  with each character other than a letter or digit as `_`: source `lemnos`
  is `GAIA_SOURCE_REV_LEMNOS`, `my-lib` is `GAIA_SOURCE_REV_MY_LIB`. It is
  always set for a git source, and never for a path, download, image or
  toolchain source.
- `@source-rev:<name>@` in a value of the build's `env` is that commit, for
  a build that reads it under a name of its own:

  ```toml
  [build]
  builder = "make"
  source = "lemnos"
  env = { LEMNOS_SOURCE_REV = "@source-rev:lemnos@" }
  ```

  A Rust build takes the token in `env` and in `settings.env` alike.
- A token naming no source, or one that is not git, is refused at
  `build.env.<KEY>` (`prefetch.env.<KEY>` in a prefetch), by
  `gaia validate` of the component and by the plan. So is an `env`
  that sets `GAIA_SOURCE_REV_*` itself: Gaia sets those from the lock.
- The variables are inputs of the build step, so they are in its key: a
  new commit in the lock is a new build.

## A source's objects: a repository for the build

A build gets a git source as a tree, with no `.git`. A build that fetches
the commit itself needs its objects instead. Cargo is one: a git
dependency in `Cargo.lock`. `objects = true` gives a make build both:

```toml
[sources.eidos]
git = "https://github.com/org/eidos.git"
ref = "main"
objects = true
```

- The tree is at `$(DEPS)/eidos` as before. Beside it, at
  `$(DEPS)/eidos.git` (`/deps/eidos.git`), is a bare repository, read-only.
  The build source's objects are there too, under its own name.
- The repository holds the locked commit and everything reachable from it.
  It has one ref, `refs/heads/locked`, at the commit, and `HEAD` names that
  ref. It has no tags, no other refs, no hooks, and no objects the commit
  does not reach. `git fetch file:///deps/eidos.git <commit>` works, and so
  does a fetch of `HEAD` or of the branches, which is what Cargo asks.
- It is made fresh for each commit, as one pack, from a cache of whole
  histories per URL beside the store (`git/<hash>.full.git`). It is never
  that cache itself, so its content follows from the commit alone. Its key
  is the commit. Local clones are asked first, as for the tree. A shallow
  clone has no history to give, and the next place is asked.
- Gaia's git runs no automatic maintenance or gc (`maintenance.auto`,
  `gc.auto`), detached or not, in a repository it stores or in a cache:
  nothing writes there once a step's git has ended.
- Only a component's make build (and its prefetch) reads objects. On a
  board's source, or for another builder, `objects` is refused at
  `sources.<name>.objects`. Without `objects`, nothing changes: no
  repository, and the same lock and keys as before.

Cargo's git dependencies, with no network, no credentials and `Cargo.lock`
unchanged: git's `insteadOf` sends the URL that `Cargo.lock` names to the
repository.

```make
FETCH = GIT_CONFIG_COUNT=1 \
	GIT_CONFIG_KEY_0=url.file://$(DEPS)/eidos.git.insteadOf \
	GIT_CONFIG_VALUE_0=https://github.com/org/eidos.git \
	CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_HOME=/work/build/cargo

all:
	$(FETCH) cargo build --locked --release
```

Each git dependency is a source with `objects = true` and its own `KEY_n`
and `VALUE_n`, with `GIT_CONFIG_COUNT` set to how many there are. The
image needs `git` (Cargo runs it with `CARGO_NET_GIT_FETCH_WITH_CLI`).
`[patch]` is not needed: it would make the dependencies path packages and
change the lock.
