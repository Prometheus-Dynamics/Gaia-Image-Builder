# Gaia

Gaia builds what a device needs in order to run: OS images, slots, recovery and flasher images,
packages for other installers, and MCU firmware (merged images, OTA bundles, fleet releases). It
builds them from descriptions of a board, its components and a product, with every source pinned
in one lock. Each build step is a node run by
[Daedalus](https://github.com/Prometheus-Dynamics/Daedalus).

`next` is the live branch.

- [`docs/design.md`](docs/design.md): the design.
- [`docs/guide/`](docs/guide/README.md): a first image, the lock, the commands, the descriptions,
  recipes and nodes.
- [`examples/`](examples): boards, components and products to start from.
- [`recipes/`](recipes): the general layouts a product's image names.
- [`AGENTS.md`](AGENTS.md): how work lands here, and the rules.

Gaia owns the builder and the general recipes. The descriptions of the shipped devices live in
HeliOS, under `devices/` (boards, families, components, products) and `boards/` (MCU firmware
sources); Gaia reads them.

## Licence

GPL-2.0-or-later; see [`LICENSE`](LICENSE). Third-party and vendored files keep their own licence.
