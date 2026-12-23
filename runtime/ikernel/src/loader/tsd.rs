// SPDX-License-Identifier: GPL-3.0-or-later

//! The shared cache's reads of the thread pointer (iDroid #3393, #3605). oneios-fwprep made each
//! `mrs xN, tpidrro_el0` a `mov xN, x18`, and some callers use x18 as a scratch register: then the library takes
//! another value for its thread's data. Each read becomes a branch to a stub that takes the thread pointer from
//! ThreadHost and leaves x18 alone.
//!
//! Which moves were reads is in an index oneios-fwprep writes beside the cache (`write_tsd_index`). A cache prepared
//! before has none: there the moves from x18 in libSystem's components and in the Objective-C runtime are the reads,
//! as only the platform may use x18. Code elsewhere is left alone, and so is corecrypto's, which checks itself.
//!
//! The index names thousands of pages. Written one by one they would be private dirty pages, whose tables every fork
//! copies. A run of them comes from a memory file instead, mapped privately and executable.

use super::{
    alloc_trampoline_near, cbuf, code_sections, encode_b, g_cache_dir, kMrsTpidrEl0, keep_with_cache, map_code,
    patch_pages_words, vm, CacheDir, Global, ThreadHost,
};
use crate::features::{on, Feature};
use std::ffi::CString;
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;

const MOV_FROM_X18: u32 = 0xAA1203E0;
const CORECRYPTO: &[u8] = b"/usr/lib/system/libcorecrypto.dylib";
const STUB_BYTES: usize = 12;
const MAX_SITES: usize = 1 << 20;
/// How far apart two patched pages may be for one run: the pages between are copied too, and every fork copies the
/// list of mappings. On iOS 27.3's first subcache: 61 runs of 8.6 MB together, against 133 of 5 MB without a gap.
const MAX_GAP: u64 = 128 << 10;
const FILE_NAME: &core::ffi::CStr = c"ikernel-tsd";

/// An executable mapping of the cache, and the file it is from.
pub(super) struct ExecMap {
    pub lo: u64,
    pub hi: u64,
    pub file_off: u64,
    pub uuid: [u8; 16],
    pub path: CString,
}

static g_exec_maps: Global<Vec<ExecMap>> = Global::new(Vec::new());

/// The cache's mappings are about to be made again.
pub(super) fn forget_maps() {
    // SAFETY: single-threaded cache setup, as for the loader's other tables.
    unsafe { (*g_exec_maps.get()).clear() };
}

pub(super) fn add_map(map: ExecMap) {
    // SAFETY: as above.
    unsafe { (*g_exec_maps.get()).push(map) };
}

fn exec_maps() -> &'static [ExecMap] {
    // SAFETY: changed only in the single-threaded setup.
    unsafe { &*g_exec_maps.get() }
}

/// What the maps file says of a run of patched pages, as the cache's own file and offset. None: not such a run.
pub fn region_source(name: &[u8], lo: u64, hi: u64) -> Option<(&'static core::ffi::CStr, u64)> {
    if !is_run(name) {
        return None;
    }
    let map = exec_maps().iter().find(|m| lo >= m.lo && hi <= m.hi)?;
    Some((map.path.as_c_str(), map.file_off + (lo - map.lo)))
}

/// The name of a run in the maps file.
pub fn is_run(name: &[u8]) -> bool {
    name.strip_prefix(b"/memfd:").is_some_and(|n| n.starts_with(FILE_NAME.to_bytes()))
}

fn is_tsd_library(name: &[u8]) -> bool {
    if name == b"/usr/lib/libobjc.A.dylib" {
        return true; // objc_autoreleasePoolPush and the tagged pointers' caches
    }
    let Some(rest) = name.strip_prefix(b"/usr/lib/system/") else { return false };
    name != CORECRYPTO && rest.starts_with(b"lib") && rest.ends_with(b".dylib") && !rest.contains(&b'/')
}

fn moved_read(insn: u32) -> Option<u32> {
    let rd = insn & 31;
    (insn & !31 == MOV_FROM_X18 && rd != 18 && rd != 31).then_some(rd)
}

