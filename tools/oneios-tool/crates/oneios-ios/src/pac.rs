//! Route indirect branches in linked arm64e Rust code through `RustPacBoundary.c`'s stripping
//! trampolines (`_nmb_pac_call_x0..29`), in place, before code signing.
//!
//! Pure-Rust port of `Droid-VM-UniXNU/scripts/rust-pac-rewrite.py`: rustc's arm64e code emits
//! plain `blr Xn`/`br Xn` instructions which fault on signed pointers handed across the arm64e
//! boundary. Every `blr`/`br` in a `__TEXT,__text` function attributed by ld64's link map to an
//! object from `archive_name` is rewritten to `bl`/`b _nmb_pac_call_xN` (`xpaci x16; br x16`).
//! `blr`/`br x30` is left alone and counted.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PacRewriteStats {
    pub blr: usize,
    pub br: usize,
    pub x30_left: usize,
    pub object_count: usize,
}

#[derive(Debug)]
struct MapSymbol {
    address: u64,
    size: u64,
    file_index: u32,
    name: String,
}

fn parse_hex(text: &str) -> Option<u64> {
    let raw = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(raw, 16).ok()
}

fn parse_link_map(map_text: &str, archive_name: &str) -> Result<(BTreeSet<u32>, (u64, u64), Vec<MapSymbol>)> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Part {
        None,
        Files,
        Sections,
        Symbols,
    }
    let mut part = Part::None;
    let mut files = BTreeSet::new();
    let mut text_section: Option<(u64, u64)> = None;
    let mut symbols = Vec::new();

    for line in map_text.lines() {
        if line.starts_with("# Object files:") {
            part = Part::Files;
            continue;
        }
        if line.starts_with("# Sections:") {
            part = Part::Sections;
            continue;
        }
        if line.starts_with("# Symbols:") {
            part = Part::Symbols;
            continue;
        }
        if line.starts_with("# Dead Stripped") {
            part = Part::None;
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        match part {
            Part::None => {}
            Part::Files => {
                if let Some(rest) = trimmed.strip_prefix('[') {
                    if let Some((idx_str, path)) = rest.split_once(']') {
                        if let Ok(idx) = idx_str.trim().parse::<u32>() {
                            if path.contains(archive_name) {
                                files.insert(idx);
                            }
                        }
                    }
                }
            }
            Part::Sections => {
                let cols: Vec<&str> = trimmed.split_whitespace().collect();
                if cols.len() >= 4 && cols[2] == "__TEXT" && cols[3] == "__text" {
                    if let (Some(addr), Some(size)) = (parse_hex(cols[0]), parse_hex(cols[1])) {
                        text_section = Some((addr, size));
                    }
                }
            }
            Part::Symbols => {
                let mut cols = trimmed.splitn(3, |c: char| c.is_ascii_whitespace());
                let (Some(addr_s), Some(size_s), Some(rest)) = (cols.next(), cols.next(), cols.next()) else {
                    continue;
                };
                let (Some(address), Some(size)) = (parse_hex(addr_s), parse_hex(size_s)) else {
                    continue;
                };
                let rest = rest.trim_start();
                let Some(after_open) = rest.strip_prefix('[') else {
                    continue;
                };
                let Some((idx_str, name)) = after_open.split_once(']') else {
                    continue;
                };
                let Ok(file_index) = idx_str.trim().parse::<u32>() else {
                    continue;
                };
                symbols.push(MapSymbol { address, size, file_index, name: name.trim().to_string() });
            }
        }
    }

    if files.is_empty() {
        bail!("link map names no object of {archive_name}");
    }
    let text = text_section.ok_or_else(|| anyhow!("link map has no __TEXT,__text section"))?;
    Ok((files, text, symbols))
}

