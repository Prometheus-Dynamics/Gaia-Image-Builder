# A signed add-on package

`hello-addon` is a package another device's installer takes as one signed
file: a manifest, a page and an icon ahead of the payload, the payload a
shell script and its configuration. The recipe is
[`signed-archive`](../../recipes/signed-archive.toml).

```sh
export EXAMPLE_KEY=/path/to/seed     # a raw Ed25519 seed, mode 0600
export EXAMPLE_PUB=/path/to/seed.pub # its public key, 64 hex digits
gaia build examples/addon/product.toml --recipes recipes \
  --setting hello-addon.key_env=EXAMPLE_KEY \
  --setting hello-addon.key_id=<the key's id: SHA-256 of the public key> \
  --setting hello-addon.trusted_env=EXAMPLE_PUB
```

The output is `hello-addon-1.0.0-aarch64.addon`. The build checks it
against `EXAMPLE_PUB` before it is an output; an edited byte anywhere in it
fails that check.
