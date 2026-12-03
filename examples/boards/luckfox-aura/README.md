# Luckfox Aura (RV1126B)

Builds a complete `u-boot-rockchip.bin` loader from source (Rockchip's
U-Boot next-dev `1c535d65` + rkbin `3e288fe8` DDR init and BL31) and packs
a full GPT microSD image (`luckfox-aura-bench`). **Untested on board.**

## How the from-source loader is built

The RV1126B has no mainline U-Boot port, so the family uses Rockchip's
own U-Boot (next-dev, `1c535d65`). Rather than running rkbin's closed x86
`boot_merger`, the family carries two source patches under
`../rv1126b/assets/patches/`:

- `u-boot-next-dev-cmd-process.patch`: fixes `cmd_process`'s declaration
  for GCC 13+ under `-Werror`.
- `u-boot-next-dev-rv1126b-loader.patch`:
  - `tools/rkcommon.c`: adds an `rv1126b` entry (`"110F"` from
    `RV1126BMINIALL.ini`, `RK_HEADER_V2`, 60 KiB TPL SRAM from
    `CONFIG_TPL_MAX_SIZE`, and SPL load address `0x4FE00000` from
    `RV1126BMINIALL.ini`'s `[LOADER2_PARAM] LOAD_ADDR` and
    `CONFIG_SPL_TEXT_BASE`), uses exact `strcmp` so `"rv1126b"` does not
    collide with `"rv1126"`, and applies `loader_address_infos` to
    2-image v2 headers.
  - `arch/arm/mach-rockchip/decode_bl31.py`: honors the `BL31` environment
    variable.
  - `arch/arm/mach-rockchip/fit_{args,nodes}.sh`: omits OP-TEE when
    `tee.bin` is absent (and avoids invoking `bc`).
  - `Makefile`: builds `idbloader.img` (`mkimage -n rv1126b -T rksd -d
    $(ROCKCHIP_TPL):spl/u-boot-spl.bin`) and `u-boot.itb` (U-Boot proper
    + BL31 ELF segments + DTB), and joins them into `u-boot-rockchip.bin`
    with `u-boot.itb` at `CONFIG_SYS_MMCSD_RAW_MODE_U_BOOT_SECTOR`
    (`0x4000`, 8 MiB on disk, matching `../rv1126b/assets/u-boot.fragment`).

## What does build

- The family's U-Boot with `u-boot-rockchip.bin` placed at sector 64.
- The U-Boot environment at a fixed offset: the top 64 KiB of the
  `uboot-env` partition (`CONFIG_ENV_OFFSET=0x1010000`), one copy, on
  mmc 0. This tree cannot find the partition by its type GUID, and keeps
  the device and the redundant copy in C headers. Whether mmc 0 is the
  microSD is UNVERIFIED.
- The board's U-Boot defconfig (`rv1126b-env-sdcard`) and rkbin's standard
  DDR blob (`rv1126b_ddr_1332MHz_v1.10.bin`, from `RV1126BMINIALL.ini`)
  are in `board.toml`, since they depend on the board.

## What the first bench run confirms

All header fields were read from rkbin's `RV1126BMINIALL.ini` and
Rockchip U-Boot's Kconfig/headers, not yet from a live RV1126B board:

- **Serial log on UART0 (1500000 baud).** The DDR blob's banner (DDR
  type, frequency, size) proves the boot ROM took the header and ran the
  init image. The SPL's banner proves the boot image entry. U-Boot
  proper proves the FIT.
- **No output at all** means the header was refused. Compare with a card
  made by Rockchip's own tools on another machine: dump sectors 64 and up
  of both cards, and diff the header words (`BOOT0_PARAM` and the
  addresses).
- **In maskrom mode,** reading back the loader area over USB (on another
  machine with Rockchip's tools) shows what `boot_merger` writes for
  these ini values.

## DDR blob

The board uses rkbin's standard `rv1126b_ddr_1332MHz_v1.10.bin` (matching
`RV1126BMINIALL.ini`, rather than a thunder-boot `_tb` build). The first
bench run reads the detected DRAM type and size from its UART0 banner.