fn find_text_segment(data: &[u8]) -> Result<(u64, u64, u64)> {
    if data.len() < 32 {
        bail!("Mach-O too short ({} bytes)", data.len());
    }
    let ncmds = u32::from_le_bytes(data[16..20].try_into().unwrap()) as usize;
    let mut at = 32usize;
    for _ in 0..ncmds {
        if at + 8 > data.len() {
            bail!("Mach-O load command truncated at {at}");
        }
        let cmd = u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
        let cmdsize = u32::from_le_bytes(data[at + 4..at + 8].try_into().unwrap()) as usize;
        if cmdsize < 8 || at + cmdsize > data.len() {
            bail!("Mach-O load command size {cmdsize} invalid at {at}");
        }
        if cmd == 0x19 && cmdsize >= 48 {
            let name_raw = &data[at + 8..at + 24];
            let name_len = name_raw.iter().position(|&b| b == 0).unwrap_or(16);
            if &name_raw[..name_len] == b"__TEXT" {
                let vmaddr = u64::from_le_bytes(data[at + 24..at + 32].try_into().unwrap());
                let vmsize = u64::from_le_bytes(data[at + 32..at + 40].try_into().unwrap());
                let fileoff = u64::from_le_bytes(data[at + 40..at + 48].try_into().unwrap());
                return Ok((vmaddr, vmsize, fileoff));
            }
        }
        at += cmdsize;
    }
    bail!("Mach-O has no __TEXT LC_SEGMENT_64")
}

/// Rewrites indirect branches in `data` according to `map_text` for objects from `archive_name`.
pub fn rewrite_rust_pac_bytes(data: &mut [u8], map_text: &str, archive_name: &str) -> Result<PacRewriteStats> {
    let (files, (lo, text_len), symbols) = parse_link_map(map_text, archive_name)?;
    let hi = lo.checked_add(text_len).ok_or_else(|| anyhow!("__TEXT,__text overflow"))?;

    let mut tramp = BTreeMap::<u32, u64>::new();
    for sym in &symbols {
        if let Some(reg_s) = sym.name.strip_prefix("_nmb_pac_call_x") {
            if let Ok(reg) = reg_s.parse::<u32>() {
                if reg < 30 {
                    tramp.insert(reg, sym.address);
                }
            }
        }
    }
    let missing: Vec<u32> = (0..30).filter(|r| !tramp.contains_key(r)).collect();
    if !missing.is_empty() {
        bail!("PAC trampolines missing: {missing:?}");
    }

    let (vmaddr, _vmsize, fileoff) = find_text_segment(data)?;
    let mut stats = PacRewriteStats { object_count: files.len(), ..PacRewriteStats::default() };

    for sym in &symbols {
        if !files.contains(&sym.file_index) || sym.address < lo || sym.address >= hi {
            continue;
        }
        let end = sym.address.saturating_add(sym.size).min(hi);
        let mut pc = sym.address;
        while pc + 4 <= end {
            let off = (pc - vmaddr + fileoff) as usize;
            if off + 4 > data.len() {
                bail!("symbol address {pc:#x} maps past end of Mach-O");
            }
            let word = u32::from_le_bytes(data[off..off + 4].try_into().unwrap());
            let op = word & 0xFFFF_FC1F;
            let is_blr = op == 0xD63F_0000;
            let is_br = op == 0xD61F_0000;
            if is_blr || is_br {
                let reg = (word >> 5) & 31;
                if reg == 30 {
                    stats.x30_left += 1;
                } else if let Some(&target) = tramp.get(&reg) {
                    let delta = ((target as i64) - (pc as i64)) >> 2;
                    if !(-(1 << 25)..(1 << 25)).contains(&delta) {
                        bail!("PAC trampoline out of branch range at {pc:#x} (delta {delta})");
                    }
                    let base = if is_blr { 0x9400_0000u32 } else { 0x1400_0000u32 };
                    let encoded = base | ((delta as u32) & 0x03FF_FFFF);
                    data[off..off + 4].copy_from_slice(&encoded.to_le_bytes());
                    if is_blr {
                        stats.blr += 1;
                    } else {
                        stats.br += 1;
                    }
                }
            }
            pc += 4;
        }
    }
    Ok(stats)
}