/// The sites (address, register) an index names, or None if it is not this mapping's or any entry is wrong.
fn parse_index(b: &[u8], map: &ExecMap) -> Option<Vec<(u64, u32)>> {
    let word = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
    if b.len() < 32 || &b[..4] != b"TSD1" || b[8..24] != map.uuid || word(24) != map.lo {
        return None;
    }
    let count = u32::from_le_bytes(b[4..8].try_into().unwrap()) as usize;
    if count > MAX_SITES || b.len() != 32 + count * 8 {
        return None;
    }
    let mut last = 0;
    (0..count)
        .map(|i| {
            let entry = word(32 + i * 8);
            let (pc, rd) = (entry >> 5, entry as u32 & 31);
            let good = rd != 31 && pc & 3 == 0 && pc >= map.lo && pc + 4 <= map.hi && pc > last;
            last = pc;
            good.then_some((pc, rd))
        })
        .collect()
}

fn read_index(dir: &core::ffi::CStr, map: &ExecMap) -> Option<Vec<(u64, u32)>> {
    let path = std::path::Path::new(dir.to_str().ok()?).join(format!("idroid-tsd-{:x}", map.lo));
    let file =
        std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut b = Vec::new();
    file.take(32 + 8 * MAX_SITES as u64 + 1).read_to_end(&mut b).ok()?;
    parse_index(&b, map)
}

/// The stub at `at` for the read of the thread pointer into x`rd` at `site`, and the site's branch to it. Nothing but
/// x`rd` changes.
fn emit_stub(at: u64, site: u64, rd: u32) -> Option<([u32; 3], u32)> {
    const OFF: u32 = core::mem::offset_of!(ThreadHost, tsd) as u32;
    const _: () = assert!(OFF % 8 == 0 && OFF / 8 < 4096);
    let (mut there, mut back) = (0, 0);
    if !encode_b(site, at, &mut there) || !encode_b(at + 8, site + 4, &mut back) {
        return None;
    }
    let load = 0xF9400000 | ((OFF / 8) << 10) | (rd << 5) | rd; // ldr xN, [xN, #tsd]
    Some(([kMrsTpidrEl0 | rd, load, back], there))
}

/// The code of a stub region at `region` for `sites`, and the sites' branches. None: one is out of reach.
fn stub_region(region: u64, sites: &[(u64, u32)]) -> Option<(Vec<u8>, Vec<(u64, u32)>)> {
    let mut code = Vec::with_capacity(sites.len() * STUB_BYTES);
    let mut branches = Vec::with_capacity(sites.len());
    for &(site, rd) in sites {
        let (stub, branch) = emit_stub(region + code.len() as u64, site, rd)?;
        stub.iter().for_each(|w| code.extend_from_slice(&w.to_le_bytes()));
        branches.push((site, branch));
    }
    Some((code, branches))
}

/// The runs of `patches` (sorted) that share a copy, as index ranges. None goes through `keep`.
fn runs(patches: &[(u64, u32)], keep: &vm::Range) -> Vec<core::ops::Range<usize>> {
    let mut out: Vec<core::ops::Range<usize>> = Vec::new();
    for i in 0..patches.len() {
        if let Some(run) = out.last_mut() {
            let (from, to) = (vm::round_up(patches[i - 1].0 + 4), vm::round_down(patches[i].0));
            if to <= from + MAX_GAP && !(from <= keep.lo && to >= keep.hi && keep.hi > keep.lo) {
                run.end = i + 1;
                continue;
            }
        }
        out.push(i..i + 1);
    }
    out
}

