# A build root from a Dockerfile

A component's build runs in an image: its `root` source. The image can come
from a registry, pulled by digest:

```toml
[sources.root]
image = "docker.io/library/debian:trixie-slim@sha256:…"
platform = "host"
```

It can also be built from a Dockerfile in the description's own repository,
when no registry holds it:

```toml
[sources.root]
image = { dockerfile = "docker/build/Dockerfile", context = "docker/build", args = { RUST = "1.99.0" } }
```

- `dockerfile` and `context` are relative to the file that writes them. Through
  `extends` they stay relative to the base's file, so a board product's
  Dockerfile in a submodule is found where it is.
- `context` defaults to the Dockerfile's directory. `args` are the build
  arguments (`--build-arg`) and are optional.
- The image is built for the machine running the build. `platform = "host"`
  may be written. `"target"` is refused.

## What is checked when the file is read

`gaia validate`, `gaia lock` and `gaia plan` all read the file, so all three
check:

- the Dockerfile is a file and the context is a directory. Each error names the
  key: `sources.root.image.dockerfile` or `sources.root.image.context`;
- both are inside the git checkout that holds the description (the nearest
  directory up with a `.git`; a submodule's `.git` is a file). Without a
  checkout, they must be inside the description's own directory. A link that
  leads out of it counts as outside;
- every image the Dockerfile starts from is pinned by digest: each `FROM`,
  `COPY --from=` and `RUN --mount=…,from=`. `scratch` and an earlier stage
  (by name or number) are allowed. A tag alone, or a variable, is an error
  that names the line:

  ```
  component.toml: sources.root.image.dockerfile: docker/build/Dockerfile:3: `FROM debian:trixie` is not pinned by digest; write `debian:trixie@sha256:<digest>`, so that every build starts from the same image
  ```

## The lock

The lock records the source as kind `dockerfile`:

```toml
[source."app.root"]
kind = "dockerfile"
path = "components/app/docker/build/Dockerfile"
digest = "sha256:…"
```

The digest covers the build's inputs:

- the Dockerfile;
- every file, link and directory in the context, by its path relative to the
  context (a file by its sha256 and whether it is executable, a link by its
  target);
- the build args.

Files outside the context are not inputs. `.dockerignore` is not read: every
file in the context counts, so keep the context to what the build uses.
Moving the repository does not change the digest.

`gaia lock` asks no registry for this entry. When an input changes, so does
the digest. `gaia lock --check` then fails, and so does `gaia plan`
(`run gaia lock`), until the lock is written again.

## The build

Node `gaia.source.dockerfile` builds the image with podman, then unpacks its
layers the way a pulled image's are unpacked. It gives the same outputs: the
root filesystem tree, with the owners of paths not owned by root, and the
image config.

- The step's key is the inputs' digest and the machine's architecture. A build
  kept in the store under that key is used as it is: podman does not run, and
  no registry is asked.
- On a miss, podman runs with an image store of the step's own (`--root`,
  `--runroot` and temporary files in the step's work directory), never the
  user's. The store is removed afterwards through `podman unshare`, whether
  the build succeeded or not. The base images, pinned by digest, are pulled
  then, the only registry access.
- podman is a tool like the others: found on `PATH`, or named with
  `--tool podman=PATH`.
