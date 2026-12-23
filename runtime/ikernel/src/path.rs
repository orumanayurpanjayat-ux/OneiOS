// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/path.h, kernel/path.cpp. Guest paths: the guest's "/" is the rootfs directory on the host. Symbolic links
//! are resolved here, component by component, so that absolute link targets stay inside the
//! root (the firmware has many: /var -> private/var, /System/Cryptexes/OS -> ...).

use core::cell::RefCell;
use core::ffi::{c_int, CStr};
use core::sync::atomic::{AtomicBool, Ordering};
use std::ffi::CString;

use crate::darwin;
use crate::global::{cbuf, cstrlen, find, Global};
use crate::sys::{errno, set_errno};

pub const kMax: usize = 4096;

// Bounded lock-free-on-contention cache of immutable system-prefix directory and symlink
// resolutions (/System outside writable Volumes/Caches, /usr outside /usr/local, /bin, /sbin).
// Each slot is guarded by its own AtomicBool try-lock: a thread finding a slot busy skips the
// cache and walks normally without blocking.
const kSysCacheSlots: usize = 1024;
const kSysCacheMaxLen: usize = 256;

#[repr(align(64))]
struct SysCacheSlot {
    busy: AtomicBool,
    valid: bool,
    kind: u8, // 1 = dir, 2 = symlink
    klen: u16,
    tlen: u16,
    hash: u64,
    key: [u8; kSysCacheMaxLen],
    target: [u8; kSysCacheMaxLen],
}

impl SysCacheSlot {
    const fn new() -> Self {
        Self {
            busy: AtomicBool::new(false),
            valid: false,
            kind: 0,
            klen: 0,
            tlen: 0,
            hash: 0,
            key: [0; kSysCacheMaxLen],
            target: [0; kSysCacheMaxLen],
        }
    }
}

static g_sys_cache: Global<[SysCacheSlot; kSysCacheSlots]> =
    Global::new([const { SysCacheSlot::new() }; kSysCacheSlots]);

#[inline]
fn fnv1a(s: &[u8]) -> u64 {
    let mut h: u64 = 14695981039346656037;
    for &b in s {
        h ^= b as u64;
        h = h.wrapping_mul(1099511628211);
    }
    h
}

#[inline]
fn has_path_prefix(s: &[u8], p: &[u8]) -> bool {
    s.len() >= p.len() && &s[..p.len()] == p && (s.len() == p.len() || s[p.len()] == b'/')
}

#[inline]
fn is_cacheable_system_prefix(guest: &[u8]) -> bool {
    if guest.len() < 4 || guest.len() >= kSysCacheMaxLen || guest[0] != b'/' {
        return false;
    }
    if has_path_prefix(guest, b"/System") {
        if has_path_prefix(guest, b"/System/Volumes") || has_path_prefix(guest, b"/System/Library/Caches") {
            return false;
        }
        return true;
    }
    if has_path_prefix(guest, b"/usr") {
        if has_path_prefix(guest, b"/usr/local") {
            return false;
        }
        return true;
    }
    has_path_prefix(guest, b"/bin") || has_path_prefix(guest, b"/sbin")
}

fn sys_cache_lookup(key: &[u8], h: u64, target_out: &mut [u8; kMax]) -> Option<(u8, usize)> {
    // SAFETY: per-slot `busy` try-lock serializes all reads and writes of the slot's fields.
    unsafe {
        let slot = &mut (*g_sys_cache.get())[(h as usize) & (kSysCacheSlots - 1)];
        if slot.busy.swap(true, Ordering::Acquire) {
            return None;
        }
        let mut res = None;
        if slot.valid && slot.hash == h && slot.klen as usize == key.len() && &slot.key[..key.len()] == key {
            if slot.kind == 1 {
                res = Some((1, 0));
            } else if slot.kind == 2 && (slot.tlen as usize) < kSysCacheMaxLen {
                let tlen = slot.tlen as usize;
                target_out[..tlen].copy_from_slice(&slot.target[..tlen]);
                target_out[tlen] = 0;
                res = Some((2, tlen));
            }
        }
        slot.busy.store(false, Ordering::Release);
        res
    }
}

fn sys_cache_insert(key: &[u8], h: u64, kind: u8, target: &[u8]) {
    if key.len() >= kSysCacheMaxLen || (kind == 2 && target.len() >= kSysCacheMaxLen) {
        return;
    }
    // SAFETY: per-slot `busy` try-lock serializes all reads and writes of the slot's fields.
    unsafe {
        let slot = &mut (*g_sys_cache.get())[(h as usize) & (kSysCacheSlots - 1)];
        if slot.busy.swap(true, Ordering::Acquire) {
            return;
        }
        slot.valid = false;
        slot.hash = h;
        slot.klen = key.len() as u16;
        slot.kind = kind;
        slot.key[..key.len()].copy_from_slice(key);
        slot.key[key.len()] = 0;
        if kind == 2 {
            slot.tlen = target.len() as u16;
            slot.target[..target.len()].copy_from_slice(target);
            slot.target[target.len()] = 0;
        } else {
            slot.tlen = 0;
        }
        slot.valid = true;
        slot.busy.store(false, Ordering::Release);
    }
}

/// Invalidates all entries in the immutable system-prefix path cache.
pub fn invalidate_sys_cache() {
    // SAFETY: each slot is acquired via its busy try-lock (spinning briefly on rare concurrent
    // invalidation) before clearing valid.
    unsafe {
        for slot in (*g_sys_cache.get()).iter_mut() {
            while slot.busy.swap(true, Ordering::Acquire) {
                core::hint::spin_loop();
            }
            slot.valid = false;
            slot.busy.store(false, Ordering::Release);
        }
    }
}

/// Clears any busy flags and entries in a single-threaded forked child.
pub fn reset_sys_cache_after_fork() {
    // SAFETY: single-threaded in forked child.
    unsafe {
        for slot in (*g_sys_cache.get()).iter_mut() {
            slot.busy.store(false, Ordering::Relaxed);
            slot.valid = false;
        }
    }
}

/// Invalidates the system-prefix cache if `host_path` falls under a cacheable system prefix.
pub fn invalidate_sys_cache_host(host_path: &CStr) {
    let root = root_bytes();
    let h = host_path.to_bytes();
    if root.is_empty() || h.len() <= root.len() || &h[..root.len()] != root {
        return;
    }
    let guest = &h[root.len()..];
    if is_cacheable_system_prefix(guest) {
        invalidate_sys_cache();
    }
}

// Opt-in only. Older Android syscall filters can reject openat2.
pub static DIRECT_LOOKUP: AtomicBool = AtomicBool::new(false);

static g_root: Global<[u8; kMax]> = Global::new([0; kMax]);
static g_shm: Global<[u8; kMax + 32]> = Global::new([0; kMax + 32]);
static g_root_len: Global<usize> = Global::new(0);
static g_cwd: Global<[u8; kMax]> = Global::new({
    let mut c = [0u8; kMax];
    c[0] = b'/';
    c
});

struct ThreadCwd {
    path: Vec<u8>,
    dev: libc::dev_t,
    ino: libc::ino_t,
}

thread_local! {
    // One host pthread per guest thread. Empty follows the process directory.
    // Allocate only on first use and reuse the bytes across the worker's opens.
    static THREAD_CWD: RefCell<ThreadCwd> = const {
        RefCell::new(ThreadCwd { path: Vec::new(), dev: 0, ino: 0 })
    };
}

fn root_bytes() -> &'static [u8] {
    // SAFETY: the root is set once at start-up (set_root), before any guest code runs.
    unsafe { &(&*g_root.get())[..*g_root_len.get()] }
}

// Appends component c to the guest path buffer p (length *len).
fn append(p: &mut [u8; kMax], len: &mut usize, c: &[u8]) -> bool {
    let n = c.len();
    if *len + 1 + n + 1 > kMax {
        return false;
    }
    if *len == 0 || p[*len - 1] != b'/' {
        p[*len] = b'/';
        *len += 1;
    }
    p[*len..*len + n].copy_from_slice(c);
    *len += n;
    p[*len] = 0;
    true
}

fn pop(p: &mut [u8; kMax], len: &mut usize) {
    while *len > 1 && p[*len - 1] != b'/' {
        *len -= 1;
    }
    if *len > 1 {
        *len -= 1;
    }
    p[*len] = 0;
}

// guest: a C string's bytes (no NUL).
fn to_host(guest: &[u8], host: &mut [u8; kMax]) -> bool {
    let root = root_bytes();
    let n = guest.len();
    if root.len() + n + 1 > kMax {
        return false;
    }
    host[..root.len()].copy_from_slice(root);
    host[root.len()..root.len() + n].copy_from_slice(guest);
    host[root.len() + n] = 0;
    true
}

fn lstat_mode(path: &[u8]) -> Option<libc::mode_t> {
    // SAFETY: path is NUL-terminated (a to_host result); st is a local.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::lstat(path.as_ptr().cast(), &mut st) != 0 {
            return None;
        }
        Some(st.st_mode & libc::S_IFMT)
    }
}

pub fn set_root(r_in: &CStr) {
    // Absolute: host paths read back from /proc/self/fd are matched against it.
    let mut abs = [0u8; kMax];
    // SAFETY: realpath writes at most PATH_MAX (4096) bytes into abs.
    let ok = unsafe { !libc::realpath(r_in.as_ptr(), abs.as_mut_ptr().cast()).is_null() };
    let r: &[u8] = if ok { cbuf(&abs).to_bytes() } else { r_in.to_bytes() };
    let mut len = r.len();
    while len > 1 && r[len - 1] == b'/' {
        len -= 1;
    }
    // SAFETY: start-up, before any other thread runs.
    unsafe {
        let root = &mut *g_root.get();
        root[..len].copy_from_slice(&r[..len]);
        root[len] = 0;
        *g_root_len.get() = len;
        let shm = &mut *g_shm.get();
        if shm[0] == 0 {
            libc::snprintf(shm.as_mut_ptr().cast(), shm.len(), c"%s/../.ikernel-shm".as_ptr(), root.as_ptr());
        }
    }
    invalidate_sys_cache();
}

pub fn root() -> &'static CStr {
    // SAFETY: set once at start-up.
    cbuf(unsafe { &*g_root.get() })
}

pub fn root_len() -> usize {
    // SAFETY: set once at start-up.
    unsafe { *g_root_len.get() }
}

/// The host directory of this boot's shared memory files (POSIX shared memory and
/// semaphores, IOSurfaces, memory entries): .ikernel-shm beside the root, where the guest
/// cannot list or clean it. A boot empties it. set_shm_parent puts it in another directory
/// (--scratch), so that a program can run beside a system booted on the same root.
pub fn set_shm_parent(dir: &CStr) {
    let mut abs = [0u8; kMax];
    // SAFETY: realpath writes at most PATH_MAX bytes into abs; start-up, before other threads.
    unsafe {
        let d = if libc::realpath(dir.as_ptr(), abs.as_mut_ptr().cast()).is_null() {
            dir.as_ptr()
        } else {
            abs.as_ptr().cast()
        };
        let shm = &mut *g_shm.get();
        libc::snprintf(shm.as_mut_ptr().cast(), shm.len(), c"%s/.ikernel-shm".as_ptr(), d);
    }
}

pub fn shm_dir() -> &'static CStr {
    // SAFETY: set once at start-up.
    cbuf(unsafe { &*g_shm.get() })
}

/// The process directory. A thread override only affects relative lookups.
fn cwd() -> &'static CStr {
    // SAFETY: as the C++ returns its g_cwd: changed only by chdir.
    cbuf(unsafe { &*g_cwd.get() })
}

/// Changes the working directory; returns 0 or a Darwin errno.
pub fn chdir(guest: &CStr) -> c_int {
    change_dir(guest, Directory::Process)
}

/// XNU's __pthread_fchdir(-1) releases just this worker's directory.
pub fn clear_thread_cwd() -> c_int {
    THREAD_CWD.with_borrow_mut(|dir| {
        if dir.path.is_empty() {
            return darwin::EBADF_;
        }
        dir.path.clear();
        0
    })
}

enum Directory<'a> {
    Process,
    Thread(Option<&'a libc::stat>),
}

