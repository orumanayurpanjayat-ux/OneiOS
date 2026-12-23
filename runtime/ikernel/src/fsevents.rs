// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/fsevents.h: the descriptors FSEVENTS_CLONE handed out. XNU answers FSEVENTS_GET_CURRENT_ID from the
//! watcher such a descriptor holds, with the id of its newest event. Those descriptors are pipes ikernel never writes
//! an event to, so the id is 0. Every other descriptor keeps ENOTTY.

use core::ffi::c_int;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};

use crate::darwin as d;

/// `_IOR('s', 103, uint64_t)`.
pub const kGetCurrentId: u32 = 0x40087367;
const kUnwatched: c_int = -1;

/// The watchers open in this process. Entries are claimed and dropped by compare-exchange, so a clone racing a close
/// takes or frees no other's entry.
static WATCHERS: [AtomicI32; 64] = [const { AtomicI32::new(kUnwatched) }; 64];

pub fn watched(fd: c_int) -> bool {
    fd >= 0 && WATCHERS.iter().any(|w| w.load(Relaxed) == fd)
}

/// fd is a pipe FSEVENTS_CLONE returned.
pub fn note(fd: c_int) {
    if fd >= 0 {
        let _ = WATCHERS.iter().find(|w| w.compare_exchange(kUnwatched, fd, Relaxed, Relaxed).is_ok());
    }
}

/// The descriptor was closed: its number can be another file's again.
pub fn forget(fd: c_int) {
    if fd >= 0 {
        for w in &WATCHERS {
            let _ = w.compare_exchange(fd, kUnwatched, Relaxed, Relaxed);
        }
    }
}

/// A duplicate is the same watcher under another number.
pub fn fd_duplicated(from: c_int, to: c_int) {
    if from != to {
        forget(to);
        if watched(from) {
            note(to);
        }
    }
}

/// FSEVENTS_GET_CURRENT_ID: a Darwin errno, or 0 with the id written to addr.
pub fn current_id(fd: c_int, addr: u64) -> c_int {
    if !watched(fd) {
        return d::ENOTTY_;
    }
    let id = 0u64;
    if addr != 0 && crate::bsd_sysctl::copy_out(addr, (&raw const id).cast(), size_of::<u64>()) {
        0
    } else {
        d::EFAULT_
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{B_close, B_dup, B_ioctl};
    use crate::trap::{Ctx, Sys};

    fn syscall(num: c_int, args: &[u64]) -> Sys {
        let mut ctx = Ctx { uc: core::ptr::null_mut(), th: core::ptr::null_mut() };
        crate::bsd::bsd(&mut ctx, num, args)
    }

    #[test]
    fn only_a_cloned_descriptor_and_its_duplicates_have_a_current_id() {
        const GET: u64 = kGetCurrentId as u64;
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let page = crate::vm::test_guest_page();
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let pipe = fds[0] as u64;
        unsafe { (page as *mut u64).write(u64::MAX) };
        assert_eq!(syscall(B_ioctl, &[pipe, GET, page]), Sys::fail(d::ENOTTY_));
        note(fds[0]);
        let copy = syscall(B_dup, &[pipe]).v0;
        assert_eq!(syscall(B_ioctl, &[copy, GET, page]), Sys::ok(0));
        assert_eq!(unsafe { (page as *const u64).read() }, 0);
        assert_eq!(syscall(B_ioctl, &[copy, GET, 0]), Sys::fail(d::EFAULT_));
        assert_eq!(syscall(B_close, &[copy]), Sys::ok(0));
        assert!(!watched(copy as c_int) && watched(fds[0]));
        assert_eq!(syscall(B_close, &[pipe]), Sys::ok(0));
        assert!(!watched(fds[0]));
        assert_eq!(syscall(B_close, &[fds[1] as u64]), Sys::ok(0));
    }
}
