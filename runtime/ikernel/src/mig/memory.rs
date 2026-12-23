// SPDX-License-Identifier: GPL-3.0-or-later

//! Task memory flavors and memorystatus_available_memory use the same RSS and
//! host headroom sample. The reported budget never changes host pressure policy.

use core::cell::Cell;
use core::ffi::CStr;

use crate::{bsd_sysctl, global::cbuf, ipc, proc, vm};

#[derive(Clone, Copy, Default)]
struct Usage {
    virtual_size: u64,
    rss: u64,
    peak: u64,
    remaining: u64,
}

fn task_limit_bytes(total: u64) -> u64 {
    (total / 2).max(1536 << 20)
}

/// Default footprint in MiB, before subtracting live RSS or host pressure.
pub(crate) fn default_task_limit_mb() -> u64 {
    (task_limit_bytes(bsd_sysctl::memsize().max(0) as u64) >> 20).min(i32::MAX as u64)
}

fn remaining(total: u64, rss: u64, available: u64, reserve: u64) -> u64 {
    task_limit_bytes(total).saturating_sub(rss).min(available.saturating_sub(reserve))
}

fn read_proc<'a>(path: &CStr, buf: &'a mut [u8]) -> &'a [u8] {
    // SAFETY: valid path, read into the caller's buffer and close only our fd.
    unsafe {
        let fd = libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            return &[];
        }
        let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
        libc::close(fd);
        &buf[..n.max(0) as usize]
    }
}

fn kb_field(buf: &[u8], key: &[u8]) -> Option<u64> {
    buf.split(|&c| c == b'\n').find_map(|line| {
        let value = core::str::from_utf8(line.strip_prefix(key)?).ok()?;
        value.split_ascii_whitespace().next()?.parse::<u64>().ok()?.checked_mul(1024)
    })
}

// Each capacity selects a complete XNU revision. Event counters without a
// Darwin equivalent stay zero. In particular, Cached overlaps Active and
// Inactive, and must never be added into the wired count.
fn pack_host_vm(info: &[u8], wide: bool, out: &mut [i32]) -> Option<u32> {
    let revisions = if wide { [40, 38, 24] } else { [15, 14, 12] };
    let count = revisions.into_iter().find(|&n| n <= out.len())?;
    let mut snapshot = [0u32; 40];
    let mut have = 0u8;
    for line in info.split(|&c| c == b'\n') {
        let mut fields = core::str::from_utf8(line).ok()?.split_ascii_whitespace();
        let Some(key) = fields.next() else { continue };
        let index = match key {
            "MemFree:" => 0,
            "Active:" => 1,
            "Inactive:" => 2,
            "Unevictable:" | "SUnreclaim:" | "KernelStack:" | "PageTables:" => 3,
            "Active(file):" | "Inactive(file):" => 34,
            "Active(anon):" | "Inactive(anon):" => 35,
            _ => continue,
        };
        let kb = fields.next()?.parse::<u64>().ok()?;
        if fields.next() != Some("kB") {
            return None;
        }
        let pages = u32::try_from(kb / (vm::kPage / 1024)).ok()?;
        snapshot[index] = snapshot[index].checked_add(pages)?;
        if index < 3 {
            have |= 1 << index;
        }
    }
    if have != 7 {
        return None;
    }
    for (dst, word) in out[..count].iter_mut().zip(snapshot) {
        *dst = word as i32;
    }
    Some(count as u32)
}

pub(super) fn host_vm(wide: bool, out: &mut [i32]) -> Option<u32> {
    if out.len() < if wide { 24 } else { 12 } {
        return None;
    }
    let mut info = [0u8; 4096];
    pack_host_vm(read_proc(c"/proc/meminfo", &mut info), wide, out)
}

