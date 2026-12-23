// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/diskimage.h, kernel/diskimage.cpp. Disk images (.dmg) for macOS guests:
//! attached by unpacking their volume on the host via fwprep, mounted read-only under /Volumes,
//! and detached cleanly on unmount(2) / hdiutil detach or at next boot.

use core::ffi::{c_char, c_int, CStr};
use core::ptr::{null, null_mut};
use core::sync::atomic::{AtomicU32, Ordering};
use std::ffi::CString;
use std::sync::Mutex;

use crate::bsd_fs::{self, VolumeAccess, VolumePlaces};
use crate::darwin as d;
use crate::global::cbuf;
use crate::path;
use crate::proc;
use crate::sys::errno;

/// Room a volume's mount point and f_mntfromname have in the mount table (NUL included).
pub const K_MOUNT_POINT_MAX: usize = 256;
pub const K_SOURCE_MAX: usize = 128;

/// Hidden folders in /Volumes used during attach unpacking and detach deletion.
pub const K_ATTACH_PREFIX: &[u8] = b".idroid-attach-";
pub const K_DETACH_PREFIX: &[u8] = b".idroid-detach-";

/// Xattr carrying an attachment's random hex token so boot cleanup removes only matching volumes.
pub const K_MARK_ATTR: &CStr = c"user.idroid.volume";
pub const K_TOKEN_BYTES: usize = 16;

// MNT_RDONLY | MNT_NOSUID | MNT_NODEV | MNT_LOCAL | MNT_DOVOLFS | MNT_IGNORE_OWNERSHIP
const K_VOLUME_FLAGS: u32 = 0x1 | 0x8 | 0x10 | 0x1000 | 0x8000 | 0x200000;
const K_DONT_BROWSE: u32 = 0x100000;

static FWPREP_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);
static DETACH_COUNTER: AtomicU32 = AtomicU32::new(0);

#[cfg(test)]
pub fn set_fwprep_for_test(path: Option<String>) {
    *FWPREP_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()) = path;
}

/// Whether a guest path is one of the attach/detach hidden folders in /Volumes or inside one.
pub fn in_hidden_folder(guest: &[u8]) -> bool {
    let Some(rest) = guest.strip_prefix(b"/Volumes/") else { return false };
    rest.starts_with(K_ATTACH_PREFIX) || rest.starts_with(K_DETACH_PREFIX)
}

/// The f_mntfromname of a volume named `name` (UTF-8): "idroid-dmg:" + %-escaped URL without spaces,
/// keeping ASCII alnum, '.', '_', '-' and whole valid UTF-8 characters. Truncates before any
/// character or escape that does not fit in `cap` bytes (including NUL).
pub fn mount_source(name: &[u8], cap: usize) -> Vec<u8> {
    if cap == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(cap.min(K_SOURCE_MAX));
    let put = |out: &mut Vec<u8>, s: &[u8]| -> bool {
        if out.len() + s.len() >= cap {
            return false;
        }
        out.extend_from_slice(s);
        true
    };
    let char_len = |p: &[u8]| -> usize {
        let c = p[0];
        let len = if (0xc2..=0xdf).contains(&c) {
            2
        } else if (0xe0..=0xef).contains(&c) {
            3
        } else if (0xf0..=0xf4).contains(&c) {
            4
        } else {
            0
        };
        if len == 0 || p.len() < len {
            return 0;
        }
        let lo = if c == 0xe0 {
            0xa0
        } else if c == 0xf0 {
            0x90
        } else {
            0x80
        };
        let hi = if c == 0xed {
            0x9f
        } else if c == 0xf4 {
            0x8f
        } else {
            0xbf
        };
        if p[1] < lo || p[1] > hi {
            return 0;
        }
        for &b in &p[2..len] {
            if !(0x80..=0xbf).contains(&b) {
                return 0;
            }
        }
        len
    };
    if put(&mut out, b"idroid-dmg:") {
        let mut i = 0usize;
        while i < name.len() {
            let c = name[i];
            if c >= 0x80 {
                let len = char_len(&name[i..]);
                if len != 0 {
                    if !put(&mut out, &name[i..i + len]) {
                        break;
                    }
                    i += len;
                    continue;
                }
            }
            let plain = c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-');
            const HEX: &[u8; 16] = b"0123456789ABCDEF";
            let esc = [b'%', HEX[(c >> 4) as usize], HEX[(c & 15) as usize]];
            let ok = if plain { put(&mut out, &[c]) } else { put(&mut out, &esc) };
            if !ok {
                break;
            }
            i += 1;
        }
    }
    out
}

