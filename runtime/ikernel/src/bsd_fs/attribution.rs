// SPDX-License-Identifier: GPL-3.0-or-later

//! SpaceAttribution on the single-Data native iPhone. On 24B156
//! SAHelper.isSAFSupported checks clone mapping on /private/var and
//! /private/var/mobile before it opens either Mach listener.

use super::{storage, Mount, DATA, HARDWARE, PREBOOT, ROOT, UPDATE, XARTS};
use crate::{
    darwin as d,
    trap::{copy_in, copy_out, Sys},
};

mod dir_stats;

const CLONE_MAPPING: u32 = 0x0400_0000;
const APFSIOC_GET_VOLUME_ROLE: u32 = 0x4002_4a6c;
const APFSIOC_DIR_STATS_OP: u32 = 0xc110_4a71;
const APFSIOC_CLONE_MAPPING: u32 = 0xc038_4a74;
const APFSIOC_CLONEGROUP_ITERATE: u32 = 0xc068_4a87;

// Match the volume roles from fwprep's V54 registry and the APFS container
// user client. A role is a 16-bit value, not a BSD minor number.
fn role(mount: Mount) -> Option<u16> {
    match mount.fsid {
        id if id == ROOT.fsid => Some(0x01),
        id if id == DATA.fsid => Some(0x40),
        id if id == PREBOOT.fsid => Some(0x10),
        id if id == UPDATE.fsid => Some(0xc0),
        id if id == XARTS.fsid => Some(0x100),
        id if id == HARDWARE.fsid => Some(0x140),
        _ => None,
    }
}

fn maps_copies(mount: Mount, host: &libc::statfs) -> bool {
    // Linux magic.h. Our clonefile fallback creates independent copies on
    // these backings. Hard links share an inode, not an APFS clone group.
    // On reflink filesystems an empty map would underreport shared extents.
    const F2FS: u32 = 0xf2f5_2010;
    const EXT4: u32 = 0xef53;
    role(mount).is_some() && matches!(host.f_type as u32, F2FS | EXT4)
}

pub(super) fn capabilities(mount: Mount, host: &libc::statfs) -> u32 {
    if storage::capacity().is_some() && maps_copies(mount, host) {
        CLONE_MAPPING
    } else {
        0
    }
}

pub(crate) fn request(req: u32, by_fd: bool, target: u64, buf: u64) -> Option<Sys> {
    if !matches!(
        req,
        APFSIOC_GET_VOLUME_ROLE | APFSIOC_CLONE_MAPPING | APFSIOC_DIR_STATS_OP | APFSIOC_CLONEGROUP_ITERATE
    ) || storage::capacity().is_none()
    {
        return None;
    }
    if req == APFSIOC_DIR_STATS_OP {
        return Some(dir_stats::request(by_fd, target, buf));
    }
    if req == APFSIOC_CLONEGROUP_ITERATE {
        return Some(Sys::fail(d::ENOTSUP_));
    }
    Some(match storage::request_statfs(by_fd, target) {
        Ok((mount, host)) => reply(req, mount, &host, buf),
        Err(err) => Sys::fail(err),
    })
}

fn reply(req: u32, mount: Mount, host: &libc::statfs, buf: u64) -> Sys {
    let copied = match req {
        APFSIOC_GET_VOLUME_ROLE => {
            let Some(value) = role(mount) else { return Sys::fail(d::ENOTSUP_) };
            copy_out(buf, value.to_le_bytes().as_ptr().cast(), 2)
        }
        APFSIOC_CLONE_MAPPING if maps_copies(mount, host) => {
            // Version 1 has an in/out byte count at 44 and a caller-owned
            // array pointer at 48. End the enumeration without overwriting
            // the request cursor, options or pointer, or touching the array.
            let mut data = [0u8; 56];
            if !copy_in(data.as_mut_ptr().cast(), buf, data.len()) {
                return Sys::fail(d::EFAULT_);
            }
            if data[..4] != 1u32.to_le_bytes() {
                return Sys::fail(d::EINVAL_);
            }
            copy_out(buf + 44, 0u32.to_le_bytes().as_ptr().cast(), 4)
        }
        _ => return Sys::fail(d::ENOTSUP_),
    };
    if copied {
        Sys::ok(0)
    } else {
        Sys::fail(d::EFAULT_)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bsd_fs::{CRYPTEX, DEV},
        vm,
    };

    fn backing(kind: u32) -> libc::statfs {
        // SAFETY: statfs has only integer fields and fixed-size arrays.
        let mut host = unsafe { std::mem::zeroed::<libc::statfs>() };
        host.f_type = kind as _;
        host
    }

    #[test]
    fn clone_map_only_covers_known_copy_backings_and_registry_volumes() {
        for kind in [0xf2f5_2010, 0xef53] {
            let host = backing(kind);
            for (mount, expected) in
                [(ROOT, 1), (DATA, 0x40), (PREBOOT, 0x10), (UPDATE, 0xc0), (XARTS, 0x100), (HARDWARE, 0x140)]
            {
                assert!(maps_copies(mount, &host));
                assert_eq!(role(mount), Some(expected));
            }
            for mount in [DEV, CRYPTEX] {
                assert!(!maps_copies(mount, &host));
                assert_eq!(role(mount), None);
            }
        }
        for kind in [0, 0x9123_683e, 0x5846_5342] {
            assert!(!maps_copies(DATA, &backing(kind)));
            assert_eq!(reply(APFSIOC_CLONE_MAPPING, DATA, &backing(kind), 0), Sys::fail(d::ENOTSUP_));
        }
    }

    #[test]
    fn clone_mapping_preserves_the_callers_descriptor_and_returns_no_shared_records() {
        let host = backing(0xf2f5_2010);
        assert_eq!(reply(APFSIOC_CLONE_MAPPING, DATA, &host, 0), Sys::fail(d::EFAULT_));
        assert_eq!(reply(APFSIOC_GET_VOLUME_ROLE, DATA, &host, 0), Sys::fail(d::EFAULT_));
        // SAFETY: private anonymous page addressed through Darwin copyin/out.
        unsafe {
            let page = libc::mmap(
                (vm::kGuestLo + 0x1870000) as *mut _,
                vm::kPage as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            let buf = page as u64;
            assert!(vm::range_in_guest(buf, vm::kPage));
            let mut expected = [0x5au8; 56];
            page.cast::<[u8; 56]>().write(expected);
            assert_eq!(reply(APFSIOC_CLONE_MAPPING, DATA, &host, buf), Sys::fail(d::EINVAL_));
            expected[..4].copy_from_slice(&1u32.to_le_bytes());
            page.cast::<[u8; 56]>().write(expected);
            assert_eq!(reply(APFSIOC_CLONE_MAPPING, DATA, &host, buf), Sys::ok(0));
            expected[44..48].fill(0);
            assert_eq!(page.cast::<[u8; 56]>().read(), expected);
            assert_eq!(reply(APFSIOC_GET_VOLUME_ROLE, DATA, &host, buf), Sys::ok(0));
            expected[..2].copy_from_slice(&0x40u16.to_le_bytes());
            assert_eq!(page.cast::<[u8; 56]>().read(), expected);
            assert_eq!(libc::munmap(page, vm::kPage as usize), 0);
        }
    }
}