/// Count one resident guest page whenever any of its host pages is in RAM.
/// Never fault a page in to measure it. Recurse callers bound their scan.
pub(super) fn resident_pages(lo: u64, hi: u64, limit: u64) -> u32 {
    // SAFETY: sysconf has no pointer arguments.
    let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64;
    if !(4096..=vm::kPage).contains(&page) || vm::kPage % page != 0 || hi <= lo {
        return 0;
    }
    let per = (vm::kPage / page) as usize;
    let mut cur = vm::round_down(lo);
    let end = vm::round_up(hi).min(cur.saturating_add(limit));
    let mut resident = 0;
    let mut bits = [0u8; 1024];
    while cur < end {
        let len = (end - cur).min(bits.len() as u64 * page);
        let n = len.div_ceil(page) as usize;
        // SAFETY: mincore checks the mapping and writes one byte per host page.
        if unsafe { libc::mincore(cur as *mut _, len as usize, bits.as_mut_ptr().cast()) } != 0 {
            break;
        }
        resident += bits[..n].chunks(per).filter(|chunk| chunk.iter().any(|&b| b & 1 != 0)).count() as u32;
        cur += len;
    }
    resident
}

fn available_bytes() -> u64 {
    let mut buf = [0; 512];
    let info = read_proc(c"/proc/meminfo", &mut buf);
    if let Some(bytes) = kb_field(info, b"MemAvailable:").or_else(|| kb_field(info, b"MemFree:")) {
        return bytes;
    }
    // SAFETY: sysinfo writes to a local. Leave no spare budget if both sources fail.
    unsafe {
        let mut info: libc::sysinfo = core::mem::zeroed();
        if libc::sysinfo(&mut info) != 0 {
            return 0;
        }
        (info.freeram as u64).saturating_mul(info.mem_unit as u64)
    }
}

fn sample(host_pid: i32) -> Option<Usage> {
    let mut path = [0u8; 48];
    let mut buf = [0; 2048];
    let mut read = |file: &CStr, buf: &mut [u8]| {
        // SAFETY: both format arguments match and the destination is bounded.
        unsafe {
            libc::snprintf(path.as_mut_ptr().cast(), path.len(), c"/proc/%d/%s".as_ptr(), host_pid, file.as_ptr());
        }
        read_proc(cbuf(&path), buf).len()
    };
    let n = read(c"status", &mut buf);
    let status = &buf[..n];
    let mut size = kb_field(status, b"VmSize:").unwrap_or(0);
    let peak = kb_field(status, b"VmHWM:").unwrap_or(0);
    let rss = if let Some(bytes) = kb_field(status, b"VmRSS:") {
        bytes
    } else {
        let n = read(c"statm", &mut buf);
        let mut fields = core::str::from_utf8(&buf[..n]).ok()?.split_ascii_whitespace();
        // SAFETY: sysconf has no precondition. statm uses host pages.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
        size = fields.next()?.parse::<u64>().ok()?.checked_mul(page)?;
        fields.next()?.parse::<u64>().ok()?.checked_mul(page)?
    };
    // Remote host VmSize includes the full PROT_NONE guest reservation.
    Some(Usage {
        virtual_size: size.saturating_sub(vm::kGuestHi - vm::kGuestLo).max(rss),
        rss,
        peak: peak.max(rss),
        remaining: remaining(bsd_sysctl::memsize().max(0) as u64, rss, available_bytes(), vm::return_reserve()),
    })
}

thread_local! {
    // A fork inherits thread-local memory but has a new host pid. A short cache
    // avoids opening procfs files on every call without a lock across traps.
    static RECENT: Cell<Option<(i32, u64, Usage)>> = const { Cell::new(None) };
}

fn self_usage() -> Option<Usage> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime writes to a local and getpid has no precondition.
    let pid = unsafe {
        libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut ts);
        libc::getpid()
    };
    let now = ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000;
    let mut usage = RECENT.with(|cache| {
        if let Some((owner, at, value)) = cache.get() {
            if owner == pid && now != 0 && now.wrapping_sub(at) < 50 {
                return Some(value);
            }
        }
        let value = sample(pid)?;
        cache.set(Some((pid, now, value)));
        Some(value)
    })?;
    usage.virtual_size = vm::mapped_bytes().max(usage.rss);
    Some(usage)
}

