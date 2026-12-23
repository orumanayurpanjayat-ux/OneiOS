// SPDX-License-Identifier: GPL-3.0-or-later

//! Native iPhones share Android's filesystem. The phone tool measures the
//! guest tree once before takeover. Track subsequent writes and frees via the
//! backing filesystem's available blocks, without walking the tree in a syscall.

use super::{Mount, DATA, HARDWARE, PREBOOT, ROOT, UPDATE, XARTS};
use crate::{
    darwin as d,
    global::cbuf,
    identity, path,
    sys::errno,
    trap::{copy_in, copy_out, Sys},
};
use std::io::Read;
use std::os::unix::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::sync::OnceLock;

const BLOCK: u64 = 4096;
const RESERVE: u64 = 2 << 30;
static BUDGET: OnceLock<Budget> = OnceLock::new();

#[derive(Clone, Copy, Debug)]
struct Budget {
    total: u64,
    withheld: u64,
    initial_used: u64,
    system: u64,
    update: u64,
    preboot: u64,
    hardware: u64,
    xarts: u64,
    limit: u64,
}

impl Budget {
    fn parse(record: &str) -> Option<Self> {
        let mut fields = record.split_ascii_whitespace();
        let version = fields.next()?;
        if !matches!(version, "v1" | "v2" | "v3") {
            return None;
        }
        let mut number = || {
            let field = fields.next()?;
            if !field.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            field.parse::<u64>().ok()
        };
        let used = number()?.checked_next_multiple_of(BLOCK)?;
        let baseline = number()? / BLOCK * BLOCK;
        let limit = number()?;
        let mut blocks = || number()?.checked_next_multiple_of(BLOCK);
        let (system, update) = if version == "v1" { (0, 0) } else { (blocks()?, blocks()?) };
        // Older records counted these paths in System or Data. They contribute
        // no *additional* allocation when a caller asks about them separately.
        let (preboot, hardware, xarts) = if version == "v3" { (blocks()?, blocks()?, blocks()?) } else { (0, 0, 0) };
        if fields.next().is_some()
            || system.checked_add(update)?.checked_add(preboot)?.checked_add(hardware)?.checked_add(xarts)? > used
            || used == 0
            || used.checked_add(baseline)? > i64::MAX as u64
        {
            return None;
        }
        let maximum = used + baseline.saturating_sub(RESERVE);
        let total = if limit == 0 { maximum } else { (limit / BLOCK * BLOCK).clamp(used, maximum) };
        Some(Self {
            total,
            withheld: RESERVE + (maximum - total),
            initial_used: used,
            system,
            update,
            preboot,
            hardware,
            xarts,
            limit,
        })
    }

    fn non_data(self) -> u64 {
        self.system + self.update + self.preboot + self.hardware + self.xarts
    }

    fn available(self, host: u64) -> u64 {
        (host.saturating_sub(self.withheld) / BLOCK * BLOCK).min(self.total - self.non_data())
    }
}

