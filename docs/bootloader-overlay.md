# A bootloader overlay from a second source

Some vendors ship their U-Boot support not as patches but as a directory of
whole files to lay over an upstream release: Canaan's K230 SDK keeps
`buildroot-overlay/boot/uboot/u-boot-2022.10-overlay`, the files of U-Boot
v2022.10 it changed or added. A board takes the ones it needs with
`overlay` in its `[bootloader]`:

```toml
[sources.u-boot]
git = "https://github.com/u-boot/u-boot.git"
ref = "v2022.10"

[sources.k230-sdk]
git = "https://github.com/kendryte/k230_linux_sdk"
ref = "fc6cc2151d54cb307be47f81815023f7ffb0eae6"
subdir = "buildroot-overlay/boot/uboot/u-boot-2022.10-overlay"

[bootloader]
source = "u-boot"
overlay = { source = "k230-sdk", keep = "assets/u-boot-k230d.keep" }
patches = [{ file = "patches/u-boot" }]
```

- `source`: one of the board's sources. It is locked like any other (the
  lock pins its commit, or a download's digest), and a source that is not
  in the lock fails the plan.
- `path`: the directory in that source the overlay is; unset or empty, the
  whole source (as above, where `subdir` already took the directory).
- `keep`: a file beside the board file that names the files taken, one a
  line; `#` begins a comment, and blank lines are skipped. A line is a path
  relative to `path`: `*` and `?` match within one component, and `**` any
  number of components.

```text
# K230D: what the board takes of Canaan's overlay.
board/canaan/k230d/**
arch/riscv/dts/k230d*.dts
drivers/mmc/k230_*.c
include/configs/k230d.h
```

The kept files are copied over the source, each at its path relative to
`path`, replacing what is there, before the board's patches apply:
source, then overlay, then patches (the board's, then Gaia's own), then
the config fragments. Nothing else of the overlay is used. A file keeps its
mode (a git source's file is 0755 when git marks it executable, so a
script the build runs directly stays runnable); a link is kept as a link;
directories are made as needed. A line that matches no file
fails the build, naming its line number, so a list that went stale with a
new SDK says so instead of taking nothing; a kept file where the source
has a directory fails too.

`gaia plan` says what came in:

```text
overlay k230d.u-boot: k230d.k230-sdk at fc6cc2151d54cb307be47f81815023f7ffb0eae6, the 146 patterns of …/assets/u-boot-k230d.keep
```

and the step (`gaia.source.overlay`) records the files it kept and their
count in the run record (`overlay` detail), and says the count in its log.
Its key is the source's tree, the overlay's, `path` and the keep list's
text, so a new SDK commit or a changed list is a new step.

A family can state the overlay once; a board's `overlay` replaces its
family's.
