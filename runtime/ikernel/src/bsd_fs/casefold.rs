// SPDX-License-Identifier: GPL-3.0-or-later

//! Mac case sensitivity is per directory on the host. A preconfigured
//! casefold tree may also be given its own mount identity for clients that
//! cache the answer by fsid. No directory or host flag is changed here.

use super::{cbuf, d, fd_host_path, path, volume_dev, Mount, MAC_MOUNTS};
use core::ffi::{c_int, CStr};
use core::sync::atomic::Ordering::Relaxed;
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::OnceLock;

pub(super) const FSID: i32 = 0x1000006;
static MOUNTS: OnceLock<[Mount; 6]> = OnceLock::new();

pub(super) fn mounts() -> &'static [Mount] {
    MOUNTS.get().map_or(&MAC_MOUNTS[..], |m| &m[..])
}

fn directory(base: c_int, name: &CStr) -> Option<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: openat borrows the base and returns a new descriptor on success.
    unsafe {
        let fd = libc::openat(base, name.as_ptr(), flags);
        (fd >= 0).then(|| OwnedFd::from_raw_fd(fd))
    }
}

fn folded(dir: &OwnedFd) -> Option<bool> {
    const FS_IOC_GETFLAGS: u32 = 0x80086601;
    const FS_CASEFOLD_FL: u32 = 0x40000000;
    let mut flags = 0u32;
    // SAFETY: despite its ioctl encoding GETFLAGS returns an int.
    let rc = unsafe { libc::ioctl(dir.as_raw_fd(), FS_IOC_GETFLAGS as _, &mut flags) };
    (rc == 0).then_some(flags & FS_CASEFOLD_FL != 0)
}

pub(super) fn folds_names(hp: &CStr, fd: c_int, mode: libc::mode_t) -> bool {
    if !d::g_macos_ssv.load(Relaxed) {
        return false;
    }
    let dir = match mode & libc::S_IFMT {
        libc::S_IFDIR if fd >= 0 => directory(fd, c"."),
        libc::S_IFDIR => directory(libc::AT_FDCWD, hp),
        libc::S_IFREG => {
            let mut buf = [0u8; path::kMax];
            let file = if fd >= 0 {
                if !fd_host_path(fd, &mut buf) {
                    return false;
                }
                cbuf(&buf).to_bytes()
            } else {
                hp.to_bytes()
            };
            let root = path::root().to_bytes();
            if root.is_empty() || !file.strip_prefix(root).is_some_and(|suffix| suffix.starts_with(b"/")) {
                return false;
            }
            let Some(end) = file.iter().rposition(|&b| b == b'/') else { return false };
            let mut parent = [0u8; path::kMax];
            if end >= parent.len() {
                return false;
            }
            parent[..end].copy_from_slice(&file[..end]);
            directory(libc::AT_FDCWD, cbuf(&parent))
        }
        _ => None,
    };
    dir.as_ref().and_then(folded).unwrap_or(false)
}

pub(crate) fn configure(guest: &CStr) -> bool {
    configure_with(guest, folded)
}

fn configure_with(guest: &CStr, inspect: impl Fn(&OwnedFd) -> Option<bool>) -> bool {
    let bytes = guest.to_bytes();
    if !d::g_macos_ssv.load(Relaxed)
        || MOUNTS.get().is_some()
        || !bytes.starts_with(b"/Users/darwin/")
        || bytes.len() >= 1024
    {
        return false;
    }
    let Some(mut parent) = directory(libc::AT_FDCWD, path::root()) else { return false };
    for component in bytes[1..].split(|&b| b == b'/') {
        // A folded parent would admit a second spelling of the mount.
        if matches!(component, b"" | b"." | b"..") || inspect(&parent) != Some(false) {
            return false;
        }
        let Ok(name) = CString::new(component) else { return false };
        let Some(next) = directory(parent.as_raw_fd(), &name) else { return false };
        parent = next;
    }
    if inspect(&parent) != Some(true) {
        return false;
    }
    let on = Box::leak(guest.to_owned().into_boxed_c_str());
    let mut mounts = [MAC_MOUNTS[2]; 6];
    mounts[..5].copy_from_slice(&MAC_MOUNTS);
    mounts[5] = Mount { on, from: on, fsid: FSID, ..MAC_MOUNTS[2] };
    MOUNTS.set(mounts).is_ok()
}

pub(super) fn held(hp: &CStr) -> bool {
    let Some(m) = MOUNTS.get() else { return false };
    let Some(path) = hp.to_bytes().strip_prefix(path::root().to_bytes()) else { return false };
    let path = path.strip_suffix(b"/").unwrap_or(path);
    m[5].on.to_bytes().strip_prefix(path).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
}

pub(super) fn crosses(a: &CStr, b: &CStr) -> bool {
    MOUNTS.get().is_some() && ((volume_dev(a) == FSID) != (volume_dev(b) == FSID))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    #[test]
    fn mount_requires_a_real_directory_and_unambiguous_spelling() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let root = std::env::temp_dir().join(format!("ikernel-fold-{}", std::process::id()));
        let tree = root.join("Users/darwin/Fold");
        std::fs::create_dir_all(&tree).unwrap();
        symlink("Fold", root.join("Users/darwin/Alias")).unwrap();
        path::set_root(&CString::new(root.as_os_str().as_encoded_bytes()).unwrap());
        let guest = c"/Users/darwin/Fold";
        let ino = std::fs::metadata(&tree).unwrap().ino();
        // Only the ioctl result is injected. Use the real nofollow walk.
        let probe = |dir: &OwnedFd| {
            let file = std::fs::File::from(dir.try_clone().unwrap());
            Some(file.metadata().unwrap().ino() == ino)
        };
        assert!(!configure_with(guest, probe));
        d::g_macos_ssv.store(true, Relaxed);
        for invalid in [
            c"/Users/darwin/Alias",
            c"/Users/darwin/../darwin/Fold",
            c"/Users/darwin/Fold/",
            c"/Users/darwin//Fold",
            c"/Users/darwin/Missing",
            c"/System/Fold",
        ] {
            assert!(!configure_with(invalid, probe));
        }
        assert!(!configure_with(guest, |_| None));
        assert!(!configure_with(guest, |_| Some(true)));
        assert!(configure_with(guest, probe));
        assert!(!configure_with(guest, probe));
        let host = |name: &str| CString::new(root.join(name).as_os_str().as_encoded_bytes()).unwrap();
        assert!(held(&host("Users/darwin")));
        assert!(held(&host("Users/darwin/Fold")));
        assert!(!held(&host("Users/darwin/F")));
        assert!(crosses(&host("Users/darwin/Fold/a"), &host("Users/darwin/Folded/a")));
        assert!(!crosses(&host("Users/darwin/Fold/a"), &host("Users/darwin/Fold/b")));
        assert_eq!(super::super::mount_point(FSID), Some(guest));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