fn make_token() -> Option<String> {
    let mut raw = [0u8; K_TOKEN_BYTES];
    // SAFETY: getrandom fills raw.
    let n = unsafe { libc::getrandom(raw.as_mut_ptr().cast(), raw.len(), 0) };
    if n != raw.len() as isize {
        return None;
    }
    let mut out = String::with_capacity(K_TOKEN_BYTES * 2);
    for b in raw {
        use core::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    Some(out)
}

fn list_path(suffix: &str) -> CString {
    let mut s = path::root().to_bytes().to_vec();
    s.extend_from_slice(b"/../attached-volumes");
    s.extend_from_slice(suffix.as_bytes());
    CString::new(s).unwrap_or_else(|_| CString::new("/tmp/attached-volumes").unwrap())
}

fn lock_list() -> c_int {
    let lp = list_path(".lock");
    // SAFETY: plain open/flock on NUL-terminated path.
    unsafe {
        let fd = libc::open(lp.as_ptr(), libc::O_RDWR | libc::O_CREAT | libc::O_CLOEXEC, 0o600);
        if fd < 0 {
            return -1;
        }
        loop {
            if libc::flock(fd, libc::LOCK_EX) == 0 {
                return fd;
            }
            if errno() != libc::EINTR {
                libc::close(fd);
                return -1;
            }
        }
    }
}

fn unlock_list(fd: c_int) {
    if fd >= 0 {
        // SAFETY: fd is an open lock descriptor.
        unsafe { libc::close(fd) };
    }
}

fn update_list(lock: c_int, token: Option<&str>, host: &str, remove: bool) -> bool {
    if lock < 0 {
        return false;
    }
    let lf = list_path("");
    let tmp = list_path(".new");
    let mut all = String::new();
    // SAFETY: plain open/read/write/fsync/rename on local paths.
    unsafe {
        let fd = libc::open(lf.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd >= 0 {
            let mut buf = [0u8; 4096];
            loop {
                let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len());
                if n > 0 {
                    all.push_str(&String::from_utf8_lossy(&buf[..n as usize]));
                } else if n == 0 {
                    break;
                } else if errno() != libc::EINTR {
                    libc::close(fd);
                    return false;
                }
            }
            libc::close(fd);
        } else if errno() != libc::ENOENT {
            return false;
        }
    }
    let mut out = String::new();
    for line in all.lines() {
        if let Some((_, p)) = line.split_once(' ') {
            if p != host {
                out.push_str(line);
                out.push('\n');
            }
        }
    }
    if !remove {
        if let Some(tok) = token {
            out.push_str(tok);
            out.push(' ');
            out.push_str(host);
            out.push('\n');
        }
    }
    // SAFETY: plain open/write/fsync/close/rename.
    unsafe {
        let fd = libc::open(tmp.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC, 0o600);
        if fd < 0 {
            return false;
        }
        let bytes = out.as_bytes();
        let mut done = 0usize;
        while done < bytes.len() {
            let n = libc::write(fd, bytes.as_ptr().add(done).cast(), bytes.len() - done);
            if n > 0 {
                done += n as usize;
            } else if n < 0 && errno() == libc::EINTR {
                continue;
            } else {
                break;
            }
        }
        let mut ok = done == bytes.len() && libc::fsync(fd) == 0;
        if libc::close(fd) != 0 {
            ok = false;
        }
        if !ok || libc::rename(tmp.as_ptr(), lf.as_ptr()) != 0 {
            libc::unlink(tmp.as_ptr());
            return false;
        }
    }
    true
}

fn remove_tree(host: &CStr) {
    let p = std::path::Path::new(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(host.to_bytes()));
    remove_tree_path(p);
}

fn remove_tree_path(p: &std::path::Path) {
    let Ok(meta) = std::fs::symlink_metadata(p) else { return };
    if meta.file_type().is_dir() {
        if let Ok(entries) = std::fs::read_dir(p) {
            for entry in entries.flatten() {
                remove_tree_path(&entry.path());
            }
        }
        let _ = std::fs::remove_dir(p);
    } else {
        let _ = std::fs::remove_file(p);
    }
}

struct HiddenFolder {
    host: CString,
}

impl HiddenFolder {
    fn new(host: CString) -> Self {
        bsd_fs::hidden_folder_made();
        Self { host }
    }
}

impl Drop for HiddenFolder {
    fn drop(&mut self) {
        // SAFETY: lstat checks whether the hidden folder has been completely removed.
        unsafe {
            let mut st: libc::stat = core::mem::zeroed();
            if libc::lstat(self.host.as_ptr(), &mut st) != 0 && errno() == libc::ENOENT {
                bsd_fs::hidden_folder_gone();
            }
        }
    }
}

/// What is at a volume's place: 0 nothing, 1 an empty folder, -1 anything else.
fn place_kind(host: &CStr) -> c_int {
    // SAFETY: plain lstat/opendir/readdir/closedir on NUL-terminated path.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::lstat(host.as_ptr(), &mut st) != 0 {
            return if errno() == libc::ENOENT { 0 } else { -1 };
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return -1;
        }
        let dir = libc::opendir(host.as_ptr());
        if dir.is_null() {
            return -1;
        }
        let mut kind = 1;
        loop {
            let e = libc::readdir(dir);
            if e.is_null() {
                break;
            }
            let name = CStr::from_ptr((*e).d_name.as_ptr()).to_bytes();
            if name != b"." && name != b".." {
                kind = -1;
            }
        }
        libc::closedir(dir);
        kind
    }
}

fn fwprep_path() -> Option<CString> {
    if let Some(p) = FWPREP_OVERRIDE.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        let c = CString::new(p).ok()?;
        return (unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0).then_some(c);
    }
    let mut exe = [0u8; path::kMax];
    // SAFETY: readlink into exe.
    let n = unsafe { libc::readlink(c"/proc/self/exe".as_ptr(), exe.as_mut_ptr().cast(), exe.len() - 1) };
    if n <= 0 {
        return None;
    }
    let slice = &exe[..n as usize];
    let slash = slice.iter().rposition(|&b| b == b'/')?;
    let dir = &slice[..slash];
    for name in [b"libfwprep.so".as_slice(), b"fwprep".as_slice()] {
        let mut cand = Vec::with_capacity(dir.len() + 1 + name.len());
        cand.extend_from_slice(dir);
        cand.push(b'/');
        cand.extend_from_slice(name);
        if let Ok(c) = CString::new(cand) {
            if unsafe { libc::access(c.as_ptr(), libc::X_OK) } == 0 {
                return Some(c);
            }
        }
    }
    None
}

