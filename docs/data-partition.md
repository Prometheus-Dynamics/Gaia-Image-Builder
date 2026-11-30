# The data partition's size

A recipe such as `slot-disk` has the generator's tool write a data
partition's contents (its `[generate.data]`), makes an ext4 of that tree,
and puts it in the board's partition of that name. The board's
`[[partitions]]` entry gives the size, in one of two ways.

## A fixed size

```toml
[[partitions]]
name = "data"
role = "data"
type = "0x83"
size = "38M"
```

The ext4 is made exactly this size, and the run's `@data-size@` is this
number. A tree that does not fit fails the build; Lemnos's writer, for one,
says how many bytes it needs.

## Sized from its contents

```toml
[[partitions]]
name = "data"
role = "data"
type = "0x83"
size = "fit"
margin = "8M"   # optional: room added
max = "1G"      # the most it may be; @data-size@ is this
```

- The ext4 is the smallest, in whole MiB, that holds the tree with Gaia's
  mke2fs options (the same as a fixed size: `-b 4096 -I 256 -m 0`, the
  recipe's inode, feature and journal settings). Gaia finds it by making it,
  from a lower bound up. When the recipe asks for a journal, a size mke2fs
  would leave the journal out of does not count as a fit.
- Then `margin` is added and the sum rounded up to 1 MiB. The image is the
  very one a fixed size of that many bytes makes.
- The run's `@data-size@` is `max`: the room the tool may fill, for a tool
  that checks the slot fits. A run that names `@data-size@` needs a `max`;
  the plan refuses it otherwise, naming the board. A tree that needs more
  than `max` fails the build with both numbers.
- The partition table gives the partition its filesystem's size, so each
  product has its own, and the board carries no product's number.
- `margin` and `max` are for `size = "fit"` only. A recipe that gives the
  data filesystem a `size` or a `margin` of its own is refused: the board's
  is the one used.

Measured on the PV 2027 slot's data tree (163,347,802 B of files):
fitted 168,820,736 B (161 MiB), and 177,209,344 B (169 MiB) with an 8 MiB
margin, the numbers worked out by hand for that slot.