pub fn thread_chdir(guest: &CStr, source: Option<&libc::stat>) -> c_int {
    change_dir(guest, Directory::Thread(source))
}

/// Only an already-canonical directory from /proc/self/fd on sealed System
/// can skip a second guest walk. Exclude writable subtrees and deleted names.
pub(crate) fn sealed_directory(guest: &CStr) -> bool {
    let g = guest.to_bytes();
    darwin::is_macos_sealed_guest_path(guest)
        && !g.ends_with(b" (deleted)")
        && ![b"/System/Volumes".as_slice(), b"/System/Library/Caches", b"/usr/local"]
            .iter()
            .any(|&p| g.strip_prefix(p).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/")))
}

pub(crate) fn chdir_fd(guest: &CStr, host: &CStr, source: &libc::stat, thread: bool) -> c_int {
    let target = if thread { Directory::Thread(Some(source)) } else { Directory::Process };
    if !sealed_directory(guest) {
        return change_dir(guest, target);
    }
    // Use the descriptor for the directory identity. The thread-local path
    // still checks that identity on every relative lookup.
    set_cwd(guest, host, source, target)
}

fn change_dir(guest: &CStr, target: Directory) -> c_int {
    let mut host = [0u8; kMax];
    let mut resolved = [0u8; kMax];
    let mut direct = None;
    let e = resolve_impl(guest, true, &mut host, Some(&mut resolved), None, Some(&mut direct));
    if e != 0 {
        return e;
    }
    if let Some(st) = direct {
        return set_cwd(cbuf(&resolved), cbuf(&host), &st, target);
    }
    // SAFETY: host is NUL-terminated by resolve; st is a local.
    let st = unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::stat(host.as_ptr().cast(), &mut st) != 0 {
            return darwin::err(errno());
        }
        st
    };
    set_cwd(cbuf(&resolved), cbuf(&host), &st, target)
}

fn set_cwd(resolved: &CStr, host: &CStr, st: &libc::stat, target: Directory) -> c_int {
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return darwin::ENOTDIR_;
    }
    let n = resolved.to_bytes().len();
    if let Directory::Thread(source) = target {
        if source.is_some_and(|fd| fd.st_dev != st.st_dev || fd.st_ino != st.st_ino) {
            return darwin::ENOENT_;
        }
        // SAFETY: host is a NUL-terminated, resolved directory.
        if unsafe { libc::access(host.as_ptr(), libc::X_OK) } != 0 {
            return darwin::err(errno());
        }
        THREAD_CWD.with_borrow_mut(|dir| {
            dir.path.clear();
            dir.path.extend_from_slice(resolved.to_bytes());
            dir.dev = st.st_dev;
            dir.ino = st.st_ino;
        });
        return 0;
    }
    // SAFETY: as the C++'s strcpy into g_cwd.
    unsafe { (&mut *g_cwd.get())[..=n].copy_from_slice(resolved.to_bytes_with_nul()) };
    0
}

/// Verify the full current spelling on every lookup. A rename or symlink
/// replacement must never inherit a previously successful direct lookup.
fn direct_lookup(guest: &[u8], follow: bool, host: &mut [u8; kMax], stat: Option<&mut Option<libc::stat>>) -> bool {
    if !darwin::g_macos_ssv.load(Ordering::Relaxed)
        || guest.len() < 10
        || ![b"/Users/".as_slice(), b"/Applications/", b"/Library/", b"/private/var/"]
            .iter()
            .any(|p| guest.starts_with(p))
        || guest[1..].split(|&b| b == b'/').any(|part| matches!(part, b"" | b"." | b"..") || part.contains(&0))
        || !to_host(guest, host)
    {
        return false;
    }
    let Some(_guard) = crate::bsd_aio::try_private_open() else { return false };
    // linux/openat2.h: flags, mode, resolve. O_PATH | O_NOFOLLOW may
    // return the final link itself but never follows a component.
    const RESOLVE_NO_SYMLINKS: u64 = 4;
    let flags = libc::O_PATH | libc::O_CLOEXEC | if follow { 0 } else { libc::O_NOFOLLOW };
    let how = [flags as u64, 0, RESOLVE_NO_SYMLINKS];
    // SAFETY: host is a NUL-terminated copy. The fresh private fd is
    // closed before the guard drops. Any failure uses the usual walker.
    unsafe {
        let fd =
            libc::syscall(libc::SYS_openat2, libc::AT_FDCWD, host.as_ptr(), how.as_ptr(), core::mem::size_of_val(&how))
                as c_int;
        if fd < 0 {
            return false;
        }
        if let Some(out) = stat {
            let mut st: libc::stat = core::mem::zeroed();
            if libc::fstat(fd, &mut st) == 0 {
                *out = Some(st);
            }
        }
        libc::close(fd);
    }
    true
}

/// Resolves a guest path (relative to cwd or base_guest if given) to a host path.
/// follow_last: resolve a symbolic link in the last component. Returns 0 or a Darwin
/// errno (ELOOP, ENAMETOOLONG). A missing component is not an error here: the host call
/// on the result reports it.
pub fn resolve(
    guest: &CStr,
    follow_last: bool,
    host_out: &mut [u8; kMax],
    guest_out: Option<&mut [u8; kMax]>,
    base: Option<&CStr>,
) -> c_int {
    resolve_impl(guest, follow_last, host_out, guest_out, base, None)
}

/// Like `resolve`, and also returns the final component's `lstat` metadata in `st_out` when the
/// walk obtained it for a non-symlink, avoiding a redundant `stat`/`lstat` syscall in `do_stat`.
pub fn resolve_stat(
    guest: &CStr,
    follow_last: bool,
    host_out: &mut [u8; kMax],
    guest_out: Option<&mut [u8; kMax]>,
    base: Option<&CStr>,
    st_out: &mut Option<libc::stat>,
) -> c_int {
    *st_out = None;
    resolve_impl(guest, follow_last, host_out, guest_out, base, Some(st_out))
}

fn resolve_impl(
    guest: &CStr,
    follow_last: bool,
    host_out: &mut [u8; kMax],
    guest_out: Option<&mut [u8; kMax]>,
    base: Option<&CStr>,
    mut stat: Option<&mut Option<libc::stat>>,
) -> c_int {
    // pending: the rest of the path still to walk; out: the resolved guest prefix.
    let mut pending = [0u8; kMax];
    let mut out = [0u8; kMax];
    let mut link = [0u8; kMax];
    let mut tmp = [0u8; kMax];
    let g = guest.to_bytes();
    let plen = g.len();
    if plen >= kMax {
        return darwin::ENAMETOOLONG_;
    }
    if plen == 0 {
        return darwin::ENOENT_;
    }
    pending[..plen].copy_from_slice(g);
    pending[plen] = 0;
    if DIRECT_LOOKUP.load(Ordering::Relaxed)
        && direct_lookup(&pending[..plen], follow_last, host_out, stat.as_deref_mut())
    {
        if let Some(resolved) = guest_out {
            resolved[..=plen].copy_from_slice(&pending[..=plen]);
        }
        return 0;
    }
    let mut olen;
    if g[0] == b'/' {
        out[0] = b'/';
        out[1] = 0;
        olen = 1;
    } else if let Some(base) = base {
        olen = base.to_bytes().len();
        out[..=olen].copy_from_slice(base.to_bytes_with_nul());
    } else {
        let (len, identity) = THREAD_CWD.with_borrow(|dir| {
            let b = if dir.path.is_empty() { cwd().to_bytes() } else { dir.path.as_slice() };
            out[..b.len()].copy_from_slice(b);
            (b.len(), (!dir.path.is_empty()).then_some((dir.dev, dir.ino)))
        });
        olen = len;
        // This path model does not hold the caller's descriptor open. Fail on a
        // moved directory rather than opening an unrelated replacement by name.
        if let Some(expected) = identity {
            if !to_host(&out[..olen], host_out) {
                return darwin::ENAMETOOLONG_;
            }
            // SAFETY: to_host terminated the path, and st is a local.
            unsafe {
                let mut st: libc::stat = core::mem::zeroed();
                if libc::lstat(host_out.as_ptr().cast(), &mut st) != 0 {
                    return darwin::err(errno());
                }
                if (st.st_dev, st.st_ino) != expected {
                    return darwin::ENOENT_;
                }
            }
        }
    }
    let mut links = 0;
    // Darwin's /.nofollow/ prefix (XNU vfs_lookup.c) forbids traversing symlinks.
    // A rename can still address a final symlink itself, as follow_last is false.
    const PREFIX: &[u8] = b"/.nofollow/";
    let nofollow = g.starts_with(PREFIX);
    let mut pos = if nofollow { PREFIX.len() } else { 0 };
    loop {
        while pending[pos] == b'/' {
            pos += 1;
        }
        if pending[pos] == 0 {
            break;
        }
        let mut end = pos;
        while pending[end] != 0 && pending[end] != b'/' {
            end += 1;
        }
        let n = end - pos;
        let mut last = true;
        let mut k = end;
        while pending[k] != 0 {
            if pending[k] != b'/' {
                last = false;
                break;
            }
            k += 1;
        }
        // "." and ".." are entries of a directory: what they follow has to be one. A file
        // before them is ENOTDIR, as XNU's namei answers, and one that is not there ENOENT.
        if (n == 1 && pending[pos] == b'.') || (n == 2 && pending[pos] == b'.' && pending[pos + 1] == b'.') {
            if !to_host(&out[..olen], &mut tmp) {
                return darwin::ENAMETOOLONG_;
            }
            match lstat_mode(&tmp) {
                None => return darwin::err(errno()),
                Some(m) if m != libc::S_IFDIR => return darwin::ENOTDIR_,
                Some(_) => {}
            }
            if n == 2 {
                pop(&mut out, &mut olen);
            }
            pos = end;
            continue;
        }
        let saved = olen;
        let mut comp = [0u8; kMax];
        comp[..n].copy_from_slice(&pending[pos..end]);
        if !append(&mut out, &mut olen, &comp[..n]) {
            return darwin::ENAMETOOLONG_;
        }
        pos = end;
        if last && !follow_last {
            break;
        }
        // Lookups under /.nofollow/ must never consult or populate the cache so symlinks always ELOOP.
        let cacheable = !nofollow && is_cacheable_system_prefix(&out[..olen]);
        let mut ch = 0u64;
        let mut cached_link_len: Option<usize> = None;
        if cacheable {
            ch = fnv1a(&out[..olen]);
            if let Some((ckind, clen)) = sys_cache_lookup(&out[..olen], ch, &mut link) {
                if ckind == 1 && (!last || stat.is_none()) {
                    continue;
                }
                if ckind == 2 {
                    cached_link_len = Some(clen);
                }
            }
        }
        let ln = if let Some(clen) = cached_link_len {
            if nofollow {
                return darwin::ELOOP_;
            }
            links += 1;
            if links > 32 {
                return darwin::ELOOP_;
            }
            clen
        } else {
            if !to_host(&out[..olen], &mut tmp) {
                return darwin::ENAMETOOLONG_;
            }
            // SAFETY: tmp is NUL-terminated (a to_host result); st is a local.
            let mut st: libc::stat = unsafe { core::mem::zeroed() };
            if unsafe { libc::lstat(tmp.as_ptr().cast(), &mut st) } != 0 {
                // Once an intermediate component fails lstat with ENOENT, none of its descendants
                // can exist or be symlinks. Append remaining components directly unless "." or ".."
                // appears later, preserving traversal/ENOTDIR/ENOENT semantics (iDroid #4378).
                if !last && errno() == libc::ENOENT {
                    let mut rp = pos;
                    let mut has_dot = false;
                    while pending[rp] != 0 {
                        while pending[rp] == b'/' {
                            rp += 1;
                        }
                        if pending[rp] == 0 {
                            break;
                        }
                        let mut re = rp;
                        while pending[re] != 0 && pending[re] != b'/' {
                            re += 1;
                        }
                        let rn = re - rp;
                        if (rn == 1 && pending[rp] == b'.')
                            || (rn == 2 && pending[rp] == b'.' && pending[rp + 1] == b'.')
                        {
                            has_dot = true;
                            break;
                        }
                        rp = re;
                    }
                    if !has_dot {
                        while pending[pos] != 0 {
                            while pending[pos] == b'/' {
                                pos += 1;
                            }
                            if pending[pos] == 0 {
                                break;
                            }
                            let mut re = pos;
                            while pending[re] != 0 && pending[re] != b'/' {
                                re += 1;
                            }
                            let rn = re - pos;
                            let mut rem = [0u8; kMax];
                            rem[..rn].copy_from_slice(&pending[pos..re]);
                            if !append(&mut out, &mut olen, &rem[..rn]) {
                                return darwin::ENAMETOOLONG_;
                            }
                            pos = re;
                        }
                        break;
                    }
                }
                continue;
            }
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype != libc::S_IFLNK {
                if cacheable && ftype == libc::S_IFDIR {
                    sys_cache_insert(&out[..olen], ch, 1, &[]);
                }
                if last && follow_last {
                    if let Some(st_out) = stat.as_deref_mut() {
                        *st_out = Some(st);
                    }
                }
                continue;
            }
            if nofollow {
                return darwin::ELOOP_;
            }
            links += 1;
            if links > 32 {
                return darwin::ELOOP_;
            }
            // SAFETY: tmp is NUL-terminated; readlink writes at most link.len() - 1 bytes.
            let raw_ln = unsafe { libc::readlink(tmp.as_ptr().cast(), link.as_mut_ptr().cast(), link.len() - 1) };
            if raw_ln <= 0 {
                continue;
            }
            let ln = raw_ln as usize;
            link[ln] = 0;
            if cacheable {
                sys_cache_insert(&out[..olen], ch, 2, &link[..ln]);
            }
            ln
        };
        // New pending = link target + rest of the old pending.
        let rest = cstrlen(&pending[pos..]);
        if ln + rest + 1 >= kMax {
            return darwin::ENAMETOOLONG_;
        }
        pending.copy_within(pos..pos + rest + 1, ln);
        pending[..ln].copy_from_slice(&link[..ln]);
        pos = 0;
        if link[0] == b'/' {
            out[0] = b'/';
            out[1] = 0;
            olen = 1;
        } else {
            olen = saved;
            out[olen] = 0;
            if olen == 0 {
                out[0] = b'/';
                out[1] = 0;
                olen = 1;
            }
        }
    }
    if let Some(go) = guest_out {
        go[..=olen].copy_from_slice(&out[..=olen]);
    }
    // Device nodes are the host's (null, zero, random, urandom, tty, ...).
    if out.starts_with(b"/dev/") && olen < kMax {
        if let Some(st_out) = stat.as_deref_mut() {
            *st_out = None;
        }
        host_out[..=olen].copy_from_slice(&out[..=olen]);
        return 0;
    }
    if !to_host(&out[..olen], host_out) {
        return darwin::ENAMETOOLONG_;
    }
    ilog!(kPath, "path %s -> %s", guest.as_ptr(), host_out.as_ptr());
    0
}