/// Runs `fwprep dmg image dest`, returning `(volume_name, size, free)` or `(darwin_errno, message)`.
fn unpack(image: &CStr, dest: &CStr) -> Result<(String, u64, u64), (c_int, String)> {
    let Some(prog) = fwprep_path() else {
        return Err((d::ENXIO_, "no fwprep to read disk images with".to_string()));
    };
    let mut pfd = [-1 as c_int; 2];
    if unsafe { libc::pipe2(pfd.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err((d::err(errno()), "cannot create pipe".to_string()));
    }
    let parent_env = CString::new(format!("FWPREP_PARENT={}", unsafe { libc::getpid() })).unwrap();
    let argv: [*const c_char; 5] =
        [c"fwprep".as_ptr(), c"dmg".as_ptr(), image.as_ptr(), dest.as_ptr(), core::ptr::null()];
    let envp: [*const c_char; 3] = [c"PATH=/system/bin".as_ptr(), parent_env.as_ptr(), core::ptr::null()];
    // SAFETY: fork + async-signal-safe child setup (signal reset, stdio redirection, execve).
    // Avoids libc::posix_spawn* which is absent from Android's Rust libc crate.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe {
            let mut none: libc::sigset_t = core::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, null_mut());
            let mut sa: libc::sigaction = core::mem::zeroed();
            sa.sa_sigaction = libc::SIG_DFL;
            for sig in 1..64 {
                if sig != libc::SIGKILL && sig != libc::SIGSTOP {
                    libc::sigaction(sig, &sa, null_mut());
                }
            }
            let devnull = libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY);
            if devnull >= 0 {
                if devnull != 0 {
                    libc::dup2(devnull, 0);
                    libc::close(devnull);
                }
            }
            libc::dup2(pfd[1], 1);
            libc::dup2(pfd[1], 2);
            libc::close(pfd[0]);
            libc::close(pfd[1]);
            libc::execve(prog.as_ptr(), argv.as_ptr(), envp.as_ptr());
            libc::_exit(127);
        }
    }
    unsafe { libc::close(pfd[1]) };
    if pid < 0 {
        let r = errno();
        unsafe { libc::close(pfd[0]) };
        let msg = unsafe { CStr::from_ptr(libc::strerror(r)) }.to_string_lossy();
        return Err((d::err(r), format!("cannot run fwprep: {msg}")));
    }

    let mut out = String::new();
    let mut status: c_int = -1;
    let mut ended = false;
    loop {
        let mut p = libc::pollfd { fd: pfd[0], events: libc::POLLIN, revents: 0 };
        let pr = unsafe { libc::poll(&mut p, 1, if ended { 0 } else { 500 }) };
        if pr > 0 {
            let mut buf = [0u8; 4096];
            let n = unsafe { libc::read(pfd[0], buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                if out.len() < 65536 {
                    out.push_str(&String::from_utf8_lossy(&buf[..n as usize]));
                }
                continue;
            }
            if n == 0 || errno() != libc::EINTR {
                break;
            }
            continue;
        }
        if pr < 0 && errno() == libc::EINTR {
            continue;
        }
        if ended {
            break;
        }
        let mut st: c_int = 0;
        let w = unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) };
        if w == pid {
            status = st;
            ended = true;
        } else if w < 0 && errno() != libc::EINTR && unsafe { libc::kill(pid, 0) } != 0 {
            ended = true;
        }
    }
    unsafe { libc::close(pfd[0]) };
    if !ended {
        let mut st: c_int = 0;
        if unsafe { libc::waitpid(pid, &mut st, 0) } == pid {
            status = st;
        }
    }

    let mut name = String::new();
    let mut size = 0u64;
    let mut free = 0u64;
    let mut named = false;
    for line in out.lines() {
        if let Some(rest) = line.strip_prefix("capacity ") {
            let mut parts = rest.split_ascii_whitespace();
            if let (Some(s), Some(f)) =
                (parts.next().and_then(|x| x.parse().ok()), parts.next().and_then(|x| x.parse().ok()))
            {
                size = s;
                free = f;
            }
        } else if let Some(rest) = line.strip_prefix("volume ") {
            if !rest.is_empty() {
                name = rest.to_string();
                named = true;
            }
        }
    }
    if named && status <= 0 {
        return Ok((name, size, free));
    }
    let trimmed = out.trim_end_matches('\n');
    let last = trimmed.rsplit('\n').next().unwrap_or("");
    let msg = last.strip_prefix("error ").unwrap_or(last);
    let msg = if msg.is_empty() { "the image could not be read".to_string() } else { msg.to_string() };
    let code = if msg.contains("not enough space") { d::ENOSPC_ } else { d::EINVAL_ };
    Err((code, msg))
}

fn image_name(p: &[u8]) -> bool {
    let Some(dot) = p.iter().rposition(|&b| b == b'.') else { return false };
    let ext: String = p[dot + 1..].iter().map(|&b| (b as char).to_ascii_lowercase()).collect();
    matches!(ext.as_str(), "dmg" | "cdr" | "iso" | "img" | "toast" | "udif" | "sparseimage" | "sparsebundle")
}

fn xml_escape(s: &str) -> String {
    let mut r = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => r.push_str("&amp;"),
            '<' => r.push_str("&lt;"),
            '>' => r.push_str("&gt;"),
            _ => r.push(c),
        }
    }
    r
}

fn make_argv(args: &[&str]) -> *mut *mut c_char {
    // SAFETY: calloc/strdup allocates a NUL-terminated C argv array freed by the caller.
    unsafe {
        let v = libc::calloc(args.len() + 1, core::mem::size_of::<*mut c_char>()).cast::<*mut c_char>();
        for (i, a) in args.iter().enumerate() {
            let c = CString::new(*a).unwrap_or_else(|_| CString::new("").unwrap());
            *v.add(i) = libc::strdup(c.as_ptr());
        }
        v
    }
}

fn disk_number(on: &CStr) -> i32 {
    let mut host = [0u8; path::kMax];
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if path::resolve(on, true, &mut host, None, None) != 0 || unsafe { libc::stat(host.as_ptr().cast(), &mut st) } != 0
    {
        return 4;
    }
    let fsid = bsd_fs::volume_dev(cbuf(&host));
    if fsid >= 0x1000010 {
        4 + (fsid - 0x1000010)
    } else {
        4
    }
}

