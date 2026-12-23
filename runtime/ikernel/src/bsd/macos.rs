// SPDX-License-Identifier: GPL-3.0-or-later

//! Darwin access checks for Finder. The mounted tree belongs to a single
//! host user. Recorded guest permissions can be narrower than the host's.

use super::{d, errno, host, proc, Sys};
use core::ffi::{c_int, CStr};
use core::sync::atomic::Ordering::Relaxed;
use libc::{R_OK, W_OK, X_OK};

/// Shortcuts fills its compiled profile vault before entering the sandbox,
/// then verifies that even an already-open directory cannot be listed.
pub(crate) fn profile_vault_denied(fd: c_int) -> bool {
    if !d::g_macos_ssv.load(Relaxed) || !proc::self_sandboxed() {
        return false;
    }
    let read = |buf: &mut [u8]| {
        // SAFETY: fgetxattr copies at most buf.len() bytes from the opened
        // object. Storage classes are bytes without a trailing NUL.
        unsafe { libc::fgetxattr(fd, c"user.com.apple.rootless".as_ptr(), buf.as_mut_ptr().cast(), buf.len()) }
    };
    let mut small = [0u8; 64];
    let n = read(&mut small);
    if n >= 0 {
        return small[..n as usize].ends_with(b"sandbox_profile");
    }
    if errno() != libc::ERANGE {
        return false;
    }
    // A second read at Linux's xattr limit avoids a size-read race.
    let mut large = vec![0u8; 65536];
    let n = read(&mut large);
    n > 0 && large[..n as usize].ends_with(b"sandbox_profile")
}

fn granted(st: &libc::stat, mode: c_int, effective: bool) -> bool {
    let cr = proc::cred_copy();
    let (uid, gid) = if effective { (cr.euid, cr.egid) } else { (cr.ruid, cr.rgid) };
    if uid == 0 {
        return mode & X_OK == 0 || st.st_mode & libc::S_IFMT == libc::S_IFDIR || st.st_mode & 0o111 != 0;
    }
    let shift = if uid == st.st_uid {
        6
    } else if gid == st.st_gid || cr.in_group(st.st_gid) {
        3
    } else {
        0
    };
    ((st.st_mode >> shift) as c_int & mode) == mode
}

pub(super) fn access(path: &CStr, mode: c_int, effective: bool) -> Sys {
    // SAFETY: path is terminated and stat writes a local record.
    unsafe {
        if !d::g_macos_ssv.load(Relaxed) || mode == libc::F_OK {
            return host(libc::access(path.as_ptr(), mode));
        }
        let mut st: libc::stat = core::mem::zeroed();
        if libc::stat(path.as_ptr(), &mut st) != 0 {
            return Sys::fail(d::err(errno()));
        }
        if libc::access(path.as_ptr(), mode) != 0 && errno() != libc::EACCES {
            return Sys::fail(d::err(errno()));
        }
        d::apply_guest_mode(&mut st, Some(path), -1, true, true, true);
        if granted(&st, mode, effective) {
            Sys::ok(0)
        } else {
            Sys::fail(d::EACCES_)
        }
    }
}

pub(super) fn extended_mode(flags: c_int) -> c_int {
    // _RATTR_OK, _REXT_OK and _RPERM_OK read metadata even on a read-only volume.
    const WRITES: c_int = (1 << 10) | (1 << 12) | (1 << 13) | (1 << 14) | (1 << 16) | (1 << 18) | (1 << 20) | W_OK;
    let mut mode = 0;
    if flags & ((1 << 9) | R_OK) != 0 {
        mode |= R_OK;
    }
    if flags & ((1 << 11) | X_OK) != 0 {
        mode |= X_OK;
    }
    if flags & WRITES != 0 {
        mode |= W_OK;
    }
    mode
}

// Verify virtualized regular files by opened inode. O_PATH cannot read
// xattrs directly, so truncate uses the pinned descriptor's procfs name.
fn check_write(fd: c_int, path: Option<&CStr>) -> Result<(), c_int> {
    let xfd = if path.is_some() { -1 } else { fd };
    let Some(mode) = d::recorded_mode(path, xfd) else { return Ok(()) };
    // SAFETY: fstat writes a local record.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(d::err(errno()));
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFREG {
        return Ok(());
    }
    d::apply_guest_mode(&mut st, path, xfd, true, true, false);
    st.st_mode = libc::S_IFREG | u32::from(mode);
    if granted(&st, W_OK, true) {
        Ok(())
    } else {
        Err(d::EACCES_)
    }
}

fn truncate_fd(fd: c_int, len: libc::off_t) -> Result<(), c_int> {
    let mut name = [0u8; 48];
    // SAFETY: snprintf fits a decimal descriptor and never writes past name.
    unsafe {
        libc::snprintf(name.as_mut_ptr().cast(), name.len(), c"/proc/self/fd/%d".as_ptr(), fd);
    }
    let pinned = crate::global::cbuf(&name);
    check_write(fd, Some(pinned))?;
    // SAFETY: the original descriptor stays open and pins the inode.
    if unsafe { libc::truncate(pinned.as_ptr(), len) } != 0 {
        return Err(d::err(errno()));
    }
    Ok(())
}

pub(super) fn finish_open(fd: c_int, flags: c_int) -> Result<(), c_int> {
    if flags & libc::O_TRUNC == 0 {
        return check_write(fd, None);
    }
    // Linux ignores O_TRUNC for a pipe or terminal.
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(d::err(errno()));
    }
    match st.st_mode & libc::S_IFMT {
        libc::S_IFDIR => Err(d::EISDIR_),
        libc::S_IFREG => truncate_fd(fd, 0),
        _ => Ok(()),
    }
}

pub(crate) fn truncate(path: &CStr, len: libc::off_t) -> Sys {
    // SAFETY: each host call uses the path or a descriptor opened here.
    unsafe {
        if !d::g_macos_ssv.load(Relaxed) {
            return host(libc::truncate(path.as_ptr(), len));
        }
        let fd = libc::open(path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
        if fd < 0 {
            return Sys::fail(d::err(errno()));
        }
        let result = truncate_fd(fd, len);
        libc::close(fd);
        result.map_or_else(Sys::fail, |_| Sys::ok(0))
    }
}
