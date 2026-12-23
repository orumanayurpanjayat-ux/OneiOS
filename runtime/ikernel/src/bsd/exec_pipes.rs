// SPDX-License-Identifier: GPL-3.0-or-later

//! Guest exec replaces the image in this process. Linux never gets an execve
//! to close the guest's anonymous pipes, and a sweep of host CLOEXEC fds
//! would also take helper pipes, logging and the fileport channel with it.

use crate::sys::{self, errno, set_errno};
use core::ffi::c_int;
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

pub(crate) struct Table {
    marked: BTreeMap<c_int, libc::ino_t>,
    replacing: Vec<c_int>,
}

static PIPES: Mutex<Table> = Mutex::new(Table { marked: BTreeMap::new(), replacing: Vec::new() });

fn pipe_inode(fd: c_int) -> Option<libc::ino_t> {
    // SAFETY: fstat writes only its local record.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        (fd >= 0
            && libc::fstat(fd, &mut st) == 0
            && st.st_mode & libc::S_IFMT == libc::S_IFIFO
            && super::is_anonymous_pipe(fd))
        .then_some(st.st_ino)
    }
}

impl Table {
    fn note(&mut self, fd: c_int) {
        if let Some(ino) = pipe_inode(fd) {
            self.marked.insert(fd, ino);
        }
    }
}

pub(crate) fn lock() -> MutexGuard<'static, Table> {
    PIPES.lock().unwrap_or_else(PoisonError::into_inner)
}

// Held across fork together with the AIO queue. A dup3 may have installed
// the pipe but still be waiting on the old socket's SO_LINGER. Only the
// child's actual descriptor table tells which endpoint it inherited.
pub(crate) fn after_fork(mut guard: MutexGuard<'static, Table>, child: bool) {
    if child {
        for fd in core::mem::take(&mut guard.replacing) {
            guard.note(fd);
        }
    }
}

pub(crate) fn pipe2(fds: &mut [c_int; 2], flags: c_int) -> c_int {
    let mut guard = (flags & libc::O_CLOEXEC != 0).then(lock);
    // SAFETY: pipe2 receives two writable descriptors.
    let rc = unsafe { libc::pipe2(fds.as_mut_ptr(), flags) };
    if rc == 0 {
        if let Some(table) = guard.as_mut() {
            for &fd in fds.iter() {
                table.note(fd);
            }
        }
    }
    rc
}

pub(super) fn set_fd_flags(fd: c_int, flags: c_int) -> c_int {
    let mut guard = (flags & libc::FD_CLOEXEC != 0).then(lock);
    // SAFETY: F_SETFD takes an integer.
    let rc = unsafe { libc::fcntl(fd, libc::F_SETFD, flags) };
    if rc == 0 {
        if let Some(table) = guard.as_mut() {
            table.note(fd);
        }
    }
    rc
}

pub(super) fn dupfd(fd: c_int, minimum: c_int) -> c_int {
    let mut table = lock();
    // SAFETY: F_DUPFD_CLOEXEC takes a minimum descriptor number.
    let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, minimum) };
    table.note(copy);
    copy
}

// Caller holds the destination's replacement guard. Neither the pipe
// table nor the AIO queue stays locked while closing the old descriptor.
pub(super) fn dup3(from: c_int, to: c_int, flags: c_int) -> c_int {
    if flags & libc::O_CLOEXEC == 0 {
        // SAFETY: only integer arguments.
        return unsafe { sys::dup3(from, to, flags) };
    }
    lock().replacing.push(to);
    // SAFETY: only integer arguments.
    let copy = unsafe { sys::dup3(from, to, flags) };
    let saved = errno();
    let mut table = lock();
    table.replacing.retain(|&fd| fd != to);
    table.note(copy);
    if copy < 0 {
        set_errno(saved);
    }
    copy
}

// Only the surviving guest thread, after draining AIO, running any spawn
// actions and disposing of old queues. Recheck both identity and CLOEXEC
// for reused, inherited or explicitly unmarked slots. The fileport keeper
// has a private fd table and its only shared descriptor is a socket.
pub(crate) fn close_marked() {
    let marked = core::mem::take(&mut lock().marked);
    for (fd, ino) in marked {
        if fd == crate::log::kLogFd || pipe_inode(fd) != Some(ino) {
            continue;
        }
        // SAFETY: only descriptor calls, with identity checked above.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0 && flags & libc::FD_CLOEXEC != 0 {
                crate::fsevents::forget(fd);
                crate::bsd_fs::revision::closed(fd);
                libc::close(fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_while_replacing_checks_the_inherited_slot() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let mut source = [0; 2];
        let mut original = [0; 2];
        assert_eq!(pipe2(&mut source, 0), 0);
        assert_eq!(pipe2(&mut original, 0), 0);
        // Reproduce the two snapshots possible while closing a lingering
        // socket. The AIO queue must remain available throughout replacement.
        let destination = original[1];
        let _slot = crate::bsd_aio::replacing(destination);
        lock().replacing.push(destination);
        for installed in [false, true] {
            if installed {
                // SAFETY: both numbers belong to the test.
                assert_eq!(unsafe { sys::dup3(source[1], destination, libc::O_CLOEXEC) }, destination);
            }
            let aio = crate::bsd_aio::before_fork();
            let pending = lock();
            let (child, _) = aio.fork();
            after_fork(pending, child == 0);
            assert!(child >= 0);
            // SAFETY: isolated child only inspects the inherited fd and exits.
            unsafe {
                if child == 0 {
                    libc::alarm(4);
                    let _child_slot = crate::bsd_aio::replacing(destination);
                    close_marked();
                    let closed = libc::fcntl(destination, libc::F_GETFD) < 0;
                    libc::_exit(i32::from(closed != installed));
                }
                let mut status = 0;
                assert_eq!(libc::waitpid(child, &mut status, 0), child);
                assert_eq!(status, 0);
            }
        }
    }
}