/// Maps a patched copy of the pages of `patches` over them, all in `lo..hi`. False: nothing changed (no executable
/// memory files here, no room, or the guest's file size limit, past which a write is a signal).
fn map_run(patches: &[(u64, u32)], bounds: &vm::Range, keep: &vm::Range) -> bool {
    let (Some(first), Some(last)) = (patches.first(), patches.last()) else { return true };
    let (lo, hi) = (vm::round_down(first.0), vm::round_up(last.0 + 4));
    let size = (hi - lo) as usize;
    if lo < bounds.lo || hi > bounds.hi || (lo < keep.hi && hi > keep.lo) {
        return false;
    }
    // SAFETY: lo..hi is inside a mapping of the cache, which stays mapped; no other thread runs yet.
    let lost = unsafe {
        let mut limit: libc::rlimit = core::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit) != 0 || size as u64 > limit.rlim_cur as u64 {
            return false;
        }
        let mut code = core::slice::from_raw_parts(lo as *const u8, size).to_vec();
        for &(at, word) in patches {
            let at = (at - lo) as usize;
            code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
        let fd = libc::syscall(libc::SYS_memfd_create, FILE_NAME.as_ptr(), 1 /* MFD_CLOEXEC */) as libc::c_int;
        if fd < 0 {
            return false;
        }
        let rx = libc::PROT_READ | libc::PROT_EXEC;
        let map = if libc::write(fd, code.as_ptr().cast(), size) == size as isize {
            libc::mmap(core::ptr::null_mut(), size, rx, libc::MAP_PRIVATE, fd, 0)
        } else {
            libc::MAP_FAILED
        };
        if map == libc::MAP_FAILED {
            libc::close(fd);
            return false;
        }
        let at = lo as *mut libc::c_void;
        let moved = vm::move_mapping(map, size as u64, lo);
        if !moved {
            libc::munmap(map, size);
        }
        // Where the move failed, the destination may be gone already.
        let lost = !moved && libc::mmap(at, size, rx, libc::MAP_PRIVATE | libc::MAP_FIXED, fd, 0) == libc::MAP_FAILED;
        libc::close(fd);
        lost
    };
    if lost {
        fatal!("ikernel: the thread pointer's pages at %#llx are not mapped", lo as core::ffi::c_ulonglong);
    }
    super::clear_cache(lo, hi);
    true
}

/// Gives each of `sites` (sorted) its stub, in one region or, where no free range is near all of them, in several.
/// Returns how many have one.
fn patch(sites: &[(u64, u32)], map: Option<&ExecMap>, keep: &vm::Range) -> usize {
    let (Some(first), Some(last)) = (sites.first(), sites.last()) else { return 0 };
    let len = vm::round_up((sites.len() * STUB_BYTES) as u64);
    let region = alloc_trampoline_near(first.0, last.0 + 4, len);
    let made = (region != 0).then(|| stub_region(region, sites)).flatten();
    let Some((code, branches)) = made else {
        if sites.len() < 64 {
            return 0;
        }
        let (a, b) = sites.split_at(sites.len() / 2);
        return patch(a, map, keep) + patch(b, map, keep);
    };
    if !map_code(region, &code, len) {
        return 0;
    }
    keep_with_cache(region, len);
    let mut left = Vec::new();
    match map {
        Some(map) => {
            let bounds = vm::Range { lo: map.lo, hi: map.hi };
            for run in runs(&branches, keep) {
                if !map_run(&branches[run.clone()], &bounds, keep) {
                    left.extend_from_slice(&branches[run]);
                }
            }
        }
        None => left = branches,
    }
    patch_pages_words(&mut left);
    sites.len()
}

