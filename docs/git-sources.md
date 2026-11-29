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

## A commit found nowhere

The build fails naming the source (its step), the commit and each place it
asked, in order, with what each said:

```
app.src: https://github.com/org/photonvision.git: cannot fetch commit de9e…
from any of the 2 places asked:
  /src/photonvision: <what git said>
  https://github.com/org/photonvision.git: <what git said>
```
