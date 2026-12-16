//! Pure-Rust, zero-unsafe ELF `PT_LOAD` -> flat `.bin` and Intel HEX (`.hex`)
//! converter for bare-metal MCU firmware.
//!
//! - Supports ELF32 and ELF64, little- and big-endian.
//! - Uses `p_paddr` (load memory address / LMA), matching `objcopy -O binary`
//!   and `objcopy -O ihex` so initialized `.data` placed in flash with a RAM
//!   `p_vaddr` lands at its flash address.
//! - Sorts `PT_LOAD` segments by `p_paddr` ascending and refuses overlaps.
//! - Encodes standard I32HEX (16 bytes/record, Extended Linear Address `04` on
//!   64 KiB boundaries, Start Linear Address `05` when `e_entry` is non-zero
//!   and fits in 32 bits, EOF `01`).

use std::fmt::Write as _;

const PT_LOAD: u32 = 1;
const DEFAULT_MAX_FLAT_BIN_BYTES: u64 = 64 * 1024 * 1024;
const IHEX_RECORD_BYTES: usize = 16;
const SREC_RECORD_BYTES: usize = 16;

/// Standard Microsoft UF2 block constants.
pub const UF2_BLOCK_BYTES: usize = 512;
pub const UF2_PAYLOAD_BYTES: usize = 256;
pub const UF2_MAGIC_START0: u32 = 0x0A32_4655;
pub const UF2_MAGIC_START1: u32 = 0x9E5D_5157;
pub const UF2_MAGIC_END: u32 = 0x0AB1_6F30;
pub const UF2_FLAG_FAMILY_ID_PRESENT: u32 = 0x0000_2000;

/// One loadable ELF `PT_LOAD` segment with non-empty file payload (`p_filesz > 0`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadSegment {
    /// Physical load address (`p_paddr` / LMA).
    pub paddr: u64,
    /// Virtual address (`p_vaddr` / VMA).
    pub vaddr: u64,
    /// Raw initialized bytes from the ELF file (`p_filesz` bytes).
    pub data: Vec<u8>,
}

/// Extracted `PT_LOAD` segments and entry point from an ELF image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfLoadImage {
    pub entry_point: u64,
    pub segments: Vec<LoadSegment>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    big: bool,
}

impl<'a> Reader<'a> {
    fn slice(&self, offset: u64, len: usize) -> Result<&'a [u8], String> {
        let start = usize::try_from(offset).map_err(|_| "ELF offset overflow".to_string())?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "ELF offset overflow".to_string())?;
        self.bytes
            .get(start..end)
            .ok_or_else(|| "truncated ELF file".to_string())
    }

    fn u16(&self, offset: u64) -> Result<u16, String> {
        let b: [u8; 2] = self
            .slice(offset, 2)?
            .try_into()
            .map_err(|_| "truncated ELF u16".to_string())?;
        Ok(if self.big {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        })
    }

    fn u32(&self, offset: u64) -> Result<u32, String> {
        let b: [u8; 4] = self
            .slice(offset, 4)?
            .try_into()
            .map_err(|_| "truncated ELF u32".to_string())?;
        Ok(if self.big {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        })
    }

    fn u64(&self, offset: u64) -> Result<u64, String> {
        let b: [u8; 8] = self
            .slice(offset, 8)?
            .try_into()
            .map_err(|_| "truncated ELF u64".to_string())?;
        Ok(if self.big {
            u64::from_be_bytes(b)
        } else {
            u64::from_le_bytes(b)
        })
    }
}