fn network_cache_link(src: &[u8], dst: &[u8]) -> bool {
    let Some(cache) = find(src, b"/NetworkCache/") else { return false };
    let Some(blobs) = find(&src[cache..], b"/Blobs/").map(|b| cache + b) else { return false };
    // strncmp(src, dst, blobs - src): dst has src's first `blobs` bytes.
    if dst.len() < blobs || src[..blobs] != dst[..blobs] {
        return false;
    }
    let record = &dst[blobs..];
    record.starts_with(b"/Records/") && record.ends_with(b"-blob")
}

fn c(s: &[u8]) -> CString {
    // The bytes come from C strings (no NUL inside).
    CString::new(s).unwrap_or_default()
}

// WebKit counts each immutable body once via Blobs and deletes it when only
// that name remains. Android can deny hard links, so give the hash and records
// aliases to one file outside WebKit's non-recursive scan of Blobs.
fn publish_blob(fd: c_int, src: &CStr, dst: &CStr) -> c_int {
    let mut body: Vec<u8> = src.to_bytes().to_vec();
    let mut links: u32 = 1;
    // SAFETY: plain system calls on NUL-terminated paths and a 4-byte xattr value.
    unsafe {
        if find(&body, b"/Blobs/.idroid/").is_some() {
            if libc::fgetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4) != 4 {
                return libc::EIO;
            }
        } else {
            let mut st: libc::stat = core::mem::zeroed();
            if libc::fstat(fd, &mut st) != 0 {
                return errno();
            }
            if (st.st_mode & libc::S_IFMT) != libc::S_IFREG || st.st_nlink != 1 {
                return libc::EACCES;
            }
            let cut = body.iter().rposition(|&b| b == b'/').map_or(0, |p| p + 1);
            let parent = body[..cut].to_vec();
            let mut dir = parent.clone();
            dir.extend_from_slice(b".idroid");
            let mut target = b".idroid/".to_vec();
            target.extend_from_slice(st.st_ino.to_string().as_bytes());
            body = parent;
            body.extend_from_slice(&target);
            let (dir, target, body_c) = (c(&dir), c(&target), c(&body));
            if libc::mkdir(dir.as_ptr(), 0o700) != 0 && errno() != libc::EEXIST {
                return errno();
            }
            if libc::lstat(dir.as_ptr(), &mut st) != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
                return libc::ENOTDIR;
            }
            if libc::fsetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4, 0) != 0 {
                return errno();
            }
            // Exchange the file and its alias without a window where the hash is missing.
            if libc::symlink(target.as_ptr(), body_c.as_ptr()) != 0 {
                return errno();
            }
            if libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                body_c.as_ptr(),
                2, /*RENAME_EXCHANGE*/
            ) != 0
            {
                let error = errno();
                libc::unlink(body_c.as_ptr());
                return error;
            }
        }
        let alias = c(&body[root_len().min(body.len())..]);
        if libc::symlink(alias.as_ptr(), dst.as_ptr()) != 0 {
            return errno();
        }
        links += 1;
        if libc::fsetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4, 0) == 0 {
            return 0;
        }
        let error = errno();
        libc::unlink(dst.as_ptr());
        error
    }
}

/// Resolved host paths. After link fails, return the Linux errno or zero for
/// a shared NetworkCache body.
pub fn link_fallback(src: &CStr, dst: &CStr, error: c_int) -> c_int {
    if error != libc::EACCES && error != libc::EPERM {
        return error;
    }
    if !src.to_bytes().starts_with(root_bytes()) || !network_cache_link(src.to_bytes(), dst.to_bytes()) {
        return error;
    }
    // SAFETY: plain system calls on NUL-terminated paths.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::lstat(dst.as_ptr(), &mut st) == 0 {
            return libc::EEXIST;
        }
        let fd = libc::open(src.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW);
        if fd < 0 {
            return errno();
        }
        let error = if libc::flock(fd, libc::LOCK_EX) != 0 { errno() } else { publish_blob(fd, src, dst) };
        libc::close(fd);
        error
    }
}