pub(crate) fn self_limit_bytes_remaining() -> u64 {
    self_usage().map_or(0, |usage| usage.remaining)
}

pub(super) fn task_info(task: i32, flavor: i32, out: &mut [i32]) -> u32 {
    let local = task == ipc::current_task();
    let usage = if local {
        self_usage()
    } else {
        let pid = ipc::pid_of_task(task);
        if pid < 0 {
            return 0;
        }
        let host_pid = proc::host_pid_of(pid);
        if host_pid <= 0 {
            return 0;
        }
        sample(host_pid)
    };
    let Some(usage) = usage else { return 0 };
    let mut times = [0; 4];
    if local && !matches!(flavor, 22 | 23) {
        // SAFETY: getrusage writes to a local.
        unsafe {
            let mut ru: libc::rusage = core::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut ru);
            times = [
                ru.ru_utime.tv_sec as i32,
                ru.ru_utime.tv_usec as i32,
                ru.ru_stime.tv_sec as i32,
                ru.ru_stime.tv_usec as i32,
            ];
        }
    }
    pack(flavor, usage, times, out)
}

// Darwin task_info.h uses pack(4). Indices below are 32-bit words, including
// unaligned 64-bit fields in legacy TASK_BASIC_INFO. Return only the requested prefix.
fn pack(flavor: i32, usage: Usage, times: [i32; 4], out: &mut [i32]) -> u32 {
    fn put(words: &mut [i32], index: usize, value: u64) {
        words[index] = value as i32;
        words[index + 1] = (value >> 32) as i32;
    }
    let mut w = [0i32; 93];
    let count = match flavor {
        4 => {
            w[1] = usage.virtual_size.min(u32::MAX as u64) as i32;
            w[2] = usage.rss.min(u32::MAX as u64) as i32;
            w[3..7].copy_from_slice(&times);
            w[7] = 1;
            8
        }
        5 | 18 => {
            put(&mut w, 1, usage.virtual_size);
            put(&mut w, 3, usage.rss);
            w[5..9].copy_from_slice(&times);
            w[9] = 1;
            10
        }
        20 => {
            put(&mut w, 0, usage.virtual_size);
            put(&mut w, 2, usage.rss);
            put(&mut w, 4, usage.peak);
            w[6..10].copy_from_slice(&times);
            w[10] = 1;
            12
        }
        22 | 23 => {
            put(&mut w, 0, usage.virtual_size);
            w[2] = 256; // upstream region-count estimate
            w[3] = vm::kPage as i32;
            put(&mut w, 4, usage.rss);
            put(&mut w, 6, usage.peak);
            put(&mut w, 12, usage.rss); // internal
            put(&mut w, 14, usage.peak);
            put(&mut w, 36, usage.rss); // phys_footprint
            put(&mut w, 38, vm::kGuestLo);
            put(&mut w, 40, vm::kGuestHi);
            put(&mut w, 42, usage.peak); // ledger_phys_footprint_peak
            put(&mut w, 84, usage.remaining);
            93
        }
        _ => return 0,
    };
    let n = out.len().min(count);
    out[..n].copy_from_slice(&w[..n]);
    n as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(w: &[i32], i: usize) -> u64 {
        w[i] as u32 as u64 | ((w[i + 1] as u64) << 32)
    }

    #[test]
    fn occupancy_uses_guest_pages_and_no_double_counting() {
        let input=b"MemFree: 33 kB\nActive: 64 kB\nInactive: 48 kB\nCached: 1024 kB\nUnevictable: 16 kB\nSUnreclaim: 32 kB\nKernelStack: 16 kB\nPageTables: 48 kB\nActive(file): 16 kB\nInactive(file): 32 kB\nActive(anon): 48 kB\nInactive(anon): 16 kB\n";
        let mut out = [-1; 41];
        assert_eq!(pack_host_vm(input, false, &mut out), Some(15));
        assert_eq!(&out[..4], &[2, 4, 3, 7]);
        assert_eq!(&out[4..15], &[0; 11]);
        assert_eq!(out[15], -1);
        assert_eq!(pack_host_vm(input, true, &mut out), Some(40));
        assert_eq!(&out[34..36], &[3, 4]);
        assert_eq!(out[40], -1);
        assert_eq!(pack_host_vm(b"MemFree: 32 kB\nActive: 16 kB", true, &mut out), None);
        assert_eq!(pack_host_vm(b"MemFree: 32 kB\nActive: 16 kB\nInactive: 30", false, &mut out), None);
    }

    #[test]
    fn host_availability_reserve_and_task_limit_all_bound_the_budget() {
        const M: u64 = 1 << 20;
        let data = b"XVmRSS: 55 kB\nVmRSS:\t  123 kB\nVmHWM: 18446744073709551615 kB\n";
        assert_eq!(kb_field(data, b"VmRSS:"), Some(123 * 1024));
        assert_eq!(kb_field(data, b"VmHWM:"), None);
        assert_eq!(remaining(12_288 * M, 100 * M, 2048 * M, 1792 * M), 256 * M);
        assert_eq!(remaining(12_288 * M, 100 * M, 128 * M, 1792 * M), 0);
        assert_eq!(remaining(12_288 * M, 6145 * M, 8192 * M, 1792 * M), 0);
        assert_eq!(remaining(12_288 * M, 144 * M, 8192 * M, 1792 * M), 6000 * M);
        assert_eq!(remaining(2048 * M, 36 * M, 2048 * M, 0), 1500 * M);
    }

    #[test]
    fn basic_and_vm_info_respect_packed_offsets_and_short_counts() {
        let u = Usage { virtual_size: 10 << 30, rss: (5 << 30) + 42, peak: 6 << 30, remaining: (4 << 30) + 3 };
        for (flavor, len) in [(4, 8), (5, 10), (18, 10), (20, 12), (22, 93), (23, 93)] {
            let mut out = [-1; 96];
            assert_eq!(pack(flavor, u, [1, 2, 3, 4], &mut out), len);
            assert_eq!(out[len as usize], -1);
            match flavor {
                4 => assert_eq!(&out[..8], &[0, -1, -1, 1, 2, 3, 4, 1]),
                5 | 18 => assert_eq!((value(&out, 1), value(&out, 3), out[9]), (u.virtual_size, u.rss, 1)),
                20 => assert_eq!((value(&out, 0), value(&out, 2), value(&out, 4)), (u.virtual_size, u.rss, u.peak)),
                _ => {
                    assert_eq!(out[3], vm::kPage as i32);
                    assert_eq!((value(&out, 36), value(&out, 42), value(&out, 84)), (u.rss, u.peak, u.remaining));
                    assert_eq!((value(&out, 38), value(&out, 40)), (vm::kGuestLo, vm::kGuestHi));
                }
            }
            let mut short = [-1; 4];
            assert_eq!(pack(flavor, u, [1, 2, 3, 4], &mut short[..3]), 3);
            assert_eq!(&short[..3], &out[..3]);
            assert_eq!(short[3], -1);
        }
    }

    #[test]
    fn current_task_and_syscall_share_the_same_sample() {
        let mut out = [0; 93];
        let usage = self_usage().unwrap();
        assert!(usage.rss > 0 && usage.peak >= usage.rss && usage.virtual_size >= usage.rss);
        assert_eq!(super::super::task_info(ipc::current_task(), 22, &mut out, 128), 93);
        assert_eq!(value(&out, 84), self_limit_bytes_remaining());
        assert_eq!(value(&out, 36), value(&out, 4));
    }
}
