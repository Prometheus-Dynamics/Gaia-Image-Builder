# Gaia's guide

How to describe a product and build its images with Gaia. Each page is a
project of its own, built up from nothing, and every file and command on
it is run by `crates/bins/gaia/tests/all/guide.rs`: what a page shows a
command printing is what Gaia prints.

- [A first image](first-image.md): one component, one board, one product,
  locked, planned, built and found in the store.
- [The lock](lock.md): what `gaia.lock` pins, and how `gaia lock` writes,
  checks and moves it.
- [The command](commands.md): each of `gaia`'s commands, run, with what
  it prints.
- [Descriptions](descriptions.md): the product, component, board and
  family files, and every key of each.
- [Recipes](recipes.md): how a recipe lays out an image, written and used.
- [Nodes](nodes.md): every kind of step a recipe can name, with what each
  takes and gives.

The design behind it is in [../design.md](../design.md).
