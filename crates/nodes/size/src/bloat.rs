//! Pure-Rust, zero-unsafe `cargo-bloat`-style per-crate symbol attribution.
//!
//! Extracts the owning crate name from ELF `SHT_SYMTAB` symbol names:
//! - **Rust v0 mangling (RFC 2603, `_R...`)**: walks leading path constructors
//!   (`N`, `I`, `M`, `X`) to the defining crate root `C[s<b62>_][u]?<len>[_]?<ident>`.
//! - **Rust legacy mangling (`_ZN...`)**: parses `<len><segment>` and unwraps
//!   `_$LT$<type>$u20$as$u20$...$GT$` trait-impl prefixes.
//! - **Demangled Rust paths (`crate::...`)**: extracts the leading crate path.
//! - **C / assembly fallback**: attributes non-Rust symbols to `"[c/asm]"`.

use crate::elf::{SectionCategory, SymbolSummary};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Bucket name for plain C, assembly, or non-Rust symbols.
pub const C_ASM_CRATE: &str = "[c/asm]";

/// Aggregated allocated symbol bytes attributed to one crate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrateSummary {
    pub name: String,
    pub flash_bytes: u64,
    pub ram_bytes: u64,
    pub symbol_count: u64,
}

fn is_rust_primitive(s: &str) -> bool {
    matches!(
        s,
        "bool"
            | "char"
            | "str"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f16"
            | "f32"
            | "f64"
            | "f128"
    )
}

fn is_crate_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn parse_decimal_len(s: &str) -> Option<(usize, &str)> {
    let digits = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let len: usize = s[..digits].parse().ok()?;
    Some((len, &s[digits..]))
}

/// Parses an RFC 2603 `<identifier>`: `[s<base62>_]? [u]? <len> [_]? <bytes>`.
fn parse_v0_ident(mut rest: &str) -> Option<&str> {
    if let Some(after_s) = rest.strip_prefix('s') {
        let end = after_s.find('_')?;
        if !after_s[..end].bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        rest = &after_s[end + 1..];
    }
    if let Some(after_u) = rest.strip_prefix('u') {
        rest = after_u;
    }
    let (len, mut body) = parse_decimal_len(rest)?;
    if len == 0 {
        return None;
    }
    if let Some(after_sep) = body.strip_prefix('_') {
        body = after_sep;
    }
    let ident = body.get(..len)?;
    is_crate_ident(ident).then_some(ident)
}

fn skip_v0_disambiguator(s: &str) -> &str {
    if let Some(after_s) = s.strip_prefix('s')
        && let Some(end) = after_s.find('_')
        && after_s[..end].bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return &after_s[end + 1..];
    }
    s
}

/// Extracts the defining crate name from a Rust v0 mangled symbol (`_R...`).
fn extract_v0_crate(sym: &str) -> Option<&str> {
    let mut rest = sym.strip_prefix("__R").or_else(|| sym.strip_prefix("_R"))?;

    // Walk RFC 2603 leading path constructors toward the defining crate root `C`.
    for _ in 0..64 {
        let first = rest.as_bytes().first().copied()?;
        match first {
            b'C' => return parse_v0_ident(&rest[1..]),
            b'N' => {
                // N <namespace: 1 ASCII letter> <path> <ident>
                let ns = *rest.as_bytes().get(1)?;
                if !ns.is_ascii_alphabetic() {
                    return None;
                }
                rest = &rest[2..];
            }
            b'I' => {
                // I <path> <generic-args> E
                rest = &rest[1..];
            }
            b'M' | b'X' => {
                // M/X <impl-path = [s<b62>_]? <path>> ...
                rest = skip_v0_disambiguator(&rest[1..]);
            }
            _ => break,
        }
    }

    // Fallback (e.g. `Y <type> <path>` where `<type>` precedes `<path>`):
    // scan for the first crate-root marker `Cs<b62>_<len><ident>`.
    let bytes = sym.as_bytes();
    for i in 2..bytes.len().saturating_sub(4) {
        if bytes[i] == b'C'
            && bytes.get(i + 1) == Some(&b's')
            && let Some(ident) = parse_v0_ident(&sym[i + 1..])
        {
            return Some(ident);
        }
    }
    None
}