fn in_use(host: &CStr) -> bool {
    let h = host.to_bytes();
    let under = |p: &[u8]| p.strip_prefix(h).is_some_and(|rest| rest.is_empty() || rest[0] == b'/');
    let mut pids = vec![0i32; 512];
    let count = proc::host_pids(&mut pids) as usize;
    for &pid in &pids[..count] {
        if pid <= 0 {
            continue;
        }
        let dir_path = CString::new(format!("/proc/{pid}/fd")).unwrap();
        // SAFETY: inspects /proc/<pid>/fd and /proc/<pid>/maps for open files under host.
        unsafe {
            let fds = libc::opendir(dir_path.as_ptr());
            if !fds.is_null() {
                let mut busy = false;
                loop {
                    let f = libc::readdir(fds);
                    if f.is_null() {
                        break;
                    }
                    if (*f).d_name[0] == b'.' as c_char {
                        continue;
                    }
                    let link = CString::new(format!(
                        "/proc/{pid}/fd/{}",
                        CStr::from_ptr((*f).d_name.as_ptr()).to_string_lossy()
                    ))
                    .unwrap();
                    let mut target = [0u8; path::kMax];
                    let len = libc::readlink(link.as_ptr(), target.as_mut_ptr().cast(), target.len() - 1);
                    if len <= 0 {
                        continue;
                    }
                    let mut st: libc::stat = core::mem::zeroed();
                    if under(&target[..len as usize])
                        && libc::stat(target.as_ptr().cast(), &mut st) == 0
                        && (st.st_mode & libc::S_IFMT) != libc::S_IFDIR
                    {
                        busy = true;
                        break;
                    }
                }
                libc::closedir(fds);
                if busy {
                    return true;
                }
            }
        }
        if let Ok(maps) = std::fs::read_to_string(format!("/proc/{pid}/maps")) {
            for line in maps.lines() {
                if let Some(idx) = line.find('/') {
                    if under(line[idx..].as_bytes()) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn volumes_child(guest: &[u8]) -> bool {
    let Some(rest) = guest.strip_prefix(b"/Volumes/") else { return false };
    !rest.is_empty() && rest[0] != b'.' && !rest.contains(&b'/')
}

/// Attaches the disk image at guest path `image`. Returns the mounted guest path or `(errno, message)`.
#[inline(never)]
pub fn attach(image: &CStr, mount_point: Option<&CStr>, browse: bool) -> Result<String, (c_int, String)> {
    let mut img_host = [0u8; path::kMax];
    let mut img_guest = [0u8; path::kMax];
    let e = path::resolve(image, true, &mut img_host, Some(&mut img_guest), None);
    if e != 0 {
        let msg = format!(
            "{}: {}",
            image.to_string_lossy(),
            if e == d::ENOENT_ { "No such file or directory" } else { "Invalid argument" }
        );
        return Err((e, msg));
    }
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::stat(img_host.as_ptr().cast(), &mut st) } != 0 {
        let err = errno();
        let msg = unsafe { CStr::from_ptr(libc::strerror(err)) }.to_string_lossy();
        return Err((d::err(err), format!("{}: {msg}", image.to_string_lossy())));
    }
    let img_guest_c = cbuf(&img_guest);
    let is_reg = (st.st_mode & libc::S_IFMT) == libc::S_IFREG;
    let is_bundle = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR && img_guest_c.to_bytes().ends_with(b".sparsebundle");
    if !is_reg && !is_bundle {
        return Err((d::EINVAL_, format!("{}: not a disk image", image.to_string_lossy())));
    }
    if let Some(existing) = bsd_fs::volume_of_image(st.st_dev as u64, st.st_ino as u64) {
        return Ok(existing);
    }
    if let Some(mp) = mount_point {
        let mut mp_host = [0u8; path::kMax];
        let mut mp_guest = [0u8; path::kMax];
        if path::resolve(mp, false, &mut mp_host, Some(&mut mp_guest), None) != 0
            || !volumes_child(cbuf(&mp_guest).to_bytes())
        {
            return Err((d::EINVAL_, format!("{}: disk images attach in /Volumes only", mp.to_string_lossy())));
        }
    }

    let mut volumes = [0u8; path::kMax];
    if path::resolve(c"/Volumes", true, &mut volumes, None, None) != 0 {
        return Err((d::ENOENT_, "no /Volumes".to_string()));
    }
    let volumes_c = cbuf(&volumes);
    unsafe {
        if libc::mkdir(volumes_c.as_ptr(), 0o755) == 0 {
            libc::chmod(volumes_c.as_ptr(), 0o755);
            d::set_guest_mode(Some(volumes_c), -1, 0o755, true);
        }
    }

    let staging_str =
        format!("{}/{}{}", volumes_c.to_string_lossy(), core::str::from_utf8(K_ATTACH_PREFIX).unwrap(), unsafe {
            libc::getpid()
        });
    let staging = CString::new(staging_str).map_err(|_| (d::EINVAL_, "invalid staging path".to_string()))?;
    let _hidden = HiddenFolder::new(staging.clone());
    remove_tree(&staging);

    logf!("ikernel: disk image %s: unpacking", img_guest_c.as_ptr());
    let (mut name, size, free) = match unpack(cbuf(&img_host), &staging) {
        Ok(v) => v,
        Err((code, msg)) => {
            remove_tree(&staging);
            let msg_c = CString::new(msg.as_str()).unwrap_or_default();
            logf!("ikernel: disk image %s: %s", img_guest_c.as_ptr(), msg_c.as_ptr());
            return Err((code, msg));
        }
    };
    name = name.replace('/', ":");
    let Some(token) = make_token() else {
        remove_tree(&staging);
        return Err((d::EIO_, "the volume cannot be marked for its removal at the next boot".to_string()));
    };
    if unsafe { libc::lsetxattr(staging.as_ptr(), K_MARK_ATTR.as_ptr(), token.as_ptr().cast(), token.len(), 0) } != 0 {
        remove_tree(&staging);
        return Err((d::EIO_, "the volume cannot be marked for its removal at the next boot".to_string()));
    }

    let from = mount_source(name.as_bytes(), K_SOURCE_MAX);
    let from_c = CString::new(from).unwrap_or_else(|_| CString::new("idroid-dmg:Volume").unwrap());
    let name_c = CString::new(name.as_str()).unwrap_or_else(|_| CString::new("Volume").unwrap());

    let list = lock_list();
    if list < 0 {
        remove_tree(&staging);
        return Err((d::EIO_, "the list of attached volumes cannot be locked".to_string()));
    }

    let mut placed_guest = None;
    let mut failure: Option<(c_int, &'static str)> = None;
    for i in 0..100 {
        let candidate = if let Some(mp) = mount_point {
            if i != 0 {
                break;
            }
            mp.to_string_lossy().into_owned()
        } else if i == 0 {
            format!("/Volumes/{name}")
        } else {
            format!("/Volumes/{name} {i}")
        };
        let Ok(cand_c) = CString::new(candidate) else { continue };
        let mut target_host = [0u8; path::kMax];
        let mut canonical = [0u8; path::kMax];
        if path::resolve(&cand_c, false, &mut target_host, Some(&mut canonical), None) != 0 {
            continue;
        }
        let canon_c = cbuf(&canonical);
        let host_c = cbuf(&target_host);
        if !volumes_child(canon_c.to_bytes()) {
            break;
        }
        if bsd_fs::is_volume(canon_c) {
            continue;
        }
        if canon_c.to_bytes().len() >= K_MOUNT_POINT_MAX {
            failure = Some((d::ENAMETOOLONG_, "the volume's name is too long"));
            break;
        }
        if place_kind(host_c) < 0 {
            continue;
        }
        let host_str = host_c.to_string_lossy().into_owned();
        if !update_list(list, Some(&token), &host_str, false) {
            failure = Some((d::EIO_, "the volume cannot be listed for its removal at the next boot"));
            break;
        }
        let fsid = {
            let _places = VolumePlaces::all();
            bsd_fs::add_volume(
                canon_c,
                &from_c,
                &name_c,
                K_VOLUME_FLAGS | if browse { 0 } else { K_DONT_BROWSE },
                img_guest_c,
                st.st_dev as u64,
                st.st_ino as u64,
                size,
                free,
                true,
                Some(&token),
            )
        };
        if fsid == -2 {
            update_list(list, None, &host_str, true);
            continue;
        }
        if fsid < 0 {
            update_list(list, None, &host_str, true);
            failure = Some((d::EBUSY_, "too many disk images attached"));
            break;
        }
        if unsafe { libc::rename(staging.as_ptr(), host_c.as_ptr()) } == 0 {
            bsd_fs::publish_volume(fsid);
            placed_guest = Some(canon_c.to_string_lossy().into_owned());
            break;
        } else {
            bsd_fs::cancel_volume(fsid);
            update_list(list, None, &host_str, true);
        }
    }
    unlock_list(list);

    let Some(target_guest) = placed_guest else {
        remove_tree(&staging);
        if let Some((code, msg)) = failure {
            return Err((code, msg.to_string()));
        }
        let label = mount_point.map_or_else(|| name.clone(), |m| m.to_string_lossy().into_owned());
        return Err((d::EBUSY_, format!("{label}: mount point not available (disk images attach in /Volumes)")));
    };

    let target_c = CString::new(target_guest.as_str()).unwrap_or_default();
    logf!("ikernel: disk image %s attached at %s", img_guest_c.as_ptr(), target_c.as_ptr());
    Ok(target_guest)
}

/// Detaches the volume mounted at guest path `on`: 0 or a Darwin errno (EBUSY while in use unless forced).
#[inline(never)]
pub fn detach(on: &CStr, force: bool) -> c_int {
    let mut host = [0u8; path::kMax];
    if path::resolve(on, false, &mut host, None, None) != 0 {
        return d::EINVAL_;
    }
    let host_c = cbuf(&host);
    let list = lock_list();
    if list < 0 {
        return d::EIO_;
    }
    if !bsd_fs::is_volume(on) {
        unlock_list(list);
        return d::EINVAL_;
    }
    let eject = VolumeAccess::new(if force { None } else { Some(host_c) }, true);
    if !force && (!eject.allowed() || in_use(host_c)) {
        unlock_list(list);
        logf!("ikernel: disk image volume %s busy: not detached", on.as_ptr());
        return d::EBUSY_;
    }
    let host_str = host_c.to_string_lossy().into_owned();
    let Some((parent, _)) = host_str.rsplit_once('/') else {
        unlock_list(list);
        return d::EINVAL_;
    };
    let pid = unsafe { libc::getpid() };
    let mut e = 0;
    let mut gone = CString::new(format!("{parent}/{}{pid}-0", core::str::from_utf8(K_DETACH_PREFIX).unwrap())).unwrap();
    let _hidden = {
        for _ in 0..64 {
            let seq = DETACH_COUNTER.fetch_add(1, Ordering::Relaxed);
            gone = CString::new(format!("{parent}/{}{pid}-{seq}", core::str::from_utf8(K_DETACH_PREFIX).unwrap()))
                .unwrap();
            e = if unsafe { libc::rename(host_c.as_ptr(), gone.as_ptr()) } == 0 { 0 } else { errno() };
            if !matches!(e, libc::EEXIST | libc::ENOTEMPTY | libc::ENOTDIR) {
                break;
            }
        }
        HiddenFolder::new(gone.clone())
    };
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if e == libc::ENOENT && unsafe { libc::lstat(host_c.as_ptr(), &mut st) } != 0 && errno() == libc::ENOENT {
        bsd_fs::remove_volume(on);
        update_list(list, None, &host_str, true);
        unlock_list(list);
        logf!("ikernel: disk image volume %s detached (its folder was gone)", on.as_ptr());
        return 0;
    }
    if e != 0 {
        unlock_list(list);
        logf!("ikernel: disk image volume %s: cannot move it away (%s): not detached", on.as_ptr(), unsafe {
            libc::strerror(e)
        });
        return d::EIO_;
    }
    bsd_fs::remove_volume(on);
    update_list(list, None, &host_str, true);
    unlock_list(list);
    remove_tree(&gone);
    logf!("ikernel: disk image volume %s detached", on.as_ptr());
    0
}

fn answer(out: &str, err: &str, code: i32, notice: Option<&str>) -> *mut *mut c_char {
    let script = "[ -n \"$4\" ] && /usr/bin/notifyutil -p \"$4\" >/dev/null 2>&1; printf '%s' \"$1\"; printf '%s' \"$2\" >&2; exit \"$3\"";
    let code_s = code.to_string();
    make_argv(&["sh", "-c", script, "sh", out, err, &code_s, notice.unwrap_or("")])
}

fn info(plist: bool) -> String {
    let vols = bsd_fs::list_volumes();
    let mut out = if plist {
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\t<key>framework</key>\n\t<string>idroid</string>\n\
\t<key>images</key>\n\t<array>\n"
            .to_string()
    } else {
        "framework       : idroid (ikernel disk images: unpacked, read-only)\n".to_string()
    };
    for v in &vols {
        let disk = 4 + (v.fsid - 0x1000010);
        let d = format!("/dev/disk{disk}");
        if plist {
            out.push_str(&format!(
                "\t\t<dict>\n\t\t\t<key>image-path</key>\n\t\t\t<string>{}</string>\n\
\t\t\t<key>image-type</key>\n\t\t\t<string>read-only disk image</string>\n\
\t\t\t<key>writeable</key>\n\t\t\t<false/>\n\t\t\t<key>removable</key>\n\t\t\t<true/>\n\
\t\t\t<key>system-entities</key>\n\t\t\t<array>\n\t\t\t\t<dict>\n\
\t\t\t\t\t<key>content-hint</key>\n\t\t\t\t\t<string>Apple_HFS</string>\n\
\t\t\t\t\t<key>dev-entry</key>\n\t\t\t\t\t<string>{d}s1</string>\n\
\t\t\t\t\t<key>mount-point</key>\n\t\t\t\t\t<string>{}</string>\n\
\t\t\t\t</dict>\n\t\t\t</array>\n\t\t</dict>\n",
                xml_escape(&v.image),
                xml_escape(&v.on)
            ));
        } else {
            out.push_str(&format!(
                "================================================\n\
image-path      : {}\n\
image-type      : read-only disk image\n\
blockcount      : {}\n\
blocksize       : 512\n\
writeable       : FALSE\n\
removable       : TRUE\n\
image-encrypted : false\n\
{d}          \tApple_partition_scheme         \t\n\
{d}s1        \tApple_HFS                      \t{}\n",
                v.image,
                v.size / 512,
                v.on
            ));
        }
    }
    if plist {
        out.push_str("\t</array>\n</dict>\n</plist>\n");
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExecRequest {
    pub verb: String,
    pub target: Option<String>,
    pub mount_point: Option<String>,
    pub mount_root: Option<String>,
    pub attaching: bool,
    pub plist: bool,
    pub quiet: bool,
    pub browse: bool,
    pub force: bool,
}

/// Parses `/usr/bin/hdiutil` attach/detach/info requests without performing any disk I/O.
#[inline(never)]
pub fn plan_exec(exe: &CStr, argv: &[*const c_char]) -> Option<ExecRequest> {
    if !d::g_macos_ssv.load(Ordering::Relaxed) || exe != c"/usr/bin/hdiutil" {
        return None;
    }
    if argv.len() < 2 || argv[0].is_null() || argv[1].is_null() {
        return None;
    }
    let arg_str = |idx: usize| -> Option<&str> {
        let p = *argv.get(idx)?;
        if p.is_null() {
            return None;
        }
        // SAFETY: argv entries are NUL-terminated strings copied by proc::enter_image.
        unsafe { CStr::from_ptr(p) }.to_str().ok()
    };
    let verb = arg_str(1)?;
    if verb == "info" {
        let mut plist = false;
        let mut i = 2;
        while let Some(a) = arg_str(i) {
            if a == "-plist" {
                plist = true;
            }
            i += 1;
        }
        return Some(ExecRequest {
            verb: verb.to_string(),
            target: None,
            mount_point: None,
            mount_root: None,
            attaching: false,
            plist,
            quiet: false,
            browse: true,
            force: false,
        });
    }
    let attaching = matches!(verb, "attach" | "mount");
    let detaching = matches!(verb, "detach" | "eject" | "unmount");
    if !attaching && !detaching {
        return None;
    }

    let (mut plist, mut quiet, mut browse, mut force) = (false, false, true, false);
    let mut mount_point = None;
    let mut mount_root = None;
    let mut target = None;
    let mut i = 2;
    while let Some(raw) = arg_str(i) {
        if raw.len() > 1 && raw.starts_with('-') {
            let opt = raw.trim_start_matches('-');
            if opt == "plist" {
                plist = true;
            } else if opt == "quiet" {
                quiet = true;
            } else if opt == "force" {
                force = true;
            } else if opt == "nobrowse" {
                browse = false;
            } else if opt == "mountpoint" {
                if let Some(val) = arg_str(i + 1) {
                    mount_point = Some(val.to_string());
                    i += 1;
                }
            } else if opt == "mountroot" {
                if let Some(val) = arg_str(i + 1) {
                    mount_root = Some(val.to_string());
                    i += 1;
                }
            } else if matches!(
                opt,
                "shadow"
                    | "drivekey"
                    | "section"
                    | "owners"
                    | "imagekey"
                    | "recover"
                    | "cacert"
                    | "encryption"
                    | "certificate"
                    | "pubkey"
            ) && arg_str(i + 1).is_some_and(|v| !v.starts_with('-'))
            {
                i += 1;
            }
        } else if target.is_none() {
            target = Some(raw.to_string());
        }
        i += 1;
    }
    let target = target?;
    Some(ExecRequest {
        verb: verb.to_string(),
        target: Some(target),
        mount_point,
        mount_root,
        attaching,
        plist,
        quiet,
        browse,
        force,
    })
}

/// Runs the planned `hdiutil` request and returns an argv array for `/bin/sh`.
#[inline(never)]
pub fn run_exec(request: &ExecRequest) -> *mut *mut c_char {
    if request.verb == "info" {
        return answer(&info(request.plist), "", 0, None);
    }
    let target = request.target.as_deref().unwrap_or("");
    let mut out = String::new();
    let mut err = String::new();
    let mut code = 0;
    let mut notice = None;
    if request.attaching {
        let computed_mp = if request.mount_point.is_none() {
            request.mount_root.as_ref().map(|mr| {
                let base = target.rsplit('/').next().unwrap_or(target);
                let stem = match base.rfind('.') {
                    Some(dot) if dot > 0 => &base[..dot],
                    _ => base,
                };
                format!("{mr}/{stem}")
            })
        } else {
            None
        };
        let mp_str = request.mount_point.as_deref().or(computed_mp.as_deref());
        let target_c = CString::new(target).unwrap_or_default();
        let mp_c = mp_str.and_then(|s| CString::new(s).ok());
        match attach(&target_c, mp_c.as_deref(), request.browse) {
            Err((_, msg)) => {
                err = format!("hdiutil: attach failed - {msg}\n");
                code = 1;
            }
            Ok(on) => {
                notice = Some("com.apple.system.kernel.mount");
                let on_c = CString::new(on.as_str()).unwrap_or_default();
                let n = disk_number(&on_c);
                if request.plist {
                    out = format!(
                        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\t<key>system-entities</key>\n\t<array>\n\t\t<dict>\n\
\t\t\t<key>content-hint</key>\n\t\t\t<string>Apple_HFS</string>\n\
\t\t\t<key>dev-entry</key>\n\t\t\t<string>/dev/disk{n}s1</string>\n\
\t\t\t<key>mount-point</key>\n\t\t\t<string>{}</string>\n\
\t\t\t<key>potentially-mountable</key>\n\t\t\t<true/>\n\
\t\t\t<key>volume-kind</key>\n\t\t\t<string>hfs</string>\n\
\t\t</dict>\n\t</array>\n</dict>\n</plist>\n",
                        xml_escape(&on)
                    );
                } else if !request.quiet {
                    out = format!(
                        "/dev/disk{n}          \tApple_partition_scheme         \t\n\
/dev/disk{n}s1        \tApple_HFS                      \t{on}\n"
                    );
                }
            }
        }
    } else {
        let mut canonical = String::new();
        let disk_num = target
            .strip_prefix("/dev/disk")
            .or_else(|| target.strip_prefix("disk"))
            .and_then(|rest| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|d| d.parse::<i32>().ok());
        if let Some(dn) = disk_num {
            for v in bsd_fs::list_volumes() {
                if 4 + (v.fsid - 0x1000010) == dn {
                    canonical = v.on;
                    break;
                }
            }
        } else if let Ok(tc) = CString::new(target) {
            let mut host = [0u8; path::kMax];
            let mut can = [0u8; path::kMax];
            if path::resolve(&tc, false, &mut host, Some(&mut can), None) == 0 {
                canonical = cbuf(&can).to_string_lossy().into_owned();
            }
        }
        let canon_c = CString::new(canonical.as_str()).unwrap_or_default();
        if canonical.is_empty() || !bsd_fs::is_volume(&canon_c) {
            return answer("", &format!("hdiutil: {} failed - No such volume\n", request.verb), 1, None);
        }
        let n = disk_number(&canon_c);
        let e = detach(&canon_c, request.force);
        if e != 0 {
            let why = if e == d::EBUSY_ { "Resource busy" } else { canonical.as_str() };
            err = format!("hdiutil: {} failed - {why}\n", request.verb);
            code = 1;
        } else {
            notice = Some("com.apple.system.kernel.unmount");
            if !request.quiet {
                out = format!("\"disk{n}\" ejected.\n");
            }
        }
    }
    answer(&out, &err, code, notice)
}

/// Hook called by `bsd::do_open` before opening a file: when `DiskImageMounter` opens a disk image
/// read-only on macOS, attach the image and replace the process with a shell that posts
/// `com.apple.system.kernel.mount` and opens the mounted volume.
#[inline(never)]
pub fn opening(host_path: &CStr, linux_flags: c_int) {
    if !d::g_macos_ssv.load(Ordering::Relaxed) || (linux_flags & libc::O_ACCMODE) != libc::O_RDONLY {
        return;
    }
    let exe = unsafe { cbuf(&*crate::g_exe_path.get()) }.to_bytes();
    if !exe.ends_with(b"/CoreServices/DiskImageMounter.app/Contents/MacOS/DiskImageMounter") {
        return;
    }
    let mut hp_bytes = host_path.to_bytes();
    if let Some(pos) = hp_bytes.windows(13).position(|w| w == b".sparsebundle") {
        let end = pos + 13;
        if end == hp_bytes.len() || hp_bytes[end] == b'/' {
            hp_bytes = &hp_bytes[..end];
        }
    }
    if !image_name(hp_bytes) {
        return;
    }
    let root = path::root().to_bytes();
    let Some(guest_bytes) = hp_bytes.strip_prefix(root).filter(|r| r.starts_with(b"/")) else {
        return;
    };
    let Ok(hp_c) = CString::new(hp_bytes) else { return };
    let mut st: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::stat(hp_c.as_ptr(), &mut st) } != 0 {
        return;
    }
    let kind = st.st_mode & libc::S_IFMT;
    if kind != libc::S_IFREG && kind != libc::S_IFDIR {
        return;
    }
    let Ok(guest_c) = CString::new(guest_bytes) else { return };
    let Ok(on) = attach(&guest_c, None, true) else { return };
    let Ok(on_c) = CString::new(on) else { return };
    let argv: [*const c_char; 6] = [
        c"sh".as_ptr(),
        c"-c".as_ptr(),
        c"/usr/bin/notifyutil -p com.apple.system.kernel.mount >/dev/null 2>&1; sleep 1; exec /usr/bin/open \"$1\""
            .as_ptr(),
        c"sh".as_ptr(),
        on_c.as_ptr(),
        null(),
    ];
    proc::exec_replace(c"/bin/sh", argv.as_ptr());
}

/// Whether this exec is `notifyutil -p com.apple.system.kernel.{mount,unmount}` (runs as root).
#[inline(never)]
pub fn root_exec(exe: &CStr, argv: *const *const c_char) -> bool {
    if !d::g_macos_ssv.load(Ordering::Relaxed) || exe != c"/usr/bin/notifyutil" || argv.is_null() {
        return false;
    }
    // SAFETY: argv is a NUL-terminated array of NUL-terminated C strings.
    unsafe {
        if (*argv).is_null() || (*argv.add(1)).is_null() || (*argv.add(2)).is_null() || !(*argv.add(3)).is_null() {
            return false;
        }
        let a1 = CStr::from_ptr(*argv.add(1));
        let a2 = CStr::from_ptr(*argv.add(2));
        a1 == c"-p" && (a2 == c"com.apple.system.kernel.mount" || a2 == c"com.apple.system.kernel.unmount")
    }
}

/// At boot, before the first process: removes volumes left attached by an earlier boot and any
/// interrupted attach/detach hidden folders in /Volumes.
pub fn boot() {
    let root = path::root().to_bytes();
    let lf = list_path("");
    let tmp = list_path(".new");
    unsafe { libc::unlink(tmp.as_ptr()) };
    if let Ok(contents) =
        std::fs::read_to_string(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(lf.as_bytes()))
    {
        for line in contents.lines() {
            let Some((token, p)) = line.split_once(' ') else { continue };
            let pb = p.as_bytes();
            let Some(guest) = pb.strip_prefix(root) else { continue };
            if !volumes_child(guest) || p.contains("/../") {
                continue;
            }
            let Ok(pc) = CString::new(p) else { continue };
            let mut mark = [0u8; 2 * K_TOKEN_BYTES + 1];
            let n =
                unsafe { libc::lgetxattr(pc.as_ptr(), K_MARK_ATTR.as_ptr(), mark.as_mut_ptr().cast(), mark.len() - 1) };
            if n > 0 && &mark[..n as usize] == token.as_bytes() {
                remove_tree(&pc);
            } else if n >= 0 || errno() != libc::ENOENT {
                logf!("ikernel: %s: not the disk image volume attached there: left", pc.as_ptr());
            }
        }
        unsafe { libc::unlink(lf.as_ptr()) };
    }
    let mut volumes = [0u8; path::kMax];
    if path::resolve(c"/Volumes", true, &mut volumes, None, None) == 0 {
        let vol_c = cbuf(&volumes);
        unsafe {
            let dir = libc::opendir(vol_c.as_ptr());
            if !dir.is_null() {
                loop {
                    let e = libc::readdir(dir);
                    if e.is_null() {
                        break;
                    }
                    let name = CStr::from_ptr((*e).d_name.as_ptr()).to_bytes();
                    if !name.starts_with(K_ATTACH_PREFIX) && !name.starts_with(K_DETACH_PREFIX) {
                        continue;
                    }
                    let mut p = vol_c.to_bytes().to_vec();
                    p.push(b'/');
                    p.extend_from_slice(name);
                    if let Ok(pc) = CString::new(p) {
                        remove_tree(&pc);
                    }
                }
                libc::closedir(dir);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn mount_source_escapes_spaces_and_preserves_utf8_without_splitting() {
        assert_eq!(mount_source(b"My App 1.0", K_SOURCE_MAX), b"idroid-dmg:My%20App%201.0");
        assert_eq!(mount_source("Café".as_bytes(), K_SOURCE_MAX), "idroid-dmg:Café".as_bytes());
        // Truncating right before a 2-byte UTF-8 char or %20 escape does not emit partial bytes.
        assert_eq!(mount_source(b"a b", 14), b"idroid-dmg:a");
        assert_eq!(mount_source("aé".as_bytes(), 14), b"idroid-dmg:a");
        assert!(in_hidden_folder(b"/Volumes/.idroid-attach-123/foo"));
        assert!(in_hidden_folder(b"/Volumes/.idroid-detach-123-0"));
        assert!(!in_hidden_folder(b"/Volumes/MyApp"));
    }

    #[test]
    fn plan_exec_handles_attach_detach_and_info_on_macos() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let prev = d::g_macos_ssv.swap(true, Ordering::Relaxed);
        let argv_attach = [
            c"hdiutil".as_ptr(),
            c"attach".as_ptr(),
            c"-nobrowse".as_ptr(),
            c"-plist".as_ptr(),
            c"-mountpoint".as_ptr(),
            c"/Volumes/Test".as_ptr(),
            c"/Users/darwin/Downloads/App.dmg".as_ptr(),
            null(),
        ];
        let req = plan_exec(c"/usr/bin/hdiutil", &argv_attach).expect("planned attach");
        assert_eq!(req.verb, "attach");
        assert!(req.attaching);
        assert!(req.plist);
        assert!(!req.browse);
        assert_eq!(req.mount_point.as_deref(), Some("/Volumes/Test"));
        assert_eq!(req.target.as_deref(), Some("/Users/darwin/Downloads/App.dmg"));

        let argv_detach =
            [c"hdiutil".as_ptr(), c"detach".as_ptr(), c"-force".as_ptr(), c"/Volumes/Test".as_ptr(), null()];
        let req2 = plan_exec(c"/usr/bin/hdiutil", &argv_detach).expect("planned detach");
        assert_eq!(req2.verb, "detach");
        assert!(!req2.attaching);
        assert!(req2.force);
        assert_eq!(req2.target.as_deref(), Some("/Volumes/Test"));

        let argv_info = [c"hdiutil".as_ptr(), c"info".as_ptr(), c"-plist".as_ptr(), null()];
        let req3 = plan_exec(c"/usr/bin/hdiutil", &argv_info).expect("planned info");
        assert_eq!(req3.verb, "info");
        assert!(req3.plist);

        let notify_argv = [c"notifyutil".as_ptr(), c"-p".as_ptr(), c"com.apple.system.kernel.mount".as_ptr(), null()];
        assert!(root_exec(c"/usr/bin/notifyutil", notify_argv.as_ptr()));
        let bad_notify = [c"notifyutil".as_ptr(), c"-p".as_ptr(), c"com.apple.other".as_ptr(), null()];
        assert!(!root_exec(c"/usr/bin/notifyutil", bad_notify.as_ptr()));

        d::g_macos_ssv.store(false, Ordering::Relaxed);
        assert!(plan_exec(c"/usr/bin/hdiutil", &argv_attach).is_none());
        assert!(!root_exec(c"/usr/bin/notifyutil", notify_argv.as_ptr()));
        d::g_macos_ssv.store(prev, Ordering::Relaxed);
    }

    #[test]
    fn unmount_and_detach_remove_attached_volume_directory() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        bsd_fs::init_volumes();
        let prev = d::g_macos_ssv.swap(true, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ikernel-dmg-{}", std::process::id()));
        let root = dir.join("rootfs");
        let _ = std::fs::remove_dir_all(&dir);
        let vol = root.join("Volumes/Sample");
        std::fs::create_dir_all(&vol).unwrap();
        std::fs::write(vol.join("readme.txt"), b"hello").unwrap();
        let root_c = CString::new(root.as_os_str().as_bytes()).unwrap();
        path::set_root(&root_c);

        let fsid = bsd_fs::add_volume(
            c"/Volumes/Sample",
            c"idroid-dmg:Sample",
            c"Sample",
            K_VOLUME_FLAGS,
            c"/Users/darwin/Sample.dmg",
            1,
            2,
            4096 * 1024,
            0,
            false,
            None,
        );
        assert!(fsid >= 0x1000010);
        let vol_c = CString::new(vol.as_os_str().as_bytes()).unwrap();
        assert!(d::is_read_only_host_path(&vol_c));
        assert!(bsd_fs::is_volume(c"/Volumes/Sample"));

        let res = bsd_fs::unmount_attached(c"/Volumes/Sample", 0x80000).expect("handled unmount");
        assert_eq!(res, crate::trap::Sys::ok(0));
        assert!(!bsd_fs::is_volume(c"/Volumes/Sample"));
        assert!(!vol.exists());
        assert!(!d::is_read_only_host_path(&vol_c));

        d::g_macos_ssv.store(prev, Ordering::Relaxed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