/// Parses all non-empty `PT_LOAD` segments from an ELF32 or ELF64 binary,
/// sorted by `p_paddr` ascending, refusing overlapping segments.
pub fn parse_load_segments(elf_rel: &str, bytes: &[u8]) -> Result<ElfLoadImage, String> {
    if bytes.len() < 52 || !bytes.starts_with(b"\x7fELF") {
        return Err(format!("`{elf_rel}` is not an ELF file"));
    }
    let is64 = match bytes.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err(format!("`{elf_rel}` has an unknown ELF class")),
    };
    let big = match bytes.get(5) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err(format!("`{elf_rel}` has an unknown ELF byte order")),
    };
    let r = Reader { bytes, big };
    let (entry_point, phoff, phentsize, phnum) = if is64 {
        (
            r.u64(24)?,
            r.u64(32)?,
            u64::from(r.u16(54)?),
            usize::from(r.u16(56)?),
        )
    } else {
        (
            u64::from(r.u32(24)?),
            u64::from(r.u32(28)?),
            u64::from(r.u16(42)?),
            usize::from(r.u16(44)?),
        )
    };

    if phnum == 0 {
        return Err(format!("`{elf_rel}` has no ELF program headers (PT_LOAD)"));
    }
    let min_ph = if is64 { 56 } else { 32 };
    if phentsize < min_ph {
        return Err(format!(
            "`{elf_rel}` program header entry size ({phentsize}) is smaller than {min_ph}"
        ));
    }

    let mut segments = Vec::new();
    for idx in 0..phnum {
        let at = phoff
            .checked_add((idx as u64).checked_mul(phentsize).ok_or("overflow")?)
            .ok_or("overflow")?;
        let (p_type, p_offset, p_vaddr, p_paddr, p_filesz) = if is64 {
            (
                r.u32(at)?,
                r.u64(at + 8)?,
                r.u64(at + 16)?,
                r.u64(at + 24)?,
                r.u64(at + 32)?,
            )
        } else {
            (
                r.u32(at)?,
                u64::from(r.u32(at + 4)?),
                u64::from(r.u32(at + 8)?),
                u64::from(r.u32(at + 12)?),
                u64::from(r.u32(at + 16)?),
            )
        };
        if p_type != PT_LOAD || p_filesz == 0 {
            continue;
        }
        let len = usize::try_from(p_filesz).map_err(|_| "PT_LOAD size overflow".to_string())?;
        let data = r.slice(p_offset, len)?.to_vec();
        segments.push(LoadSegment {
            paddr: p_paddr,
            vaddr: p_vaddr,
            data,
        });
    }

    if segments.is_empty() {
        return Err(format!(
            "`{elf_rel}` has no loadable PT_LOAD segments with non-zero file size"
        ));
    }

    segments.sort_by(|a, b| a.paddr.cmp(&b.paddr).then_with(|| a.vaddr.cmp(&b.vaddr)));
    for pair in segments.windows(2) {
        let prev_end = pair[0]
            .paddr
            .checked_add(pair[0].data.len() as u64)
            .ok_or_else(|| "PT_LOAD address overflow".to_string())?;
        if prev_end > pair[1].paddr {
            return Err(format!(
                "`{elf_rel}` has overlapping PT_LOAD segments: [{:#x}..{:#x}) overlaps {:#x}",
                pair[0].paddr, prev_end, pair[1].paddr
            ));
        }
    }

    Ok(ElfLoadImage {
        entry_point,
        segments,
    })
}

/// Packs sorted, non-overlapping `PT_LOAD` segments into a flat raw binary
/// starting at the lowest `p_paddr`, filling inter-segment gaps with `pad_byte`.
///
/// Enforces `max_bytes` when non-zero, or a 64 MiB safety ceiling when zero to
/// prevent accidental multi-gigabyte allocations from sparse address maps.
/// Returns `(base_paddr, bin_bytes)`.
pub fn to_flat_bin(
    image: &ElfLoadImage,
    pad_byte: u8,
    max_bytes: u64,
) -> Result<(u64, Vec<u8>), String> {
    let first = image
        .segments
        .first()
        .ok_or_else(|| "no loadable segments".to_string())?;
    let last = image
        .segments
        .last()
        .ok_or_else(|| "no loadable segments".to_string())?;
    let base = first.paddr;
    let end = last
        .paddr
        .checked_add(last.data.len() as u64)
        .ok_or_else(|| "flat binary end address overflow".to_string())?;
    let total = end
        .checked_sub(base)
        .ok_or_else(|| "flat binary span underflow".to_string())?;

    if max_bytes > 0 && total > max_bytes {
        return Err(format!(
            "flat binary span is {total} bytes ({base:#x}..{end:#x}), over max_bytes ({max_bytes}) by {} bytes",
            total - max_bytes
        ));
    }
    if max_bytes == 0 && total > DEFAULT_MAX_FLAT_BIN_BYTES {
        return Err(format!(
            "flat binary span is {total} bytes ({base:#x}..{end:#x}), exceeding default 64 MiB safety limit (set `max_bytes` explicitly if intended)"
        ));
    }

    let total_usize =
        usize::try_from(total).map_err(|_| "flat binary size exceeds host usize".to_string())?;
    let mut out = vec![pad_byte; total_usize];
    for seg in &image.segments {
        let off = usize::try_from(seg.paddr - base)
            .map_err(|_| "segment offset exceeds host usize".to_string())?;
        let seg_end = off + seg.data.len();
        out[off..seg_end].copy_from_slice(&seg.data);
    }
    Ok((base, out))
}