/// Extracts the leading crate name from a Rust legacy mangled symbol (`_ZN...`).
fn extract_legacy_crate(sym: &str) -> Option<&str> {
    let rest = sym
        .strip_prefix("__ZN")
        .or_else(|| sym.strip_prefix("_ZN"))
        .or_else(|| sym.strip_prefix("ZN"))?;
    let (len, body) = parse_decimal_len(rest)?;
    let first = body.get(..len)?;

    if let Some(mut inner) = first.strip_prefix("_$LT$") {
        // Unwrap reference/pointer/mut/slice wrappers: &T, &mut T, *const T, [T]
        loop {
            if let Some(s) = inner.strip_prefix("$RF$") {
                inner = s;
            } else if let Some(s) = inner.strip_prefix("$BP$") {
                inner = s;
            } else if let Some(s) = inner.strip_prefix("$u26$") {
                inner = s;
            } else if let Some(s) = inner.strip_prefix("$u5b$") {
                inner = s;
            } else if let Some(s) = inner.strip_prefix("mut$u20$") {
                inner = s;
            } else if let Some(s) = inner.strip_prefix("const$u20$") {
                inner = s;
            } else {
                break;
            }
        }
        let end = inner
            .find("..")
            .or_else(|| inner.find('$'))
            .unwrap_or(inner.len());
        let cand = &inner[..end];
        if is_crate_ident(cand) && !is_rust_primitive(cand) {
            return Some(cand);
        }
        // If the self type is a primitive (e.g. `<u32 as core::fmt::Display>`),
        // extract the trait crate after `$u20$as$u20$`.
        if let Some((_, rhs)) = inner.split_once("$u20$as$u20$") {
            let rhs_end = rhs
                .find("..")
                .or_else(|| rhs.find('$'))
                .unwrap_or(rhs.len());
            let rhs_cand = &rhs[..rhs_end];
            if is_crate_ident(rhs_cand) && !is_rust_primitive(rhs_cand) {
                return Some(rhs_cand);
            }
        }
        return None;
    }

    is_crate_ident(first).then_some(first)
}

/// Extracts the owning crate from a demangled Rust path (`crate::mod::fn` or
/// `<crate::Type as ...>::fn`).
fn extract_demangled_crate(sym: &str) -> Option<&str> {
    if !sym.contains("::") {
        return None;
    }
    let trimmed = sym
        .trim_start_matches('<')
        .trim_start_matches('&')
        .trim_start_matches("mut ");
    let first = trimmed.split("::").next()?;
    is_crate_ident(first).then_some(first)
}

/// Attributes one ELF symbol name to its owning crate, falling back to
/// [`C_ASM_CRATE`] (`"[c/asm]"`) for plain C/assembly symbols.
pub fn extract_crate_name(symbol: &str) -> String {
    if let Some(c) = extract_v0_crate(symbol) {
        return c.to_string();
    }
    if let Some(c) = extract_legacy_crate(symbol) {
        return c.to_string();
    }
    if let Some(c) = extract_demangled_crate(symbol) {
        return c.to_string();
    }
    C_ASM_CRATE.to_string()
}

/// Aggregates allocated symbols (`st_size > 0`) into a deterministic per-crate
/// breakdown sorted by `flash_bytes` descending, then `ram_bytes` descending,
/// then `name` ascending.
pub fn aggregate_crates(symbols: &[SymbolSummary]) -> Vec<CrateSummary> {
    let mut map: BTreeMap<String, (u64, u64, u64)> = BTreeMap::new();
    for sym in symbols {
        let (flash_add, ram_add) = match sym.category {
            SectionCategory::Text | SectionCategory::Rodata => (sym.size, 0),
            SectionCategory::Data => (sym.size, sym.size),
            SectionCategory::Bss => (0, sym.size),
            SectionCategory::Other => continue,
        };
        let entry = map
            .entry(extract_crate_name(&sym.name))
            .or_insert((0, 0, 0));
        entry.0 = entry.0.saturating_add(flash_add);
        entry.1 = entry.1.saturating_add(ram_add);
        entry.2 = entry.2.saturating_add(1);
    }
    let mut out: Vec<CrateSummary> = map
        .into_iter()
        .map(
            |(name, (flash_bytes, ram_bytes, symbol_count))| CrateSummary {
                name,
                flash_bytes,
                ram_bytes,
                symbol_count,
            },
        )
        .collect();
    out.sort_by(|a, b| {
        b.flash_bytes
            .cmp(&a.flash_bytes)
            .then_with(|| b.ram_bytes.cmp(&a.ram_bytes))
            .then_with(|| a.name.cmp(&b.name))
    });
    out
}