/// Rewrites `image` in place using `link_map` for all objects originating from `archive_name`.
pub fn rewrite_rust_pac_branches(image: &Path, link_map: &Path, archive_name: &str) -> Result<PacRewriteStats> {
    let mut data = std::fs::read(image).with_context(|| image.display().to_string())?;
    let map_bytes = std::fs::read(link_map).with_context(|| link_map.display().to_string())?;
    let map_text = String::from_utf8_lossy(&map_bytes);
    let stats = rewrite_rust_pac_bytes(&mut data, &map_text, archive_name)?;
    std::fs::write(image, &data).with_context(|| image.display().to_string())?;
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_macho(text_fileoff: usize, text_words: &[u32]) -> Vec<u8> {
        let mut data = vec![0u8; text_fileoff + text_words.len() * 4];
        data[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
        data[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds = 1
                                                           // LC_SEGMENT_64 __TEXT at offset 32 (72 bytes)
        data[32..36].copy_from_slice(&0x19u32.to_le_bytes());
        data[36..40].copy_from_slice(&72u32.to_le_bytes());
        data[40..46].copy_from_slice(b"__TEXT");
        data[56..64].copy_from_slice(&0x1000u64.to_le_bytes()); // vmaddr
        data[64..72].copy_from_slice(&0x1000u64.to_le_bytes()); // vmsize
        data[72..80].copy_from_slice(&(text_fileoff as u64).to_le_bytes()); // fileoff
        for (i, w) in text_words.iter().enumerate() {
            data[text_fileoff + i * 4..text_fileoff + (i + 1) * 4].copy_from_slice(&w.to_le_bytes());
        }
        data
    }

    #[test]
    fn rewrites_blr_and_br_from_rust_archive_and_skips_x30_and_non_rust() {
        // 30 trampolines at 0x1000..0x1078 (4 B each), rust fn at 0x1080, objc fn at 0x1090
        let mut words = vec![0xD503_201Fu32; 40]; // NOP
                                                  // rust fn at word 32 (0x1080): blr x8, br x16, blr x30, nop
        words[32] = 0xD63F_0000 | (8 << 5);
        words[33] = 0xD61F_0000 | (16 << 5);
        words[34] = 0xD63F_0000 | (30 << 5);
        // objc fn at word 36 (0x1090): blr x8 (must NOT be rewritten)
        words[36] = 0xD63F_0000 | (8 << 5);

        let mut data = synthetic_macho(0x100, &words);
        let mut map = String::from(
            "# Object files:\n[  1] RustPacBoundary.o\n[  2] libnative_metal_v2_ffi_pac.a(ffi.o)\n[  3] NativeAdrenoMetalV2.o\n\
             # Sections:\n0x00001000\t0x000000A0\t__TEXT\t__text\n# Symbols:\n",
        );
        for r in 0..30u64 {
            map.push_str(&format!("0x{:08x}\t0x00000004\t[  1] _nmb_pac_call_x{r}\n", 0x1000 + r * 4));
        }
        map.push_str("0x00001080\t0x00000010\t[  2] _rust_fn\n");
        map.push_str("0x00001090\t0x00000004\t[  3] _objc_fn\n");

        let stats = rewrite_rust_pac_bytes(&mut data, &map, "libnative_metal_v2_ffi_pac.a").unwrap();
        assert_eq!(stats, PacRewriteStats { blr: 1, br: 1, x30_left: 1, object_count: 1 });

        let w32 = u32::from_le_bytes(data[0x100 + 32 * 4..0x100 + 33 * 4].try_into().unwrap());
        let w33 = u32::from_le_bytes(data[0x100 + 33 * 4..0x100 + 34 * 4].try_into().unwrap());
        let w34 = u32::from_le_bytes(data[0x100 + 34 * 4..0x100 + 35 * 4].try_into().unwrap());
        let w36 = u32::from_le_bytes(data[0x100 + 36 * 4..0x100 + 37 * 4].try_into().unwrap());
        // bl from 0x1080 to _nmb_pac_call_x8 (0x1020): delta = -24 words
        assert_eq!(w32, 0x9400_0000 | ((-24i32 as u32) & 0x03FF_FFFF));
        // b from 0x1084 to _nmb_pac_call_x16 (0x1040): delta = -17 words
        assert_eq!(w33, 0x1400_0000 | ((-17i32 as u32) & 0x03FF_FFFF));
        // blr x30 untouched
        assert_eq!(w34, 0xD63F_0000 | (30 << 5));
        // objc blr x8 untouched
        assert_eq!(w36, 0xD63F_0000 | (8 << 5));
    }
}
