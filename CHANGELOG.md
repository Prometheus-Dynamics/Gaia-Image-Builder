# Changelog

All notable changes to this workspace should be documented in this file.

The format is based on Keep a Changelog and this project follows Semantic Versioning.

## [Unreleased]

- Every file Buildroot downloads is in the lock. `gaia lock` records each image's Buildroot downloads as `<image>.os.downloads`: each file's path under the download directory, every http(s) place Buildroot gives for it (upstream first, then sources.buildroot.net), its sha256, and where the sha256 came from (`hash-file` for a Buildroot `.hash` line, `first-fetch` for a file no line names, which `gaia lock` fetched once and hashed). A build fetches each file by its digest, trying the places in order, checks Buildroot's list for the config against the lock before Buildroot runs, and gives Buildroot no site to fetch from. See [docs/buildroot-downloads.md](docs/buildroot-downloads.md).

  **Upgrade step:** run `gaia lock <product.toml>` once for each product with a Buildroot image, then commit its `gaia.lock`. It takes about 30 s per image and needs no network, except for `first-fetch` files. Until then `gaia plan` and `gaia build` stop with `<image>.os.downloads is not in the lock; run \`gaia lock <product.toml>\``.
