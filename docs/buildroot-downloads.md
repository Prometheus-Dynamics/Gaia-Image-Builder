# Buildroot downloads in the lock

An image with an OS built by Buildroot downloads its packages' sources.
`gaia lock` records each of those files, so a build fetches exactly what the
lock names, by digest, and Buildroot itself fetches nothing.

## What the lock records

The entry is `<image>.os.downloads`, kind `downloads`:

```toml
[source."zero-3e-demo.os.downloads"]
kind = "downloads"
inputs = "sha256:…"
files = [
  { path = "busybox/busybox-1.38.0.tar.bz2", digest = "sha256:…", hashed = "hash-file", urls = ["https://www.busybox.net/downloads/busybox-1.38.0.tar.bz2", "https://sources.buildroot.net/busybox/busybox-1.38.0.tar.bz2", "https://sources.buildroot.net/busybox-1.38.0.tar.bz2"] },
  { path = "gcc/gcc-15.3.0.tar.xz", digest = "sha256:…", hashed = "first-fetch", urls = […] },
]
```

- `path`: under Buildroot's download directory, `<dl dir>/<file>`.
- `urls`: every http(s) place Buildroot gives for the file, upstream first,
  then `sources.buildroot.net`. The build tries them in order. The digest
  decides, so a mirror can never change the content, and one dead host does
  not stop a build.
- `digest`: the file's sha256.
- `hashed`: where the digest came from. `hash-file` means a `sha256` line of
  Buildroot's own `.hash` files. `first-fetch` means no such line names the
  file (gcc and binutils have only sha512 lines, for example), so `gaia lock`
  fetched it once and recorded what it got. Those files are marked so they
  stay visible.
- `inputs`: a digest of what the list is worked out from: the image's OS
  table, the Buildroot source's lock entry, and the image's board, family
  and OS fragment files. `gaia lock --check` compares it, offline.

## Recording

`gaia lock` asks Buildroot. It builds only the image's download list,
`<image>.os-sources` (node `gaia.os.buildroot.sources`): Buildroot configured
as the host plan configures it, then `make show-info` for each package's
files and places, and `make printvars VARS=%_HASH_FILES` for its hash files.
This needs no network and no `--setting`. A `first-fetch` file already in
the old entry keeps its digest; only a new one is fetched. A file with no
http(s) place at all cannot be locked, and the step names it with its
packages.

## Building

- Each file is a `gaia.source.download` step, keyed on its digest alone, so
  two images or two products that lock one file fetch it once.
- `<image>.os-downloads` (`gaia.os.buildroot.locked-downloads`) takes them
  all, with the list Buildroot gives for the config as it is now. A file the
  list has and the lock does not, or one whose `.hash` line now names
  another sha256, stops the build there, before Buildroot runs:

  ```
  the lock's zero-3e-demo.os.downloads is not for this config:
    not locked: libfoo/libfoo-1.2.tar.gz
  run `gaia lock --update zero-3e-demo.os.downloads`, which asks Buildroot and records what it downloads
  ```

  This also catches a download a component's fragment adds, which the
  `inputs` digest does not cover. Otherwise it puts each file in the
  download directory, checked against its digest.
- The host tools' build and the OS builds wait for it, and run make with
  `BR2_PRIMARY_SITE` set to a site with nothing in it and
  `BR2_PRIMARY_SITE_ONLY=y`. A file missing from the download directory then
  fails the make instead of being fetched from anywhere. `GAIA_BUILDROOT_MIRROR`
  is not used for such a build.
- `gaia plan` and `gaia build` refuse an image whose lock has no
  `<image>.os.downloads`, and give the command to run:
  `zero-3e-demo.os.downloads is not in the lock; run \`gaia lock
  examples/products/zero-3e-demo/product.toml\``.