/// Every read of the thread pointer in the cache just mapped.
pub(super) fn patch_shared_cache(images: &[(u64, &[u8])]) {
    if !on(Feature::TsdReads) {
        return;
    }
    // SAFETY: set by map_shared_cache before.
    let Some(dir) = CacheDir::resolve(cbuf(unsafe { &*g_cache_dir.get() })) else { return };
    let text = |address| code_sections(address).into_iter().map(|(at, words)| (at, words));
    let keep = images.iter().find(|(_, name)| *name == CORECRYPTO).map_or(vm::Range { lo: 0, hi: 0 }, |&(at, _)| {
        let ends = text(at).fold((u64::MAX, 0), |(lo, hi), (at, w)| (lo.min(at), hi.max(at + w.len() as u64 * 4)));
        vm::Range { lo: vm::round_down(ends.0.min(ends.1)), hi: vm::round_up(ends.1) }
    });
    let (mut total, mut indexed) = (0, 0);
    for map in exec_maps() {
        if let Some(mut sites) = read_index(cbuf(&dir.host), map) {
            // SAFETY: each site is inside the mapping.
            let live = |pc: u64| unsafe { *(pc as *const u32) };
            // A code patch may have replaced one since.
            sites.retain(|&(pc, rd)| (pc < keep.lo || pc >= keep.hi) && live(pc) == MOV_FROM_X18 | rd);
            total += patch(&sites, Some(map), &keep);
            indexed += 1;
            continue;
        }
        for &(address, _) in images.iter().filter(|&&(at, n)| at >= map.lo && at < map.hi && is_tsd_library(n)) {
            let mut sites: Vec<(u64, u32)> = text(address)
                .filter(|&(at, words)| at & 3 == 0 && at >= map.lo && at + words.len() as u64 * 4 <= map.hi)
                .flat_map(|(at, words)| words.iter().enumerate().map(move |(i, &w)| (at + i as u64 * 4, w)))
                .filter_map(|(pc, w)| moved_read(w).map(|rd| (pc, rd)))
                .collect();
            sites.sort_unstable();
            sites.dedup();
            total += patch(&sites, None, &keep);
        }
    }
    ilog!(
        kLoad,
        "thread pointer: %zu reads in the shared cache have a stub (%zu of %zu mappings indexed)",
        total,
        indexed as usize,
        exec_maps().len()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map_at(lo: u64, hi: u64) -> ExecMap {
        let path = CString::new("/cache/dyld_shared_cache_arm64e.01").unwrap();
        ExecMap { lo, hi, file_off: 0x8000, uuid: *b"0123456789abcdef", path }
    }

    fn index(map: &ExecMap, entries: &[u64]) -> Vec<u8> {
        let mut b = b"TSD1".to_vec();
        b.extend((entries.len() as u32).to_le_bytes());
        b.extend(map.uuid);
        b.extend(map.lo.to_le_bytes());
        entries.iter().for_each(|e| b.extend(e.to_le_bytes()));
        b
    }

    #[test]
    fn one_wrong_entry_refuses_the_index() {
        let map = map_at(0x1_8000_0000, 0x1_8010_0000);
        let at = |pc: u64, rd: u64| (map.lo + pc) << 5 | rd;
        let good = index(&map, &[at(0, 8), at(0x40, 18)]);
        assert_eq!(parse_index(&good, &map), Some(vec![(map.lo, 8), (map.lo + 0x40, 18)]));
        assert_eq!(parse_index(&index(&map, &[]), &map), Some(vec![]), "an index without reads is an answer");
        for bad in [at(2, 1), at(0x40, 31), at(0x10_0000, 1), (map.lo - 4) << 5, u64::MAX] {
            assert_eq!(parse_index(&index(&map, &[bad]), &map), None, "{bad:#x}");
        }
        assert_eq!(parse_index(&index(&map, &[at(0x40, 1), at(0x40, 1)]), &map), None);
        assert_eq!(parse_index(&good[..good.len() - 1], &map), None);
        for at in [0, 8, 24] {
            let mut other = good.clone();
            other[at] ^= 1;
            assert_eq!(parse_index(&other, &map), None, "byte {at}");
        }
    }

    #[test]
    fn a_stub_changes_the_read_s_register_only() {
        let (site, at) = (0x1_8000_1000u64, 0x1_8400_0000u64);
        let (stub, there) = emit_stub(at, site, 9).unwrap();
        let target = |pc: u64, w: u32| pc.wrapping_add_signed(i64::from((w << 6) as i32 >> 6) * 4);
        assert_eq!((there >> 26, target(site, there)), (5, at));
        // mrs x9, tpidr_el0; ldr x9, [x9, #16]; b site + 4
        assert_eq!(stub[..2], [0xD53BD049, 0xF9400929]);
        assert_eq!((stub[2] >> 26, target(at + 8, stub[2])), (5, site + 4));
        assert_eq!(emit_stub(site + (1 << 27), site, 9), None);
        assert_eq!(stub_region(at, &[(site, 1), (site + 8, 2)]).unwrap().0.len(), 24);
    }

    #[test]
    fn only_the_platform_s_libraries_are_searched_without_an_index() {
        for yes in ["/usr/lib/libobjc.A.dylib", "/usr/lib/system/libsystem_malloc.dylib"] {
            assert!(is_tsd_library(yes.as_bytes()), "{yes}");
        }
        for no in ["/usr/lib/system/libcorecrypto.dylib", "/usr/lib/libc++.1.dylib", "/usr/lib/system/x/liba.dylib"] {
            assert!(!is_tsd_library(no.as_bytes()), "{no}");
        }
        assert_eq!([0xAA1203E8, 0xAA1203F2, 0xAA1203FF, 0xAA1103E8].map(moved_read), [Some(8), None, None, None]);
    }

    #[test]
    fn runs_join_near_pages_but_not_across_the_self_checked_code() {
        let p = |page: u64| (page * vm::kPage, 0u32);
        let sites = [p(1), p(2), p(8), p(40)];
        assert_eq!(runs(&sites, &vm::Range { lo: 0, hi: 0 }), [0..3, 3..4]);
        assert_eq!(runs(&sites, &vm::Range { lo: 4 * vm::kPage, hi: 5 * vm::kPage }), [0..2, 2..3, 3..4]);
    }

    #[test]
    fn a_run_is_a_patched_private_copy_and_keeps_its_file_s_name() {
        let size = 6 * vm::kPage;
        // SAFETY: a fresh anonymous mapping of the test's, aligned below.
        let raw = unsafe {
            let prot = libc::PROT_READ | libc::PROT_WRITE;
            let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
            libc::mmap(core::ptr::null_mut(), (size + vm::kPage) as usize, prot, flags, -1, 0)
        };
        assert_ne!(raw, libc::MAP_FAILED);
        let lo = vm::round_up(raw as u64);
        let word = |at: u64| unsafe { ((lo + at) as *mut u32).read_volatile() };
        for at in (0..size).step_by(4) {
            // SAFETY: inside the mapping.
            unsafe { ((lo + at) as *mut u32).write_volatile(at as u32) };
        }
        let (bounds, none) = (vm::Range { lo, hi: lo + size }, vm::Range { lo: 0, hi: 0 });
        let (a, b) = (vm::kPage + 8, 3 * vm::kPage + 4);
        let patches = [(lo + a, 0xAAAA), (lo + b, 0xBBBB)];
        assert!(!map_run(&patches, &vm::Range { lo: lo + 2 * vm::kPage, ..bounds }, &none), "out of the mapping");
        assert!(!map_run(&patches, &bounds, &vm::Range { lo: lo + 2 * vm::kPage, hi: lo + 3 * vm::kPage }));
        assert_eq!(word(a), a as u32);
        assert!(map_run(&patches, &bounds, &none));
        for at in (0..size).step_by(4) {
            let want = if at == a { 0xAAAA } else { u64::from(at == b) * 0xBBBB + u64::from(at != b) * at };
            assert_eq!(u64::from(word(at)), want, "{at:#x}");
        }
        let maps = std::fs::read_to_string("/proc/self/maps").unwrap();
        let line = maps.lines().find(|l| l.starts_with(&format!("{:x}-", lo + vm::kPage))).unwrap();
        assert!(line.contains("r-xp"), "{line}");
        let name = &line[line.find('/').unwrap()..];
        add_map(map_at(lo, lo + size));
        let (path, off) = region_source(name.as_bytes(), lo + vm::kPage, lo + 4 * vm::kPage).unwrap();
        assert_eq!((path.to_bytes(), off), (&b"/cache/dyld_shared_cache_arm64e.01"[..], 0x8000 + vm::kPage));
        assert_eq!(region_source(b"/memfd:other", lo, lo + vm::kPage), None);
        // SAFETY: the test's mapping.
        unsafe { libc::munmap(raw, (size + vm::kPage) as usize) };
    }
}