fn push_ihex_record(out: &mut String, addr16: u16, rec_type: u8, payload: &[u8]) {
    let len = payload.len() as u8;
    let hi = (addr16 >> 8) as u8;
    let lo = (addr16 & 0xff) as u8;
    let mut sum: u8 = len.wrapping_add(hi).wrapping_add(lo).wrapping_add(rec_type);
    let _ = write!(out, ":{len:02X}{addr16:04X}{rec_type:02X}");
    for &b in payload {
        sum = sum.wrapping_add(b);
        let _ = write!(out, "{b:02X}");
    }
    let checksum = (!sum).wrapping_add(1);
    let _ = writeln!(out, "{checksum:02X}");
}

/// Encodes `PT_LOAD` segments as deterministic standard Intel HEX (I32HEX).
///
/// Emits Extended Linear Address (`04`) records whenever the upper 16 bits of
/// the load address change, splits records at 16 bytes and 64 KiB boundaries,
/// emits Start Linear Address (`05`) when `entry_point` is non-zero and fits in
/// 32 bits, and ends with `:00000001FF\n`.
pub fn to_intel_hex(image: &ElfLoadImage) -> Result<String, String> {
    if image.segments.is_empty() {
        return Err("no loadable segments".into());
    }
    let max_ihex_end = u64::from(u32::MAX) + 1;
    let mut out = String::new();
    let mut current_upper: Option<u16> = None;

    for seg in &image.segments {
        let seg_end = seg
            .paddr
            .checked_add(seg.data.len() as u64)
            .ok_or_else(|| "segment address overflow".to_string())?;
        if seg_end > max_ihex_end {
            return Err(format!(
                "segment [{:#x}..{:#x}) exceeds 32-bit Intel HEX (I32HEX) address range",
                seg.paddr, seg_end
            ));
        }

        let mut addr = seg.paddr;
        let mut cursor = 0usize;
        while cursor < seg.data.len() {
            let upper = (addr >> 16) as u16;
            let low = (addr & 0xffff) as u16;
            if current_upper != Some(upper) {
                if current_upper.is_some() || upper != 0 {
                    push_ihex_record(&mut out, 0, 0x04, &upper.to_be_bytes());
                }
                current_upper = Some(upper);
            }
            // Never cross a 64 KiB boundary inside one data record.
            let room_in_bank = 0x1_0000usize - usize::from(low);
            let remaining = seg.data.len() - cursor;
            let chunk = remaining.min(IHEX_RECORD_BYTES).min(room_in_bank);
            push_ihex_record(&mut out, low, 0x00, &seg.data[cursor..cursor + chunk]);
            addr += chunk as u64;
            cursor += chunk;
        }
    }

    if image.entry_point != 0
        && let Ok(entry32) = u32::try_from(image.entry_point)
    {
        push_ihex_record(&mut out, 0, 0x05, &entry32.to_be_bytes());
    }
    push_ihex_record(&mut out, 0, 0x01, &[]);
    Ok(out)
}