/// unlink_file follows unlink(2)'s return convention.
pub fn unlink_file(name: &CStr) -> c_int {
    let nb = name.to_bytes();
    let rl = root_len();
    // SAFETY (each block below): plain system calls on NUL-terminated paths.
    if find(nb, b"/NetworkCache/").is_none()
        || !nb.starts_with(root_bytes())
        || (find(nb, b"/Blobs/").is_none() && !nb.ends_with(b"-blob"))
    {
        return unsafe { libc::unlink(name.as_ptr()) };
    }
    let mut body = [0u8; kMax];
    let rest = CStr::from_bytes_with_nul(&name.to_bytes_with_nul()[rl..]).unwrap_or(c"");
    if resolve(rest, true, &mut body, None, None) != 0 || cbuf(&body) == name {
        return unsafe { libc::unlink(name.as_ptr()) };
    }
    let bb = cbuf(&body).to_bytes();
    let backing = find(bb, b"/Blobs/.idroid/");
    match backing {
        Some(b) if nb.len() >= b && bb[..b] == nb[..b] => {}
        _ => return unsafe { libc::unlink(name.as_ptr()) },
    }
    unsafe {
        let fd =
            libc::open(body.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
        if fd < 0 {
            return if errno() == libc::ENOENT { libc::unlink(name.as_ptr()) } else { -1 };
        }
        let mut links: u32 = 0;
        let mut error = 0;
        if libc::flock(fd, libc::LOCK_EX) != 0 {
            error = errno();
        } else if libc::fgetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4) != 4 || links == 0 {
            error = if libc::unlink(name.as_ptr()) != 0 { errno() } else { 0 };
        } else {
            links -= 1;
            if libc::fsetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4, 0) != 0 {
                error = errno();
            } else if libc::unlink(name.as_ptr()) != 0 {
                error = errno();
                links += 1;
                libc::fsetxattr(fd, darwin::kBlobLinks.as_ptr(), (&raw mut links).cast(), 4, 0);
            } else if links == 0 && libc::unlink(body.as_ptr().cast()) != 0 {
                error = errno();
            }
        }
        libc::close(fd);
        if error == 0 {
            return 0;
        }
        set_errno(error);
        -1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gen::{B___pthread_chdir, B___pthread_fchdir, B_open_dprotected_np};
    use crate::trap::{Ctx, Sys};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::symlink;

    fn syscall(num: c_int, args: &[u64]) -> Sys {
        let mut ctx = Ctx { uc: std::ptr::null_mut(), th: std::ptr::null_mut() };
        crate::bsd::bsd(&mut ctx, num, args)
    }

    /// `v` where the guest could have it, as the calls that copy their arguments in require.
    fn in_guest<T: Copy>(v: &T) -> u64 {
        let page = crate::vm::test_guest_page();
        // SAFETY: a fresh page of this test's own.
        unsafe { (page as *mut T).write(*v) };
        page
    }

    /// One root for every test of this module (the root is process-wide, set once as at start-up).
    fn test_root() -> &'static std::path::Path {
        static ROOT: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
        ROOT.get_or_init(|| {
            let base = std::env::temp_dir().join(format!("ikernel-path-test-{}", std::process::id()));
            let root = base.join("root");
            let _ = std::fs::remove_dir_all(&base);
            std::fs::create_dir_all(root.join("private/var/mobile")).unwrap();
            std::fs::create_dir_all(root.join("System/Cryptexes/OS/usr/lib")).unwrap();
            std::fs::write(root.join("private/var/file"), b"x").unwrap();
            symlink("private/var", root.join("var")).unwrap();
            symlink("/System/Cryptexes/OS/usr", root.join("System/os-usr")).unwrap();
            symlink("../file", root.join("private/var/mobile/up")).unwrap();
            symlink("loop2", root.join("loop1")).unwrap();
            symlink("loop1", root.join("loop2")).unwrap();
            let c = CString::new(format!("{}/", root.display())).unwrap();
            set_root(&c);
            root
        })
    }

    fn host(guest: &str, follow: bool) -> (c_int, String, String) {
        let root = test_root();
        let mut h = [0u8; kMax];
        let mut g = [0u8; kMax];
        let e = resolve(&CString::new(guest).unwrap(), follow, &mut h, Some(&mut g), None);
        let rel = cbuf(&h).to_str().unwrap().strip_prefix(root.to_str().unwrap()).unwrap_or("?").to_string();
        (e, rel, cbuf(&g).to_str().unwrap().to_string())
    }

    #[test]
    fn sys_cache_prefix_hits_invalidation_and_enoent_short_circuit() {
        let root = test_root();
        // Verify cacheable prefix filter excludes writable subtrees.
        assert!(is_cacheable_system_prefix(b"/System"));
        assert!(is_cacheable_system_prefix(b"/System/Library/Frameworks"));
        assert!(is_cacheable_system_prefix(b"/usr/lib"));
        assert!(is_cacheable_system_prefix(b"/bin/sh"));
        assert!(is_cacheable_system_prefix(b"/sbin/launchd"));
        assert!(!is_cacheable_system_prefix(b"/System/Volumes/Data/foo"));
        assert!(!is_cacheable_system_prefix(b"/System/Library/Caches/foo"));
        assert!(!is_cacheable_system_prefix(b"/usr/local/lib"));
        assert!(!is_cacheable_system_prefix(b"/private/var/mobile"));

        // Create a symlink under /usr/lib and verify cache hit, /.nofollow/ ELOOP, and invalidation.
        let usr_lib = root.join("usr/lib");
        std::fs::create_dir_all(&usr_lib).unwrap();
        std::fs::write(usr_lib.join("target_a"), b"hello").unwrap();
        std::fs::write(usr_lib.join("target_b"), b"world!").unwrap();
        let link_path = usr_lib.join("sys_cache_link");
        let _ = std::fs::remove_file(&link_path);
        symlink("target_a", &link_path).unwrap();
        invalidate_sys_cache();

        let mut hp = [0u8; kMax];
        let mut st = None;
        assert_eq!(resolve_stat(c"/usr/lib/sys_cache_link", true, &mut hp, None, None, &mut st), 0);
        assert!(cbuf(&hp).to_str().unwrap().ends_with("/usr/lib/target_a"));
        assert_eq!(st.unwrap().st_size, 5);

        // /.nofollow/ must still return ELOOP even though /usr/lib/sys_cache_link is cached.
        assert_eq!(resolve(c"/.nofollow/usr/lib/sys_cache_link", true, &mut hp, None, None), darwin::ELOOP_);
        assert_eq!(resolve(c"/.nofollow/usr/lib/sys_cache_link", false, &mut hp, None, None), 0);

        // Replace symlink on disk and invalidate: cache must reflect target_b.
        std::fs::remove_file(&link_path).unwrap();
        symlink("target_b", &link_path).unwrap();
        invalidate_sys_cache_host(&CString::new(link_path.to_str().unwrap()).unwrap());
        assert_eq!(resolve_stat(c"/usr/lib/sys_cache_link", true, &mut hp, None, None, &mut st), 0);
        assert!(cbuf(&hp).to_str().unwrap().ends_with("/usr/lib/target_b"));
        assert_eq!(st.unwrap().st_size, 6);

        // ENOENT short-circuit preserves deep missing paths and still rejects trailing .. on missing parents.
        let mut gp = [0u8; kMax];
        assert_eq!(resolve(c"/private/var/no_such_dir/a/b/c/d", true, &mut hp, Some(&mut gp), None), 0);
        assert_eq!(cbuf(&gp), c"/private/var/no_such_dir/a/b/c/d");
        assert_eq!(resolve(c"/private/var/no_such_dir/a/../b", true, &mut hp, None, None), darwin::ENOENT_);
        // /dev/ returns None for pre-stat so host /dev/* is stat'd directly.
        assert_eq!(resolve_stat(c"/dev/null", true, &mut hp, None, None, &mut st), 0);
        assert_eq!(cbuf(&hp), c"/dev/null");
        assert!(st.is_none());

        let _ = std::fs::remove_file(&link_path);
        invalidate_sys_cache();
    }

    #[test]
    fn root_is_absolute_without_trailing_slash() {
        let root = test_root();
        assert_eq!(root.to_str().unwrap().as_bytes(), root_bytes());
        assert_eq!(root_len(), root.to_str().unwrap().len());
        assert!(shm_dir().to_str().unwrap().ends_with("/root/../.ikernel-shm"));
    }

    #[test]
    fn links_resolve_inside_the_root() {
        assert_eq!(host("/var/mobile", true), (0, "/private/var/mobile".into(), "/private/var/mobile".into()));
        assert_eq!(host("/System/os-usr/lib", true).1, "/System/Cryptexes/OS/usr/lib");
        assert_eq!(host("/var/mobile/up", true).1, "/private/var/file");
        // The last component is a link that is not followed.
        assert_eq!(host("/var/mobile/up", false).1, "/private/var/mobile/up");
        assert_eq!(host("/var", false).1, "/var");
    }

    #[test]
    fn metadata_trailing_slash_requires_a_directory_even_for_lstat() {
        use crate::gen::{B_fstatat64, B_getattrlist, B_getattrlistat, B_lstat64, B_lstat64_extended, B_stat64};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let base = std::fs::File::open(root.join("System")).unwrap();
        let fd = base.as_raw_fd() as u64;
        let mut stat = darwin::stat64_::default();
        let out = std::ptr::addr_of_mut!(stat) as u64;
        let nofollow = darwin::AT_SYMLINK_NOFOLLOW_ as u64;
        assert_eq!(syscall(B_lstat64, &[c"/var".as_ptr() as u64, out]), Sys::ok(0));
        assert_eq!(stat.mode as u32 & libc::S_IFMT, libc::S_IFLNK);
        for call in [B_lstat64, B_lstat64_extended, B_stat64] {
            assert_eq!(syscall(call, &[c"/var/".as_ptr() as u64, out, 0, 0]), Sys::ok(0));
            assert_eq!(stat.mode as u32 & libc::S_IFMT, libc::S_IFDIR);
            for (name, err) in [
                (c"/private/var/file/", darwin::ENOTDIR_),
                (c"/var/mobile/up//", darwin::ENOTDIR_),
                (c"/missing/", darwin::ENOENT_),
                (c"/loop1/", darwin::ELOOP_),
                (c"/.nofollow/var/", darwin::ELOOP_),
            ] {
                assert_eq!(syscall(call, &[name.as_ptr() as u64, out, 0, 0]), Sys::fail(err));
            }
        }
        // Absolute link targets remain inside the guest even from a relative dirfd lookup.
        let link = c"os-usr///".as_ptr() as u64;
        assert_eq!(syscall(B_fstatat64, &[fd, link, out, nofollow]), Sys::ok(0));
        assert_eq!(stat.mode as u32 & libc::S_IFMT, libc::S_IFDIR);
        let attrs = [5u32, 8, 0, 0, 0, 0]; // ATTR_CMN_OBJTYPE
        let mut info = [0u32; 2];
        let a = in_guest(&attrs);
        let b = info.as_mut_ptr() as u64;
        assert_eq!(syscall(B_getattrlist, &[c"/var".as_ptr() as u64, a, b, 8, 1]), Sys::ok(0));
        assert_eq!(info, [8, 5]); // VLNK
        assert_eq!(syscall(B_getattrlistat, &[fd, link, a, b, 8, 1]), Sys::ok(0));
        assert_eq!(info, [8, 2]); // VDIR
    }

    /// iDroid #3351: the ATTR_CMNEXT_* attributes, which share the fork bitmap.
    #[test]
    fn getattrlist_answers_the_extended_common_attributes() {
        use crate::gen::B_getattrlist;
        use std::os::unix::fs::MetadataExt;
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let file = c"/private/var/mobile/extended-attrs";
        let host = test_root().join("private/var/mobile/extended-attrs");
        std::fs::write(&host, b"x").unwrap();
        let get = |name: &CStr, common: u32, fork: u32, options: u64| {
            let mut out = [0u32; 64];
            let list = in_guest(&[5u32, common, 0, 0, 0, fork]);
            let r = syscall(B_getattrlist, &[name.as_ptr() as u64, list, out.as_mut_ptr() as u64, 256, options]);
            (r, out)
        };
        for (common, fork, options) in [(2, 0x10, 0), (2, 1, 0x20), (2, 2, 0x20), (2, 0x100, 0x20)] {
            assert_eq!(get(file, common, fork, options).0, Sys::fail(darwin::EINVAL_), "{fork:#x} {options:#x}");
        }
        // An unknown one is left out of the returned set instead.
        let (r, out) = get(file, 0x80000000, 0x1f4, 0x20);
        assert_eq!((r, &out[1..6]), (Sys::ok(0), &[0x80000000, 0, 0, 0, 0xf4][..]));
        let text = |at: usize| {
            let start = (at * 4) as i32 + out[at] as i32;
            // SAFETY: the reference points into `out`, at a string the call ended.
            unsafe { CStr::from_ptr(out.as_ptr().byte_offset(start as isize).cast()) }
        };
        assert_eq!(text(6), c"/mobile/extended-attrs");
        assert_eq!(u64::from(out[8]) | u64::from(out[9]) << 32, std::fs::metadata(&host).unwrap().ino());
        assert_eq!(text(10), file);
        assert_eq!(out[12..15], [0x1000002, 0x1000002, 0x1a]);
        assert_eq!(out[0] as usize % 4, 0);
        let (_, out) = get(c"/private/var", 0x80000000, 4, 0x20);
        assert_eq!(out[8], u32::from_ne_bytes(*b"/\0\0\0"));
    }

    #[test]
    fn nofollow_prefix_forbids_traversing_symlinks() {
        assert_eq!(
            host("/.nofollow/private/var/file", false),
            (0, "/private/var/file".into(), "/private/var/file".into())
        );
        assert_eq!(
            host("/.nofollow//private/var/file", true),
            (0, "/private/var/file".into(), "/private/var/file".into())
        );
        assert_eq!(host("/.nofollow/var/file", false).0, darwin::ELOOP_);
        assert_eq!(host("/.nofollow/var", true).0, darwin::ELOOP_);
        assert_eq!(host("/.nofollow/var", false), (0, "/var".into(), "/var".into()));
        assert_eq!(host("/.nofollow-other", true), (0, "/.nofollow-other".into(), "/.nofollow-other".into()));
    }

    #[test]
    fn dots_and_errors() {
        assert_eq!(host("/private/./var/../var/mobile/..", true).1, "/private/var");
        assert_eq!(host("/private/var/file/.", true).0, darwin::ENOTDIR_);
        assert_eq!(host("/loop1", true).0, darwin::ELOOP_);
        assert_eq!(host("", true).0, darwin::ENOENT_);
        let long = "a".repeat(kMax);
        assert_eq!(host(&long, true).0, darwin::ENAMETOOLONG_);
        // A missing component is not an error here.
        assert_eq!(host("/nope/x", true), (0, "/nope/x".into(), "/nope/x".into()));
    }

    #[test]
    fn device_nodes_are_the_hosts() {
        let mut h = [0u8; kMax];
        test_root();
        assert_eq!(resolve(c"/dev/null", true, &mut h, None, None), 0);
        assert_eq!(cbuf(&h), c"/dev/null");
    }

    #[test]
    fn relative_to_base_and_chdir() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        test_root();
        let mut h = [0u8; kMax];
        let mut g = [0u8; kMax];
        assert_eq!(resolve(c"mobile", true, &mut h, Some(&mut g), Some(c"/private/var")), 0);
        assert_eq!(cbuf(&g), c"/private/var/mobile");
        assert_eq!(chdir(c"/var"), 0);
        assert_eq!(cwd(), c"/private/var");
        assert_eq!(resolve(c"mobile/..", true, &mut h, Some(&mut g), None), 0);
        assert_eq!(cbuf(&g), c"/private/var");
        assert_eq!(chdir(c"/private/var/file"), darwin::ENOTDIR_);
        assert_eq!(chdir(c"/"), 0);
    }

    #[test]
    fn file_provider_volume_requires_data_revision_support() {
        use crate::gen::{B_fgetattrlist, B_getattrlist};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let dir = std::fs::File::open(root.join("private/var/mobile")).unwrap();
        // The 24B156 fstatfs_ext fast path reads f_flags at byte offset 44.
        let attrs = [5u32, 0x80000004, 0x8078d001, 0, 0, 0];
        let mut info = [0u32; 535];
        let args = [dir.as_raw_fd() as u64, in_guest(&attrs), info.as_mut_ptr() as u64, 2140, 0x200];
        assert_eq!(syscall(B_fgetattrlist, &args), Sys::ok(0));
        assert_eq!(info[11] & 0x1001, 0x1000, "local writable mount");
        let base = 36 + info[9] as usize;
        let bytes = unsafe { std::slice::from_raw_parts(info.as_ptr().cast::<u8>(), 2140) };
        assert_eq!(cbuf(&bytes[base..]), c"/private/var");
        // FPFSVolume asks for ATTR_CMN_DEVID and ATTR_VOL_CAPABILITIES.
        let attrs = [5u32, 2, 0x80020000, 0, 0, 0];
        let caps = |path: &CStr| {
            let mut caps = [0u32; 10];
            let args = [path.as_ptr() as u64, in_guest(&attrs), caps.as_mut_ptr() as u64, 40, 0x21];
            assert_eq!(syscall(B_getattrlist, &args), Sys::ok(0));
            assert_eq!(caps[0], 40);
            caps
        };
        let data = caps(c"/private/var");
        assert_eq!(data[1], info[6]);
        assert_eq!(data[3] & 0x90000, 0x90000, "clone and exclusive rename");
        assert_eq!(data[2] & 0x180000, 0x180000, "document IDs and write generation counts");
        assert_eq!(caps(c"/")[2] & 0x180000, 0);
    }

    #[test]
    fn generation_counts_successful_data_writes_and_truncation() {
        use crate::gen::{B_close, B_dup, B_fgetattrlist, B_ftruncate, B_getattrlist, B_open, B_pwrite, B_write};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let name = c"/private/var/mobile/revision-writes".as_ptr() as u64;
        let flags = darwin::O_CREAT_ | darwin::O_RDWR_ | darwin::O_EXCL_;
        let opened = syscall(B_open, &[name, flags as u64, 0o600]);
        assert_eq!(opened.err, 0);
        let fd = opened.v0;
        let attrs = [5u32, 0x00180000, 0, 0, 0, 0];
        let revision = |call, arg, options| {
            let mut rec = [0u32; 3];
            let args = [arg, in_guest(&attrs), rec.as_mut_ptr() as u64, 12, options];
            assert_eq!(syscall(call, &args), Sys::ok(0));
            assert_eq!(rec[0], 12);
            (rec[1], rec[2])
        };
        assert_eq!(revision(B_getattrlist, name, 0), (0, 0));
        assert_eq!(revision(B_getattrlist, name, 0x20), (1, 0));
        let source = b"abcdefgh".as_ptr() as u64;
        assert_eq!(syscall(B_write, &[fd, source, 8]), Sys::ok(8));
        let duplicate = syscall(B_dup, &[fd]);
        assert_eq!(duplicate.err, 0);
        assert_eq!(syscall(B_pwrite, &[duplicate.v0, source, 8, 0]), Sys::ok(8));
        assert_eq!(syscall(B_close, &[duplicate.v0]), Sys::ok(0));
        assert_eq!(revision(B_fgetattrlist, fd, 0x20), (3, 0));
        assert_eq!(syscall(B_write, &[fd, source, 0]), Sys::ok(0));
        assert_ne!(syscall(B_pwrite, &[fd, source, 8, u64::MAX]).err, 0);
        assert_eq!(revision(B_getattrlist, name, 0x20), (3, 0));
        assert_eq!(syscall(B_ftruncate, &[fd, 3]), Sys::ok(0));
        assert_eq!(revision(B_fgetattrlist, fd, 0x20), (4, 0));
        assert_eq!(syscall(B_close, &[fd]), Sys::ok(0));
        // An older runtime or a mapped write can modify the same file without
        // passing through the current session's write counter.
        crate::bsd_fs::revision::init();
        assert_eq!(revision(B_getattrlist, name, 0x20), (4, 0));
        std::fs::write(root.join("private/var/mobile/revision-writes"), b"changed").unwrap();
        assert_eq!(revision(B_getattrlist, name, 0x20), (5, 0));
        assert_eq!(revision(B_getattrlist, name, 0x20), (5, 0));
    }

    /// iDroid #3515 to #3524: the checks XNU makes before it looks at a name or a buffer.
    #[test]
    fn mac_directory_case_matches_pathconf_descriptor_and_volume_capabilities() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        darwin::g_macos_ssv.store(true, std::sync::atomic::Ordering::Relaxed);
        let dir = std::fs::File::open(root.join("private/var")).unwrap();
        let mut flags = 0u32;
        // SAFETY: FS_IOC_GETFLAGS writes an int. Unsupported filesystems are sensitive.
        let ok = unsafe { libc::ioctl(dir.as_raw_fd(), 0x80086601u32 as _, &mut flags) } == 0;
        let sensitive = u64::from(!ok || flags & 0x40000000 == 0);
        let attrs = in_guest(&[5u32, 2, 0x80020000, 0, 0, 0]);
        for name in [c"/private/var", c"/private/var/file"] {
            let path = name.as_ptr() as u64;
            let fd = syscall(B_open, &[path, 0, 0]);
            assert_eq!(fd.err, 0);
            assert_eq!(syscall(B_pathconf, &[path, 11]), Sys::ok(sensitive));
            assert_eq!(syscall(B_fpathconf, &[fd.v0, 11]), Sys::ok(sensitive));
            for (call, target) in [(B_getattrlist, path), (B_fgetattrlist, fd.v0)] {
                let mut caps = [0u32; 10];
                assert_eq!(syscall(call, &[target, attrs, caps.as_mut_ptr() as u64, 40, 0x21]), Sys::ok(0));
                assert_eq!(caps[2] & 0x300, 0x200 | ((sensitive as u32) << 8));
            }
            assert_eq!(syscall(B_close, &[fd.v0]), Sys::ok(0));
        }
        assert_eq!(syscall(B_fpathconf, &[999999, 11]), Sys::fail(darwin::EBADF_));
        assert_eq!(syscall(B_pathconf, &[0, 11]), Sys::fail(darwin::EFAULT_));
    }

    #[test]
    fn shortcuts_profile_vault_closes_to_the_sandbox_even_through_an_old_descriptor() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        darwin::g_macos_ssv.store(true, Ordering::Relaxed);
        let dir = test_root().join("Users/darwin/vault");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cache"), b"test").unwrap();
        let held = std::fs::File::open(dir).unwrap();
        let fd = held.as_raw_fd() as u64;
        let set = |name: &CStr| {
            let args = in_guest(&[fd, name.as_ptr() as u64]);
            assert_eq!(syscall(B___mac_syscall, &[c"Sandbox".as_ptr() as u64, 0x105, args]), Sys::ok(0));
        };
        let open = || syscall(B_open, &[c"/Users/darwin/vault".as_ptr() as u64, darwin::O_DIRECTORY_ as u64, 0]);
        set(c"shortcuts_sandbox_profile");
        assert!(!crate::bsd::macos::profile_vault_denied(held.as_raw_fd()));
        let opened = open();
        assert_eq!(opened.err, 0);
        assert_eq!(syscall(B_close, &[opened.v0]), Sys::ok(0));
        crate::proc::set_sandboxed();
        for name in [
            c"shortcuts_sandbox_profile",
            c"long_storage_class_for_background_shortcut_runner_which_exceeds_the_small_buffer_sandbox_profile",
        ] {
            set(name);
            assert_eq!(open(), Sys::fail(darwin::EPERM_));
            assert_eq!(syscall(B_getdirentries64, &[fd, 0, 0, 0]), Sys::fail(darwin::EPERM_));
            assert_eq!(syscall(B_getattrlistbulk, &[fd, 0, 0, 0, 0]), Sys::fail(darwin::EPERM_));
        }
        set(c"com.apple.QuickLook.thumbnailcache");
        let mut out = [0u8; 128];
        let attrs = in_guest(&[5u32, 0x80000001, 0, 0, 0, 0]);
        assert_eq!(syscall(B_getattrlistbulk, &[fd, attrs, out.as_mut_ptr() as u64, out.len() as u64, 0]), Sys::ok(1));
        set(c"shortcuts_sandbox_profile_copy");
        assert!(!crate::bsd::macos::profile_vault_denied(held.as_raw_fd()));
    }

    #[test]
    fn direct_lookup_revalidates_links_and_falls_back_without_blocking_on_fd_changes() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let root = test_root();
        let path = root.join("Users/darwin/Library");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("file"), b"test").unwrap();
        let mut hp = [0; kMax];
        let name = b"/Users/darwin/Library/file";
        assert!(!direct_lookup(name, true, &mut hp, None));
        darwin::g_macos_ssv.store(true, Ordering::Relaxed);
        DIRECT_LOOKUP.store(true, Ordering::Relaxed);
        let mut stat = None;
        assert!(direct_lookup(name, true, &mut hp, Some(&mut stat)));
        assert_eq!(stat.unwrap().st_size, 4);
        for rejected in [
            b"/Users/darwin/Library/".as_slice(),
            b"/Users//darwin/Library",
            b"/Users/darwin/./Library",
            b"/Users/darwin/Library/../Library",
            b"/Users/darwin/Library/missing",
            b"/Users/darwin/Library/file\0x",
            b"Users/darwin/Library",
            b"/System/Cryptexes/OS",
        ] {
            assert!(!direct_lookup(rejected, true, &mut hp, None));
        }
        {
            let _fork = crate::bsd_aio::before_fork();
            assert!(!direct_lookup(name, true, &mut hp, None));
            assert_eq!(host("/Users/darwin/Library/file", true).0, 0);
        }
        {
            let _change = crate::bsd_aio::replacing(42);
            assert!(!direct_lookup(name, true, &mut hp, None));
        }
        assert!(direct_lookup(name, true, &mut hp, None));
        assert_eq!(thread_chdir(c"/Users/darwin/Library", None), 0);
        assert_eq!(host("file", true).1, "/Users/darwin/Library/file");
        std::fs::rename(&path, path.with_file_name("previous")).unwrap();
        symlink("/private/var", &path).unwrap();
        assert!(!direct_lookup(name, true, &mut hp, None));
        assert_eq!(host("/Users/darwin/Library/file", true).1, "/private/var/file");
        assert_eq!(host("file", true).0, darwin::ENOENT_);
        assert!(direct_lookup(b"/Users/darwin/Library", false, &mut hp, None));
        assert!(!direct_lookup(b"/Users/darwin/Library", true, &mut hp, None));
        assert_eq!(host("/.nofollow/Users/darwin/Library/file", true).0, darwin::ELOOP_);
    }

    #[test]
    fn sealed_directories_share_parent_identity_for_bulk_and_relative_lookups() {
        use crate::gen::{B_fchdir, B_getattrlistbulk};
        use std::os::unix::fs::MetadataExt;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let root = test_root();
        assert!(!sealed_directory(c"/System/Library"));
        darwin::g_macos_ssv.store(true, std::sync::atomic::Ordering::Relaxed);
        for name in [c"/System", c"/System/Library", c"/usr/lib", c"/usr/locality", c"/sbin"] {
            assert!(sealed_directory(name), "{name:?}");
        }
        for name in [
            c"/System/Volumes/Data",
            c"/System/Volumes/Preboot",
            c"/System/Library/Caches",
            c"/usr/local/bin",
            c"/usr/lib (deleted)",
            c"/dev",
            c"/Users",
            c"/private/var",
        ] {
            assert!(!sealed_directory(name), "{name:?}");
        }
        let base = root.join("System/Library/Guests");
        std::fs::create_dir_all(&base).unwrap();
        for item in ["a", "b"] {
            std::fs::write(base.join(item), b"guest").unwrap();
        }
        let dir = std::fs::File::open(&base).unwrap();
        let fd = dir.as_raw_fd() as u64;
        assert_eq!(syscall(B___pthread_fchdir, &[fd]), Sys::ok(0));
        assert_eq!(host("a", true).1, "/System/Library/Guests/a");
        assert_eq!(syscall(B___pthread_fchdir, &[u64::MAX]), Sys::ok(0));
        assert_eq!(syscall(B_fchdir, &[fd]), Sys::ok(0));
        assert_eq!(host("b", true).1, "/System/Library/Guests/b");
        let mut rec = [0u8; 256];
        let attrs = in_guest(&[5u32, 0x84000001, 0, 0, 0, 0]);
        let args = [fd, attrs, rec.as_mut_ptr() as u64, rec.len() as u64, 0];
        assert_eq!(syscall(B_getattrlistbulk, &args), Sys::ok(2));
        let second = u32::from_ne_bytes(rec[..4].try_into().unwrap()) as usize;
        for offset in [0, second] {
            assert_eq!(&rec[offset + 32..offset + 40], &dir.metadata().unwrap().ino().to_ne_bytes());
        }
        assert_eq!(syscall(B_getattrlistbulk, &args), Sys::ok(0));
        let outside = std::fs::File::open(root.parent().unwrap()).unwrap();
        assert_eq!(syscall(B_fchdir, &[outside.as_raw_fd() as u64]), Sys::fail(darwin::EACCES_));
    }

    #[test]
    fn sealed_system_times_match_across_guest_queries_and_clones() {
        use crate::gen::*;
        use std::os::unix::fs::MetadataExt;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        darwin::g_macos_ssv.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut source = CString::new("").unwrap();
        for path in [c"/System/whole", c"/private/var/data"] {
            let hp = root.join(&path.to_str().unwrap()[1..]);
            std::fs::write(&hp, b"data").unwrap();
            let host = CString::new(hp.as_os_str().as_encoded_bytes()).unwrap();
            let times = [libc::timespec { tv_sec: 1_700_000_000, tv_nsec: 777777 }; 2];
            // SAFETY: a temporary test file and its pair of timestamps.
            assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, host.as_ptr(), times.as_ptr(), 0) }, 0);
            let sealed = path == c"/System/whole";
            if sealed {
                source = host;
            }
            let name = path.as_ptr() as u64;
            let expected = if sealed { 0 } else { 777777 };
            let fd = syscall(B_open, &[name, 0, 0]);
            assert_eq!(fd.err, 0);
            for (call, obj) in [(B_stat64, name), (B_fstat64, fd.v0)] {
                let mut st = darwin::stat64_::default();
                assert_eq!(syscall(call, &[obj, &raw mut st as u64]), Sys::ok(0));
                assert_eq!((st.mtime.sec, st.mtime.nsec), (1_700_000_000, expected));
                if sealed {
                    assert_eq!((st.atime.nsec, st.ctime.nsec, st.birthtime.nsec), (0, 0, 0));
                }
            }
            let list = in_guest(&[5u32, 0x400, 0, 0, 0, 0]);
            let mut bytes = [0u8; 32];
            assert_eq!(syscall(B_getattrlist, &[name, list, bytes.as_mut_ptr() as u64, 32, 0]), Sys::ok(0));
            assert_eq!(i64::from_ne_bytes(bytes[12..20].try_into().unwrap()), expected);
            let info = crate::vm::test_guest_page();
            for flavor in [1, 2] {
                assert_eq!(syscall(B_proc_info, &[3, 0, flavor, fd.v0, info, 1200]).err, 0);
                // SAFETY: proc_fileinfo + vinfo_stat mtime nanoseconds on our guest page.
                assert_eq!(unsafe { ((info + 24 + 48) as *const i64).read_unaligned() }, expected);
            }
            assert_eq!(syscall(B_close, &[fd.v0]), Sys::ok(0));
        }
        let cwd = darwin::AT_FDCWD_ as u64;
        assert_eq!(
            syscall(
                B_clonefileat,
                &[cwd, c"/System/whole".as_ptr() as u64, cwd, c"/private/var/copy".as_ptr() as u64, 0]
            ),
            Sys::ok(0)
        );
        let copy = root.join("private/var/copy");
        let meta = std::fs::metadata(copy).unwrap();
        assert_eq!((meta.mtime(), meta.mtime_nsec()), (1_700_000_000, 0));
        assert_eq!(std::fs::metadata(source.to_str().unwrap()).unwrap().mtime_nsec(), 777777);
    }

    #[test]
    fn finder_checks_admin_groups_and_read_only_metadata() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        darwin::g_macos_ssv.store(true, std::sync::atomic::Ordering::Relaxed);
        let apps = root.join("Applications");
        std::fs::create_dir_all(&apps).unwrap();
        let hp = CString::new(apps.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(darwin::set_guest_mode(Some(&hp), -1, 0o775, true), 0);
        let dir = c"/Applications".as_ptr() as u64;
        let file = c"/Applications/staged".as_ptr() as u64;
        let existing = apps.join("staged");
        std::fs::write(&existing, b"staged").unwrap();
        let item = CString::new(existing.as_os_str().as_encoded_bytes()).unwrap();
        let stat = |call, what| {
            let mut st = darwin::stat64_::default();
            assert_eq!(syscall(call, &[what, &raw mut st as u64]), Sys::ok(0));
            (st.uid, st.gid)
        };
        assert_eq!(stat(B_stat64, dir), (0, 80));
        assert_eq!(stat(B_stat64, file), (0, 0));
        let fd = syscall(B_open, &[dir, 0, 0]);
        assert_eq!(fd.err, 0);
        assert_eq!(darwin::set_owner(Some(&hp), -1, 0, 0, true, false), 0);
        assert_eq!(stat(B_fstat64, fd.v0), (0, 0));
        assert_eq!(darwin::set_owner(None, fd.v0 as c_int, 0, 80, true, false), 0);
        assert_eq!(stat(B_stat64, dir), (0, 80));
        assert_eq!(syscall(B_close, &[fd.v0]), Sys::ok(0));
        assert_eq!(darwin::set_owner(Some(&item), -1, 0, 80, true, false), 0);
        assert_eq!(darwin::set_guest_mode(Some(&item), -1, 0o460, true), 0);
        // SAFETY: this isolated process has one guest task.
        unsafe {
            let cr = &mut *crate::proc::cred();
            cr.euid = 501;
            cr.ruid = 501;
            cr.egid = 20;
            cr.rgid = 20;
        }
        let check = |path: &CStr, flags: u32| {
            let mut input = vec![0u8; 16];
            input[0..4].copy_from_slice(&16u32.to_ne_bytes());
            input[4..8].copy_from_slice(&flags.to_ne_bytes());
            input.extend_from_slice(path.to_bytes_with_nul());
            let mut result = -1i32;
            assert_eq!(
                syscall(B_access_extended, &[input.as_ptr() as u64, input.len() as u64, &raw mut result as u64, 501]),
                Sys::ok(0)
            );
            result
        };
        for bit in [15, 17, 19] {
            assert_eq!(check(c"/System", 1 << bit), 0);
        }
        for bit in [10, 12, 13, 14, 16, 18, 20] {
            assert_eq!(check(c"/System", 1 << bit), darwin::EROFS_);
        }
        let trunc = (darwin::O_TRUNC_ | 1) as u64;
        assert_eq!(check(c"/Applications", 2), darwin::EACCES_);
        assert_eq!(syscall(B_open, &[file, trunc, 0]), Sys::fail(darwin::EACCES_));
        assert_eq!(syscall(B_truncate, &[file, 1]), Sys::fail(darwin::EACCES_));
        assert_eq!(std::fs::read(&existing).unwrap(), b"staged");
        // SAFETY: add the admin group without changing the primary group.
        unsafe {
            let cr = &mut *crate::proc::cred();
            cr.groups[0] = 80;
            cr.ngroups = 1;
        }
        assert_eq!(check(c"/Applications", 2), 0);
        assert_eq!(syscall(B_access, &[dir, 2]), Sys::ok(0));
        assert_eq!(syscall(B_truncate, &[file, 2]), Sys::ok(0));
        assert_eq!(std::fs::read(&existing).unwrap(), b"st");
        let write = syscall(B_open, &[file, trunc, 0]);
        assert_eq!(write.err, 0);
        assert_eq!(syscall(B_close, &[write.v0]), Sys::ok(0));
        assert!(std::fs::read(&existing).unwrap().is_empty());
    }

    #[test]
    fn unsupported_compression_keeps_the_data_fork() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let file = test_root().join("private/var/bom");
        std::fs::write(&file, b"original BOM").unwrap();
        let path = c"/private/var/bom".as_ptr() as u64;
        let name = c"com.apple.decmpfs".as_ptr() as u64;
        let fd = syscall(B_open, &[path, 2, 0]);
        assert_eq!(fd.err, 0);
        for (call, target) in [(B_setxattr, path), (B_fsetxattr, fd.v0)] {
            assert_eq!(syscall(call, &[target, name, b"fpmc".as_ptr() as u64, 4, 0, 2]), Sys::fail(darwin::ENOTSUP_));
        }
        assert_eq!(syscall(B_getxattr, &[path, name, 0, 0, 0, 0]), Sys::fail(darwin::ENOATTR_));
        assert_eq!(syscall(B_close, &[fd.v0]), Sys::ok(0));
        assert_eq!(std::fs::read(file).unwrap(), b"original BOM");
    }

    #[test]
    fn update_links_keep_directory_ownership_and_target_attributes() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let directory = test_root().join("private/var/folders/ShipIt");
        std::fs::create_dir_all(&directory).unwrap();
        let hp = std::ffi::CString::new(directory.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(darwin::set_owner(Some(&hp), -1, 501, 20, true, false), 0);
        std::fs::write(directory.join("target"), b"original").unwrap();
        symlink("target", directory.join("link")).unwrap();
        symlink("missing", directory.join("dangling")).unwrap();
        let link = c"/private/var/folders/ShipIt/link".as_ptr() as u64;
        let missing = c"/private/var/folders/ShipIt/dangling".as_ptr() as u64;
        let target = c"/private/var/folders/ShipIt/target".as_ptr() as u64;
        let attr = c"com.apple.quarantine".as_ptr() as u64;
        let value = b"test";
        let set = |p, options| syscall(B_setxattr, &[p, attr, value.as_ptr() as u64, 4, 0, options]);
        assert_eq!(set(target, 4), Sys::fail(darwin::ENOATTR_));
        assert_eq!(set(target, 6), Sys::fail(darwin::EINVAL_));
        assert_eq!(set(target, 2), Sys::ok(0));
        assert_eq!(set(target, 2), Sys::fail(darwin::EEXIST_));
        assert_eq!(set(target, 4), Sys::ok(0));
        let _ = syscall(B_setxattr, &[link, attr, value.as_ptr() as u64, 2, 0, 1]);
        assert_eq!(syscall(B_getxattr, &[target, attr, 0, 0, 0, 0]), Sys::ok(4));
        let opened = syscall(B_open, &[link, darwin::O_SYMLINK_ as u64, 0]);
        assert_eq!(opened.err, 0);
        let mut named = darwin::stat64_::default();
        let mut by_fd = darwin::stat64_::default();
        assert_eq!(syscall(B_lstat64, &[link, &raw mut named as u64]), Sys::ok(0));
        assert_eq!(syscall(B_fstat64, &[opened.v0, &raw mut by_fd as u64]), Sys::ok(0));
        assert_eq!((named.uid, named.gid), (501, 20));
        assert_eq!((by_fd.uid, by_fd.gid, by_fd.dev, by_fd.ino), (501, 20, named.dev, named.ino));
        for name in [link, missing] {
            assert_eq!(syscall(B_removexattr, &[name, attr, 1]), Sys::fail(darwin::ENOATTR_));
        }
        assert_eq!(syscall(B_fremovexattr, &[opened.v0, attr, 0]), Sys::fail(darwin::ENOATTR_));
        assert_eq!(syscall(B_close, &[opened.v0]), Sys::ok(0));
        assert_eq!(syscall(B_fremovexattr, &[999_999, attr, 0]), Sys::fail(darwin::EBADF_));
        assert_eq!(syscall(B_getxattr, &[target, attr, 0, 0, 0, 0]), Sys::ok(4));
        assert_eq!(syscall(B_removexattr, &[link, attr, 0]), Sys::ok(0));
        assert_eq!(syscall(B_getxattr, &[target, attr, 0, 0, 0, 0]), Sys::fail(darwin::ENOATTR_));
    }

    #[test]
    fn pty_grant_uses_guest_real_user_and_recycled_pairs_start_ungranted() {
        use crate::gen::*;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        crate::proc::init_first(1);
        let _root = test_root();
        let open = |s: &CStr| {
            let r = syscall(B_open, &[s.as_ptr() as u64, (darwin::O_NOCTTY_ | 2) as u64, 0]);
            assert_eq!(r.err, 0);
            r.v0
        };
        // SAFETY: the isolated task alone owns these guest credentials and descriptors.
        unsafe {
            (*crate::proc::cred()).ruid = 501;
            let master = open(c"/dev/ptmx");
            let mut ptn = 0u32;
            assert_eq!(libc::ioctl(master as c_int, 0x80045430u32 as _, &mut ptn), 0);
            assert_eq!(syscall(B_ioctl, &[master, 0x20007454, 0]), Sys::ok(0));
            assert_eq!(syscall(B_ioctl, &[master, 0x20007452, 0]), Sys::ok(0));
            let mut name = [0u8; 128];
            assert_eq!(syscall(B_ioctl, &[master, 0x40807453, name.as_mut_ptr() as u64]), Sys::ok(0));
            let slave = open(cbuf(&name));
            (*crate::proc::cred()).ruid = 502;
            let mut st: darwin::stat64_ = core::mem::zeroed();
            assert_eq!(syscall(B_fstat64, &[slave, &raw mut st as u64]), Sys::ok(0));
            assert_eq!((st.uid, st.gid), (501, 4));
            assert_eq!(syscall(B_stat64, &[name.as_ptr() as u64, &raw mut st as u64]), Sys::ok(0));
            assert_eq!((st.uid, st.gid), (501, 4));
            assert_eq!(crate::proc::pty_owner(u32::MAX), 502);
            assert_eq!(syscall(B_close, &[slave]), Sys::ok(0));
            assert_eq!(syscall(B_close, &[master]), Sys::ok(0));
            let next = open(c"/dev/ptmx");
            let mut new_number = 0u32;
            assert_eq!(libc::ioctl(next as c_int, 0x80045430u32 as _, &mut new_number), 0);
            assert_eq!(crate::proc::pty_owner(new_number), 502);
            assert_eq!(syscall(B_close, &[next]), Sys::ok(0));
        }
    }

    #[test]
    fn descriptors_and_flags_are_refused_as_xnu_refuses_them() {
        use crate::gen::*;
        use darwin::*;
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let dir = root.join("private/var/mobile/flags");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("file"), b"x").unwrap();
        symlink("nowhere", dir.join("dangling")).unwrap();
        let cwd = AT_FDCWD_ as u64;
        let name = |n: &'static CStr| n.as_ptr() as u64;
        let file = name(c"/private/var/mobile/flags/file");
        let folder = name(c"/private/var/mobile/flags");
        let link = name(c"/private/var/mobile/flags/dangling");
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let pipe = fds[0] as u64;
        let sock = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) } as u64;
        let open = syscall(B_open, &[file, 2, 0]);
        assert_eq!(open.err, 0);
        let (fd, closed) = (open.v0, 999_999u64);

        // getentropy: the length before the buffer, then the buffer.
        let page = crate::vm::test_guest_page();
        // SAFETY: the page is this test's own.
        let bytes = unsafe { &mut *(page as *mut [u8; 256]) };
        let out = page;
        assert_eq!(syscall(B_getentropy, &[0, 257]), Sys::fail(EINVAL_));
        assert_eq!(syscall(B_getentropy, &[0, 0]), Sys::ok(0));
        assert_eq!(syscall(B_getentropy, &[8, 16]), Sys::fail(EFAULT_));
        assert_eq!(syscall(B_getentropy, &[out, 256]), Sys::ok(0));
        assert_ne!(*bytes, [0; 256]);

        assert_eq!(syscall(B_munmap, &[page, 0]), Sys::fail(EINVAL_));

        for (bad, err) in [(pipe, EINVAL_), (sock, EINVAL_), (closed, EBADF_)] {
            assert_eq!(syscall(B_fsync, &[bad]), Sys::fail(err));
        }
        assert_eq!(syscall(B_fsync, &[fd]), Sys::ok(0));

        // flock: LOCK_SH 1, LOCK_EX 2, LOCK_NB 4, LOCK_UN 8, read a bit at a time.
        for op in [1, 2, 1 | 2 | 4, 8, 8 | 2, 8 | 0x40] {
            assert_eq!(syscall(B_flock, &[fd, op]), Sys::ok(0), "operation {op:#x}");
        }
        assert_eq!(syscall(B_flock, &[fd, 4]), Sys::fail(EBADF_));
        assert_eq!(syscall(B_flock, &[closed, 2]), Sys::fail(EBADF_));
        assert_eq!(syscall(B_flock, &[pipe, 2]), Sys::fail(ENOTSUP_));
        assert_eq!(syscall(B_flock, &[sock, 0]), Sys::fail(ENOTSUP_));

        for flag in [8u64, 0x40, 0x8000_0000] {
            assert_eq!(syscall(B_renameatx_np, &[cwd, 0, cwd, 0, flag]), Sys::fail(EINVAL_));
        }

        // fcntl hints: F_NOCACHE 48, F_RDADVISE 44, F_RDAHEAD 45, F_FULLFSYNC 51, F_SPECULATIVE_READ 101.
        let dirfd = syscall(B_open, &[folder, 0, 0]).v0;
        for cmd in [48, 44, 45, 51, 85, 101] {
            assert_eq!(syscall(B_fcntl, &[fd, cmd, 0]), Sys::ok(0));
            for bad in [pipe, sock, closed] {
                assert_eq!(syscall(B_fcntl, &[bad, cmd, 0]), Sys::fail(EBADF_), "command {cmd}");
            }
            let want = if cmd == 44 || cmd == 101 { Sys::fail(EINVAL_) } else { Sys::ok(0) };
            assert_eq!(syscall(B_fcntl, &[dirfd, cmd, 0]), want, "command {cmd} of a directory");
        }

        // ioctl: TIOCPTYGRANT is a pty master's; an unknown request of a closed descriptor is EBADF.
        const TIOCPTYGRANT: u64 = 0x2000_7454;
        assert_eq!(syscall(B_ioctl, &[fd, TIOCPTYGRANT, 0]), Sys::fail(ENOTTY_));
        assert_eq!(syscall(B_ioctl, &[closed, TIOCPTYGRANT, 0]), Sys::fail(EBADF_));
        assert_eq!(syscall(B_ioctl, &[fd, 0x2000_7a7a, 0]), Sys::fail(ENOTTY_));
        assert_eq!(syscall(B_ioctl, &[closed, 0x2000_7a7a, 0]), Sys::fail(EBADF_));
        let pty = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY) };
        if pty >= 0 {
            assert_eq!(syscall(B_ioctl, &[pty as u64, TIOCPTYGRANT, 0]), Sys::ok(0));
            unsafe { libc::close(pty) };
        }

        // faccessat and the other *at flags.
        assert_eq!(syscall(B_faccessat, &[cwd, file, 4, 0x40]), Sys::fail(EINVAL_));
        assert_eq!(syscall(B_faccessat, &[cwd, 0, 4, 0]), Sys::fail(EFAULT_));
        assert_eq!(syscall(B_faccessat, &[cwd, file, 4, 0x10]), Sys::ok(0));
        assert_eq!(syscall(B_faccessat, &[cwd, link, 0, 0]), Sys::fail(ENOENT_));
        assert_eq!(syscall(B_faccessat, &[cwd, link, 4, 0x20]), Sys::ok(0));
        let slashed = name(c"/private/var/mobile/flags/file/");
        assert_eq!(syscall(B_faccessat, &[cwd, slashed, 0, 0x20]), Sys::fail(ENOTDIR_));
        assert_eq!(syscall(B_access, &[name(c"/private/var/mobile/flags/"), 0]), Sys::ok(0));
        let mut st = [0u8; 256];
        let st = st.as_mut_ptr() as u64;
        assert_eq!(syscall(B_fstatat64, &[cwd, file, st, 0x80]), Sys::fail(EINVAL_));
        assert_eq!(syscall(B_fstatat64, &[cwd, link, st, 0x620]), Sys::ok(0));
        assert_eq!(syscall(B_fchmodat, &[cwd, file, 0o644, 0x200]), Sys::fail(EINVAL_));
        assert_eq!(syscall(B_fchownat, &[cwd, file, u64::MAX, u64::MAX, 0x40]), Sys::fail(EINVAL_));

        assert_eq!(syscall(B_unlink, &[folder]), Sys::fail(EPERM_));

        for fd in [fd, dirfd, sock, pipe, fds[1] as u64] {
            assert_eq!(syscall(B_close, &[fd]), Sys::ok(0));
        }
    }

    #[test]
    fn document_identity_follows_tracked_saves_but_not_clones() {
        use crate::gen::{B_chflags, B_clonefileat, B_getattrlist, B_rename, B_renameatx_np};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let existing = root.join("private/var/mobile/revision-doc");
        std::fs::write(&existing, b"old").unwrap();
        std::fs::write(root.join("private/var/mobile/revision-temp"), b"new").unwrap();
        let file = c"/private/var/mobile/revision-doc".as_ptr() as u64;
        let temp = c"/private/var/mobile/revision-temp".as_ptr() as u64;
        let saved = c"/private/var/mobile/revision-saved".as_ptr() as u64;
        let copy = c"/private/var/mobile/revision-copy".as_ptr() as u64;
        let cwd = darwin::AT_FDCWD_ as u64;
        let id = |name: u64| {
            let attrs = [5u32, 0x00100000, 0, 0, 0, 0];
            let mut rec = [0u32; 2];
            let args = [name, in_guest(&attrs), rec.as_mut_ptr() as u64, 8, 0x20];
            assert_eq!(syscall(B_getattrlist, &args), Sys::ok(0));
            assert_eq!(rec[0], 8);
            rec[1]
        };
        assert_eq!(id(file), 0);
        // Older installs already have UF_TRACKED but lack a document record.
        let existing = CString::new(existing.to_str().unwrap()).unwrap();
        assert_eq!(darwin::set_guest_flags(Some(&existing), -1, 0x40, true), 0);
        let original = id(file);
        assert_ne!(original, 0);
        crate::bsd_fs::revision::init();
        assert_eq!(id(file), original);
        assert_eq!(syscall(B_renameatx_np, &[cwd, temp, cwd, file, 4]), Sys::fail(darwin::EEXIST_));
        assert_eq!((id(temp), id(file)), (0, original));
        assert_eq!(syscall(B_rename, &[temp, file]), Sys::ok(0));
        assert_eq!(std::fs::read(root.join("private/var/mobile/revision-doc")).unwrap(), b"new");
        assert_eq!(id(file), original);
        assert_eq!(syscall(B_rename, &[file, saved]), Sys::ok(0));
        assert_eq!(id(saved), original);
        assert_eq!(syscall(B_clonefileat, &[cwd, saved, cwd, copy, 0]), Sys::ok(0));
        let copy_id = id(copy);
        assert_ne!(copy_id, 0);
        assert_ne!(copy_id, original);
        assert_eq!(syscall(B_chflags, &[saved, 0]), Sys::ok(0));
        assert_eq!(id(saved), 0);
        assert_eq!(syscall(B_chflags, &[saved, 0x40]), Sys::ok(0));
        let next_id = id(saved);
        assert!(![0, copy_id, original].contains(&next_id));
        assert_eq!(syscall(B_rename, &[copy, saved]), Sys::ok(0));
        assert_eq!(id(saved), copy_id);
    }

    #[test]
    fn setattrlist_tracking_reaches_bulk_directory_reads() {
        use crate::gen::{B_getattrlistbulk, B_setattrlist};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let base = test_root().join("private/var/mobile/revision-bulk");
        std::fs::create_dir(&base).unwrap();
        std::fs::write(base.join("item"), b"one").unwrap();
        // setattrlist imports arguments from guest addresses and holds O_PATH
        // across authorization. Supply a mapping hint without replacing pages.
        let page = unsafe {
            libc::mmap(
                (crate::vm::kGuestLo + 0x100000) as *mut _,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        let address = page as u64;
        assert!(crate::vm::range_in_guest(address, 4096));
        let name = c"/private/var/mobile/revision-bulk/item".to_bytes_with_nul();
        let set = [5u32, 0x40000, 0, 0, 0, 0, 0x40];
        // SAFETY: both values fit, with the trailing flags word at offset 152.
        unsafe {
            std::ptr::copy_nonoverlapping(name.as_ptr(), page.cast(), name.len());
            page.byte_add(128).cast::<[u32; 7]>().write(set);
        }
        let result = syscall(B_setattrlist, &[address, address + 128, address + 152, 4, 0]);
        assert_eq!(unsafe { libc::munmap(page, 4096) }, 0);
        assert_eq!(result, Sys::ok(0));
        let dir = std::fs::File::open(base).unwrap();
        let mut rec = [0u32; 12];
        let out = rec.as_mut_ptr() as u64;
        // iDroid #3351: refused whole, before an entry is read. NAME and RETURNED_ATTRS are required, a volume group
        // and the fork bits are not taken, and ATTR_CMNEXT_* only with FSOPT_ATTR_CMN_EXTENDED.
        for (attrs, options) in [
            ([5u32, 0x80180000, 0, 0, 0, 0], 0x20),
            ([5, 0x00180001, 0, 0, 0, 0], 0x20),
            ([5, 0x80180001, 1, 0, 0, 0], 0x20),
            ([5, 0x80180001, 0, 0, 0, 1], 0x20),
            ([5, 0x80180001, 0, 0, 0, 0x10], 0),
        ] {
            let args = [dir.as_raw_fd() as u64, in_guest(&attrs), out, 48, options];
            assert_eq!(syscall(B_getattrlistbulk, &args), Sys::fail(darwin::EINVAL_));
        }
        assert_eq!(syscall(B_getattrlistbulk, &[dir.as_raw_fd() as u64, 8, out, 48, 0x20]), Sys::fail(darwin::EFAULT_));
        let attrs = [5u32, 0x80180001, 0, 0, 0, 0];
        let args = [dir.as_raw_fd() as u64, in_guest(&attrs), out, 48, 0x20];
        assert_eq!(syscall(B_getattrlistbulk, &args), Sys::ok(1));
        assert_eq!(&rec[..6], &[48, 0x80180001, 0, 0, 0, 0]);
        assert_eq!(rec[8], 1);
        assert_ne!(rec[9], 0);
    }

    #[test]
    fn private_revision_records_reject_guests_and_preserve_unknown_xattrs() {
        use crate::gen::{B_fchflags, B_fsetxattr};
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let data = root.join("private/var/mobile/revision-private");
        let file = std::fs::File::create_new(&data).unwrap();
        let fd = file.as_raw_fd();
        let value = b"original";
        let private = c"user.idroid.oneios.document.v1";
        // A pre-existing value has the same size, but no native version tag.
        let ret =
            unsafe { libc::fsetxattr(fd, private.as_ptr(), value.as_ptr().cast(), value.len(), libc::XATTR_CREATE) };
        assert_eq!(ret, 0);
        let args = [fd as u64, c"idroid.oneios.document.v1".as_ptr() as u64, b"no".as_ptr() as u64, 2, 0, 0];
        assert_eq!(syscall(B_fsetxattr, &args), Sys::fail(darwin::EACCES_));
        assert_eq!(syscall(B_fchflags, &[fd as u64, 0x40]), Sys::fail(darwin::EIO_));
        assert_eq!(darwin::get_guest_flags(None, fd, true) & 0x40, 0);
        let mut after = [0; 8];
        let n = unsafe { libc::fgetxattr(fd, private.as_ptr(), after.as_mut_ptr().cast(), after.len()) };
        assert_eq!(n, 8);
        assert_eq!(&after, value);
    }

    #[test]
    fn pthread_fchdir_scopes_a_relative_protected_open_to_one_worker() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let root = test_root();
        let dir = std::fs::File::open(root.join("private/var/mobile")).unwrap();
        assert_eq!(syscall(B___pthread_fchdir, &[dir.as_raw_fd() as u64]), Sys::ok(0));
        drop(dir);
        assert_eq!(std::thread::spawn(|| host("indexState", true).1).join().unwrap(), "/indexState");
        let flags = darwin::O_CREAT_ | darwin::O_RDWR_ | darwin::O_EXCL_;
        let args = [c"indexState".as_ptr() as u64, flags as u64, 3, 0, 0o600];
        let opened = syscall(B_open_dprotected_np, &args);
        assert_eq!(opened.err, 0);
        // SAFETY: successful open returns a new, owned descriptor.
        let mut file = unsafe { std::fs::File::from_raw_fd(opened.v0 as c_int) };
        std::io::Write::write_all(&mut file, b"index").unwrap();
        assert_eq!(syscall(B_open_dprotected_np, &args), Sys::fail(darwin::EEXIST_));
        assert_eq!(syscall(B___pthread_fchdir, &[u32::MAX as u64]), Sys::ok(0));
        assert_eq!(host("indexState", true).1, "/indexState");
        assert_eq!(std::fs::read(root.join("private/var/mobile/indexState")).unwrap(), b"index");
        assert!(!root.join("indexState").exists());
    }

    #[test]
    fn pthread_chdir_rejects_bad_directories_and_honors_explicit_bases() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = test_root();
        // copy_in_path accepts only guest memory. Supply an address hint without MAP_FIXED.
        let buf = unsafe {
            libc::mmap(
                crate::vm::kGuestLo as *mut _,
                4096,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert!(crate::vm::range_in_guest(buf as u64, 4096));
        let enter = |name: &CStr| {
            let bytes = name.to_bytes_with_nul();
            assert!(bytes.len() <= 4096);
            // SAFETY: the fresh page is writable and large enough.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf.cast(), bytes.len()) };
            syscall(B___pthread_chdir, &[buf as u64])
        };
        assert_eq!(syscall(B___pthread_chdir, &[0]), Sys::fail(darwin::EFAULT_));
        assert_eq!(enter(c"/var"), Sys::ok(0));
        assert_eq!(enter(c"mobile"), Sys::ok(0));
        let file = std::fs::File::open(root.join("private/var/file")).unwrap();
        assert_eq!(syscall(B___pthread_fchdir, &[file.as_raw_fd() as u64]), Sys::fail(darwin::ENOTDIR_));
        assert_eq!(syscall(B___pthread_fchdir, &[(-2_i64) as u64]), Sys::fail(darwin::EBADF_));
        let outside = std::fs::File::open(root.parent().unwrap()).unwrap();
        assert_eq!(syscall(B___pthread_fchdir, &[outside.as_raw_fd() as u64]), Sys::fail(darwin::EACCES_));
        assert_eq!(enter(c"missing"), Sys::fail(darwin::ENOENT_));
        // SAFETY: release the anonymous page obtained above.
        unsafe { libc::munmap(buf, 4096) };
        assert_eq!(host(".", true).1, "/private/var/mobile");
        assert_eq!(host("/System", true).1, "/System");
        let mut h = [0u8; kMax];
        let mut g = [0u8; kMax];
        assert_eq!(resolve(c"file", true, &mut h, Some(&mut g), Some(c"/private/var")), 0);
        assert_eq!(cbuf(&g), c"/private/var/file");
        assert_eq!(syscall(B___pthread_fchdir, &[u64::MAX]), Sys::ok(0));
        assert_eq!(syscall(B___pthread_fchdir, &[u64::MAX]), Sys::fail(darwin::EBADF_));
        assert_eq!(host(".", true).1, "/");
    }

    #[test]
    fn pthread_fchdir_does_not_follow_a_replacement_directory() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = test_root().join("index-dir");
        std::fs::create_dir(&dir).unwrap();
        let source = std::fs::File::open(&dir).unwrap();
        assert_eq!(syscall(B___pthread_fchdir, &[source.as_raw_fd() as u64]), Sys::ok(0));
        std::fs::rename(&dir, dir.with_extension("moved")).unwrap();
        std::fs::create_dir(&dir).unwrap();
        assert_eq!(host("indexState", true).0, darwin::ENOENT_);
        assert_eq!(syscall(B___pthread_fchdir, &[u64::MAX]), Sys::ok(0));
    }

    /// iDroid #3412: proc_info's queries for the file mapped at an address.
    #[test]
    fn proc_info_names_the_file_mapped_at_an_address() {
        use crate::gen::B_proc_info;
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        let page = crate::vm::test_guest_page();
        let host = test_root().join("private/var/mobile/mapped");
        std::fs::write(&host, vec![7u8; 8192]).unwrap();
        let file = std::fs::File::open(&host).unwrap();
        // SAFETY: over this test's own page.
        let map = unsafe {
            let flags = libc::MAP_PRIVATE | libc::MAP_FIXED;
            libc::mmap(page as *mut _, 4096, libc::PROT_READ, flags, file.as_raw_fd(), 4096)
        };
        assert_eq!(map as u64, page);
        let mut out = [0u8; 1272];
        let ask = |flavor: u64, arg: u64, out: &mut [u8]| {
            syscall(B_proc_info, &[2, 1, flavor, arg, out.as_mut_ptr() as u64, out.len() as u64])
        };
        let word = |b: &[u8], at: usize| u64::from_ne_bytes(b[at..at + 8].try_into().unwrap());
        assert_eq!(ask(31, page + 100, &mut out[..1040]), Sys::ok(1040));
        assert_eq!((word(&out, 0), word(&out, 8)), (page, 4096));
        assert_eq!(cbuf(&out[16..]), c"/private/var/mobile/mapped");
        assert_eq!(ask(31, page, &mut out[..1039]), Sys::fail(darwin::ENOMEM_));
        for (flavor, arg) in [(8, page), (22, page), (23, 0x1000002)] {
            out.fill(0);
            assert_eq!(ask(flavor, arg, &mut out), Sys::ok(1272), "flavor {flavor}");
            assert_eq!(out[0], 1); // VM_PROT_READ
            assert_eq!((word(&out, 16), word(&out, 80), word(&out, 88)), (4096, page, 4096));
            assert_eq!(word(&out, 96 + 88), 8192); // vst_size
            assert_eq!(out[96 + 136], 1); // VREG
            assert_eq!(cbuf(&out[248..]), c"/private/var/mobile/mapped");
        }
        assert_eq!(ask(31, crate::vm::kGuestHi, &mut out), Sys::fail(darwin::EINVAL_));
        assert_eq!(syscall(B_proc_info, &[2, 77, 31, page, 0, 0]), Sys::fail(darwin::ESRCH_));
    }

    /// iDroid #3607: mkdir_extended, mkfifo_extended and umask_extended, and a clone's mode under a umask.
    #[test]
    fn extended_calls_check_the_filesec_and_a_clone_keeps_its_mode() {
        use crate::gen::*;
        use darwin::*;
        use std::os::unix::fs::PermissionsExt;
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        crate::proc::init_first(1);
        // This thread's own umask, so no other test's files are made under it.
        // SAFETY: no pointers.
        assert_eq!(unsafe { libc::unshare(libc::CLONE_FS) }, 0);
        let dir = test_root().join("private/var/mobile/extended");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let page = crate::vm::test_guest_page();
        let filesec = |magic: u32, count: u32| {
            // SAFETY: the page is this test's own.
            unsafe {
                (page as *mut u32).write(magic);
                ((page + 36) as *mut u32).write(count);
            }
        };
        let name = |n: &'static CStr| n.as_ptr() as u64;
        let made = name(c"/private/var/mobile/extended/made");
        for (magic, count, err) in [(1, 0, EINVAL_), (kFilesecMagic, 129, EINVAL_)] {
            filesec(magic, count);
            for call in [B_mkdir_extended, B_mkfifo_extended] {
                assert_eq!(syscall(call, &[made, 0, 0, 0o755, page]), Sys::fail(err));
                assert_eq!(syscall(call, &[made, 0, 0, 0o755, 8]), Sys::fail(EFAULT_));
            }
        }
        assert!(!dir.join("made").exists());

        let mode = |n: &str| std::fs::symlink_metadata(dir.join(n)).unwrap().permissions().mode() & 0o7777;
        filesec(kFilesecMagic, u32::MAX);
        syscall(B_umask, &[0o022]);
        assert_eq!(syscall(B_mkdir_extended, &[made, 0, 0, 0o775, page]), Sys::ok(0));
        assert_eq!(mode("made"), 0o755);
        let fifo = name(c"/private/var/mobile/extended/fifo");
        assert_eq!(syscall(B_mkfifo_extended, &[fifo, 0, 0, 0o640, 0]), Sys::ok(0));
        assert_eq!(mode("fifo"), 0o640);

        std::fs::write(dir.join("made/tool"), b"x").unwrap();
        std::fs::set_permissions(dir.join("made/tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(syscall(B_umask_extended, &[0o077, 8]), Sys::ok(0o022));
        let cwd = AT_FDCWD_ as u64;
        let copy = name(c"/private/var/mobile/extended/copy");
        assert_eq!(syscall(B_clonefileat, &[cwd, made, cwd, copy, 0]), Sys::ok(0));
        assert_eq!((mode("copy"), mode("copy/tool")), (0o755, 0o755));
    }

    #[test]
    fn network_cache_names() {
        assert!(network_cache_link(b"/r/NetworkCache/v/Blobs/abc", b"/r/NetworkCache/v/Records/x/y-blob"));
        assert!(!network_cache_link(b"/r/NetworkCache/v/Blobs/abc", b"/r/NetworkCache/v/Records/x/y"));
        assert!(!network_cache_link(b"/r/NetworkCache/v/abc", b"/r/NetworkCache/v/Records/x-blob"));
        assert!(!network_cache_link(b"/r/NetworkCache/v/Blobs/abc", b"/s/NetworkCache/v/Records/x-blob"));
    }
}