/// Read before the first guest fork so even early statfs calls and lazy
/// registry construction in other processes agree on the same capacity.
pub(crate) fn init() {
    if !identity::get().machine().to_bytes().starts_with(b"iPhone") {
        return;
    }
    let mut hp = [0; path::kMax];
    if path::resolve(c"/System/Library/Caches/idroid/oneios-storage", false, &mut hp, None, None) != 0 {
        return;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(std::ffi::OsStr::from_bytes(cbuf(&hp).to_bytes()))
    else {
        return;
    };
    let mut record = String::new();
    if !file.metadata().is_ok_and(|m| m.is_file())
        || file.take(172).read_to_string(&mut record).is_err()
        || record.len() > 171
    {
        return;
    }
    if let Some(budget) = Budget::parse(&record) {
        let _ = BUDGET.set(budget);
        logf!(
            "ikernel: storage: used %llu total %llu available %llu limit %llu reserve %llu system %llu data %llu update %llu bytes",
            budget.initial_used,
            budget.total,
            budget.total - budget.initial_used,
            budget.limit,
            RESERVE,
            budget.non_data() - budget.update,
            budget.initial_used - budget.non_data(),
            budget.update
        );
    }
}

pub(crate) fn capacity() -> Option<u64> {
    BUDGET.get().map(|budget| budget.total)
}

pub(crate) fn has_update_volume() -> bool {
    BUDGET.get().is_some_and(|b| b.update != 0)
}

pub(super) fn space(mount: Mount, host: &libc::statfs) -> (u64, u64, u64) {
    volume_space(mount, host, BUDGET.get())
}

pub(super) fn request_statfs(by_fd: bool, target: u64) -> Result<(Mount, libc::statfs), libc::c_int> {
    let mut guest = [0; path::kMax];
    // SAFETY: statfs consists entirely of integers and fixed-size arrays.
    let mut stats = unsafe { std::mem::zeroed::<libc::statfs>() };
    let rc = if by_fd {
        let e = super::fd_guest_path(target as libc::c_int, &mut guest);
        if e != 0 {
            return Err(e);
        }
        // SAFETY: the descriptor is checked by fstatfs and stats is writable.
        unsafe { libc::fstatfs(target as libc::c_int, &mut stats) }
    } else {
        let mut input = [0; super::K_DARWIN_PATH_MAX];
        let e = super::copy_in_path(target, &mut input);
        if e != 0 {
            return Err(e);
        }
        let mut host = [0; path::kMax];
        let e = path::resolve(cbuf(&input), true, &mut host, Some(&mut guest), None);
        if e != 0 {
            return Err(e);
        }
        // SAFETY: resolve supplied a terminated path and stats is writable.
        unsafe { libc::statfs(cbuf(&host).as_ptr(), &mut stats) }
    };
    if rc != 0 {
        return Err(d::err(errno()));
    }
    Ok((super::mount_of(cbuf(&guest).to_bytes()), stats))
}

// 24B156 deleted, -[CacheDelete getReserveSpaceFromUpdateVolume:]: the
// 96-byte read request returns CACHE_DELETE_EXTRA_SHARED_FREE at offset 64.
// There are no dedicated APFS reservations on the shared Android filesystem.
pub(crate) const APFSIOC_ENTITLED_RESERVE: u32 = 0xc0604a3f;
const RESERVE_WORDS: usize = 12;
fn reserve_reply(operation: u64, available: u64) -> Result<[u64; RESERVE_WORDS], libc::c_int> {
    // Operation 1 sets reservations. Never claim to have reserved host blocks.
    if operation != 0 {
        return Err(d::ENOTSUP_);
    }
    let mut reply = [0; RESERVE_WORDS];
    reply[8] = available;
    Ok(reply)
}

pub(crate) fn reserve_query(by_fd: bool, target: u64, buf: u64) -> Sys {
    let (mount, host) = match request_statfs(by_fd, target) {
        Ok(info) => info,
        Err(e) => return Sys::fail(e),
    };
    if mount.fsid != ROOT.fsid && mount.fsid != DATA.fsid && mount.fsid != UPDATE.fsid {
        return Sys::fail(d::ENOTSUP_);
    }
    let mut request = [0u64; RESERVE_WORDS];
    let size = std::mem::size_of_val(&request);
    if !copy_in(request.as_mut_ptr().cast(), buf, size) {
        return Sys::fail(d::EFAULT_);
    }
    let (_, _, available) = space(mount, &host);
    let reply = match reserve_reply(request[0], available) {
        Ok(words) => words,
        Err(e) => return Sys::fail(e),
    };
    if !copy_out(buf, reply.as_ptr().cast(), size) {
        return Sys::fail(d::EFAULT_);
    }
    Sys::ok(0)
}

// CacheDelete subtracts the System volume's allocation from the container
// size when sizing Data. Only the free pool is common to both volumes.
pub(super) fn used(mount: Mount, total: u64, free: u64) -> u64 {
    volume_used(mount, total, free, BUDGET.get())
}

fn volume_used(mount: Mount, total: u64, free: u64, budget: Option<&Budget>) -> u64 {
    let used = total.saturating_sub(free);
    match (budget, mount.fsid) {
        (Some(b), fsid) if fsid == ROOT.fsid => b.system,
        (Some(b), fsid) if fsid == UPDATE.fsid => b.update,
        (Some(b), fsid) if fsid == PREBOOT.fsid => b.preboot,
        (Some(b), fsid) if fsid == HARDWARE.fsid => b.hardware,
        (Some(b), fsid) if fsid == XARTS.fsid => b.xarts,
        (Some(b), fsid) if fsid == DATA.fsid => used.saturating_sub(b.non_data()),
        _ => used,
    }
}

fn volume_space(mount: Mount, host: &libc::statfs, budget: Option<&Budget>) -> (u64, u64, u64) {
    let bytes = |blocks: u64| blocks.saturating_mul(host.f_bsize as u64);
    let available = bytes(host.f_bavail as u64);
    if let Some(budget) =
        budget.filter(|_| [ROOT, DATA, UPDATE, PREBOOT, HARDWARE, XARTS].iter().any(|volume| volume.fsid == mount.fsid))
    {
        let free = budget.available(available);
        return (budget.total, free, free);
    }
    (bytes(host.f_blocks as u64), bytes(host.f_bfree as u64), available)
}

#[cfg(test)]
mod tests {
    use super::super::{CRYPTEX, DEV};
    use super::*;

    const GIB: u64 = 1 << 30;

    fn budget(cap: u64) -> Budget {
        Budget::parse(&format!("v1 {} {} {cap}\n", 18 * GIB, 22 * GIB)).unwrap()
    }

    #[test]
    fn native_root_and_data_share_only_guest_usage_and_safe_free_space() {
        // SAFETY: zero-initialized statfs contains only integer fields.
        let mut host: libc::statfs = unsafe { std::mem::zeroed() };
        host.f_bsize = 8192;
        host.f_blocks = (492 * GIB / 8192) as _;
        host.f_bfree = (24 * GIB / 8192) as _;
        host.f_bavail = (22 * GIB / 8192) as _;
        let raw = (492 * GIB, 24 * GIB, 22 * GIB);
        for mount in [ROOT, DATA, UPDATE, PREBOOT, HARDWARE, XARTS] {
            assert_eq!(volume_space(mount, &host, None), raw);
            assert_eq!(volume_space(mount, &host, Some(&budget(0))), (38 * GIB, 20 * GIB, 20 * GIB));
            assert_eq!(volume_space(mount, &host, Some(&budget(32 * GIB))), (32 * GIB, 14 * GIB, 14 * GIB));
        }
        for mount in [DEV, CRYPTEX] {
            assert_eq!(volume_space(mount, &host, Some(&budget(0))), raw);
        }
    }

    #[test]
    fn limits_never_hide_existing_files_or_advertise_unavailable_space() {
        let capped = budget(32 * GIB);
        assert_eq!(capped.available(19 * GIB), 11 * GIB);
        assert_eq!(capped.available(7 * GIB), 0);
        assert_eq!(capped.available(50 * GIB), capped.total);
        assert_eq!(budget(100 * GIB).total, 38 * GIB);
        assert_eq!(budget(GIB).total, 18 * GIB);
        assert_eq!(budget(GIB).available(22 * GIB), 0);
        let full = Budget::parse("v1 4097 0 0\n").unwrap();
        assert_eq!(full.total, 8192);
        assert_eq!(full.available(RESERVE + 4095), 0);
        assert_eq!(full.available(RESERVE + 4096), 4096);
    }

    #[test]
    fn update_reserve_query_returns_live_shared_bytes_with_no_dedicated_reservations() {
        let automatic = budget(0);
        let limited = budget(25 * GIB);
        for (b, host, expected) in [
            (automatic, 22 * GIB, 20 * GIB),
            (limited, 22 * GIB, 7 * GIB),
            (limited, 19 * GIB, 4 * GIB),
            (automatic, GIB, 0),
        ] {
            let reply = reserve_reply(0, b.available(host)).unwrap();
            assert_eq!(std::mem::size_of_val(&reply), ((APFSIOC_ENTITLED_RESERVE >> 16) & 0x1fff) as usize);
            assert_eq!(reply[64 / 8], expected);
            assert_eq!(reply.iter().sum::<u64>(), expected);
        }
        assert_eq!(reserve_reply(1, 20 * GIB), Err(d::ENOTSUP_));
    }

    #[test]
    fn cache_delete_can_subtract_system_usage_without_losing_data_capacity() {
        let b = Budget::parse(&format!("v2 {} {} 0 {} {}", 25 * GIB, 22 * GIB, 17 * GIB, GIB)).unwrap();
        assert_eq!(b.total, 45 * GIB);
        for host in [22 * GIB, 20 * GIB, 40 * GIB, GIB] {
            let free = b.available(host);
            let root = volume_used(ROOT, b.total, free, Some(&b));
            let data = volume_used(DATA, b.total, free, Some(&b));
            assert_eq!(root, 17 * GIB);
            let update = volume_used(UPDATE, b.total, free, Some(&b));
            assert_eq!(update, GIB);
            assert_eq!(b.total - root, free + data + update);
            if host == 22 * GIB {
                assert_eq!(data, 7 * GIB);
                assert_eq!(free, 20 * GIB);
            }
            assert_eq!(volume_used(PREBOOT, b.total, free, Some(&b)), 0);
            assert_eq!(volume_used(DATA, b.total, free, None), b.total - free);
        }
    }

    #[test]
    fn space_attribution_adds_each_iphone_volume_once() {
        let fields = [27, 23, 0, 18, 1, 3, 1, 1].map(|n| (n * GIB).to_string());
        let b = Budget::parse(&format!("v3 {}\n", fields.join(" "))).unwrap();
        assert_eq!(b.total, 48 * GIB);
        for host in [23, 21, 31, 1] {
            let available = b.available(host * GIB);
            let used = |mount| volume_used(mount, b.total, available, Some(&b));
            let system = [ROOT, PREBOOT, HARDWARE, XARTS].into_iter().map(used).sum::<u64>();
            assert_eq!(system, 23 * GIB);
            assert_eq!(system + used(DATA) + used(UPDATE) + available, b.total);
            assert_eq!(used(UPDATE), GIB);
        }
    }

    #[test]
    fn malformed_or_impossible_snapshots_use_the_host_fallback() {
        for bad in [
            "",
            "v3 4096 8192 0 0 0 0 0",
            "v3 4096 8192 0 0 0 4096 4096 0",
            "v3 4096 8192 0 0 0 0 4096 18446744073709547520",
            "v2 1 2 3",
            "v2 4096 8192 0 8192 0",
            "v2 4096 8192 0 4096 4096",
            "v1 1 2",
            "v1 1 2 3 4",
            "v1 -1 2 0",
            "v1 0 1 2",
            "v1 18446744073709551615 0 0",
            "v1 4096 18446744073709551615 0",
        ] {
            assert!(Budget::parse(bad).is_none(), "{bad}");
        }
    }
}