/// Encodes `PT_LOAD` segments as deterministic Microsoft UF2 (512-byte blocks,
/// 256 bytes of payload per block, zero-padded to 476 bytes).
///
/// When `family_id != 0`, sets `UF2_FLAG_FAMILY_ID_PRESENT` (`0x0000_2000`)
/// and writes `family_id` into bytes `28..32` of every block. When
/// `family_id == 0`, clears the flag and writes `0`.
pub fn to_uf2(image: &ElfLoadImage, family_id: u32) -> Result<Vec<u8>, String> {
    if image.segments.is_empty() {
        return Err("no loadable segments".into());
    }
    let max_uf2_end = u64::from(u32::MAX) + 1;
    let mut total_blocks: u64 = 0;
    for seg in &image.segments {
        let seg_end = seg
            .paddr
            .checked_add(seg.data.len() as u64)
            .ok_or_else(|| "segment address overflow".to_string())?;
        if seg_end > max_uf2_end {
            return Err(format!(
                "segment [{:#x}..{:#x}) exceeds 32-bit UF2 target address range",
                seg.paddr, seg_end
            ));
        }
        let blocks = (seg.data.len() as u64).div_ceil(UF2_PAYLOAD_BYTES as u64);
        total_blocks = total_blocks
            .checked_add(blocks)
            .ok_or_else(|| "UF2 block count overflow".to_string())?;
    }
    let num_blocks =
        u32::try_from(total_blocks).map_err(|_| "UF2 block count exceeds u32::MAX".to_string())?;
    let total_bytes = (num_blocks as usize)
        .checked_mul(UF2_BLOCK_BYTES)
        .ok_or_else(|| "UF2 output size overflow".to_string())?;

    let flags = if family_id != 0 {
        UF2_FLAG_FAMILY_ID_PRESENT
    } else {
        0
    };
    let mut out = Vec::with_capacity(total_bytes);
    let mut block_no: u32 = 0;

    for seg in &image.segments {
        let mut addr = seg.paddr as u32;
        for chunk in seg.data.chunks(UF2_PAYLOAD_BYTES) {
            let mut block = [0u8; UF2_BLOCK_BYTES];
            block[0..4].copy_from_slice(&UF2_MAGIC_START0.to_le_bytes());
            block[4..8].copy_from_slice(&UF2_MAGIC_START1.to_le_bytes());
            block[8..12].copy_from_slice(&flags.to_le_bytes());
            block[12..16].copy_from_slice(&addr.to_le_bytes());
            block[16..20].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
            block[20..24].copy_from_slice(&block_no.to_le_bytes());
            block[24..28].copy_from_slice(&num_blocks.to_le_bytes());
            block[28..32].copy_from_slice(&family_id.to_le_bytes());
            block[32..32 + chunk.len()].copy_from_slice(chunk);
            block[508..512].copy_from_slice(&UF2_MAGIC_END.to_le_bytes());
            out.extend_from_slice(&block);
            addr = addr.wrapping_add(chunk.len() as u32);
            block_no += 1;
        }
    }

    Ok(out)
}

fn push_srec_record(out: &mut String, rec_type: u8, addr_bytes: &[u8], payload: &[u8]) {
    let count = (addr_bytes.len() + payload.len() + 1) as u8;
    let mut sum = count;
    let _ = write!(out, "S{rec_type}{count:02X}");
    for &b in addr_bytes {
        sum = sum.wrapping_add(b);
        let _ = write!(out, "{b:02X}");
    }
    for &b in payload {
        sum = sum.wrapping_add(b);
        let _ = write!(out, "{b:02X}");
    }
    let checksum = !sum;
    let _ = writeln!(out, "{checksum:02X}");
}

/// Encodes `PT_LOAD` segments as deterministic Motorola S-Record (`.srec`):
/// `S0` header (`"GAIA"`), `S1` (16-bit), `S2` (24-bit), or `S3` (32-bit)
/// 16-byte data records chosen automatically by maximum address, terminated
/// with the matching `S9`/`S8`/`S7` start-address record.
pub fn to_srec(image: &ElfLoadImage) -> Result<String, String> {
    if image.segments.is_empty() {
        return Err("no loadable segments".into());
    }
    let max_srec_end = u64::from(u32::MAX) + 1;
    let mut max_addr: u64 = 0;
    for seg in &image.segments {
        let seg_end = seg
            .paddr
            .checked_add(seg.data.len() as u64)
            .ok_or_else(|| "segment address overflow".to_string())?;
        if seg_end > max_srec_end {
            return Err(format!(
                "segment [{:#x}..{:#x}) exceeds 32-bit S-Record address range",
                seg.paddr, seg_end
            ));
        }
        if let Some(last) = seg_end.checked_sub(1) {
            max_addr = max_addr.max(last);
        }
    }
    let entry32 = u32::try_from(image.entry_point).unwrap_or(0);
    max_addr = max_addr.max(u64::from(entry32));

    let (data_type, term_type, addr_len): (u8, u8, usize) = if max_addr <= 0xFFFF {
        (1, 9, 2)
    } else if max_addr <= 0xFF_FFFF {
        (2, 8, 3)
    } else {
        (3, 7, 4)
    };

    let mut out = String::new();
    push_srec_record(&mut out, 0, &[0, 0], b"GAIA");

    for seg in &image.segments {
        let mut addr = seg.paddr as u32;
        for chunk in seg.data.chunks(SREC_RECORD_BYTES) {
            let be = addr.to_be_bytes();
            push_srec_record(&mut out, data_type, &be[4 - addr_len..], chunk);
            addr = addr.wrapping_add(chunk.len() as u32);
        }
    }

    let entry_be = entry32.to_be_bytes();
    push_srec_record(&mut out, term_type, &entry_be[4 - addr_len..], &[]);
    Ok(out)
}
