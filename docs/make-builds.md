# Make builds and prefetch

A component with `builder = "make"` runs its Makefile in its `root` image,
sandboxed and offline:

```toml
[sources.src]
git = "https://example.org/app.git"
ref = "main"

[sources.root]
image = "docker.io/library/debian:trixie-slim@sha256:…"

[build]
builder = "make"
source = "src"
env = { CFLAGS = "-O2", GRADLE_OPTS = "-Dorg.gradle.daemon=false" }
outputs = ["bin/app", "share/app"]
```

- The source is at `$(SRC)`, every other source of the component (not `root`)
  at `$(DEPS)/<name>`, and the build writes to `$(OUT)`.
- A git source with `objects = true` is also at `$(DEPS)/<name>.git`, a
  bare repository of its commit and history, for a build that fetches it
  itself, such as Cargo (see [git sources](git-sources.md)).
- The build's environment starts from the root image's own: the `Env` of
  its config, which the image's digest pins (a pulled image's, or one built
  from a Dockerfile, `ENV` lines included). `PATH` is the image's, or
  `/usr/bin:/bin` when the root has no config (a path source) or its `Env`
  sets no `PATH`. Gaia's own variables come next and win: `SRC`, `DEPS`,
  `OUT`, `SOURCE_DATE_EPOCH=0`, `LC_ALL=C`, `HOME` and `TMPDIR`. A prefetch
  gets the same.
- Each git source's locked commit is `GAIA_SOURCE_REV_<NAME>`, and
  `@source-rev:<name>@` in an `env` value is that commit (see
  [git sources](git-sources.md)).
- `@setting:<name>@` in an `env` value is a setting of the images the
  component is built for (see [descriptions](guide/descriptions.md)).
- `env` is added after Gaia's own variables. It cannot set `SRC`, `DEPS`, `OUT`
  or `PATH`. A name must be letters, digits and `_`. An error names the key,
  for example `build.env.OUT`.
- `outputs` lists paths under `$(OUT)` that the build must make. They are
  relative and stay inside `$(OUT)`. A missing one fails the build and names
  it: `the Makefile did not make $(OUT)/bin/app, a declared output`.

## Prefetch: the one step with the network

A build has no network. It cannot pull its dependencies the way
`gradle build` or `pnpm install` would. A `[prefetch]` table fetches them
first, and locks the result by digest:

```toml
[prefetch]
builder = "make"
source = "src"
network = true
env = { GRADLE_USER_HOME = "/work/build/gradle" }
outputs = ["maven"]
```

- Only a `[prefetch]` may write `network = true`, and a prefetch must write it.
  `network = true` in `[build]` is refused at `build.network`.
- A prefetch is a make build in the component's own `root` image. It takes the
  same sources a build does, except that its own `source` is `$(SRC)`. The
  component must have a make `[build]`. No source may be named `prefetch`.
- What the prefetch writes to `$(OUT)` is mounted read-only into the build at
  `$(DEPS)/prefetch` (`/deps/prefetch`). The build itself stays offline.

### The lock

`gaia lock` records a prefetch by running it. The lock entry (kind `fixed`)
holds two digests:

```toml
[source."app.prefetch"]
kind = "fixed"
inputs = "sha256:…"   # the prefetch's description
digest = "sha256:…"   # the tree it made
```

- `inputs` covers the `[prefetch]` table (builder, source, settings, env,
  outputs) and how each source of the component is described (a git URL and
  ref, a download URL, an image reference, a Dockerfile's input digest, a
  path's place).
- `gaia lock` runs the prefetch when the lock has no entry for it, or when
  `--update app.prefetch` is given. Otherwise it keeps the entry as it is.
  To record it, `gaia lock` plans only the prefetch and what it takes: its
  sources and its `root` image, for the board of the first image that has
  the component. It plans none of the product's images or generate steps.
  A product whose images need a setting given at plan time (`--setting`,
  such as a slot) records its prefetches without it; a prefetch's inputs
  never depend on an image's settings.
- `gaia lock --check` compares `inputs` only. It stays offline, runs nothing
  and is quick. A description changed since the lock fails it.
- One `gaia lock` at a time: it holds the lock's directory (`flock`) for its
  whole run and writes `.gaia.lock.holder` beside it, its pid and command,
  removed at the end. A `gaia plan` or `gaia build` that starts while it
  runs fails at once and names it (`gaia.lock: \`gaia lock\` is recording it
  now (pid 3170712: gaia lock product.toml --update app.prefetch)`); a
  second `gaia lock` fails the same way. A build holds the lock shared only
  while it reads it, and `gaia lock` waits for that. A build never writes
  the lock.
- `gaia plan` and `gaia build` refuse a prefetch the lock does not record,
  or one recorded from another description, and say to run `gaia lock`.
- `gaia build` runs the prefetch with the network (once; then it is kept in
  the store under its key like any step) and hashes the tree it made. A tree
  other than the one the lock records fails the build with both digests:

  ```
  the prefetch made sha256:1ec8…, and the lock records sha256:68c4…: what it
  fetched has changed. If the new result is the one wanted, record it with
  `gaia lock --update <component>.prefetch`
  paths that differ from the recorded tree (2 in all):
    maven/org/example/lib/1.2/lib-1.2.pom
    …
  ```

  The paths are listed when the recorded tree is still in the store.

A path source's files are not part of `inputs`, only its place. A changed
Makefile in a path source shows up as a different tree when the build runs,
not in `--check`.

### Network, names and certificates

- A prefetch shares the network of the machine running Gaia. Every other step
  has a network namespace of its own with only `lo`.
- Names resolve as they do on that machine: the host's `/etc/resolv.conf` is
  bound read-only into the prefetch's `/etc`, and into no other step's.
- CA certificates come from the `root` image (`/etc/ssl/certs`, the image's
  `ca-certificates` package). Gaia does not bring the host's. An image without
  them cannot fetch over HTTPS.

### A stable layout

The digest covers each file's content, its mode, and the links. It does not
cover modification times. The same fetch must therefore make the same files.
A tool's cache usually does not: it holds access times in its files, lock
files, logs, or indexes with dates. Write a layout of the fetched files
themselves to `$(OUT)`, and leave the tool's own state in the work directory
(`/work/build`), which is not kept.

To check a prefetch, run `gaia lock --update <component>.prefetch` twice. The
same digest both times means the layout is stable.

Gradle: resolve into the Gradle home in `/work/build`, then copy the resolved
artifacts into a Maven repository layout. The build then reads that
repository offline:

```make
all:
	gradle --no-daemon -g /work/build/gradle dependencies copyToMavenRepo \
	    -PrepoDir=$(OUT)/maven
```

```kotlin
// build.gradle.kts: the build reads only the prefetched repository.
repositories { maven { url = uri("/deps/prefetch/maven") } }
```

Here `copyToMavenRepo` is the project's own task. It writes
`group/artifact/version/artifact-version.{jar,pom}` for each resolved
artifact, and none of Gradle's `caches/` (its `*.lock` files and the
`modules-2/metadata-*` binaries change on every run). The build runs
`gradle --offline`.

pnpm: fetch the lockfile's packages into a store under `$(OUT)`, then drop
what records a time or a run:

```make
all:
	pnpm fetch --store-dir $(OUT)/pnpm-store --frozen-lockfile
	find $(OUT) -name '.modules.yaml' -delete
	find $(OUT) -name '*.lock' -delete
```

The build runs
`pnpm install --offline --frozen-lockfile --store-dir /deps/prefetch/pnpm-store`.
If two `--update` runs still give two digests, the error's list of differing
paths shows which files move. Drop them or rewrite them in the Makefile.
