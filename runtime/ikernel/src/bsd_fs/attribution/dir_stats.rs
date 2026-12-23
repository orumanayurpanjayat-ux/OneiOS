// SPDX-License-Identifier: GPL-3.0-or-later

//! On 24B156 SATraverse asks for v3 directory statistics before trying SET.
//! If both return ENOTSUP the usual app-size query skips that directory.
//! Compute GET from the current tree on copy backings. There is no persistent
//! APFS index here, so SET and lookups by index key or origin stay unsupported.

use crate::{
    bsd_fs::{copy_in_path, dirent64, fd_host_path, mount_of, K_DARWIN_PATH_MAX},
    darwin as d,
    global::cbuf,
    path,
    sys::errno,
    trap::{copy_in, copy_out, Sys},
};
use std::{
    collections::HashSet,
    ffi::CStr,
    mem::{size_of_val, zeroed},
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

type Result<T> = std::result::Result<T, libc::c_int>;
type Request = [u64; 34];

#[derive(Debug, PartialEq)]
struct Stats {
    ino: u64,
    files: u64,
    bytes: u64,
}

pub(super) fn request(by_fd: bool, target: u64, buf: u64) -> Sys {
    let mut data: Request = [0; 34];
    if !copy_in(data.as_mut_ptr().cast(), buf, size_of_val(&data)) {
        return Sys::fail(d::EFAULT_);
    }
    if let Err(e) = query(&mut data, || open_target(by_fd, target).and_then(measure)) {
        return Sys::fail(e);
    }
    if !copy_out(buf, data.as_ptr().cast(), size_of_val(&data)) {
        return Sys::fail(d::EFAULT_);
    }
    Sys::ok(0)
}

fn query(data: &mut Request, measure: impl FnOnce() -> Result<Stats>) -> Result<()> {
    // The first two u32 fields are version and operation (GET = 0).
    if data[0] != 3 || data[1] != 1 {
        return Err(d::ENOTSUP_);
    }
    let stats = measure()?;
    data[1] |= 4; // valid directory statistics
    data[2] = 0xb; // physical, clone and purgeable accounting
    data[3] = stats.ino;
    data[4] = stats.ino;
    data[7] = stats.files;
    data[8] = stats.bytes;
    // No reflinks or APFS purgeable extents on these copy backings.
    data[9..=10].fill(0);
    Ok(())
}

fn open_target(by_fd: bool, target: u64) -> Result<OwnedFd> {
    if by_fd {
        // Reopen even an O_PATH directory independently. Do not advance the
        // caller's cursor, and never interpret a negative fd as AT_FDCWD.
        let fd = target as libc::c_int;
        return if fd < 0 { Err(d::EBADF_) } else { open_dir(fd, c".") };
    }
    let mut input = [0; K_DARWIN_PATH_MAX];
    let e = copy_in_path(target, &mut input);
    if e != 0 {
        return Err(e);
    }
    let mut host = [0; path::kMax];
    let e = path::resolve(cbuf(&input), false, &mut host, None, None);
    if e != 0 {
        return Err(e);
    }
    open_dir(libc::AT_FDCWD, cbuf(&host))
}

fn open_dir(parent: i32, name: &CStr) -> Result<OwnedFd> {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: name is terminated, no create flag. Each successful open
    // gives us a new fd, owned only by the returned handle.
    let fd = unsafe { libc::openat(parent, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(d::err(errno()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn guest_path<'a>(root: &[u8], host: &'a [u8]) -> Result<&'a [u8]> {
    if root.is_empty() || host.len() >= path::kMax - 1 || host.ends_with(b" (deleted)") {
        return Err(d::EACCES_);
    }
    let guest = if root == b"/" { host } else { host.strip_prefix(root).ok_or(d::EACCES_)? };
    if !guest.starts_with(b"/") {
        return Err(d::EACCES_);
    }
    if mount_of(guest).on.to_bytes() == guest {
        return Err(d::ENOTSUP_);
    }
    Ok(guest)
}

fn measure(dir: OwnedFd) -> Result<Stats> {
    let fd = dir.as_raw_fd();
    let mut host = [0; path::kMax];
    if !fd_host_path(fd, &mut host) {
        return Err(d::EBADF_);
    }
    let guest = guest_path(path::root().to_bytes(), cbuf(&host).to_bytes())?;
    // SAFETY: fd is live and statfs is writable integer storage.
    let mut fs = unsafe { zeroed() };
    if unsafe { libc::fstatfs(fd, &mut fs) } != 0 {
        return Err(d::err(errno()));
    }
    if !super::maps_copies(mount_of(guest), &fs) {
        return Err(d::ENOTSUP_);
    }
    static WORK: AtomicU64 = AtomicU64::new(0);
    // SAFETY: host monotonic timestamp in a local timespec.
    let mut ts = unsafe { zeroed() };
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_COARSE, &mut ts) } != 0 {
        return Err(d::err(errno()));
    }
    walk(dir, guest, &WORK, ts.tv_sec as u64 / 5)
}

// A request may not hold open more than MAX_DEPTH directories or visit more
// than MAX_ENTRIES nodes. Repeated or overlapping queries from all threads of
// the daemon share a process budget per five-second window. Don't cache a
// subtree total by directory mtime: in-place changes to children don't bump it.
const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 32_768;
const WINDOW_ENTRIES: u64 = 262_144;

fn charge(work: &AtomicU64, window: u64) -> Result<()> {
    #[allow(deprecated)] // try_update requires a newer Rust than the runtime's 1.88.
    work.fetch_update(Relaxed, Relaxed, |value| {
        let current = value.max(window << 32);
        ((current as u32 as u64) < WINDOW_ENTRIES).then_some(current + 1)
    })
    .map(|_| ())
    .map_err(|_| d::ENOTSUP_)
}

fn stat_at(fd: i32, name: &CStr) -> Result<libc::stat> {
    // SAFETY: stat is writable integer storage. No symlink target is followed.
    let mut st = unsafe { zeroed() };
    if unsafe { libc::fstatat(fd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(d::err(errno()));
    }
    Ok(st)
}

struct Cursor {
    dir: OwnedFd,
    path_len: usize,
    buf: Vec<u8>,
    pos: usize,
    end: usize,
}

impl Cursor {
    fn new(dir: OwnedFd, path_len: usize) -> Self {
        Self { dir, path_len, buf: vec![0; 4096], pos: 0, end: 0 }
    }

    fn next(&mut self) -> Result<Option<&CStr>> {
        if self.pos == self.end {
            // SAFETY: the kernel fills at most buf.len() bytes of this cursor.
            let rc = unsafe {
                libc::syscall(libc::SYS_getdents64, self.dir.as_raw_fd(), self.buf.as_mut_ptr(), self.buf.len())
            };
            if rc < 0 {
                return Err(d::err(errno()));
            }
            if rc == 0 {
                return Ok(None);
            }
            self.pos = 0;
            self.end = rc as usize;
        }
        let (_, size, name) = dirent64(&self.buf[self.pos..self.end]).ok_or(d::EIO_)?;
        self.pos += size;
        Ok(Some(name))
    }
}

fn walk(dir: OwnedFd, guest: &[u8], work: &AtomicU64, window: u64) -> Result<Stats> {
    charge(work, window)?;
    let root = stat_at(dir.as_raw_fd(), c".")?;
    let mut stats = Stats { ino: root.st_ino, files: 0, bytes: root.st_blocks as u64 * 512 };
    let mut links = HashSet::new();
    let mut path = guest.to_vec();
    let mount = mount_of(guest);
    let mut stack = vec![Cursor::new(dir, path.len())];
    let mut entries = 1;
    while !stack.is_empty() {
        let depth = stack.len();
        let cursor = &mut stack[depth - 1];
        let parent = cursor.dir.as_raw_fd();
        path.truncate(cursor.path_len);
        let Some(name) = cursor.next()? else {
            stack.pop();
            continue;
        };
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        if name.to_bytes().is_empty() || name.to_bytes().contains(&b'/') {
            return Err(d::EIO_);
        }
        if entries == MAX_ENTRIES {
            return Err(d::ENOTSUP_);
        }
        entries += 1;
        charge(work, window)?;
        let st = match stat_at(parent, name) {
            Err(d::ENOENT_) => continue,
            other => other?,
        };
        if st.st_dev != root.st_dev {
            continue;
        }
        if st.st_mode & libc::S_IFMT == libc::S_IFDIR {
            path.push(b'/');
            path.extend_from_slice(name.to_bytes());
            if mount_of(&path).fsid != mount.fsid {
                continue;
            }
            if depth == MAX_DEPTH {
                return Err(d::ENOTSUP_);
            }
            let child = open_dir(parent, name)?;
            let opened = stat_at(child.as_raw_fd(), c".")?;
            if (st.st_dev, st.st_ino) != (opened.st_dev, opened.st_ino) {
                return Err(d::EAGAIN_);
            }
            stack.push(Cursor::new(child, path.len()));
        } else {
            if st.st_nlink > 1 && !links.insert(st.st_ino) {
                continue;
            }
            stats.files += 1;
        }
        stats.bytes += st.st_blocks as u64 * 512;
    }
    Ok(stats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::{self, File, OpenOptions},
        os::unix::fs::{symlink, MetadataExt, OpenOptionsExt},
    };

    #[test]
    fn v3_get_only_returns_complete_stats_and_preserves_other_fields() {
        assert_eq!(request(true, 0, 0), Sys::fail(d::EFAULT_));
        let mut data = [0x55; 34];
        assert_eq!(size_of_val(&data) as u32, (super::super::APFSIOC_DIR_STATS_OP >> 16) & 0x1fff);
        for (op, flags) in [(2, 1), (0x100000003, 0x1c), (3, 3), (3, 0x21)] {
            data[..2].copy_from_slice(&[op, flags]);
            assert_eq!(query(&mut data, || panic!("must not scan")), Err(d::ENOTSUP_));
        }
        data[..2].copy_from_slice(&[3, 1]);
        let before = data;
        assert_eq!(query(&mut data, || Err(d::EIO_)), Err(d::EIO_));
        assert_eq!(data, before);
        query(&mut data, || Ok(Stats { ino: 47, files: 9, bytes: 4096 })).unwrap();
        assert_eq!(data[..11], [3, 5, 0xb, 47, 47, 0x55, 0x55, 9, 4096, 0, 0]);
        assert_eq!(data[11..], before[11..]);
    }

    #[test]
    fn fd_must_resolve_inside_the_guest_and_below_a_mount_root() {
        assert_eq!(guest_path(b"/root", b"/root/private/var/mobile"), Ok(b"/private/var/mobile".as_slice()));
        assert_eq!(guest_path(b"/root", b"/root/private/var"), Err(d::ENOTSUP_));
        assert_eq!(guest_path(b"/root", b"/root-copy/a"), Err(d::EACCES_));
        assert_eq!(guest_path(b"/root", b"/other/a"), Err(d::EACCES_));
        assert_eq!(guest_path(b"/root", b"/root/a (deleted)"), Err(d::EACCES_));
        assert_eq!(open_target(true, libc::AT_FDCWD as u64).unwrap_err(), d::EBADF_);
        let nondir = File::open("/dev/null").unwrap();
        assert_eq!(open_target(true, nondir.as_raw_fd() as u64).unwrap_err(), d::ENOTDIR_);
    }

    #[test]
    fn allocated_blocks_are_live_and_links_do_not_expand_the_tree() {
        let base = std::env::temp_dir().join(format!("ikernel-dir-stats-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let sub = base.join("var");
        fs::create_dir(&sub).unwrap();
        let file = sub.join("file");
        let sparse = base.join("sparse");
        let link = sub.join("loop");
        fs::write(&file, [0x12; 8192]).unwrap();
        fs::hard_link(&file, base.join("other")).unwrap();
        File::create(&sparse).unwrap().set_len(1 << 30).unwrap();
        symlink("..", &link).unwrap();
        let expected = || {
            [&base, &sub, &file, &sparse, &link]
                .iter()
                .map(|path| fs::symlink_metadata(path).unwrap().blocks() * 512)
                .sum::<u64>()
        };
        let source = File::open(&base).unwrap();
        let path_fd = OpenOptions::new().read(true).custom_flags(libc::O_PATH).open(&base).unwrap();
        let work = AtomicU64::new(0);
        let scan = |fd: &File, window| {
            let dir = open_target(true, fd.as_raw_fd() as u64).unwrap();
            walk(dir, b"/private/var/mobile/test", &work, window)
        };
        let first = scan(&source, 0).unwrap();
        assert_eq!(first, Stats { ino: source.metadata().unwrap().ino(), files: 3, bytes: expected() });
        assert_eq!(work.load(Relaxed), 6); // every entry once, even the second hard link
                                           // The same host layout under /private has a nested Data volume. Its
                                           // files must not leak into System even when both live on one st_dev.
        let dir = open_target(true, source.as_raw_fd() as u64).unwrap();
        let system = walk(dir, b"/private", &work, 0).unwrap();
        assert_eq!(system.files, 2);
        assert_eq!(
            system.bytes,
            expected() - (sub.metadata().unwrap().blocks() + link.symlink_metadata().unwrap().blocks()) * 512
        );
        assert_eq!(work.load(Relaxed), 10);
        // SAFETY: query the still-owned directory's cursor without moving it.
        assert_eq!(unsafe { libc::lseek(source.as_raw_fd(), 0, libc::SEEK_CUR) }, 0);
        fs::write(&file, []).unwrap();
        let next = scan(&path_fd, 0).unwrap();
        assert_eq!(next.bytes, expected());
        assert!(next.bytes < first.bytes);
        work.store(WINDOW_ENTRIES - 2, Relaxed);
        assert_eq!(scan(&source, 0), Err(d::ENOTSUP_));
        assert_eq!(scan(&path_fd, 0), Err(d::ENOTSUP_));
        assert_eq!(scan(&path_fd, 1), Ok(next));
        let mut child = sub.clone();
        for _ in 0..MAX_DEPTH {
            child.push("d");
            fs::create_dir(&child).unwrap();
        }
        assert_eq!(scan(&source, 1), Err(d::ENOTSUP_));
        fs::remove_dir_all(&base).unwrap();
    }
}
