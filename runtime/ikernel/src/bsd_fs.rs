// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/bsd_fs.cpp (G2): file system calls beyond open/read/write.

use core::ffi::{c_char, c_int, c_void, CStr};
use core::mem::{size_of, size_of_val, zeroed};
use core::ptr::{null, null_mut, read_unaligned, write_unaligned};
use core::sync::atomic::{fence, AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering::*};

use crate::darwin as d;
use crate::features::{self, Feature};
use crate::gen::*;
use crate::global::{cbuf, copy_cstr};
use crate::log::is_log_file;
use crate::path;
use crate::proc;
use crate::qos;
use crate::shm;
use crate::sys::errno;
use crate::threads;
use crate::trap::{bsd_name, copy_in, copy_out, Ctx, Sys};

pub(crate) mod attribution;
pub(crate) mod casefold;
pub(crate) mod revision;
pub(crate) mod storage;

#[derive(Clone, Copy)]
struct Mount {
    on: &'static CStr,
    kind: &'static CStr,
    from: &'static CStr,
    flags: u32,
    fsid: i32,
}

const ROOT: Mount = Mount {
    on: c"/",
    kind: c"apfs",
    from: c"com.apple.os.update-0000000000000000@/dev/disk0s1s1",
    flags: 0x1 | 0x1000 | 0x4000 | 0x8000 | 0x800000 | 0x40000000,
    fsid: 0x1000001,
};
const DEV: Mount = Mount { on: c"/dev", kind: c"devfs", from: c"devfs", flags: 0x1000 | 0x100000, fsid: 0x2000002 };
const DATA: Mount = Mount {
    on: c"/private/var",
    kind: c"apfs",
    from: c"/dev/disk0s1s2",
    flags: 0x8 | 0x10 | 0x1000 | 0x8000 | 0x800000,
    fsid: 0x1000002,
};
const PREBOOT: Mount = Mount { on: c"/private/preboot", from: c"/dev/disk0s1s3", fsid: 0x1000003, ..DATA };
// Match the Update role already published by the V54 iPhone registry.
const UPDATE: Mount =
    Mount { on: c"/private/var/MobileSoftwareUpdate", from: c"/dev/disk0s1s5", fsid: 0x1000005, ..DATA };
const XARTS: Mount = Mount { on: c"/private/xarts", from: c"/dev/disk0s1s6", fsid: 0x1000006, ..DATA };
const HARDWARE: Mount = Mount { on: c"/private/var/hardware", from: c"/dev/disk0s1s7", fsid: 0x1000007, ..DATA };
const CRYPTEX: Mount = Mount {
    on: c"/System/Cryptexes/OS",
    kind: c"apfs",
    from: c"/dev/disk2s1",
    flags: 0x1 | 0x8 | 0x10 | 0x1000 | 0x8000 | 0x100000,
    fsid: 0x1000004,
};
const MOUNTS: [Mount; 5] = [ROOT, DEV, DATA, PREBOOT, CRYPTEX];
const PHONE_MOUNTS: [Mount; 8] = [ROOT, DEV, DATA, PREBOOT, CRYPTEX, XARTS, HARDWARE, UPDATE];
const MAC_PREBOOT_ON: &CStr = c"/System/Volumes/Preboot";
const MAC_DATA_ON: &CStr = c"/System/Volumes/Data";
const MAC_HARDWARE: Mount = Mount {
    on: c"/System/Volumes/Hardware",
    kind: c"apfs",
    from: c"/dev/disk0s2s3",
    flags: DATA.flags | 0x100000,
    fsid: 0x1000005,
};
const MAC_MOUNTS: [Mount; 5] = [
    Mount { from: c"/dev/disk0s1s1", flags: 0x1000 | 0x4000 | 0x8000 | 0x800000, ..ROOT },
    DEV,
    Mount { on: MAC_DATA_ON, flags: DATA.flags | 0x100000, ..DATA },
    Mount { on: MAC_PREBOOT_ON, flags: PREBOOT.flags | 0x100000, ..PREBOOT },
    Mount { from: c"/dev/disk0s1s3", ..CRYPTEX },
];

/// Returns `/System/Volumes/Data` if `guest` is a macOS firmlinked root (`/Users`, `/private`,
/// `/Applications`, `/Library`, `/opt`), matching `bsd_fs.cpp:firmlink_mount`.
pub fn firmlink_mount(guest: &[u8]) -> Option<&'static CStr> {
    if !d::g_macos_ssv.load(Relaxed) || !guest.starts_with(b"/") {
        return None;
    }
    let mounts = casefold::mounts();
    if mounts.len() > 5 {
        let fold = mounts[5].on.to_bytes();
        if guest.strip_prefix(fold).is_some_and(|rest| rest.is_empty() || rest[0] == b'/') {
            return None;
        }
    }
    for root in [b"/Users".as_slice(), b"/private", b"/Applications", b"/Library", b"/opt"] {
        if guest.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest[0] == b'/') {
            return Some(MAC_DATA_ON);
        }
    }
    None
}

pub fn firmlink_alias(fsid: i32) -> i32 {
    if d::g_macos_ssv.load(Relaxed) && fsid == DATA.fsid {
        ROOT.fsid
    } else {
        fsid
    }
}

#[derive(Clone)]
struct ResolvedMount {
    on: [u8; crate::diskimage::K_MOUNT_POINT_MAX],
    kind: &'static CStr,
    from: [u8; crate::diskimage::K_SOURCE_MAX],
    name: [u8; 256],
    flags: u32,
    fsid: i32,
    vol_size: u64,
    vol_free: u64,
    attached: bool,
    static_mount: Mount,
}

impl ResolvedMount {
    fn from_static(m: Mount) -> Self {
        let mut on = [0u8; crate::diskimage::K_MOUNT_POINT_MAX];
        let mut from = [0u8; crate::diskimage::K_SOURCE_MAX];
        copy_cstr(&mut on, m.on.to_bytes());
        copy_cstr(&mut from, m.from.to_bytes());
        Self {
            on,
            kind: m.kind,
            from,
            name: [0u8; 256],
            flags: m.flags,
            fsid: m.fsid,
            vol_size: 0,
            vol_free: 0,
            attached: false,
            static_mount: m,
        }
    }

    fn on_cstr(&self) -> &CStr {
        cbuf(&self.on)
    }

    fn from_cstr(&self) -> &CStr {
        cbuf(&self.from)
    }

    fn name_cstr(&self) -> &CStr {
        cbuf(&self.name)
    }
}

// ---- Runtime attached disk image volumes (shared in shm) --------------------------------

const K_MAX_VOLUMES: usize = 8;

#[repr(C)]
struct Volume {
    access_tid: [i32; 65],
    generation: u64,
    used: bool,
    pending: bool,
    on: [u8; crate::diskimage::K_MOUNT_POINT_MAX],
    from: [u8; crate::diskimage::K_SOURCE_MAX],
    name: [u8; 256],
    token: [u8; 2 * crate::diskimage::K_TOKEN_BYTES + 1],
    owner_pid: i32,
    owner_start: u64,
    image: [u8; 1024],
    flags: u32,
    fsid: i32,
    image_dev: u64,
    image_ino: u64,
    size: u64,
    free: u64,
}

#[repr(C)]
struct Volumes {
    lock: shm::Lock,
    gen: AtomicU32,
    count: AtomicU32,
    pending: AtomicU32,
    places: shm::Lock,
    hidden: AtomicU32,
    next_generation: u64,
    v: [Volume; K_MAX_VOLUMES],
}

static G_VOLUMES: core::sync::atomic::AtomicPtr<Volumes> = core::sync::atomic::AtomicPtr::new(null_mut());

pub fn init_volumes() {
    if G_VOLUMES.load(Acquire).is_null() {
        let p = shm::make::<Volumes>(1);
        if !p.is_null() {
            let _ = G_VOLUMES.compare_exchange(null_mut(), p, AcqRel, Acquire);
        }
    }
}

fn volumes_table() -> Option<&'static mut Volumes> {
    let p = G_VOLUMES.load(Acquire);
    if p.is_null() {
        None
    } else {
        // SAFETY: allocated once in shm before fork and lives for the process lifetime.
        Some(unsafe { &mut *p })
    }
}

fn process_start(pid: i32) -> (i32, u64) {
    let saved = errno();
    let mut path_buf = [0u8; 40];
    let mut buf = [0u8; 512];
    unsafe {
        libc::snprintf(path_buf.as_mut_ptr().cast(), path_buf.len(), c"/proc/%d/stat".as_ptr(), pid);
        let mut fd;
        loop {
            fd = libc::open(path_buf.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
            if fd >= 0 || errno() != libc::EINTR {
                break;
            }
        }
        let mut res = (-1, 0u64);
        if fd < 0 {
            let e = errno();
            if e == libc::ENOENT || e == libc::ESRCH {
                res = (0, 0);
            }
        } else {
            let mut n;
            loop {
                n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len() - 1);
                if n >= 0 || errno() != libc::EINTR {
                    break;
                }
            }
            if n < 0 && errno() == libc::ESRCH {
                res = (0, 0);
            }
            libc::close(fd);
            if n > 0 {
                let s = &buf[..n as usize];
                if let Some(pos) = s.iter().rposition(|&b| b == b')') {
                    let tail = &s[pos + 1..];
                    if tail.len() >= 2 && tail[0] == b' ' && matches!(tail[1], b'Z' | b'X') {
                        res = (0, 0);
                    } else if let Ok(text) = core::str::from_utf8(tail) {
                        // Field 3 is the first whitespace-separated token after ')', field 22 is index 19.
                        if let Some(tok) = text.split_ascii_whitespace().nth(19) {
                            if let Ok(t) = tok.parse::<u64>() {
                                res = (1, t);
                            }
                        }
                    }
                }
            }
        }
        crate::sys::set_errno(saved);
        res
    }
}

fn self_start() -> u64 {
    static START: AtomicU64 = AtomicU64::new(0);
    static PID: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);
    let now = unsafe { libc::getpid() };
    if PID.load(Relaxed) != now {
        let (r, t) = process_start(now);
        if r != 1 {
            return 0;
        }
        START.store(t, Relaxed);
        PID.store(now, Relaxed);
        return t;
    }
    START.load(Relaxed)
}

fn stale_pending(v: &Volume) -> bool {
    if !v.used || !v.pending || v.owner_pid <= 0 {
        return false;
    }
    let start = if v.owner_pid == unsafe { libc::getpid() } {
        self_start()
    } else {
        let (r, t) = process_start(v.owner_pid);
        if r == 0 {
            return true;
        }
        if r < 0 {
            return false;
        }
        t
    };
    start != 0 && v.owner_start != 0 && start != v.owner_start
}

fn free_slot(vols: &Volumes, v: &mut Volume) {
    if v.pending {
        vols.pending.fetch_sub(1, AcqRel);
    }
    v.used = false;
    vols.count.fetch_sub(1, AcqRel);
    vols.gen.fetch_add(1, AcqRel);
}

fn unpend(vols: &Volumes, v: &mut Volume) {
    v.pending = false;
    v.owner_pid = 0;
    vols.pending.fetch_sub(1, AcqRel);
    vols.gen.fetch_add(1, AcqRel);
}

fn placed(v: &Volume) -> i32 {
    if v.token[0] == 0 {
        return 0;
    }
    let saved = errno();
    let mut root = path::root().to_bytes();
    while root.len() > 1 && root.last() == Some(&b'/') {
        root = &root[..root.len() - 1];
    }
    let on = cbuf(&v.on).to_bytes();
    let mut host = [0u8; path::kMax];
    let mut r = 0;
    if root.len() + on.len() < host.len() {
        host[..root.len()].copy_from_slice(root);
        host[root.len()..root.len() + on.len()].copy_from_slice(on);
        host[root.len() + on.len()] = 0;
        let mut mark = [0u8; 2 * crate::diskimage::K_TOKEN_BYTES + 2];
        let mut n;
        loop {
            n = unsafe {
                libc::lgetxattr(
                    host.as_ptr().cast(),
                    crate::diskimage::K_MARK_ATTR.as_ptr(),
                    mark.as_mut_ptr().cast(),
                    mark.len() - 1,
                )
            };
            if n >= 0 || errno() != libc::EINTR {
                break;
            }
        }
        if n >= 0 {
            mark[n as usize] = 0;
            r = i32::from(cbuf(&mark).to_bytes() == cbuf(&v.token).to_bytes());
        } else {
            let e = errno();
            if e == libc::ERANGE {
                r = 0;
            } else if !matches!(e, libc::ENOENT | libc::ENOTDIR | libc::ENODATA) {
                r = -1;
            }
        }
    }
    crate::sys::set_errno(saved);
    r
}

fn settle_all(v_list: &mut [Volume; K_MAX_VOLUMES], pending: &AtomicU32, count: &AtomicU32, gen: &AtomicU32) {
    for v in v_list.iter_mut() {
        if stale_pending(v) {
            let r = placed(v);
            if r > 0 {
                v.pending = false;
                v.owner_pid = 0;
                pending.fetch_sub(1, AcqRel);
                gen.fetch_add(1, AcqRel);
            } else if r == 0 {
                if v.pending {
                    pending.fetch_sub(1, AcqRel);
                }
                v.used = false;
                count.fetch_sub(1, AcqRel);
                gen.fetch_add(1, AcqRel);
            }
        }
    }
}

pub struct AttachedVolume {
    pub on: String,
    pub image: String,
    pub fsid: i32,
    pub size: u64,
}

#[allow(clippy::too_many_arguments)]
pub fn add_volume(
    on: &CStr,
    from: &CStr,
    name: &CStr,
    flags: u32,
    image: &CStr,
    image_dev: u64,
    image_ino: u64,
    size: u64,
    free: u64,
    pending: bool,
    token: Option<&str>,
) -> i32 {
    let Some(vols) = volumes_table() else { return -1 };
    if on.to_bytes().len() >= crate::diskimage::K_MOUNT_POINT_MAX
        || from.to_bytes().len() >= crate::diskimage::K_SOURCE_MAX
    {
        return -1;
    }
    let _h = shm::Hold::new(&vols.lock);
    settle_all(&mut vols.v, &vols.pending, &vols.count, &vols.gen);
    for v in &vols.v {
        if v.used && cbuf(&v.on) == on {
            return -2;
        }
    }
    for i in 0..K_MAX_VOLUMES {
        if vols.v[i].used {
            continue;
        }
        vols.next_generation = vols.next_generation.wrapping_add(1);
        let gen = vols.next_generation;
        let v = &mut vols.v[i];
        *v = unsafe { zeroed() };
        v.generation = gen;
        copy_cstr(&mut v.on, on.to_bytes());
        copy_cstr(&mut v.from, from.to_bytes());
        copy_cstr(&mut v.name, name.to_bytes());
        copy_cstr(&mut v.image, image.to_bytes());
        v.size = size;
        v.free = free;
        v.flags = flags;
        v.fsid = 0x1000010 + i as i32;
        v.image_dev = image_dev;
        v.image_ino = image_ino;
        v.pending = pending;
        if let Some(tok) = token {
            copy_cstr(&mut v.token, tok.as_bytes());
        }
        if pending {
            v.owner_pid = unsafe { libc::getpid() };
            v.owner_start = self_start();
            vols.pending.fetch_add(1, AcqRel);
        }
        v.used = true;
        vols.count.fetch_add(1, AcqRel);
        vols.gen.fetch_add(1, AcqRel);
        return v.fsid;
    }
    -1
}

pub fn publish_volume(fsid: i32) -> bool {
    let Some(vols) = volumes_table() else { return false };
    let _h = shm::Hold::new(&vols.lock);
    let me = unsafe { libc::getpid() };
    for i in 0..K_MAX_VOLUMES {
        if vols.v[i].used && vols.v[i].pending && vols.v[i].fsid == fsid && vols.v[i].owner_pid == me {
            vols.v[i].pending = false;
            vols.v[i].owner_pid = 0;
            vols.pending.fetch_sub(1, AcqRel);
            vols.gen.fetch_add(1, AcqRel);
            return true;
        }
    }
    false
}

pub fn cancel_volume(fsid: i32) -> bool {
    let Some(vols) = volumes_table() else { return false };
    let _h = shm::Hold::new(&vols.lock);
    let me = unsafe { libc::getpid() };
    for i in 0..K_MAX_VOLUMES {
        if vols.v[i].used && vols.v[i].pending && vols.v[i].fsid == fsid && vols.v[i].owner_pid == me {
            vols.v[i].used = false;
            vols.pending.fetch_sub(1, AcqRel);
            vols.count.fetch_sub(1, AcqRel);
            vols.gen.fetch_add(1, AcqRel);
            return true;
        }
    }
    false
}

pub fn remove_volume(on: &CStr) -> bool {
    let Some(vols) = volumes_table() else { return false };
    let _h = shm::Hold::new(&vols.lock);
    for i in 0..K_MAX_VOLUMES {
        if vols.v[i].used && cbuf(&vols.v[i].on) == on {
            if vols.v[i].pending {
                vols.pending.fetch_sub(1, AcqRel);
            }
            vols.v[i].used = false;
            vols.count.fetch_sub(1, AcqRel);
            vols.gen.fetch_add(1, AcqRel);
            return true;
        }
    }
    false
}

pub fn is_volume(on: &CStr) -> bool {
    let Some(vols) = volumes_table() else { return false };
    let _h = shm::Hold::new(&vols.lock);
    settle_all(&mut vols.v, &vols.pending, &vols.count, &vols.gen);
    vols.v.iter().any(|v| v.used && !v.pending && cbuf(&v.on) == on)
}

pub fn volume_of_image(image_dev: u64, image_ino: u64) -> Option<String> {
    let vols = volumes_table()?;
    let _h = shm::Hold::new(&vols.lock);
    settle_all(&mut vols.v, &vols.pending, &vols.count, &vols.gen);
    for v in &vols.v {
        if v.used && !v.pending && v.image_dev == image_dev && v.image_ino == image_ino {
            return Some(cbuf(&v.on).to_string_lossy().into_owned());
        }
    }
    None
}

pub fn list_volumes() -> Vec<AttachedVolume> {
    let Some(vols) = volumes_table() else { return Vec::new() };
    let _h = shm::Hold::new(&vols.lock);
    settle_all(&mut vols.v, &vols.pending, &vols.count, &vols.gen);
    let mut out = Vec::new();
    for v in &vols.v {
        if v.used && !v.pending {
            out.push(AttachedVolume {
                on: cbuf(&v.on).to_string_lossy().into_owned(),
                image: cbuf(&v.image).to_string_lossy().into_owned(),
                fsid: v.fsid,
                size: v.size,
            });
        }
    }
    out
}

pub fn volumes_attached() -> bool {
    volumes_table().is_some_and(|v| v.count.load(Acquire) > 0)
}

pub fn read_only_folders() -> bool {
    volumes_table().is_some_and(|v| v.count.load(Acquire) > 0 || v.hidden.load(Acquire) > 0)
}

pub fn hidden_folder_made() {
    if let Some(vols) = volumes_table() {
        vols.hidden.fetch_add(1, AcqRel);
    }
}

pub fn hidden_folder_gone() {
    if let Some(vols) = volumes_table() {
        vols.hidden.fetch_sub(1, AcqRel);
    }
}

fn under_volumes(host_path: &CStr) -> bool {
    let mut root = path::root().to_bytes();
    while root.len() > 1 && root.last() == Some(&b'/') {
        root = &root[..root.len() - 1];
    }
    host_path
        .to_bytes()
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix(b"/Volumes/"))
        .is_some_and(|tail| !tail.is_empty())
}

pub fn on_attached_volume(host_path: &CStr) -> bool {
    let mut root = path::root().to_bytes();
    while root.len() > 1 && root.last() == Some(&b'/') {
        root = &root[..root.len() - 1];
    }
    let Some(guest) = host_path.to_bytes().strip_prefix(root) else { return false };
    if !guest.starts_with(b"/") {
        return false;
    }
    if crate::diskimage::in_hidden_folder(guest) {
        return true;
    }
    if !volumes_attached() {
        return false;
    }
    let Some(vols) = volumes_table() else { return false };
    let _h = shm::Hold::new(&vols.lock);
    for i in 0..K_MAX_VOLUMES {
        if !vols.v[i].used {
            continue;
        }
        let on = cbuf(&vols.v[i].on).to_bytes();
        if on.is_empty() || !guest.strip_prefix(on).is_some_and(|r| r.is_empty() || r[0] == b'/') {
            continue;
        }
        if stale_pending(&vols.v[i]) {
            let r = placed(&vols.v[i]);
            if r > 0 {
                vols.v[i].pending = false;
                vols.v[i].owner_pid = 0;
                vols.pending.fetch_sub(1, AcqRel);
                vols.gen.fetch_add(1, AcqRel);
            } else if r == 0 {
                if vols.v[i].pending {
                    vols.pending.fetch_sub(1, AcqRel);
                }
                vols.v[i].used = false;
                vols.count.fetch_sub(1, AcqRel);
                vols.gen.fetch_add(1, AcqRel);
                continue;
            }
        }
        return true;
    }
    false
}

std::thread_local! {
    static PLACES_DEPTH: core::cell::Cell<u32> = const { core::cell::Cell::new(0) };
}

pub struct VolumePlaces {
    held: bool,
}

impl VolumePlaces {
    pub fn all() -> Self {
        if let Some(vols) = volumes_table() {
            PLACES_DEPTH.with(|d| {
                let n = d.get();
                if n == 0 {
                    vols.places.lock();
                }
                d.set(n + 1);
            });
            Self { held: true }
        } else {
            Self { held: false }
        }
    }

    pub fn for_path(host_path: &CStr) -> Self {
        if under_volumes(host_path) {
            Self::all()
        } else {
            Self { held: false }
        }
    }
}

impl Drop for VolumePlaces {
    fn drop(&mut self) {
        if self.held {
            if let Some(vols) = volumes_table() {
                PLACES_DEPTH.with(|d| {
                    let n = d.get().saturating_sub(1);
                    d.set(n);
                    if n == 0 {
                        vols.places.unlock();
                    }
                });
            }
        }
    }
}

pub struct VolumeAccess {
    volume: i32,
    slot: usize,
    generation: u64,
    allowed: bool,
}

impl VolumeAccess {
    pub fn new(host_path: Option<&CStr>, eject: bool) -> Self {
        let mut me = Self { volume: -1, slot: 0, generation: 0, allowed: true };
        let Some(host_path) = host_path else { return me };
        if !under_volumes(host_path) {
            return me;
        }
        let Some(vols) = volumes_table() else { return me };
        let mut root = path::root().to_bytes();
        while root.len() > 1 && root.last() == Some(&b'/') {
            root = &root[..root.len() - 1];
        }
        let Some(guest) = host_path.to_bytes().strip_prefix(root) else { return me };
        let _h = shm::Hold::new(&vols.lock);
        for i in 0..K_MAX_VOLUMES {
            let v = &mut vols.v[i];
            if !v.used {
                continue;
            }
            let on = cbuf(&v.on).to_bytes();
            if !guest.strip_prefix(on).is_some_and(|r| r.is_empty() || r[0] == b'/') {
                continue;
            }
            let live = |tid: &mut i32| -> bool {
                if *tid != 0 && process_start(*tid).0 == 0 {
                    *tid = 0;
                }
                *tid != 0
            };
            me.allowed = false;
            if live(&mut v.access_tid[0]) {
                return me;
            }
            let mut slot = 0usize;
            if eject {
                for tid in &mut v.access_tid {
                    if live(tid) {
                        return me;
                    }
                }
            } else {
                slot = 1;
                while slot < v.access_tid.len() && v.access_tid[slot] != 0 {
                    slot += 1;
                }
                if slot == v.access_tid.len() {
                    slot = 1;
                    while slot < v.access_tid.len() && live(&mut v.access_tid[slot]) {
                        slot += 1;
                    }
                    if slot == v.access_tid.len() {
                        return me;
                    }
                }
            }
            v.access_tid[slot] = unsafe { libc::gettid() };
            me.volume = i as i32;
            me.slot = slot;
            me.generation = v.generation;
            me.allowed = true;
            return me;
        }
        me
    }

    pub fn allowed(&self) -> bool {
        self.allowed
    }
}

impl Drop for VolumeAccess {
    fn drop(&mut self) {
        if self.volume < 0 {
            return;
        }
        if let Some(vols) = volumes_table() {
            let _h = shm::Hold::new(&vols.lock);
            let v = &mut vols.v[self.volume as usize];
            if v.used && v.generation == self.generation {
                v.access_tid[self.slot] = 0;
            }
        }
    }
}

pub fn unmount_attached(guest: &CStr, flags: u64) -> Option<Sys> {
    if !volumes_attached() {
        return None;
    }
    let mut host = [0u8; path::kMax];
    let mut on = [0u8; path::kMax];
    if path::resolve(guest, true, &mut host, Some(&mut on), None) != 0 || !is_volume(cbuf(&on)) {
        return None;
    }
    let e = crate::diskimage::detach(cbuf(&on), (flags & 0x80000) != 0);
    Some(if e != 0 { Sys::fail(e) } else { Sys::ok(0) })
}

fn active_mounts() -> &'static [Mount] {
    if d::g_macos_ssv.load(Relaxed) {
        casefold::mounts()
    } else if storage::has_update_volume() {
        &PHONE_MOUNTS
    } else if storage::capacity().is_some() {
        &PHONE_MOUNTS[..PHONE_MOUNTS.len() - 1]
    } else {
        &MOUNTS
    }
}

fn active_mounts_vec() -> Vec<ResolvedMount> {
    let mut out = Vec::with_capacity(16);
    if d::g_macos_ssv.load(Relaxed) {
        let m = casefold::mounts();
        for &entry in &m[..5] {
            out.push(ResolvedMount::from_static(entry));
        }
        out.push(ResolvedMount::from_static(MAC_HARDWARE));
        if m.len() > 5 {
            out.push(ResolvedMount::from_static(m[5]));
        }
    } else {
        for &entry in active_mounts() {
            out.push(ResolvedMount::from_static(entry));
        }
    }
    if let Some(vols) = volumes_table() {
        if vols.gen.load(Acquire) != 0 {
            let _h = shm::Hold::new(&vols.lock);
            if vols.pending.load(Acquire) > 0 {
                settle_all(&mut vols.v, &vols.pending, &vols.count, &vols.gen);
            }
            for v in &vols.v {
                if !v.used || v.pending {
                    continue;
                }
                let mut rm = ResolvedMount::from_static(MAC_MOUNTS[2]);
                rm.on = v.on;
                rm.from = v.from;
                rm.name = v.name;
                rm.kind = c"apfs";
                rm.flags = v.flags;
                rm.fsid = v.fsid;
                rm.vol_size = v.size;
                rm.vol_free = v.free;
                rm.attached = true;
                out.push(rm);
            }
        }
    }
    out
}

fn mount_of_full(guest: &[u8]) -> ResolvedMount {
    if firmlink_mount(guest).is_some() {
        return ResolvedMount::from_static(MAC_MOUNTS[2]);
    }
    let mounts = active_mounts_vec();
    let mut best = 0usize;
    for (i, mount) in mounts.iter().enumerate().skip(1) {
        let prefix = mount.on_cstr().to_bytes();
        if prefix.len() > mounts[best].on_cstr().to_bytes().len()
            && guest.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
        {
            best = i;
        }
    }
    mounts.into_iter().nth(best).unwrap()
}

fn identity_mount_full(guest: &[u8]) -> ResolvedMount {
    if firmlink_mount(guest).is_some() {
        return ResolvedMount::from_static(MAC_MOUNTS[0]);
    }
    mount_of_full(guest)
}

fn mount_of(guest: &[u8]) -> Mount {
    if firmlink_mount(guest).is_some() {
        return MAC_MOUNTS[2];
    }
    if d::g_macos_ssv.load(Relaxed)
        && guest.strip_prefix(MAC_HARDWARE.on.to_bytes()).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
    {
        return MAC_HARDWARE;
    }
    mount_in(guest, active_mounts())
}

fn mount_in(guest: &[u8], mounts: &[Mount]) -> Mount {
    let mut best = mounts[0];
    for &mount in &mounts[1..] {
        let prefix = mount.on.to_bytes();
        if prefix.len() > best.on.to_bytes().len()
            && guest.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest[0] == b'/')
        {
            best = mount;
        }
    }
    best
}

#[repr(C)]
struct Statfs64 {
    bsize: u32,
    iosize: i32,
    blocks: u64,
    bfree: u64,
    bavail: u64,
    files: u64,
    ffree: u64,
    fsid: [i32; 2],
    owner: u32,
    kind: u32,
    flags: u32,
    subtype: u32,
    fstypename: [u8; 16],
    mntonname: [u8; 1024],
    mntfromname: [u8; 1024],
    reserved: [u32; 8],
}

fn statfs64_full(mount: &ResolvedMount, hs: &libc::statfs) -> Statfs64 {
    let mut out: Statfs64 = unsafe { zeroed() };
    out.bsize = 4096;
    out.iosize = 1 << 20;
    let (total, free, available) = if mount.attached && mount.vol_size != 0 {
        (mount.vol_size, mount.vol_free, mount.vol_free)
    } else {
        storage::space(mount.static_mount, hs)
    };
    out.blocks = total / u64::from(out.bsize);
    out.bfree = free / u64::from(out.bsize);
    out.bavail = available / u64::from(out.bsize);
    out.files = hs.f_files as u64;
    out.ffree = hs.f_ffree as u64;
    out.kind = if mount.kind == c"apfs" { 0x1a } else { 0x13 };
    out.fsid = [mount.fsid, out.kind as i32];
    out.flags = mount.flags;
    copy_cstr(&mut out.fstypename, mount.kind.to_bytes());
    copy_cstr(&mut out.mntonname, mount.on_cstr().to_bytes());
    copy_cstr(&mut out.mntfromname, mount.from_cstr().to_bytes());
    out
}

fn statfs64(mount: Mount, hs: &libc::statfs) -> Statfs64 {
    statfs64_full(&ResolvedMount::from_static(mount), hs)
}

unsafe fn fill_statfs_full(mount: &ResolvedMount, host_path: &CStr, out: u64) {
    let mut hs = zeroed();
    libc::statfs(host_path.as_ptr(), &mut hs);
    write_unaligned(out as *mut Statfs64, statfs64_full(mount, &hs));
}

type PathBuf = [u8; path::kMax];

fn fd_host_path(fd: c_int, out: &mut PathBuf) -> bool {
    read_fd_path(fd, out).is_ok()
}

fn read_fd_path(fd: c_int, out: &mut PathBuf) -> Result<(), c_int> {
    let mut proc = [0u8; 64];
    unsafe {
        libc::snprintf(proc.as_mut_ptr().cast(), proc.len(), c"/proc/self/fd/%d".as_ptr(), fd);
        let len = libc::readlink(proc.as_ptr().cast(), out.as_mut_ptr().cast(), out.len());
        if len <= 0 {
            return Err(d::EBADF_);
        }
        if len as usize == out.len() {
            return Err(d::ENAMETOOLONG_);
        }
        out[len as usize] = 0;
    }
    Ok(())
}

fn fd_guest_path(fd: c_int, out: &mut PathBuf) -> c_int {
    let mut host = [0; path::kMax];
    if let Err(e) = read_fd_path(fd, &mut host) {
        return e;
    }
    let host = cbuf(&host).to_bytes();
    let guest = host.strip_prefix(path::root().to_bytes()).unwrap_or(host);
    copy_cstr(out, if guest.is_empty() { b"/" } else { guest });
    0
}

fn directory_path(fd: c_int, host: &mut PathBuf) -> Result<(&CStr, &CStr), c_int> {
    read_fd_path(fd, host)?;
    let host = cbuf(host);
    let root = path::root().to_bytes();
    if root == b"/" {
        return Ok((host, host));
    }
    match host.to_bytes().strip_prefix(root) {
        Some([]) => Ok((c"/", host)),
        Some(rest) if rest.starts_with(b"/") => Ok((cbuf(&host.to_bytes_with_nul()[root.len()..]), host)),
        _ => Err(d::EACCES_),
    }
}

fn chdir_fd(fd: c_int, thread: bool) -> c_int {
    if thread && fd == -1 {
        return path::clear_thread_cwd();
    }
    // MetadataUtilities uses a real directory fd. Reject non-directories and
    // descriptors outside the guest root before interpreting a host path.
    let mut st = unsafe { zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return d::err(errno());
    }
    if st.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return d::ENOTDIR_;
    }
    let mut host = [0; path::kMax];
    let (guest, canonical) = match directory_path(fd, &mut host) {
        Ok(paths) => paths,
        Err(e) => return e,
    };
    path::chdir_fd(guest, canonical, &st, thread)
}

fn at_path(dirfd: c_int, guest: &CStr, follow: bool, host: &mut PathBuf, resolved: Option<&mut PathBuf>) -> c_int {
    if guest.to_bytes().first() == Some(&b'/') || dirfd == d::AT_FDCWD_ {
        return path::resolve(guest, follow, host, resolved, None);
    }
    let mut base = [0; path::kMax];
    let error = fd_guest_path(dirfd, &mut base);
    if error != 0 {
        return error;
    }
    path::resolve(guest, follow, host, resolved, Some(cbuf(&base)))
}

unsafe fn at(dirfd: c_int, addr: u64, follow: bool, host: &mut PathBuf, resolved: Option<&mut PathBuf>) -> c_int {
    if addr == 0 {
        return d::EFAULT_;
    }
    at_path(dirfd, CStr::from_ptr(addr as *const c_char), follow, host, resolved)
}

const INO_CACHE_SIZE: usize = 512;

struct InoCacheSlot {
    seq: AtomicU32,
    key: AtomicU64,
    path: [AtomicU8; 256],
}

static INO_CACHE: [InoCacheSlot; INO_CACHE_SIZE] = [const {
    InoCacheSlot { seq: AtomicU32::new(0), key: AtomicU64::new(0), path: [const { AtomicU8::new(0) }; 256] }
}; INO_CACHE_SIZE];

fn ino_key(fsid: i32, ino: u64) -> u64 {
    (u64::from(fsid as u32) << 48) ^ ino
}

fn record_inode_path(fsid: i32, ino: u64, guest: &CStr) {
    let bytes = guest.to_bytes_with_nul();
    if ino <= 2 || bytes[0] != b'/' || bytes.len() > 256 {
        return;
    }
    let key = ino_key(fsid, ino);
    let slot = &INO_CACHE[key as usize % INO_CACHE_SIZE];
    let seq = slot.seq.load(Relaxed);
    if seq & 1 != 0 || slot.seq.compare_exchange(seq, seq.wrapping_add(1), Acquire, Relaxed).is_err() {
        return;
    }
    fence(Release);
    slot.key.store(key, Relaxed);
    for (dst, &byte) in slot.path.iter().zip(bytes) {
        dst.store(byte, Relaxed);
    }
    slot.seq.store(seq.wrapping_add(2), Release);
}

pub fn mount_point(fsid: i32) -> Option<&'static CStr> {
    if d::g_macos_ssv.load(Relaxed) && fsid == MAC_HARDWARE.fsid {
        return Some(MAC_HARDWARE.on);
    }
    active_mounts().iter().find(|m| m.fsid == fsid).map(|m| m.on)
}

pub fn mount_point_into(fsid: i32, out: &mut [u8]) -> bool {
    for m in active_mounts_vec() {
        if m.fsid == fsid {
            let b = m.on_cstr().to_bytes();
            if b.len() < out.len() {
                copy_cstr(out, b);
                return true;
            }
            return false;
        }
    }
    false
}

fn lookup_inode_exact(fsid: i32, ino: u64, out: &mut [u8]) -> bool {
    if ino <= 2 {
        return false;
    }
    let key = ino_key(fsid, ino);
    let slot = &INO_CACHE[key as usize % INO_CACHE_SIZE];
    let seq = slot.seq.load(Acquire);
    if seq & 1 != 0 || slot.key.load(Relaxed) != key {
        return false;
    }
    let mut tmp = [0; 256];
    for (dst, src) in tmp.iter_mut().zip(&slot.path) {
        *dst = src.load(Relaxed);
    }
    fence(Acquire);
    let len = tmp[..255].iter().position(|&b| b == 0).unwrap_or(255);
    if slot.seq.load(Relaxed) != seq || len == 0 || len >= out.len() {
        return false;
    }
    out[..=len].copy_from_slice(&tmp[..=len]);
    true
}

pub fn lookup_inode_path(fsid: i32, ino: u64, out: &mut [u8]) -> bool {
    if lookup_inode_exact(fsid, ino, out) {
        return true;
    }
    let alias = firmlink_alias(fsid);
    alias != fsid && lookup_inode_exact(alias, ino, out) && firmlink_mount(cbuf(out).to_bytes()).is_some()
}

pub fn volume_dev(host_path: &CStr) -> i32 {
    let mut root = path::root().to_bytes();
    while root.len() > 1 && root.last() == Some(&b'/') {
        root = &root[..root.len() - 1];
    }
    let host = host_path.to_bytes();
    if let Some(rest) = host.strip_prefix(root) {
        if rest.is_empty() || rest[0] == b'/' {
            let guest = if rest.is_empty() { b"/".as_slice() } else { rest };
            return identity_mount_full(guest).fsid;
        }
    }
    if host.strip_prefix(b"/dev").is_some_and(|rest| rest.is_empty() || rest[0] == b'/') {
        return DEV.fsid;
    }
    -1
}

pub fn identity_matches(fsid: i32, host_path: &CStr) -> bool {
    let dev = volume_dev(host_path);
    if dev == fsid {
        return true;
    }
    let alias = firmlink_alias(fsid);
    if alias == fsid || dev != alias {
        return false;
    }
    let mut root = path::root().to_bytes();
    while root.len() > 1 && root.last() == Some(&b'/') {
        root = &root[..root.len() - 1];
    }
    host_path.to_bytes().strip_prefix(root).is_some_and(|rest| rest.starts_with(b"/") && firmlink_mount(rest).is_some())
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum InodeWalk {
    Tree,
    Apps,
    Bundle,
    Contents,
    Executables,
}

const K_INODE_WALK_DEPTH: usize = 8;

fn preboot_path(fsid: i32, ino: u64, out: &mut [u8]) -> bool {
    let mut host = [0u8; path::kMax];
    if path::resolve(MAC_PREBOOT_ON, true, &mut host, None, None) != 0 || volume_dev(cbuf(&host)) != fsid {
        return false;
    }
    let mut budget = 32768i32;
    find_inode_at(cbuf(&host), MAC_PREBOOT_ON, fsid, ino, out, 0, &mut budget, &[], InodeWalk::Tree, 32)
}

#[allow(clippy::too_many_arguments)]
fn find_inode_at(
    host_dir: &CStr,
    guest_dir: &CStr,
    fsid: i32,
    ino: u64,
    out: &mut [u8],
    depth: usize,
    budget: &mut i32,
    skip_roots: &[&[u8]],
    walk: InodeWalk,
    max_depth: usize,
) -> bool {
    if depth > max_depth || *budget <= 0 || !identity_matches(fsid, host_dir) {
        return false;
    }
    let dir = unsafe { libc::opendir(host_dir.as_ptr()) };
    if dir.is_null() {
        return false;
    }
    let mut found = false;
    let mut h = [0u8; path::kMax];
    let mut g = [0u8; path::kMax];
    let hdir = host_dir.to_bytes();
    let gdir = if guest_dir.to_bytes() == b"/" { b"".as_slice() } else { guest_dir.to_bytes() };
    if hdir.len() + 2 < h.len() && gdir.len() + 2 < g.len() {
        h[..hdir.len()].copy_from_slice(hdir);
        h[hdir.len()] = b'/';
        let hbase = hdir.len() + 1;
        g[..gdir.len()].copy_from_slice(gdir);
        g[gdir.len()] = b'/';
        let gbase = gdir.len() + 1;
        loop {
            let de = unsafe { libc::readdir(dir) };
            if de.is_null() {
                break;
            }
            *budget -= 1;
            if *budget <= 0 {
                break;
            }
            let dname = unsafe { CStr::from_ptr((*de).d_name.as_ptr()) }.to_bytes();
            if matches!(dname, b"." | b"..") {
                continue;
            }
            let d_ino = unsafe { (*de).d_ino };
            let d_type = unsafe { (*de).d_type };
            if d_ino != 0 && d_ino != ino && d_type != libc::DT_DIR && d_type != libc::DT_UNKNOWN {
                continue;
            }
            if hbase + dname.len() >= h.len() || gbase + dname.len() >= g.len() {
                continue;
            }
            h[hbase..hbase + dname.len()].copy_from_slice(dname);
            h[hbase + dname.len()] = 0;
            g[gbase..gbase + dname.len()].copy_from_slice(dname);
            g[gbase + dname.len()] = 0;
            let mut st: libc::stat = unsafe { zeroed() };
            if unsafe { libc::lstat(h.as_ptr().cast(), &mut st) } != 0 {
                continue;
            }
            if st.st_ino == ino && identity_matches(fsid, cbuf(&h)) {
                record_inode_path(volume_dev(cbuf(&h)), st.st_ino, cbuf(&g));
                let out_len = gbase + dname.len();
                if out_len > 0 && out_len < out.len() {
                    out[..out_len].copy_from_slice(&g[..out_len]);
                    out[out_len] = 0;
                    found = true;
                }
                break;
            }
            if st.st_mode & libc::S_IFMT == libc::S_IFDIR && depth < max_depth {
                let next = match walk {
                    InodeWalk::Apps => {
                        if !dname.ends_with(b".app") || dname.len() <= 4 {
                            continue;
                        }
                        InodeWalk::Bundle
                    }
                    InodeWalk::Bundle => {
                        if dname != b"Contents" {
                            continue;
                        }
                        InodeWalk::Contents
                    }
                    InodeWalk::Contents => {
                        if dname != b"MacOS" {
                            continue;
                        }
                        InodeWalk::Executables
                    }
                    InodeWalk::Executables => continue,
                    InodeWalk::Tree => InodeWalk::Tree,
                };
                if skip_roots.iter().any(|&s| s == &g[..gbase + dname.len()]) {
                    continue;
                }
                if find_inode_at(cbuf(&h), cbuf(&g), fsid, ino, out, depth + 1, budget, skip_roots, next, max_depth) {
                    found = true;
                    break;
                }
            }
        }
    }
    unsafe { libc::closedir(dir) };
    found
}

pub fn find_inode_path(fsid: i32, ino: u64, out: &mut [u8], stale: Option<&CStr>) -> bool {
    if out.is_empty() || ino <= 2 {
        return false;
    }
    let mut mount_buf = [0u8; crate::diskimage::K_MOUNT_POINT_MAX];
    if !mount_point_into(fsid, &mut mount_buf) {
        return false;
    }
    let mount = cbuf(&mount_buf);

    if let Some(stale) = stale {
        let sb = stale.to_bytes();
        if sb.starts_with(b"/") {
            if let Some(slash) = sb.iter().rposition(|&b| b == b'/') {
                let len = if slash == 0 { 1 } else { slash };
                if len < path::kMax {
                    let mut parent = [0u8; path::kMax];
                    let mut host = [0u8; path::kMax];
                    copy_cstr(&mut parent, &sb[..len]);
                    let mut budget = 4096i32;
                    if path::resolve(cbuf(&parent), true, &mut host, None, None) == 0
                        && find_inode_at(
                            cbuf(&host),
                            cbuf(&parent),
                            fsid,
                            ino,
                            out,
                            K_INODE_WALK_DEPTH,
                            &mut budget,
                            &[],
                            InodeWalk::Tree,
                            K_INODE_WALK_DEPTH,
                        )
                    {
                        return true;
                    }
                }
            }
        }
    }

    let try_root = |r: &CStr, start_depth: usize, budget: &mut i32, skip: &[&[u8]], walk: InodeWalk, out: &mut [u8]| {
        let mut h = [0u8; path::kMax];
        if path::resolve(r, true, &mut h, None, None) != 0 {
            return false;
        }
        let mut st: libc::stat = unsafe { zeroed() };
        if unsafe { libc::lstat(h.as_ptr().cast(), &mut st) } == 0
            && identity_matches(fsid, cbuf(&h))
            && st.st_ino == ino
        {
            record_inode_path(volume_dev(cbuf(&h)), st.st_ino, r);
            if r.to_bytes().len() < out.len() {
                copy_cstr(out, r.to_bytes());
                return true;
            }
            return false;
        }
        find_inode_at(cbuf(&h), r, fsid, ino, out, start_depth, budget, skip, walk, K_INODE_WALK_DEPTH)
    };

    if d::g_macos_ssv.load(Relaxed) {
        if mount == MAC_PREBOOT_ON {
            return preboot_path(fsid, ino, out);
        }
        let cm = casefold::mounts();
        if cm.len() > 5 && mount == cm[5].on {
            let mut budget = 4096i32;
            return try_root(mount, 0, &mut budget, &[], InodeWalk::Tree, out);
        }
        for r in [c"/Users/darwin/Downloads", c"/Users/darwin/Documents", c"/Users/darwin/Desktop"] {
            if identity_mount_full(r.to_bytes()).fsid != firmlink_alias(fsid) {
                continue;
            }
            let mut budget = 1024i32;
            if try_root(r, 3, &mut budget, &[], InodeWalk::Tree, out) {
                return true;
            }
        }
        for r in [c"/Applications", c"/System/Applications", c"/System/Applications/Utilities"] {
            if identity_mount_full(r.to_bytes()).fsid != firmlink_alias(fsid) {
                continue;
            }
            let mut budget = 2048i32;
            if try_root(r, 0, &mut budget, &[], InodeWalk::Apps, out) {
                return true;
            }
        }
    }

    const PRIORITY_ROOTS: [&CStr; 2] =
        [c"/private/var/mobile/Containers/Shared/AppGroup", c"/private/var/mobile/Containers/Data/Application"];
    let mut completed: [&[u8]; 2] = [&[], &[]];
    let mut n_completed = 0usize;
    for r in PRIORITY_ROOTS {
        let mut budget = 2048i32;
        if try_root(r, 3, &mut budget, &[], InodeWalk::Tree, out) {
            return true;
        }
        if budget > 0 {
            completed[n_completed] = r.to_bytes();
            n_completed += 1;
        }
    }

    let mut budget = 4096i32;
    for r in
        [c"/private/var/mobile", c"/private/var/containers", c"/private/var/db", c"/private/var/tmp", c"/private/tmp"]
    {
        if try_root(r, 0, &mut budget, &completed[..n_completed], InodeWalk::Tree, out) {
            return true;
        }
        if budget <= 0 {
            break;
        }
    }
    false
}

pub fn volume_dev_fd(fd: c_int) -> i32 {
    let mut host = [0; path::kMax];
    if fd_host_path(fd, &mut host) {
        volume_dev(cbuf(&host))
    } else {
        -1
    }
}

/// XNU reads the operation a bit at a time where Linux wants exactly one of them: LOCK_UN wins over the locks,
/// LOCK_EX over LOCK_SH, other bits are ignored and none of the three is EBADF. A pipe or a socket is ENOTSUP. The
/// bits are the same on both.
fn do_flock(fd: c_int, op: c_int) -> Sys {
    let lock = [libc::LOCK_UN, libc::LOCK_EX, libc::LOCK_SH].into_iter().find(|bit| op & bit != 0);
    let mut st = unsafe { zeroed::<libc::stat>() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Sys::fail(d::EBADF_);
    }
    if crate::bsd::is_pipe_or_socket(fd, &st) {
        return Sys::fail(d::ENOTSUP_);
    }
    let Some(lock) = lock else { return Sys::fail(d::EBADF_) };
    host(unsafe { libc::flock(fd, lock | (op & libc::LOCK_NB)) })
}

pub fn fs_call(c: &mut Ctx, n: c_int, a: &[u64], out: &mut Sys) -> bool {
    unsafe { fs_call_inner(c, n, a, out) }
}

unsafe fn fs_call_inner(c: &mut Ctx, n: c_int, a: &[u64], out: &mut Sys) -> bool {
    let mut hp = [0; path::kMax];
    let mut hp2 = [0; path::kMax];
    let mut guest = [0; path::kMax];
    *out = match n {
        B_statfs64 | B_fstatfs64 => {
            let e = if n == B_statfs64 {
                at(d::AT_FDCWD_, a[0], true, &mut hp, Some(&mut guest))
            } else {
                let e = fd_guest_path(a[0] as c_int, &mut guest);
                if e == 0 {
                    path::resolve(cbuf(&guest), true, &mut hp, None, None);
                }
                e
            };
            if e != 0 {
                Sys::fail(e)
            } else if n == B_statfs64 && crate::bsd::sandbox::host_path_denied(cbuf(&hp), false) {
                Sys::fail(d::EPERM_)
            } else {
                let mut mount = mount_of_full(cbuf(&guest).to_bytes());
                if mount.on_cstr() == c"/" && d::is_macos_sealed_guest_path(cbuf(&guest)) {
                    mount.flags |= 0x1 | 0x40000000;
                }
                fill_statfs_full(&mount, cbuf(&hp), a[1]);
                Sys::ok(0)
            }
        }
        B_getfsstat64 => {
            let mounts = active_mounts_vec();
            if a[0] == 0 {
                Sys::ok(mounts.len() as u64)
            } else {
                let count = ((a[1] / size_of::<Statfs64>() as u64) as i32).clamp(0, mounts.len() as i32);
                for (i, mount) in mounts[..count as usize].iter().enumerate() {
                    path::resolve(mount.on_cstr(), true, &mut hp, None, None);
                    fill_statfs_full(mount, cbuf(&hp), a[0] + (i * size_of::<Statfs64>()) as u64);
                }
                Sys::ok(count as u64)
            }
        }
        B_mkdir | B_mkdirat | B_mkdir_extended => {
            // mkdir_extended(path, uid, gid, mode, xsecurity) is mkdirx_np's: XNU only audits uid and gid, as a new
            // directory is its creator's, and takes the ACL xsecurity carries, which is checked and not kept.
            let isat = n == B_mkdirat;
            let refused = if n == B_mkdir_extended { copy_in_filesec(a[4]) } else { 0 };
            if refused != 0 {
                *out = Sys::fail(refused);
                return true;
            }
            let e = at(if isat { a[0] as c_int } else { d::AT_FDCWD_ }, a[usize::from(isat)], false, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let _places = VolumePlaces::for_path(cbuf(&hp));
                let want = match n {
                    B_mkdirat => a[2],
                    B_mkdir_extended => a[3],
                    _ => a[1],
                } as u32
                    & 0o7777;
                if libc::mkdir(hp.as_ptr().cast(), (want | 0o700) as libc::mode_t) != 0 {
                    Sys::fail(d::err(errno()))
                } else {
                    if (want & 0o700) != 0o700 {
                        d::set_guest_mode(Some(cbuf(&hp)), -1, want, true);
                    }
                    let cr = *proc::cred();
                    d::set_owner(Some(cbuf(&hp)), -1, cr.euid, cr.egid, true, true);
                    Sys::ok(0)
                }
            }
        }
        B_clonefileat | B_fclonefileat => {
            // clonefileat(src_dirfd, src, dst_dirfd, dst, flags); fclonefileat(srcfd, dst_dirfd,
            // dst, flags). Flags: CLONE_NOFOLLOW 1, CLONE_NOOWNERCOPY 2, CLONE_ACL 4.
            let byfd = n == B_fclonefileat;
            let fl = a[if byfd { 3 } else { 4 }] as u32;
            let e = if byfd {
                let mut g = [0; path::kMax];
                let e = fd_guest_path(a[0] as c_int, &mut g);
                if e != 0 {
                    e
                } else {
                    path::resolve(cbuf(&g), true, &mut hp, None, None)
                }
            } else {
                at(a[0] as c_int, a[1], fl & 1 == 0, &mut hp, None)
            };
            let e = if e != 0 {
                e
            } else {
                at(a[if byfd { 1 } else { 2 }] as c_int, a[if byfd { 2 } else { 3 }], false, &mut hp2, None)
            };
            if e != 0 {
                Sys::fail(e)
            } else if d::is_read_only_host_path(cbuf(&hp2)) {
                Sys::fail(d::EROFS_)
            } else {
                let mut st = zeroed::<libc::stat>();
                if libc::lstat(hp2.as_ptr().cast(), &mut st) == 0 {
                    Sys::fail(d::EEXIST_)
                } else {
                    // Only root keeps the source's owners; anyone else owns the copy.
                    let own = (fl & 2) != 0 || (*proc::cred()).euid != 0;
                    let e = clone_tree(cbuf(&hp), cbuf(&hp2), own, 0);
                    ilog!(kLoad, "clonefile %s -> %s flags %#x: %d", hp.as_ptr(), hp2.as_ptr(), fl, e);
                    if e != 0 {
                        Sys::fail(e)
                    } else {
                        Sys::ok(0)
                    }
                }
            }
        }
        B_rmdir => {
            let e = at(d::AT_FDCWD_, a[0], false, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if casefold::held(cbuf(&hp)) {
                Sys::fail(d::EBUSY_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let _places = VolumePlaces::for_path(cbuf(&hp));
                ilog!(kLoad, "rmdir %s by pid %d", hp.as_ptr(), proc::self_pid());
                let r = host(libc::rmdir(hp.as_ptr().cast()));
                if r.err == 0 {
                    path::invalidate_sys_cache_host(cbuf(&hp));
                }
                r
            }
        }
        B_unlink | B_unlinkat => {
            let isat = n == B_unlinkat;
            let e = at(if isat { a[0] as c_int } else { d::AT_FDCWD_ }, a[usize::from(isat)], false, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if casefold::held(cbuf(&hp)) {
                Sys::fail(d::EBUSY_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let _places = VolumePlaces::for_path(cbuf(&hp));
                let rmd = isat && (a[2] as c_int & d::AT_REMOVEDIR_) != 0;
                if rmd {
                    ilog!(kLoad, "rmdir %s by pid %d", hp.as_ptr(), proc::self_pid());
                }
                let r = host(if rmd { libc::rmdir(hp.as_ptr().cast()) } else { path::unlink_file(cbuf(&hp)) });
                if r.err == 0 {
                    path::invalidate_sys_cache_host(cbuf(&hp));
                }
                // XNU says EPERM for unlink of a directory where Linux says EISDIR.
                if !rmd && r.err == d::EISDIR_ {
                    Sys::fail(d::EPERM_)
                } else {
                    r
                }
            }
        }
        // RENAME_SECLUDE 0x1, RENAME_SWAP 0x2, RENAME_EXCL 0x4, RENAME_NOFOLLOW_ANY 0x10 and
        // RENAME_RESOLVE_BENEATH 0x20 are all there are: XNU refuses others before the paths.
        B_renameatx_np if a[4] as u32 & !0x37 != 0 => Sys::fail(d::EINVAL_),
        B_rename | B_renameat | B_renameatx_np => {
            let isat = n != B_rename;
            let fd1 = if isat { a[0] as c_int } else { d::AT_FDCWD_ };
            let fd2 = if isat { a[2] as c_int } else { d::AT_FDCWD_ };
            let e = at(fd1, a[if isat { 1 } else { 0 }], false, &mut hp, None);
            let e = if e != 0 { e } else { at(fd2, a[if isat { 3 } else { 1 }], false, &mut hp2, None) };
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true)
                || crate::bsd::sandbox::host_path_denied(cbuf(&hp2), true)
            {
                Sys::fail(d::EPERM_)
            } else if casefold::held(cbuf(&hp)) || casefold::held(cbuf(&hp2)) {
                Sys::fail(d::EBUSY_)
            } else if casefold::crosses(cbuf(&hp), cbuf(&hp2)) {
                Sys::fail(d::EXDEV_)
            } else if d::is_read_only_host_path(cbuf(&hp)) || d::is_read_only_host_path(cbuf(&hp2)) {
                Sys::fail(d::EROFS_)
            } else {
                let _places1 = VolumePlaces::for_path(cbuf(&hp));
                let _places2 = VolumePlaces::for_path(cbuf(&hp2));
                let fl = if n == B_renameatx_np { a[4] as u32 } else { 0 };
                // RENAME_SWAP 0x2 / RENAME_EXCL 0x4 -> Linux RENAME_EXCHANGE / RENAME_NOREPLACE
                let lf = (if fl & 0x2 != 0 { 2u32 } else { 0 }) | (if fl & 0x4 != 0 { 1 } else { 0 });
                if fl & !0x6 != 0 {
                    ilog!(kMissing, "renameatx_np flags %#x", fl);
                }
                let r = if lf != 0 {
                    host(libc::syscall(
                        libc::SYS_renameat2,
                        libc::AT_FDCWD,
                        hp.as_ptr(),
                        libc::AT_FDCWD,
                        hp2.as_ptr(),
                        lf,
                    ))
                } else {
                    match revision::rename(cbuf(&hp), cbuf(&hp2)) {
                        Ok(()) => Sys::ok(0),
                        Err(err) => Sys::fail(err),
                    }
                };
                if r.err == 0 {
                    path::invalidate_sys_cache_host(cbuf(&hp));
                    path::invalidate_sys_cache_host(cbuf(&hp2));
                }
                r
            }
        }
        B_symlink | B_symlinkat => {
            let target = a[0];
            let lp = if n == B_symlink { a[1] } else { a[2] };
            let fd = if n == B_symlink { d::AT_FDCWD_ } else { a[1] as c_int };
            let e = at(fd, lp, false, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else if target == 0 {
                Sys::fail(d::EFAULT_)
            } else {
                let _places = VolumePlaces::for_path(cbuf(&hp));
                let r = host(libc::symlink(target as *const c_char, hp.as_ptr().cast()));
                if r.err == 0 {
                    path::invalidate_sys_cache_host(cbuf(&hp));
                }
                r
            }
        }
        B_link | B_linkat => {
            let isat = n == B_linkat;
            let e =
                at(if isat { a[0] as c_int } else { d::AT_FDCWD_ }, a[if isat { 1 } else { 0 }], true, &mut hp, None);
            let e = if e != 0 {
                e
            } else {
                at(if isat { a[2] as c_int } else { d::AT_FDCWD_ }, a[if isat { 3 } else { 1 }], false, &mut hp2, None)
            };
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), false)
                || crate::bsd::sandbox::host_path_denied(cbuf(&hp2), true)
            {
                Sys::fail(d::EPERM_)
            } else if d::is_read_only_host_path(cbuf(&hp2)) {
                Sys::fail(d::EROFS_)
            } else if d::is_read_only_host_path(cbuf(&hp)) || casefold::crosses(cbuf(&hp), cbuf(&hp2)) {
                Sys::fail(d::EXDEV_)
            } else if libc::link(hp.as_ptr().cast(), hp2.as_ptr().cast()) == 0 {
                Sys::ok(0)
            } else {
                let e = path::link_fallback(cbuf(&hp), cbuf(&hp2), errno());
                if e != 0 {
                    Sys::fail(d::err(e))
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_chmod_extended => {
            // (path, uid, gid, mode, xsecurity): -1 leaves an id or the mode alone; ACLs are not kept.
            let e = at(d::AT_FDCWD_, a[0], true, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let r = if (a[3] as i32) != -1 { d::set_guest_mode(Some(cbuf(&hp)), -1, a[3] as u32, true) } else { 0 };
                if r != 0 {
                    Sys::fail(r)
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_fchmodat if a[3] as u32 & !d::AT_ATTR_FLAGS_ != 0 => Sys::fail(d::EINVAL_),
        B_fchownat if a[4] as u32 & !d::AT_ATTR_FLAGS_ != 0 => Sys::fail(d::EINVAL_),
        B_chmod | B_fchmodat => {
            let isat = n == B_fchmodat;
            let e =
                at(if isat { a[0] as c_int } else { d::AT_FDCWD_ }, a[if isat { 1 } else { 0 }], true, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else {
                let r = d::set_guest_mode(Some(cbuf(&hp)), -1, a[if isat { 2 } else { 1 }] as u32, true);
                if r != 0 {
                    Sys::fail(r)
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_fchmod => {
            let r = d::set_guest_mode(None, a[0] as c_int, a[1] as u32, true);
            if r != 0 {
                Sys::fail(r)
            } else {
                Sys::ok(0)
            }
        }
        B_chown | B_lchown | B_fchown | B_fchownat => {
            // (path|fd, uid, gid) / fchownat(dirfd, path, uid, gid, flag); -1 keeps a value
            let follow = n != B_lchown && !(n == B_fchownat && (a[4] & 0x20) != 0);
            let fd = if n == B_fchown { a[0] as c_int } else { -1 };
            let e = if fd < 0 {
                if n == B_fchownat {
                    at(a[0] as c_int, a[1], follow, &mut hp, None)
                } else {
                    at(d::AT_FDCWD_, a[0], follow, &mut hp, None)
                }
            } else {
                0
            };
            if e != 0 {
                Sys::fail(e)
            } else {
                let mut st = zeroed::<libc::stat>();
                let r = if fd >= 0 {
                    libc::fstat(fd, &mut st)
                } else if follow {
                    libc::stat(hp.as_ptr().cast(), &mut st)
                } else {
                    libc::lstat(hp.as_ptr().cast(), &mut st)
                };
                if r != 0 {
                    Sys::fail(d::err(errno()))
                } else {
                    let host_opt = (fd < 0).then(|| cbuf(&hp));
                    d::apply_guest_mode(&mut st, host_opt, fd, follow, true, true);
                    let k = if n == B_fchownat { 2 } else { 1 };
                    let uid = a[k] as u32;
                    let gid = a[k + 1] as u32;
                    let cr = *proc::cred();
                    let jb_chown_ok = host_opt.is_some_and(|hp_cstr| {
                        let root_str = path::root().to_str().unwrap_or("");
                        let jb_on = crate::jailbreak::JailbreakGates::resolve_current(std::path::Path::new(root_str))
                            .jailbreak_enabled;
                        jb_on
                            && hp_cstr.to_str().ok().and_then(|s| s.strip_prefix(root_str)).is_some_and(|gp| {
                                let gp = if gp.starts_with('/') { gp } else { "" };
                                crate::jailbreak::allow_var_jb_chown(gp, true)
                            })
                    });
                    if !jb_chown_ok && cr.euid != 0 && ((uid != u32::MAX && uid != st.st_uid) || st.st_uid != cr.euid) {
                        Sys::fail(d::EPERM_)
                    } else {
                        let err_own = d::set_owner(
                            host_opt,
                            fd,
                            if uid == u32::MAX { st.st_uid } else { uid },
                            if gid == u32::MAX { st.st_gid } else { gid },
                            follow,
                            false,
                        );
                        if err_own != 0 {
                            Sys::fail(err_own)
                        } else {
                            Sys::ok(0)
                        }
                    }
                }
            }
        }
        B_chflags => {
            let e = at(d::AT_FDCWD_, a[0], true, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else {
                let r = revision::set_flags(Some(cbuf(&hp)), -1, a[1] as u32);
                if r != 0 {
                    Sys::fail(r)
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_fchflags => {
            let r = revision::set_flags(None, a[0] as c_int, a[1] as u32);
            if r != 0 {
                Sys::fail(r)
            } else {
                Sys::ok(0)
            }
        }
        B_utimes | B_futimes => do_utimes(n, a, &mut hp),
        B_truncate => {
            let e = at(d::AT_FDCWD_, a[0], true, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let result = crate::bsd::macos::truncate(cbuf(&hp), a[1] as libc::off_t);
                if result.err == 0 {
                    revision::truncated(cbuf(&hp));
                }
                result
            }
        }
        B_ftruncate => {
            let fd = a[0] as c_int;
            if d::is_read_only_fd(fd) {
                Sys::fail(d::EROFS_)
            } else if is_log_file(fd, None) {
                logf!(
                    "ikernel: pid %d (%s) truncates the kernel log (fd %d): refused",
                    proc::self_pid(),
                    (*crate::g_exe_path.get()).as_ptr(),
                    fd
                );
                Sys::ok(0)
            } else {
                let result = host(libc::ftruncate(fd, a[1] as libc::off_t));
                if result.err == 0 {
                    revision::changed(fd);
                }
                result
            }
        }
        // Same strategy as F_FULLFSYNC / F_BARRIERFSYNC in do_fcntl: keep SQLite and app
        // installs from stalling on host block-device flushes during boot.
        // A pipe or a socket has nothing to write out: EINVAL.
        B_fsync | B_fsync_nocancel => {
            let mut st = zeroed::<libc::stat>();
            if libc::fstat(a[0] as c_int, &mut st) != 0 {
                Sys::fail(d::EBADF_)
            } else if crate::bsd::is_pipe_or_socket(a[0] as c_int, &st) {
                Sys::fail(d::EINVAL_)
            } else {
                Sys::ok(0)
            }
        }
        B_sync => Sys::ok(0),
        B___pthread_chdir | B___pthread_fchdir => {
            let error = if n == B___pthread_fchdir {
                chdir_fd(a[0] as c_int, true)
            } else {
                let mut name = [0; K_DARWIN_PATH_MAX];
                let error = copy_in_path(a[0], &mut name);
                if error == 0 {
                    path::thread_chdir(cbuf(&name), None)
                } else {
                    error
                }
            };
            if error == 0 {
                Sys::ok(0)
            } else {
                Sys::fail(error)
            }
        }
        B_chdir => {
            if a[0] == 0 {
                Sys::fail(d::EFAULT_)
            } else {
                let e = path::chdir(CStr::from_ptr(a[0] as *const c_char));
                if e != 0 {
                    Sys::fail(e)
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_fchdir => {
            let e = chdir_fd(a[0] as c_int, false);
            if e != 0 {
                Sys::fail(e)
            } else {
                Sys::ok(0)
            }
        }
        B_pipe => {
            let mut fds = [0 as c_int; 2];
            if libc::pipe(fds.as_mut_ptr()) != 0 {
                Sys::fail(d::err(errno()))
            } else {
                Sys::ok2(fds[0] as u64, fds[1] as u64)
            }
        }
        B_pipe2 => {
            // Darwin's pipe2(fildes, flags) passes flags in a[1] and returns the pair in x0/x1
            // just like pipe(2); libsystem_kernel stores them into fildes in user space.
            let flags = a[1] as c_int;
            if (flags & !(d::O_NONBLOCK_ | d::O_CLOEXEC_ | d::O_CLOFORK_)) != 0 {
                Sys::fail(d::EINVAL_)
            } else {
                let lflags = (if (flags & d::O_NONBLOCK_) != 0 { libc::O_NONBLOCK } else { 0 })
                    | (if (flags & d::O_CLOEXEC_) != 0 { libc::O_CLOEXEC } else { 0 });
                let mut fds = [0 as c_int; 2];
                if crate::bsd::exec_pipes::pipe2(&mut fds, lflags) != 0 {
                    Sys::fail(d::err(errno()))
                } else {
                    Sys::ok2(fds[0] as u64, fds[1] as u64)
                }
            }
        }
        B_poll | B_poll_nocancel => do_poll(a),
        B_select | B_select_nocancel | B_pselect | B_pselect_nocancel => do_select(c, n, a),
        B_flock => do_flock(a[0] as c_int, a[1] as c_int),
        B_getdtablesize => Sys::ok(1000),
        // umask_extended(newmask, xsecurity): XNU sets the mask and does not look at xsecurity.
        B_umask | B_umask_extended => Sys::ok(u64::from(libc::umask(a[0] as libc::mode_t))),
        B_mkfifo | B_mkfifo_extended => {
            // mkfifo_extended(path, uid, gid, mode, xsecurity): as mkdir_extended.
            let refused = if n == B_mkfifo_extended { copy_in_filesec(a[4]) } else { 0 };
            if refused != 0 {
                *out = Sys::fail(refused);
                return true;
            }
            let mode = a[if n == B_mkfifo_extended { 3 } else { 1 }];
            let e = at(d::AT_FDCWD_, a[0], false, &mut hp, None);
            if e != 0 {
                Sys::fail(e)
            } else if crate::bsd::sandbox::host_path_denied(cbuf(&hp), true) {
                Sys::fail(d::EPERM_)
            } else if d::is_read_only_host_path(cbuf(&hp)) {
                Sys::fail(d::EROFS_)
            } else {
                let _places = VolumePlaces::for_path(cbuf(&hp));
                host(libc::mkfifo(hp.as_ptr().cast(), mode as libc::mode_t))
            }
        }
        B_pathconf | B_fpathconf if a[1] == 11 && d::g_macos_ssv.load(Relaxed) => {
            let mut st = zeroed::<libc::stat>();
            let fd = if n == B_fpathconf { a[0] as c_int } else { -1 };
            let result = if n == B_fpathconf {
                libc::fstat(fd, &mut st)
            } else {
                let e = at(d::AT_FDCWD_, a[0], true, &mut hp, None);
                if e != 0 {
                    *out = Sys::fail(e);
                    return true;
                }
                libc::stat(hp.as_ptr().cast(), &mut st)
            };
            if result != 0 {
                Sys::fail(d::err(errno()))
            } else {
                Sys::ok(u64::from(!casefold::folds_names(cbuf(&hp), fd, st.st_mode)))
            }
        }
        B_pathconf | B_fpathconf => {
            // _PC_LINK_MAX 1, NAME_MAX 4, PATH_MAX 5, PIPE_BUF 6, CASE_SENSITIVE 11, ...
            const K_VALS: [i64; 14] = [0, 32767, 255, 255, 255, 1024, 512, 1, 0, 0, 0, 1, 1, 64];
            let name = a[1] as i64;
            Sys::ok(if (0..14).contains(&name) { K_VALS[name as usize] as u64 } else { 0 })
        }
        B_getattrlist | B_getattrlistat | B_fgetattrlist => {
            if n == B_fgetattrlist {
                let fd = a[0] as c_int;
                let e = fd_guest_path(fd, &mut guest);
                if e != 0 {
                    Sys::fail(e)
                } else {
                    path::resolve(cbuf(&guest), true, &mut hp, None, None);
                    match AttrList::copy_in(a[1]) {
                        Some(list) => do_getattrlist(cbuf(&hp), cbuf(&guest), &list, a[2], a[3], a[4], fd, None),
                        None => Sys::fail(d::EFAULT_),
                    }
                }
            } else {
                let i = usize::from(n == B_getattrlistat);
                let fd = if i == 0 { d::AT_FDCWD_ } else { a[0] as c_int };
                let options = a[i + 4];
                let e = crate::bsd::metadata_path(fd as i64, a[i], options & 1 == 0, &mut hp, Some(&mut guest));
                if e != 0 {
                    Sys::fail(e)
                } else {
                    match AttrList::copy_in(a[i + 1]) {
                        Some(list) => do_getattrlist(cbuf(&hp), cbuf(&guest), &list, a[i + 2], a[i + 3], options, -1, None),
                        None => Sys::fail(d::EFAULT_),
                    }
                }
            }
        }
        B_setattrlist | B_setattrlistat | B_fsetattrlist => do_setattrlist_call(n, a, &mut hp),
        B_shm_open | B_shm_unlink => {
            // POSIX shared memory objects: files shared by every process through the host file system.
            let mut safe = [0u8; 256];
            sanitize_ipc_name(a[0], &mut safe);
            let hdir = path::shm_dir();
            libc::mkdir(hdir.as_ptr(), 0o777);
            libc::snprintf(hp.as_mut_ptr().cast(), hp.len(), c"%s/%s".as_ptr(), hdir.as_ptr(), safe.as_ptr());
            if n == B_shm_unlink {
                host(libc::unlink(hp.as_ptr().cast()))
            } else {
                host(libc::open(
                    hp.as_ptr().cast(),
                    d::open_flags_to_linux(a[1] as c_int) | libc::O_CLOEXEC,
                    a[2] as libc::c_uint,
                ))
            }
        }
        B_sem_open | B_sem_unlink => do_sem_open(n, a, path::shm_dir(), &mut hp),
        B_sem_close => host(libc::close(a[0] as c_int)),
        B_sem_wait | B_sem_wait_nocancel | B_sem_trywait | B_sem_post => do_sem_op(n, a),
        B_getattrlistbulk => do_getattrlistbulk(a),
        B_getxattr | B_fgetxattr => {
            // (path|fd, name, value, size, position, options)
            let mut nm = [0u8; 256];
            let e = xattr_name(CStr::from_ptr(a[1] as *const c_char), &mut nm);
            if e != 0 {
                Sys::fail(e)
            } else {
                let r = if n == B_fgetxattr {
                    libc::fgetxattr(a[0] as c_int, nm.as_ptr().cast(), a[2] as *mut c_void, a[3] as usize)
                } else {
                    let e = at(d::AT_FDCWD_, a[0], (a[5] & 1) == 0, &mut hp, None);
                    if e != 0 {
                        *out = Sys::fail(e);
                        return true;
                    }
                    if (a[5] & 1) != 0 {
                        libc::lgetxattr(hp.as_ptr().cast(), nm.as_ptr().cast(), a[2] as *mut c_void, a[3] as usize)
                    } else {
                        libc::getxattr(hp.as_ptr().cast(), nm.as_ptr().cast(), a[2] as *mut c_void, a[3] as usize)
                    }
                };
                let e = errno();
                if r < 0 && (e == libc::ENODATA || e == libc::ENOTSUP || e == libc::EOPNOTSUPP) {
                    Sys::fail(d::ENOATTR_)
                } else {
                    host(r as i64)
                }
            }
        }
        B_setxattr | B_fsetxattr | B_removexattr | B_fremovexattr => change_xattr(n, a, &mut hp),
        B_listxattr | B_flistxattr => Sys::ok(0),
        B_setsid => proc::setsid(),
        B_getsid => proc::getsid(a[0] as i32),
        B_setpgid => proc::setpgid(a[0] as i32, a[1] as i32),
        B_getpgid => proc::getpgid(a[0] as i32),
        B_getpgrp => proc::getpgid(0),
        B_setuid | B_seteuid | B_setgid | B_setegid | B_setreuid | B_setregid => do_setid(n, a),
        B_settid | B_settid_with_pid => {
            // pthread_setugid_np: the calling thread acts as another user until it goes back
            // (installd works as _installd this way). settid_with_pid takes the ids of a process.
            let mut uid = a[0] as u32;
            let mut gid = a[1] as u32;
            let mut missing = false;
            if n == B_settid_with_pid {
                let mut other = proc::Cred::default();
                if a[1] == 0 {
                    uid = proc::kAuthIdNone;
                    gid = proc::kAuthIdNone;
                } else if !proc::cred_of_pid(a[0] as i32, &mut other) {
                    missing = true;
                } else {
                    uid = other.euid;
                    gid = other.egid;
                }
            }
            if missing {
                Sys::fail(d::ESRCH_)
            } else {
                let e = proc::assume_identity(uid, gid);
                let cr = *proc::cred();
                ilog!(kTrap, "  thread cred uid %u gid %u: %d", cr.euid, cr.egid, e);
                if e != 0 {
                    Sys::fail(e)
                } else {
                    Sys::ok(0)
                }
            }
        }
        B_setgroups | B_initgroups => {
            // (ngroups, gidset[, gmuid]): root's, as XNU's; anyone else's is answered and kept out, as before.
            let count = a[0] as u32 as usize;
            let mut gids = [0u32; proc::kMaxGroups];
            if count > gids.len() {
                Sys::fail(d::EINVAL_)
            } else if count != 0 && !copy_in(gids.as_mut_ptr().cast(), a[1], count * 4) {
                Sys::fail(d::EFAULT_)
            } else {
                proc::set_groups(&gids[..count]);
                Sys::ok(0)
            }
        }
        B_setlogin => Sys::ok(0),
        B_getgroups => {
            // (gidsetsize, gidset): the groups membership counts; with a size of 0, only how many.
            let mut gids = [0u32; proc::kMaxGroups];
            let count = proc::cred_copy().group_list(&mut gids);
            let size = a[0] as u32 as usize;
            if size == 0 {
                Sys::ok(count as u64)
            } else if size < count {
                Sys::fail(d::EINVAL_)
            } else if !copy_out(a[1], gids.as_ptr().cast(), count * 4) {
                Sys::fail(d::EFAULT_)
            } else {
                Sys::ok(count as u64)
            }
        }
        B_getlogin => {
            if a[0] != 0 && a[1] >= 5 {
                core::ptr::copy_nonoverlapping(b"root\0".as_ptr(), a[0] as *mut u8, 5);
            }
            Sys::ok(0)
        }
        B_getpriority if a[0] == 6 /*PRIO_DARWIN_ROLE*/ => proc::get_darwin_role(a[1] as i32),
        B_getpriority => Sys::ok(0),
        B_setpriority if a[0] == 6 => proc::set_darwin_role(a[1] as i32, a[2] as i32),
        B_setpriority => {
            // (PRIO_DARWIN_THREAD, 0, PRIO_DARWIN_BG or 0): the calling thread's background state.
            if a[0] == 3 && a[1] == 0 && features::on(Feature::QosPolicy) {
                threads::change_own_state(qos::Change::Background(a[2] & 0x1000 != 0));
            }
            Sys::ok(0)
        }
        B_mount | B_unmount | B_fmount | B_funmount => {
            if n == B_unmount && a[0] != 0 {
                if let Some(res) = unmount_attached(CStr::from_ptr(a[0] as *const c_char), a[1]) {
                    *out = res;
                    return true;
                }
            }
            if n == B_mount || n == B_unmount {
                let p = if n == B_mount { a[1] } else { a[0] };
                ilog!(kMissing, "%s %s: pretended", bsd_name(n).as_ptr(), p as *const c_char);
            } else {
                ilog!(kMissing, "%s fd %lld: pretended", bsd_name(n).as_ptr(), a[usize::from(n == B_fmount)] as i64);
            }
            Sys::ok(0)
        }
        _ => return false,
    };
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn named_semaphores_validate_names_and_both_path_boundaries_before_io() {
        let page = crate::vm::test_guest_page();
        let mut path = [0u8; path::kMax];
        let dir = c"/fixture";
        let save = |addr, data: &[u8]| assert!(copy_out(addr, data.as_ptr().cast(), data.len()));
        save(page + 32, &[b'a'; 256]);
        for n in [B_sem_open, B_sem_unlink] {
            for (addr, err) in [(0, d::EFAULT_), (1, d::EFAULT_), (page, d::EINVAL_), (page + 32, d::ENAMETOOLONG_)] {
                // No access to the directory is possible for a rejected name.
                let result = unsafe { do_sem_open(n, &[addr, 0, 0, 0], dir, &mut path) };
                assert_eq!(result.err, err);
            }
        }
        save(page, &[b'x'; 255]);
        save(page + 255, &[0]);
        assert_eq!(sem_host_path(page, dir, &mut path), 0);
        assert_eq!(cbuf(&path).to_bytes().len(), b"/fixture/sem-".len() + 255);
        // Valid name straddling two pages, with its final NUL on the second.
        let addr = page + 4096 - 6;
        save(addr, b"/ab/cd\0");
        let len = b"/fixture/sem-_ab_cd\0".len();
        assert_eq!(sem_host_path(addr, dir, &mut path[..len]), 0);
        assert_eq!(cbuf(&path), c"/fixture/sem-_ab_cd");
        assert_eq!(sem_host_path(addr, dir, &mut path[..len - 1]), d::ENAMETOOLONG_);
        // SAFETY: the page is local to this test.
        assert_eq!(unsafe { libc::munmap(page as *mut c_void, crate::vm::kPage as usize) }, 0);
    }

    #[test]
    fn named_semaphore_creation_publishes_one_initialized_counter() {
        use std::os::fd::FromRawFd;
        use std::os::unix::fs::{FileExt, MetadataExt};

        let dir = std::env::temp_dir().join(format!("ik-sem-create-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let hdir = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()).unwrap();
        let page = crate::vm::test_guest_page();
        let create = |flags, value| {
            let args = [page, flags as u64, 0, value];
            // SAFETY: guest name on the shared read-only test page and per-invocation output.
            let r = unsafe { do_sem_open(B_sem_open, &args, &hdir, &mut [0; path::kMax]) };
            if r.err != 0 {
                return Err(r.err);
            }
            // SAFETY: successful sem_open transferred a new descriptor.
            let file = unsafe { std::fs::File::from_raw_fd(r.v0 as c_int) };
            let meta = file.metadata().unwrap();
            let mut counter = [0; 4];
            file.read_exact_at(&mut counter, 0).unwrap();
            Ok((meta.ino(), meta.len(), u32::from_ne_bytes(counter)))
        };
        let unlink = || {
            // SAFETY: the test retains the name and removes only its own published file.
            let r = unsafe { do_sem_open(B_sem_unlink, &[page], &hdir, &mut [0; path::kMax]) };
            assert_eq!(r.err, 0);
        };
        assert!(copy_out(page, c"/race".as_ptr().cast(), 6));
        const CALLERS: usize = 6;
        for exclusive in [true, false] {
            let flags = d::O_CREAT_ | if exclusive { d::O_EXCL_ } else { 0 };
            for _ in 0..8 {
                let start = std::sync::Barrier::new(CALLERS);
                let results = std::thread::scope(|scope| {
                    let workers: Vec<_> = (0..CALLERS)
                        .map(|_| {
                            scope.spawn(|| {
                                start.wait();
                                create(flags, 7)
                            })
                        })
                        .collect();
                    workers.into_iter().map(|w| w.join().unwrap()).collect::<Vec<_>>()
                });
                let existing = create(0, 99).unwrap();
                unlink();
                assert_eq!((existing.1, existing.2), (4096, 7));
                assert_eq!(results.iter().filter(|r| r.is_ok()).count(), if exclusive { 1 } else { CALLERS });
                for result in results {
                    assert!(result == Ok(existing) || (exclusive && result == Err(d::EEXIST_)), "{result:?}");
                }
            }
        }
        // The final file name fits NAME_MAX exactly. A staging suffix must not overflow it.
        let mut long = [b'q'; 252];
        long[251] = 0;
        assert!(copy_out(page, long.as_ptr().cast(), long.len()));
        assert_eq!(create(d::O_CREAT_, 17).unwrap().2, 17);
        unlink();
        // SAFETY: all workers have finished with this private test mapping.
        assert_eq!(unsafe { libc::munmap(page as *mut c_void, crate::vm::kPage as usize) }, 0);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn named_semaphore_each_post_grants_one_wait() {
        use std::os::fd::{AsRawFd, FromRawFd};
        // Separate mappings of the same counter, as when two tasks open the same name.
        let fd = unsafe { libc::memfd_create(c"sem-count".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        let writer = unsafe { std::fs::File::from_raw_fd(fd) };
        writer.set_len(4096).unwrap();
        let reader = writer.try_clone().unwrap();
        let post = || unsafe { do_sem_op(B_sem_post, &[writer.as_raw_fd() as u64]).err };
        let take = || unsafe { do_sem_op(B_sem_trywait, &[reader.as_raw_fd() as u64]).err };
        assert_eq!(take(), d::EAGAIN_);
        assert_eq!(post(), 0);
        assert_eq!(take(), 0);
        assert_eq!(take(), d::EAGAIN_);
        assert_eq!(post(), 0);
        assert_eq!(post(), 0);
        assert_eq!(take(), 0);
        assert_eq!(take(), 0);
        assert_eq!(take(), d::EAGAIN_);
    }

    #[test]
    fn statfs64_layout_and_conversion() {
        assert_eq!(size_of::<Statfs64>(), 2168);
        assert_eq!(offset_of!(Statfs64, fsid), 48);
        assert_eq!(offset_of!(Statfs64, kind), 60);
        assert_eq!(offset_of!(Statfs64, fstypename), 72);
        assert_eq!(offset_of!(Statfs64, mntonname), 88);
        assert_eq!(offset_of!(Statfs64, mntfromname), 1112);
        let mut host: libc::statfs = unsafe { zeroed() };
        host.f_bsize = 8192;
        host.f_blocks = 25;
        host.f_bfree = 9;
        host.f_bavail = 7;
        host.f_files = 50;
        host.f_ffree = 20;
        let out = statfs64(DEV, &host);
        assert_eq!((out.blocks, out.bfree, out.bavail), (50, 18, 14));
        assert_eq!((out.files, out.ffree), (50, 20));
        assert_eq!(out.fsid, [DEV.fsid, 0x13]);
        assert_eq!(cbuf(&out.fstypename), c"devfs");
        assert_eq!(cbuf(&out.mntonname), c"/dev");
        assert_eq!(out.reserved, [0; 8]);
    }

    #[test]
    fn mount_selection_and_inode_cache() {
        assert_eq!(mount_of(b"/").fsid, ROOT.fsid);
        assert_eq!(mount_of(b"/dev").fsid, DEV.fsid);
        assert_eq!(mount_of(b"/dev/null").fsid, DEV.fsid);
        assert_eq!(mount_of(b"/device").fsid, ROOT.fsid);
        assert_eq!(mount_of(b"/private/var/mobile").fsid, DATA.fsid);
        assert_eq!(mount_in(b"/private/var/MobileSoftwareUpdate/MobileAsset", &PHONE_MOUNTS).fsid, UPDATE.fsid);
        assert_eq!(mount_in(b"/private/var/MobileSoftwareUpdate2", &PHONE_MOUNTS).fsid, DATA.fsid);
        assert_eq!(mount_in(b"/private/xarts", &PHONE_MOUNTS).fsid, XARTS.fsid);
        assert_eq!(mount_in(b"/private/var/hardware/model", &PHONE_MOUNTS).fsid, HARDWARE.fsid);
        assert_eq!(mount_in(b"/private/var/hardware2", &PHONE_MOUNTS).fsid, DATA.fsid);
        assert_eq!(mount_in(b"/private/var/hardware", &MOUNTS).fsid, DATA.fsid);
        assert_eq!(mount_in(b"/private/var/MobileSoftwareUpdate", &MOUNTS).fsid, DATA.fsid);
        assert_eq!(mount_point(DEV.fsid), Some(c"/dev"));
        assert_eq!(mount_point(0x7777777), None);

        record_inode_path(DATA.fsid, 2, c"/private/var");
        let mut buf = [0u8; 64];
        assert!(!lookup_inode_path(DATA.fsid, 2, &mut buf));
        record_inode_path(DATA.fsid, 4242, c"/private/var/mobile/test");
        assert!(lookup_inode_path(DATA.fsid, 4242, &mut buf));
        assert_eq!(cbuf(&buf), c"/private/var/mobile/test");
        let mut tiny = [0u8; 4];
        assert!(!lookup_inode_path(DATA.fsid, 4242, &mut tiny));
    }

    #[test]
    fn attr_helpers_and_timespec_normalization() {
        assert_eq!(vnode_type(libc::S_IFREG), 1);
        assert_eq!(vnode_type(libc::S_IFDIR), 2);
        assert_eq!(vnode_type(libc::S_IFLNK), 5);
        assert_eq!(vnode_type(0), 0);

        let ts = normalize_timespec(10, 2_500_000_000);
        assert_eq!((ts.tv_sec, ts.tv_nsec), (12, 500_000_000));
        let ts_neg = normalize_timespec(10, -1);
        assert_eq!((ts_neg.tv_sec, ts_neg.tv_nsec), (9, 999_999_999));
        let ts_hi = normalize_timespec(i64::MAX, 2_000_000_000);
        assert_eq!((ts_hi.tv_sec as i64, ts_hi.tv_nsec as i64), (i64::MAX, 999_999_999));
        let ts_lo = normalize_timespec(i64::MIN, -1);
        assert_eq!((ts_lo.tv_sec as i64, ts_lo.tv_nsec as i64), (i64::MIN, 0));

        let mut st: libc::stat = unsafe { zeroed() };
        st.st_uid = 501;
        st.st_gid = 20;
        st.st_mode = 0o640;
        let root_cr = proc::Cred { euid: 0, egid: 0, ..Default::default() };
        let owner_cr = proc::Cred { euid: 501, egid: 99, ..Default::default() };
        let grp_cr = proc::Cred { euid: 502, egid: 20, ..Default::default() };
        assert!(guest_may_write(&st, &root_cr));
        assert!(guest_may_write(&st, &owner_cr));
        assert!(!guest_may_write(&st, &grp_cr));

        let mut xname = [0u8; 16];
        assert_eq!(xattr_name(c"foo", &mut xname), 0);
        assert_eq!(cbuf(&xname), c"user.foo");
        let mut small = [0u8; 6];
        assert_eq!(xattr_name(c"toolong", &mut small), d::ENAMETOOLONG_);

        let mut ipc = [0u8; 256];
        unsafe { sanitize_ipc_name(c"/foo/bar".as_ptr() as u64, &mut ipc) };
        assert_eq!(cbuf(&ipc), c"_foo_bar");
    }

    #[test]
    fn getattrlist_and_clone_tree_roundtrip() {
        let base = std::env::temp_dir().join(format!("ikernel-bsdfs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let src_dir = base.join("src");
        let dst_dir = base.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        let file = src_dir.join("hello.txt");
        std::fs::write(&file, b"hello-bsdfs").unwrap();
        std::os::unix::fs::symlink("hello.txt", src_dir.join("link")).unwrap();

        let file_c = std::ffi::CString::new(file.to_str().unwrap()).unwrap();
        let alist = AttrList {
            bitmap_count: 5,
            reserved: 0,
            common: 0x80000000 | 0x1 | 0x8 | 0x20000000 | 0x40000000,
            volume: 0,
            directory: 0,
            file: 0x2,
            fork: 0,
        };
        let mut buf = [0u8; 256];
        let r = unsafe {
            do_getattrlist(
                &file_c,
                c"/private/var/hello.txt",
                &alist,
                buf.as_mut_ptr() as u64,
                buf.len() as u64,
                0,
                -1,
                None,
            )
        };
        assert_eq!(r.err, 0);
        let total = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
        assert!(total > 24 && total <= buf.len());
        let ret_cmn = u32::from_ne_bytes(buf[4..8].try_into().unwrap());
        // ATTR_CMN_ERROR is omitted from returned set when FSOPT_PACK_INVAL_ATTRS is unset.
        assert_eq!(ret_cmn, 0x80000000 | 0x1 | 0x8 | 0x40000000);
        let ret_file = u32::from_ne_bytes(buf[16..20].try_into().unwrap());
        assert_eq!(ret_file, 0x2);
        // After 4-byte length + 20-byte returned attrset:
        // ATTR_CMN_NAME ref at 24..32, OBJTYPE at 32..36, DATA_PROTECT_FLAGS at 36..40, FILE_DATALENGTH at 40..48.
        let name_off = i32::from_ne_bytes(buf[24..28].try_into().unwrap());
        let name_len = u32::from_ne_bytes(buf[28..32].try_into().unwrap()) as usize;
        assert_eq!(&buf[(24 + name_off as usize)..(24 + name_off as usize + name_len)], b"hello.txt\0");
        assert_eq!(u32::from_ne_bytes(buf[32..36].try_into().unwrap()), 1); // VREG
        assert_eq!(u32::from_ne_bytes(buf[36..40].try_into().unwrap()), 4); // class D
        assert_eq!(u64::from_ne_bytes(buf[40..48].try_into().unwrap()), 11);

        let src_c = std::ffi::CString::new(src_dir.to_str().unwrap()).unwrap();
        let dst_c = std::ffi::CString::new(dst_dir.to_str().unwrap()).unwrap();
        let err = unsafe { clone_tree(&src_c, &dst_c, false, 0) };
        assert_eq!(err, 0);
        assert_eq!(std::fs::read(dst_dir.join("hello.txt")).unwrap(), b"hello-bsdfs");
        assert_eq!(std::fs::read_link(dst_dir.join("link")).unwrap(), std::path::Path::new("hello.txt"));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pselect_switches_mask_only_for_the_wait() {
        use std::io::Write;
        use std::os::fd::AsRawFd;
        use std::os::unix::net::UnixStream;
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        const GUEST_USR1: u32 = 1 << 29;
        static CAUGHT: AtomicBool = AtomicBool::new(false);
        extern "C" fn caught(_: c_int) {
            CAUGHT.store(true, Relaxed);
        }
        let mut mask_addr = 0;
        let page = crate::vm::kPage;
        assert_eq!(crate::vm::map_anon(&mut mask_addr, page, 0, 1, 3), 0);
        // SAFETY: one isolated process with its own signal action and mapped guest word.
        // The descriptor set and thread block live throughout each syscall.
        unsafe {
            let mut th: crate::signals::ThreadHost = zeroed();
            th.guest_sigmask = GUEST_USR1;
            let mut ctx = Ctx { uc: null_mut(), th: &raw mut th };
            let mut out = Sys::default();
            let zero = [0u64; 2];
            let limit = [1u64, 0];
            let mut args = [0, 0, 0, 0, zero.as_ptr() as u64, 1];
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::fail(d::EFAULT_));
            args[5] = mask_addr;
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::ok(0));
            let (reader, mut writer) = UnixStream::pair().unwrap();
            writer.write_all(&[1]).unwrap();
            let fd = reader.as_raw_fd() as usize;
            let mut set = vec![0u32; fd / 32 + 1];
            set[fd / 32] = 1 << (fd % 32);
            let ready = [fd as u64 + 1, set.as_mut_ptr() as u64, 0, 0, limit.as_ptr() as u64, mask_addr];
            assert!(fs_call(&mut ctx, B_pselect_nocancel, &ready, &mut out));
            assert_eq!(out, Sys::ok(1));
            assert_eq!(set[fd / 32], 1 << (fd % 32));
            th.pending_sigs = GUEST_USR1;
            (mask_addr as *mut u32).write(GUEST_USR1);
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::ok(0));
            assert_eq!(th.has_sigsuspend_restore, 0);
            (mask_addr as *mut u32).write(0);
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::fail(d::EINTR_));
            assert_eq!(th.has_sigsuspend_restore, 1);
            assert_eq!(th.sigsuspend_restore_mask, GUEST_USR1);
            assert_eq!(th.sigsuspend_temp_mask, 0);
            th.pending_sigs = 0;
            th.has_sigsuspend_restore = 0;
            let mut blocked: libc::sigset_t = zeroed();
            let mut prior: libc::sigset_t = zeroed();
            libc::sigemptyset(&mut blocked);
            libc::sigaddset(&mut blocked, libc::SIGUSR1);
            assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut prior), 0);
            let prev = libc::signal(libc::SIGUSR1, caught as *const () as libc::sighandler_t);
            assert_ne!(prev, libc::SIG_ERR);
            assert_eq!(libc::pthread_kill(libc::pthread_self(), libc::SIGUSR1), 0);
            args[5] = 0;
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::ok(0));
            assert!(!CAUGHT.load(Relaxed));
            args[4] = limit.as_ptr() as u64;
            args[5] = mask_addr;
            assert!(fs_call(&mut ctx, B_pselect, &args, &mut out));
            assert_eq!(out, Sys::fail(d::EINTR_));
            assert!(CAUGHT.load(Relaxed));
            assert_eq!(th.has_sigsuspend_restore, 1);
            assert_eq!(th.guest_sigmask, GUEST_USR1);
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, null(), &mut blocked), 0);
            assert_eq!(libc::sigismember(&blocked, libc::SIGUSR1), 1);
            libc::signal(libc::SIGUSR1, prev);
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, &prior, null_mut()), 0);
        }
        assert_eq!(crate::vm::deallocate(mask_addr, page), 0);
    }

    #[test]
    fn pipe_poll_select_and_misc_calls() {
        let mut ctx = Ctx { uc: null_mut(), th: null_mut() };
        let mut out = Sys::default();

        // pipe2 rejects unknown flags, accepts O_NONBLOCK_ | O_CLOEXEC_.
        assert!(fs_call(&mut ctx, B_pipe2, &[0, 0xdeadbeef], &mut out));
        assert_eq!(out.err, d::EINVAL_);
        assert!(fs_call(&mut ctx, B_pipe2, &[0, (d::O_NONBLOCK_ | d::O_CLOEXEC_) as u64], &mut out));
        assert_eq!(out.err, 0);
        let (rfd, wfd) = (out.v0 as c_int, out.v1 as c_int);

        assert_eq!(unsafe { libc::write(wfd, b"x".as_ptr().cast(), 1) }, 1);
        let mut pfd = libc::pollfd { fd: rfd, events: libc::POLLIN | 0x40, revents: 0 };
        assert!(fs_call(&mut ctx, B_poll, &[(&mut pfd as *mut libc::pollfd) as u64, 1, 10], &mut out));
        assert_eq!(out.err, 0);
        assert_eq!(out.v0, 1);
        assert_eq!(pfd.revents & (libc::POLLIN | 0x40), libc::POLLIN | 0x40);

        let mut rfds = [0u8; 128];
        rfds[(rfd / 8) as usize] |= 1u8 << (rfd % 8);
        let tv: [u32; 4] = [0, 0, 0, 0];
        assert!(fs_call(
            &mut ctx,
            B_select,
            &[(rfd + 1) as u64, rfds.as_mut_ptr() as u64, 0, 0, tv.as_ptr() as u64],
            &mut out,
        ));
        assert_eq!(out.err, 0);
        assert_eq!(out.v0, 1);
        assert_ne!(rfds[(rfd / 8) as usize] & (1u8 << (rfd % 8)), 0);

        // iDroid #3303: a timeout out of range is refused, a very long one is not, and the sets are left alone.
        for (sec, usec, ready) in
            [(-1i64, 0i64, None), (0, -1, None), (0, 1_000_000, None), (i64::MAX, 999_999, Some(1))]
        {
            let tv = [sec, usec];
            rfds[(rfd / 8) as usize] |= 1u8 << (rfd % 8);
            let args = [(rfd + 1) as u64, rfds.as_mut_ptr() as u64, 0, 0, tv.as_ptr() as u64];
            assert!(fs_call(&mut ctx, B_select, &args, &mut out));
            assert_eq!(out, ready.map_or(Sys::fail(d::EINVAL_), Sys::ok), "{sec} s {usec} us");
            assert_ne!(rfds[(rfd / 8) as usize] & (1u8 << (rfd % 8)), 0);
        }
        // More descriptors than the stack holds: each answer is in its own place.
        let mut many = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 100];
        many[0].fd = rfd;
        many[64].fd = rfd;
        many[99].fd = rfd;
        assert!(fs_call(&mut ctx, B_poll, &[many.as_mut_ptr() as u64, 100, 0], &mut out));
        assert_eq!(out, Sys::ok(3));
        let ready: Vec<usize> = (0..100).filter(|&i| many[i].revents != 0).collect();
        assert_eq!(ready, [0, 64, 99]);

        // XNU syncs no pipe (iDroid #3515).
        assert!(fs_call(&mut ctx, B_fsync, &[rfd as u64], &mut out));
        assert_eq!(out.err, d::EINVAL_);
        unsafe {
            libc::close(rfd);
            libc::close(wfd);
        }
        // Other host tests may acquire the pipe's fd numbers as soon as we close them.
        assert!(fs_call(&mut ctx, B_fsync, &[(-1_i64) as u64], &mut out));
        assert_eq!(out.err, d::EBADF_);

        assert!(fs_call(&mut ctx, B_getdtablesize, &[0], &mut out));
        assert_eq!((out.err, out.v0), (0, 1000));
        assert!(fs_call(&mut ctx, B_pathconf, &[0, 5], &mut out));
        assert_eq!((out.err, out.v0), (0, 1024));
        assert!(fs_call(&mut ctx, B_pathconf, &[0, 99], &mut out));
        assert_eq!((out.err, out.v0), (0, 0));

        let mut login = [0u8; 16];
        assert!(fs_call(&mut ctx, B_getlogin, &[login.as_mut_ptr() as u64, login.len() as u64], &mut out));
        assert_eq!(out.err, 0);
        assert_eq!(cbuf(&login), c"root");
    }

    #[test]
    fn macos_mounts_firmlinks_and_volume_capabilities() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        let prev = d::g_macos_ssv.swap(true, Relaxed);
        let base = std::env::temp_dir().join(format!("ikernel-macos-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let user_dir = base.join("Users/darwin");
        let preboot_dir = base.join("System/Volumes/Preboot");
        let hw_dir = base.join("System/Volumes/Hardware");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::create_dir_all(&preboot_dir).unwrap();
        std::fs::create_dir_all(&hw_dir).unwrap();
        let doc = user_dir.join("notes.txt");
        std::fs::write(&doc, b"macos-firmlink").unwrap();

        let root_c = std::ffi::CString::new(base.to_str().unwrap()).unwrap();
        path::set_root(&root_c);

        // Verify MAC_MOUNTS cryptex device and Hardware volume in active_mounts_vec.
        assert_eq!(MAC_MOUNTS[4].on, c"/System/Cryptexes/OS");
        assert_eq!(MAC_MOUNTS[4].from, c"/dev/disk0s1s3");
        let mounts = active_mounts_vec();
        assert!(mounts.iter().any(|m| m.on_cstr() == c"/System/Volumes/Hardware"
            && m.from_cstr() == c"/dev/disk0s2s3"
            && m.fsid == 0x1000005));

        // Firmlinked path: CMNEXT_NOFIRMLINKPATH prepends /System/Volumes/Data, DEVID is ROOT while REALDEVID is DATA.
        let doc_c = std::ffi::CString::new(doc.to_str().unwrap()).unwrap();
        let alist = AttrList {
            bitmap_count: 5,
            reserved: 0,
            common: 0x2,     // ATTR_CMN_DEVID
            volume: 0x20000, // ATTR_VOL_CAPABILITIES
            directory: 0,
            file: 0,
            fork: CMNEXT_RELPATH | CMNEXT_NOFIRMLINKPATH | CMNEXT_REALDEVID,
        };
        let mut buf = [0u8; 512];
        let r = unsafe {
            do_getattrlist(
                &doc_c,
                c"/Users/darwin/notes.txt",
                &alist,
                buf.as_mut_ptr() as u64,
                buf.len() as u64,
                revision::EXTENDED,
                -1,
                None,
            )
        };
        assert_eq!(r.err, 0);
        // Layout: 4 (len) + 4 (DEVID) + 32 (VOL_CAPABILITIES) + 8 (RELPATH) + 8 (NOFIRMLINKPATH) + 4 (REALDEVID)
        let devid = i32::from_ne_bytes(buf[4..8].try_into().unwrap());
        let fmt_caps = u32::from_ne_bytes(buf[8..12].try_into().unwrap());
        let rel_off = i32::from_ne_bytes(buf[40..44].try_into().unwrap());
        let rel_len = u32::from_ne_bytes(buf[44..48].try_into().unwrap()) as usize;
        let nfl_off = i32::from_ne_bytes(buf[48..52].try_into().unwrap());
        let nfl_len = u32::from_ne_bytes(buf[52..56].try_into().unwrap()) as usize;
        let real_devid = i32::from_ne_bytes(buf[56..60].try_into().unwrap());

        assert_eq!(devid, ROOT.fsid);
        assert_eq!(real_devid, DATA.fsid);
        assert_eq!(fmt_caps & 0x4000, 0, "firmlinked Data omits VOL_CAP_FMT_PATH_FROM_ID on macOS");
        assert_ne!(fmt_caps & 0x0400_0000, 0, "macOS sets VOL_CAP_FMT_CLONE_MAPPING");
        assert_eq!(&buf[(40 + rel_off as usize)..(40 + rel_off as usize + rel_len)], b"/Users/darwin/notes.txt\0");
        assert_eq!(
            &buf[(48 + nfl_off as usize)..(48 + nfl_off as usize + nfl_len)],
            b"/System/Volumes/Data/Users/darwin/notes.txt\0"
        );

        // Preboot enables VOL_CAP_FMT_PATH_FROM_ID on macOS.
        let preboot_c = std::ffi::CString::new(preboot_dir.to_str().unwrap()).unwrap();
        let pb_list =
            AttrList { bitmap_count: 5, reserved: 0, common: 0, volume: 0x20000, directory: 0, file: 0, fork: 0 };
        let mut pb_buf = [0u8; 128];
        let r = unsafe {
            do_getattrlist(
                &preboot_c,
                c"/System/Volumes/Preboot",
                &pb_list,
                pb_buf.as_mut_ptr() as u64,
                pb_buf.len() as u64,
                0,
                -1,
                None,
            )
        };
        assert_eq!(r.err, 0);
        let pb_fmt = u32::from_ne_bytes(pb_buf[4..8].try_into().unwrap());
        assert_ne!(pb_fmt & 0x4000, 0, "Preboot must advertise VOL_CAP_FMT_PATH_FROM_ID");

        // Firmlink inode lookup and identity_matches alias DATA.fsid <-> ROOT.fsid.
        assert!(identity_matches(ROOT.fsid, &doc_c));
        assert!(identity_matches(DATA.fsid, &doc_c));
        record_inode_path(ROOT.fsid, 98765, c"/Users/darwin/notes.txt");
        let mut looked = [0u8; 128];
        assert!(lookup_inode_path(DATA.fsid, 98765, &mut looked));
        assert_eq!(cbuf(&looked), c"/Users/darwin/notes.txt");

        d::g_macos_ssv.store(prev, Relaxed);
        let _ = std::fs::remove_dir_all(&base);
    }
}

fn host(result: impl Into<i64>) -> Sys {
    let result = result.into();
    if result < 0 {
        Sys::fail(d::err(errno()))
    } else {
        Sys::ok(result as u64)
    }
}

#[repr(C)]
struct AttrList {
    bitmap_count: u16,
    reserved: u16,
    common: u32,
    volume: u32,
    directory: u32,
    file: u32,
    fork: u32,
}

impl AttrList {
    fn copy_in(addr: u64) -> Option<Self> {
        // SAFETY: plain integers, for which zero is valid.
        let mut list = unsafe { zeroed::<Self>() };
        copy_in((&raw mut list).cast(), addr, size_of::<Self>()).then_some(list)
    }
}

#[repr(C)]
struct AttrReference {
    offset: i32,
    length: u32,
}

struct AttrOut {
    buf: *mut u8,
    cap: u32,
    fixed: u32,
    var: u32,
    overflow: bool,
}

impl AttrOut {
    unsafe fn put(&mut self, bytes: &[u8]) {
        let n = bytes.len() as u32;
        if self.fixed + n <= self.cap {
            core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.buf.add(self.fixed as usize), bytes.len());
        } else {
            self.overflow = true;
        }
        self.fixed += align4(n);
    }

    unsafe fn put32(&mut self, v: u32) {
        self.put(&v.to_ne_bytes());
    }
    unsafe fn put64(&mut self, v: u64) {
        self.put(&v.to_ne_bytes());
    }
    unsafe fn words(&mut self, v: &[u32]) {
        self.put(core::slice::from_raw_parts(v.as_ptr().cast(), core::mem::size_of_val(v)));
    }
    unsafe fn time(&mut self, sec: i64, nsec: i64) {
        let pair = [sec, nsec];
        self.put(core::slice::from_raw_parts(pair.as_ptr().cast(), 16));
    }

    unsafe fn reference(&mut self, bytes: &[u8]) {
        let n = bytes.len() as u32;
        let reference = AttrReference { offset: self.var.wrapping_sub(self.fixed) as i32, length: n };
        self.words(&[reference.offset as u32, reference.length]);
        if self.var + n <= self.cap {
            if n != 0 {
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), self.buf.add(self.var as usize), bytes.len());
            }
        } else {
            self.overflow = true;
        }
        self.var += align4(n);
    }
}

const fn align4(n: u32) -> u32 {
    (n + 3) & !3
}

fn cmn_size(bit: u32) -> u32 {
    const SIZES: [u8; 32] =
        [8, 4, 8, 4, 4, 8, 8, 8, 4, 16, 16, 16, 16, 16, 32, 4, 4, 4, 4, 4, 4, 4, 8, 16, 16, 8, 8, 8, 16, 4, 4, 20];
    u32::from(SIZES[bit as usize])
}

fn attr_bits(mask: u32) -> impl Iterator<Item = u32> {
    (0..32).filter(move |&bit| mask & (1 << bit) != 0)
}

pub fn vnode_type(mode: libc::mode_t) -> u32 {
    match mode & libc::S_IFMT {
        libc::S_IFREG => 1,
        libc::S_IFDIR => 2,
        libc::S_IFBLK => 3,
        libc::S_IFCHR => 4,
        libc::S_IFLNK => 5,
        libc::S_IFSOCK => 6,
        libc::S_IFIFO => 7,
        _ => 0,
    }
}

unsafe fn parent_inode(guest: &CStr, mount_on: &CStr, devid: i32) -> u64 {
    if let Some(slash) = guest.to_bytes().iter().rposition(|&b| b == b'/') {
        if slash > 0 && slash < path::kMax && &guest.to_bytes()[..slash] != mount_on.to_bytes() {
            let mut parent = [0; path::kMax];
            let mut host = [0; path::kMax];
            copy_cstr(&mut parent, &guest.to_bytes()[..slash]);
            let parent = cbuf(&parent);
            let mut st = zeroed::<libc::stat>();
            if path::resolve(parent, true, &mut host, None, None) == 0 && libc::stat(host.as_ptr().cast(), &mut st) == 0
            {
                record_inode_path(devid, st.st_ino as u64, parent);
                return st.st_ino as u64;
            }
        }
    }
    2
}

unsafe fn dir_entry_count(host: &CStr) -> u32 {
    let dir = libc::opendir(host.as_ptr());
    if dir.is_null() {
        return 0;
    }
    let mut count = 0u32;
    loop {
        let entry = libc::readdir(dir);
        if entry.is_null() {
            break;
        }
        if !matches!(CStr::from_ptr((*entry).d_name.as_ptr()).to_bytes(), b"." | b"..") {
            count = count.wrapping_add(1);
        }
    }
    libc::closedir(dir);
    count
}

// Darwin bsd/sys/attr.h: ATTR_CMNEXT_*, which share the fork bitmap.
const CMNEXT_RELPATH: u32 = 0x4;
const CMNEXT_LINKID: u32 = 0x10;
const CMNEXT_NOFIRMLINKPATH: u32 = 0x20;
const CMNEXT_REALDEVID: u32 = 0x40;
const CMNEXT_REALFSID: u32 = 0x80;
const CMNEXT_KNOWN: u32 = CMNEXT_RELPATH | CMNEXT_LINKID | CMNEXT_NOFIRMLINKPATH | CMNEXT_REALDEVID | CMNEXT_REALFSID;
const CMNEXT_VALID: u32 = 0x1ffc;
const FORK_VALID: u32 = 0x3;

unsafe fn do_getattrlist(
    host_path: &CStr,
    guest: &CStr,
    list: &AttrList,
    buf: u64,
    size: u64,
    options: u64,
    fd: c_int,
    sealed_parent: Option<(i32, u64)>,
) -> Sys {
    let AttrList { common, volume: vol, directory: dir, file, fork, .. } = *list;
    // FSOPT_ATTR_CMN_EXTENDED makes the fork bitmap the ATTR_CMNEXT_* one; XNU refuses the bits of the other.
    let extended = options & revision::EXTENDED != 0;
    if fork & (if extended { FORK_VALID } else { CMNEXT_VALID }) != 0 {
        return Sys::fail(d::EINVAL_);
    }
    let ext = if extended { fork & CMNEXT_KNOWN } else { 0 };
    ilog!(
        kTrap,
        "  getattrlist %s common %#x vol %#x dir %#x file %#x fork %#x opts %#llx size %llu",
        guest.as_ptr(),
        common,
        vol,
        dir,
        file,
        fork,
        options,
        size
    );
    let follow = options & 1 == 0;
    let mut st = zeroed::<libc::stat>();
    let result = if fd >= 0 {
        libc::fstat(fd, &mut st)
    } else if follow {
        libc::stat(host_path.as_ptr(), &mut st)
    } else {
        libc::lstat(host_path.as_ptr(), &mut st)
    };
    if result != 0 {
        return Sys::fail(d::err(errno()));
    }
    d::apply_guest_mode(&mut st, Some(host_path), fd, follow, common & 0x18000 != 0, common & 0x20000 != 0);

    const CMN_KNOWN: u32 = 0x7fffffff;
    const VOL_KNOWN: u32 = 0xf0ffffff;
    const DIR_KNOWN: u32 = 0x3f;
    const FILE_KNOWN: u32 = 0x37ff & !0x800;
    let returned = common & 0x80000000 != 0;
    let unknown_ext = if extended { fork & !CMNEXT_KNOWN } else { 0 };
    if !returned && (common & !CMN_KNOWN | vol & !VOL_KNOWN | dir & !DIR_KNOWN | file & !FILE_KNOWN | unknown_ext) != 0
    {
        ilog!(
            kMissing,
            "getattrlist %s: unsupported attrs common %#x vol %#x dir %#x file %#x fork %#x",
            guest.as_ptr(),
            common & !CMN_KNOWN,
            vol & !VOL_KNOWN,
            dir & !DIR_KNOWN,
            file & !FILE_KNOWN,
            unknown_ext
        );
        return Sys::fail(d::EINVAL_);
    }
    let is_dir = st.st_mode & libc::S_IFMT == libc::S_IFDIR;
    let rc = common & CMN_KNOWN;
    let rv = vol & VOL_KNOWN;
    let rd = if is_dir { dir & DIR_KNOWN } else { 0 };
    let rf = if is_dir { 0 } else { file & FILE_KNOWN };
    const VOL: [u32; 31] =
        [4, 4, 8, 8, 8, 8, 8, 4, 4, 4, 4, 4, 8, 8, 4, 8, 8, 32, 16, 4, 8, 4, 4, 8, 0, 0, 0, 0, 8, 8, 40];
    const DIR: [u32; 6] = [4, 4, 4, 8, 4, 8];
    const FILE: [u32; 14] = [4, 8, 8, 4, 4, 4, 4, 4, 8, 8, 8, 0, 8, 8];
    let fixed = 4
        + if returned { 20 } else { 0 }
        + attr_bits(rc).map(|b| align4(cmn_size(b))).sum::<u32>()
        + attr_bits(rv & 0x7fffffff).map(|b| VOL[b as usize]).sum::<u32>()
        + attr_bits(rd).map(|b| DIR[b as usize]).sum::<u32>()
        + attr_bits(rf).map(|b| FILE[b as usize]).sum::<u32>()
        + attr_bits(ext).map(|b| if 1 << b == CMNEXT_REALDEVID { 4 } else { 8 }).sum::<u32>();
    let mut o = AttrOut { buf: buf as *mut u8, cap: size as u32, fixed: 4, var: fixed, overflow: false };
    let error_packed = rc & 0x20000000 != 0 && (!returned || options & 8 != 0);
    if returned {
        let cmn = if error_packed { rc } else { rc & !0x20000000 };
        o.words(&[cmn | 0x80000000, rv, rd, rf, ext]);
    }
    if error_packed {
        o.put32(0);
    }
    let bytes = guest.to_bytes_with_nul();
    let name = match guest.to_bytes().iter().rposition(|&b| b == b'/') {
        Some(i) if i + 2 < bytes.len() => &bytes[i + 1..],
        _ => bytes,
    };
    let mut mnt = mount_of_full(guest.to_bytes());
    let firmlink = firmlink_mount(guest.to_bytes());
    let devid = if firmlink.is_some() { ROOT.fsid } else { mnt.fsid };
    let sealed = mnt.on_cstr() == c"/" && d::is_macos_sealed_guest_path(guest);
    if sealed {
        mnt.flags |= 0x1 | 0x40000000;
    }
    let vol_root = guest == mnt.on_cstr() || (guest == c"" && mnt.on_cstr() == c"/");
    let revision_attrs = rc & (revision::GEN_COUNT | revision::DOCUMENT_ID);
    let macos = d::g_macos_ssv.load(Relaxed);
    let (generation, document) =
        if revision_attrs != 0 && mnt.fsid == DATA.fsid && (macos || options & revision::EXTENDED != 0) {
            match revision::attributes(host_path, fd, &st, revision_attrs) {
                Ok(values) => values,
                Err(err) => return Sys::fail(err),
            }
        } else {
            (0, 0)
        };
    let ino = if vol_root { 2 } else { st.st_ino as u64 };
    if !vol_root {
        record_inode_path(devid, ino, guest);
    }
    let parent = if vol_root {
        1
    } else if rc & (0x80 | 0x4000000) != 0 {
        sealed_parent
            .filter(|&(fsid, _)| fsid == devid)
            .map_or_else(|| parent_inode(guest, mnt.on_cstr(), devid), |(_, ino)| ino)
    } else {
        2
    };
    for bit in attr_bits(rc) {
        match 1 << bit {
            0x1 => o.reference(name),
            0x2 => o.put32(devid as u32),
            0x4 => o.words(&[devid as u32, 0x1a]),
            0x8 => o.put32(vnode_type(st.st_mode)),
            0x10 => o.put32(29),
            0x20 | 0x40 | 0x2000000 => o.put64(ino),
            0x80 | 0x4000000 => o.put64(parent),
            0x100 => o.put32(0),
            revision::GEN_COUNT => o.put32(generation),
            revision::DOCUMENT_ID => o.put32(document),
            0x200 | 0x800 | 0x10000000 => o.time(st.st_ctime as i64, st.st_ctime_nsec as i64),
            0x400 => o.time(st.st_mtime as i64, st.st_mtime_nsec as i64),
            0x1000 => o.time(st.st_atime as i64, st.st_atime_nsec as i64),
            0x2000 => o.time(0, 0),
            0x4000 => o.put(&[0; 32]),
            0x8000 => o.put32(st.st_uid),
            0x10000 => o.put32(st.st_gid),
            0x20000 => o.put32(st.st_mode as u32 & 0o177777),
            0x40000 => o.put32(d::get_guest_flags((fd < 0).then_some(host_path), fd, follow)),
            0x200000 => o.put32(7),
            0x400000 => o.reference(&[]),
            0x800000 | 0x1000000 => o.put(&[0; 16]),
            0x8000000 => o.reference(bytes),
            0x20000000 => (), // Already placed after the returned set.
            0x40000000 => o.put32(4),
            _ => unreachable!(),
        }
    }
    if rv != 0 {
        let mut hs = zeroed::<libc::statfs>();
        libc::statfs(host_path.as_ptr(), &mut hs);
        let (total, free, avail) = if mnt.attached && mnt.vol_size != 0 {
            (mnt.vol_size, mnt.vol_free, mnt.vol_free)
        } else {
            storage::space(mnt.static_mount, &hs)
        };
        const ORDER: [u32; 27] =
            [0, 1, 2, 3, 4, 23, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 28, 29, 30, 20, 22, 21];
        for bit in ORDER {
            if rv & (1 << bit) == 0 {
                continue;
            }
            match 1 << bit {
                0x1 => o.put32(0x1a),
                0x2 => o.put32(0x4244),
                0x4 => o.put64(total),
                0x8 => o.put64(free),
                0x10 => o.put64(avail),
                0x20 | 0x40 => o.put64(4096),
                0x80 => o.put32(1 << 20),
                0x100 | 0x200 | 0x400 | 0x800 | 0x80000 | 0x200000 | 0x400000 => o.put32(0),
                0x1000 => o.reference(mnt.on_cstr().to_bytes_with_nul()),
                0x2000 => o.reference(if mnt.attached {
                    mnt.name_cstr().to_bytes_with_nul()
                } else if macos && mnt.fsid == ROOT.fsid {
                    b"Macintosh HD\0"
                } else if macos && mnt.fsid == MAC_HARDWARE.fsid {
                    b"Hardware\0"
                } else if macos && mnt.fsid == casefold::FSID {
                    mnt.on_cstr().to_bytes_with_nul().rsplit(|&b| b == b'/').next().unwrap()
                } else if mnt.fsid == UPDATE.fsid {
                    b"Update\0"
                } else if mnt.fsid == HARDWARE.fsid {
                    b"Hardware\0"
                } else if mnt.fsid == XARTS.fsid {
                    b"xART\0"
                } else if mnt.fsid == PREBOOT.fsid && storage::capacity().is_some() {
                    b"Preboot\0"
                } else {
                    b"Data\0"
                }),
                0x4000 => o.put32(mnt.flags),
                0x8000 => o.reference(mnt.from_cstr().to_bytes_with_nul()),
                0x10000 | 0x10000000 | 0x20000000 => o.put64(0),
                0x20000 => {
                    let path_from_id = !macos || mnt.on_cstr() == MAC_PREBOOT_ON;
                    let fmt = 0x1
                        | 0x2
                        | 0x4
                        | 0x40
                        | 0x80
                        | if casefold::folds_names(host_path, fd, st.st_mode) { 0 } else { 0x100 }
                        | 0x200
                        | 0x400
                        | 0x800
                        | 0x2000
                        | if path_from_id { 0x4000 } else { 0 }
                        | 0x10000
                        | 0x20000
                        | revision::capabilities(mnt.fsid)
                        | if macos { 0x0400_0000 } else { attribution::capabilities(mnt.static_mount, &hs) }
                        | if sealed { 0x02000000 } else { 0 };
                    let interfaces =
                        0x2 | 0x8 | 0x80 | 0x100 | 0x200 | 0x400 | 0x800 | 0x4000 | 0x10000 | 0x40000 | 0x80000;
                    o.words(&[fmt, interfaces, 0, 0, u32::MAX, u32::MAX, 0, 0]);
                }
                0x40000 => {
                    let mut uuid = [0; 16];
                    uuid[0] = mnt.fsid as u8;
                    o.put(&uuid);
                }
                0x100000 => o.reference(b"apfs\0"),
                0x800000 => o.put64(if mnt.attached {
                    total.saturating_sub(free)
                } else {
                    storage::used(mnt.static_mount, total, free)
                }), // ATTR_VOL_SPACEUSED
                0x40000000 => o.words(&[
                    CMN_KNOWN, VOL_KNOWN, DIR_KNOWN, FILE_KNOWN, 0, CMN_KNOWN, VOL_KNOWN, DIR_KNOWN, FILE_KNOWN, 0,
                ]),
                _ => unreachable!(),
            }
        }
    }
    let blocks = (st.st_blocks as u64).wrapping_mul(512);
    for bit in attr_bits(rd) {
        match 1 << bit {
            0x1 => o.put32(st.st_nlink as u32),
            0x2 => o.put32(dir_entry_count(host_path)),
            0x4 => o.put32(u32::from(vol_root)),
            0x8 => o.put64(blocks),
            0x10 => o.put32(4096),
            0x20 => o.put64(st.st_size as u64),
            _ => unreachable!(),
        }
    }
    for bit in attr_bits(rf) {
        match 1 << bit {
            0x1 => o.put32(st.st_nlink as u32),
            0x2 | 0x200 => o.put64(st.st_size as u64),
            0x4 | 0x400 => o.put64(blocks),
            0x8 | 0x10 => o.put32(4096),
            0x20 => o.put32(d::dev_from_linux(st.st_rdev as u64) as u32),
            0x40 => o.put32(0),
            0x80 => o.put32(1),
            0x100 => o.reference(&[]),
            0x1000 | 0x2000 => o.put64(0),
            _ => unreachable!(),
        }
    }
    for bit in attr_bits(ext) {
        match 1 << bit {
            // The path from the volume's own root.
            CMNEXT_RELPATH => {
                let strip = mnt.on_cstr() != c"/" && firmlink.is_none();
                match bytes.strip_prefix(mnt.on_cstr().to_bytes()) {
                    _ if vol_root => o.reference(b"/\0"),
                    Some(rest) if strip => o.reference(rest),
                    _ => o.reference(bytes),
                }
            }
            CMNEXT_LINKID => o.put64(st.st_ino as u64),
            CMNEXT_NOFIRMLINKPATH => {
                if let Some(prefix) = firmlink {
                    let mut full = [0u8; path::kMax + 32];
                    let pb = prefix.to_bytes();
                    if pb.len() + bytes.len() > full.len() {
                        return Sys::fail(d::ENAMETOOLONG_);
                    }
                    full[..pb.len()].copy_from_slice(pb);
                    full[pb.len()..pb.len() + bytes.len()].copy_from_slice(bytes);
                    o.reference(&full[..pb.len() + bytes.len()]);
                } else {
                    o.reference(bytes);
                }
            }
            CMNEXT_REALDEVID => o.put32(mnt.fsid as u32),
            CMNEXT_REALFSID => o.words(&[mnt.fsid as u32, if mnt.kind == c"apfs" { 0x1a } else { 0x13 }]),
            _ => unreachable!(),
        }
    }
    if size >= 4 {
        let total = if o.overflow && options & 4 == 0 { size as u32 } else { o.var };
        write_unaligned(buf as *mut u32, total);
    }
    Sys::ok(0)
}

#[repr(C, packed)]
struct LinuxDirent64 {
    ino: u64,
    offset: i64,
    reclen: u16,
    kind: u8,
}

fn dirent64(entry: &[u8]) -> Option<(i64, usize, &CStr)> {
    let header_len = size_of::<LinuxDirent64>();
    if entry.len() <= header_len {
        return None;
    }
    let header = unsafe { read_unaligned(entry.as_ptr().cast::<LinuxDirent64>()) };
    let len = usize::from(header.reclen);
    let name = CStr::from_bytes_until_nul(entry.get(header_len..len)?).ok()?;
    Some((header.offset, len, name))
}

unsafe fn do_getattrlistbulk(a: &[u64]) -> Sys {
    let fd = a[0] as c_int;
    if crate::bsd::macos::profile_vault_denied(fd) {
        return Sys::fail(d::EPERM_);
    }
    let mut canonical = [0; path::kMax];
    let (guest, resolved) = match directory_path(fd, &mut canonical) {
        Ok(paths) => paths,
        Err(e) => return Sys::fail(e),
    };
    if a[4] & 0x40 != 0 {
        return Sys::ok(0);
    }
    // XNU takes a bulk listing only with the attributes it needs and no volume group. Check the whole list before
    // reading entries, whose offset moves. The entries then see this copy, not a list the guest may change.
    let Some(list) = AttrList::copy_in(a[1]) else { return Sys::fail(d::EFAULT_) };
    const REQUIRED: u32 = 0x1 | 0x80000000; // ATTR_CMN_NAME, ATTR_CMN_RETURNED_ATTRS
    let refused = if a[4] & revision::EXTENDED != 0 { FORK_VALID } else { FORK_VALID | CMNEXT_VALID };
    if list.volume != 0 || list.common & REQUIRED != REQUIRED || list.fork & refused != 0 {
        return Sys::fail(d::EINVAL_);
    }
    let mut walked = [0; path::kMax];
    let mut sealed_parent = None;
    let host = if path::sealed_directory(guest) {
        let mount = mount_of(guest.to_bytes());
        if list.common & (0x80 | 0x4000000) != 0 && guest != mount.on {
            let mut st = zeroed::<libc::stat>();
            if libc::fstat(fd, &mut st) == 0 {
                sealed_parent = Some((mount.fsid, st.st_ino as u64));
                record_inode_path(mount.fsid, st.st_ino as u64, guest);
            }
        }
        resolved
    } else {
        let e = path::resolve(guest, true, &mut walked, None, None);
        if e != 0 {
            return Sys::fail(e);
        }
        cbuf(&walked)
    };
    let mut used = 0;
    let mut count = 0;
    let mut dbuf = [0u8; 4096];
    loop {
        let mut pos = libc::lseek(fd, 0, libc::SEEK_CUR);
        let nb = libc::syscall(libc::SYS_getdents64, fd, dbuf.as_mut_ptr(), dbuf.len());
        if nb <= 0 {
            break;
        }
        let mut full = false;
        let mut entries = &dbuf[..nb as usize];
        while let Some((offset, len, name)) = dirent64(entries) {
            entries = &entries[len..];
            if matches!(name.to_bytes(), b"." | b"..") {
                pos = offset;
                continue;
            }
            let mut ch = [0; path::kMax];
            let mut cg = [0; path::kMax];
            let prefix = if guest == c"/" { c"" } else { guest };
            libc::snprintf(ch.as_mut_ptr().cast(), ch.len(), c"%s/%s".as_ptr(), host.as_ptr(), name.as_ptr());
            libc::snprintf(cg.as_mut_ptr().cast(), cg.len(), c"%s/%s".as_ptr(), prefix.as_ptr(), name.as_ptr());
            let mut rec = [0u8; 8192];
            let r = do_getattrlist(
                cbuf(&ch),
                cbuf(&cg),
                &list,
                rec.as_mut_ptr() as u64,
                8184,
                1 | (a[4] & (8 | revision::EXTENDED)),
                -1,
                sealed_parent,
            );
            let len = u32::from_ne_bytes(rec[..4].try_into().unwrap()) as usize;
            if r.err != 0 || !(4..=8184).contains(&len) {
                pos = offset;
                continue;
            }
            let aligned = (len + 7) & !7;
            if aligned as u64 > a[3] - used {
                full = true;
                break;
            }
            rec[..4].copy_from_slice(&(aligned as u32).to_ne_bytes());
            rec[len..aligned].fill(0);
            core::ptr::copy_nonoverlapping(rec.as_ptr(), (a[2] + used) as *mut u8, aligned);
            used += aligned as u64;
            count += 1;
            pos = offset;
        }
        libc::lseek(fd, pos, libc::SEEK_SET);
        if full {
            break;
        }
    }
    Sys::ok(count)
}

pub(crate) const K_DARWIN_PATH_MAX: usize = 1024;

/// A path of the guest's as XNU's copyinstr takes it: EFAULT where it cannot be read,
/// ENAMETOOLONG where it does not end within the caller's name or path limit.
pub(crate) fn copy_in_path(p: u64, out: &mut [u8]) -> c_int {
    let mut len = 0usize;
    while len < out.len() {
        let addr = p.wrapping_add(len as u64);
        let n = (out.len() - len).min((4096 - (addr & 4095)) as usize);
        if !copy_in(unsafe { out.as_mut_ptr().add(len).cast() }, addr, n) {
            return d::EFAULT_;
        }
        if out[len..len + n].contains(&0) {
            return 0;
        }
        len += n;
    }
    d::ENAMETOOLONG_
}

static G_FICLONE_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

/// clonefile: dst becomes a copy of src, a file, a symbolic link or a whole directory tree,
/// with the guest's modes, extended attributes and (unless the caller is to own the copy)
/// owners. APFS shares the blocks; here a reflink is tried and otherwise the data is
/// copied. Returns a Darwin errno.
unsafe fn clone_tree(src: &CStr, dst: &CStr, own: bool, depth: c_int) -> c_int {
    let _src_access = if depth == 0 {
        let a = VolumeAccess::new(Some(src), false);
        if !a.allowed() {
            return d::EBUSY_;
        }
        Some(a)
    } else {
        None
    };
    let mut st = zeroed::<libc::stat>();
    if libc::lstat(src.as_ptr(), &mut st) != 0 {
        return d::err(errno());
    }
    let mut guest = st;
    d::apply_guest_mode(&mut guest, Some(src), -1, false, true, true);
    let kind = st.st_mode & libc::S_IFMT;
    if kind == libc::S_IFLNK {
        let mut target = [0u8; path::kMax];
        let n = libc::readlink(src.as_ptr(), target.as_mut_ptr().cast(), target.len() - 1);
        if n < 0 {
            return d::err(errno());
        }
        target[n as usize] = 0;
        if libc::symlink(target.as_ptr().cast(), dst.as_ptr()) != 0 {
            return d::err(errno());
        }
    } else if kind == libc::S_IFDIR {
        if depth > 64 {
            return d::ELOOP_;
        }
        if libc::mkdir(dst.as_ptr(), ((st.st_mode as u32 & 0o7777) | 0o700) as libc::mode_t) != 0 {
            return d::err(errno());
        }
        let dir = libc::opendir(src.as_ptr());
        if dir.is_null() {
            return d::err(errno());
        }
        let mut e = 0;
        loop {
            let de = libc::readdir(dir);
            if de.is_null() {
                break;
            }
            let dname = CStr::from_ptr((*de).d_name.as_ptr());
            if matches!(dname.to_bytes(), b"." | b"..") {
                continue;
            }
            let mut s2 = [0u8; path::kMax];
            let mut d2 = [0u8; path::kMax];
            if libc::snprintf(s2.as_mut_ptr().cast(), s2.len(), c"%s/%s".as_ptr(), src.as_ptr(), dname.as_ptr())
                >= s2.len() as c_int
                || libc::snprintf(d2.as_mut_ptr().cast(), d2.len(), c"%s/%s".as_ptr(), dst.as_ptr(), dname.as_ptr())
                    >= d2.len() as c_int
            {
                e = d::ENAMETOOLONG_;
                break;
            }
            e = clone_tree(cbuf(&s2), cbuf(&d2), own, depth + 1);
            if e != 0 {
                break;
            }
        }
        libc::closedir(dir);
        if e != 0 {
            return e;
        }
    } else if kind == libc::S_IFREG {
        let in_fd = libc::open(src.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if in_fd < 0 {
            return d::err(errno());
        }
        let mode = ((st.st_mode as u32 & 0o7777) | 0o600) as libc::c_uint;
        let out_fd = libc::open(dst.as_ptr(), libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC, mode);
        if out_fd < 0 {
            let e = d::err(errno());
            libc::close(in_fd);
            return e;
        }
        let mut e = 0;
        let mut cloned = false;
        if !G_FICLONE_UNSUPPORTED.load(Relaxed) {
            if libc::ioctl(out_fd, 0x40049409u32 as _, in_fd) == 0 {
                cloned = true;
            } else if matches!(errno(), libc::EOPNOTSUPP | libc::ENOTTY | libc::EINVAL | libc::ENOSYS) {
                G_FICLONE_UNSUPPORTED.store(true, Relaxed);
            }
        }
        if !cloned {
            let mut left = st.st_size;
            while left > 0 && e == 0 {
                let k = libc::syscall(
                    libc::SYS_copy_file_range,
                    in_fd,
                    null_mut::<libc::off_t>(),
                    out_fd,
                    null_mut::<libc::off_t>(),
                    left as usize,
                    0usize,
                );
                if k > 0 {
                    left -= k as libc::off_t;
                    continue;
                }
                if k == 0 {
                    break;
                }
                if errno() == libc::EINTR {
                    continue;
                }
                // (not across these file systems, or not this kernel): by hand
                let mut buf = [0u8; 1 << 16];
                let mut r;
                loop {
                    r = libc::read(in_fd, buf.as_mut_ptr().cast(), buf.len());
                    if r <= 0 {
                        break;
                    }
                    if libc::write(out_fd, buf.as_ptr().cast(), r as usize) != r {
                        e = d::err(errno());
                        break;
                    }
                }
                if r < 0 {
                    e = d::err(errno());
                }
                break;
            }
        }
        libc::close(in_fd);
        libc::close(out_fd);
        if e != 0 {
            libc::unlink(dst.as_ptr());
            return e;
        }
    } else {
        return d::ENOTSUP_;
    }
    if kind != libc::S_IFLNK {
        // The firmware's own attributes (not the ones the mode and owner are kept in).
        let mut names = [0u8; 4096];
        let mut value = [0u8; 8192];
        let n = libc::llistxattr(src.as_ptr(), names.as_mut_ptr().cast(), names.len());
        let mut i = 0isize;
        while i < n {
            let name = CStr::from_ptr(names.as_ptr().add(i as usize).cast());
            let nb = name.to_bytes();
            i += nb.len() as isize + 1;
            if !nb.starts_with(b"user.") || nb.starts_with(b"user.idroid.") {
                continue;
            }
            let v = libc::lgetxattr(src.as_ptr(), name.as_ptr(), value.as_mut_ptr().cast(), value.len());
            if v >= 0 {
                libc::lsetxattr(dst.as_ptr(), name.as_ptr(), value.as_ptr().cast(), v as usize, 0);
            }
        }
        // The copy was made through the host, under the caller's umask; a clone keeps the source's mode whatever the
        // umask, so it is set, not compared with what was asked for.
        d::set_guest_mode(Some(dst), -1, guest.st_mode as u32 & 0o7777, false);
        let mut fl = d::get_guest_flags(Some(src), -1, false);
        if d::g_macos_ssv.load(Relaxed) {
            fl &= !d::UF_TRACKED_;
        }
        if fl != 0 {
            d::set_guest_flags(Some(dst), -1, fl, false);
        }
    }
    if own {
        let cr = *proc::cred();
        d::set_owner(Some(dst), -1, cr.euid, cr.egid, false, true);
    } else {
        d::set_owner(Some(dst), -1, guest.st_uid, guest.st_gid, false, true);
    }
    if d::is_macos_sealed_host_path(src) {
        // Copy the same timestamps the guest read from System, including
        // on a symlink and after the last child of a directory was added.
        let times = [
            libc::timespec { tv_sec: guest.st_atime, tv_nsec: guest.st_atime_nsec },
            libc::timespec { tv_sec: guest.st_mtime, tv_nsec: guest.st_mtime_nsec },
        ];
        if libc::utimensat(libc::AT_FDCWD, dst.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) != 0 {
            return d::err(errno());
        }
    }
    0
}

// ---- setattrlist ------------------------------------------------------------------------

const K_CMN_SET: u32 = 0x51c7ff00;
const K_CMN_VOL_SET: u32 = 0x00006700;
const K_VOL_SET: u32 = 0x80002000;
const K_FILE_SET: u32 = 0x20;
const K_ATTR_MAX_BUFFER: u64 = 8192;
const K_FSOPT_NO_FOLLOW: u64 = 0x1;
const K_FSOPT_UTIMES_NULL: u64 = 0x400;
const K_FSOPT_NO_FOLLOW_ANY: u64 = 0x800;
const K_FSOPT_RESOLVE_BENEATH: u64 = 0x1000;
const K_FSOPT_RESTRICTED_LOOKUP: u64 = K_FSOPT_NO_FOLLOW_ANY | K_FSOPT_RESOLVE_BENEATH;

/// The xsecurity of a `*_extended` call: a kauth_filesec in the guest's memory (d::filesec_size), or none at 0.
/// XNU's kauth_copyinfilesec reads it whole before the call does anything else: EFAULT where it cannot be read,
/// EINVAL where it is not one. The ACL is not kept: no file here has one (open_extended, stat64_extended).
fn copy_in_filesec(addr: u64) -> c_int {
    if addr == 0 {
        return 0;
    }
    let mut whole = [0u8; d::kFilesecHeader + d::kAclMaxEntries as usize * d::kAclEntrySize];
    if !copy_in(whole.as_mut_ptr().cast(), addr, d::kFilesecHeader) {
        return d::EFAULT_;
    }
    let word = |at: usize| u32::from_ne_bytes(whole[at..at + 4].try_into().unwrap());
    let Some(size) = d::filesec_size(word(0), word(36)) else { return d::EINVAL_ };
    let acl = size - d::kFilesecHeader;
    if acl != 0 && !copy_in(whole.as_mut_ptr().cast(), addr + d::kFilesecHeader as u64, acl) {
        return d::EFAULT_;
    }
    0
}

fn guest_may_write(st: &libc::stat, cr: &proc::Cred) -> bool {
    if cr.euid == 0 {
        return true;
    }
    if st.st_uid == cr.euid {
        return (st.st_mode as u32 & 0o200) != 0;
    }
    if cr.in_group(st.st_gid) {
        return (st.st_mode as u32 & 0o020) != 0;
    }
    (st.st_mode as u32 & 0o002) != 0
}

fn normalize_timespec(sec_in: i64, nsec_in: i64) -> libc::timespec {
    let mut carry = nsec_in / 1_000_000_000;
    let mut nsec = nsec_in % 1_000_000_000;
    if nsec < 0 {
        nsec += 1_000_000_000;
        carry -= 1;
    }
    let (sec, nsec) = match sec_in.checked_add(carry) {
        Some(s) => (s, nsec),
        None => (sec_in, if carry > 0 { 999_999_999 } else { 0 }),
    };
    libc::timespec { tv_sec: sec as libc::time_t, tv_nsec: nsec as libc::c_long }
}

unsafe fn do_setattrlist(held: c_int, alist: u64, buf: u64, size: u64, options: u64) -> Sys {
    let mut host_path_buf = [0u8; 32];
    libc::snprintf(host_path_buf.as_mut_ptr().cast(), host_path_buf.len(), c"/proc/self/fd/%d".as_ptr(), held);
    let host_path = cbuf(&host_path_buf);
    const FD: c_int = -1;
    const FOLLOW: bool = true;
    let mut st = zeroed::<libc::stat>();
    if libc::fstat(held, &mut st) != 0 {
        return Sys::fail(d::err(errno()));
    }

    let mut al = [0u32; 6]; // bitmapcount|reserved, common, vol, dir, file, fork
    if !copy_in(al.as_mut_ptr().cast(), alist, size_of_val(&al)) {
        return Sys::fail(d::EFAULT_);
    }
    if (al[0] & 0xffff) != 5 {
        return Sys::fail(d::EINVAL_);
    }
    let (common, vol, dir, file, fork) = (al[1], al[2], al[3], al[4], al[5]);
    let bad_mask = if vol != 0 {
        (vol & !K_VOL_SET) != 0 || (common & !K_CMN_VOL_SET) != 0 || file != 0 || fork != 0
    } else {
        (common & !K_CMN_SET) != 0 || dir != 0 || (file & !K_FILE_SET) != 0 || fork != 0
    };
    if bad_mask {
        return Sys::fail(d::EINVAL_);
    }
    if common == 0 && (vol & !0x80000000) == 0 && dir == 0 && file == 0 && fork == 0 {
        return Sys::ok(0);
    }
    if size > K_ATTR_MAX_BUFFER {
        return Sys::fail(d::ENOMEM_);
    }
    let mut data = [0u8; K_ATTR_MAX_BUFFER as usize];
    if size != 0 && !copy_in(data.as_mut_ptr().cast(), buf, size as usize) {
        return Sys::fail(d::EFAULT_);
    }

    let mut off = 0u64;
    let mut has_times = false;
    let mut has_uid = false;
    let mut has_gid = false;
    let mut has_mode = false;
    let mut has_flags = false;
    let mut mode_given = false;
    let mut owner_given = false;
    let mut ts = [
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
    ];
    let mut new_uid = 0u32;
    let mut new_gid = 0u32;
    let mut new_mode = 0u32;
    let mut new_flags = 0u32;
    let mut dropped = 0u32;

    for b in 0..31u32 {
        if common & (1u32 << b) == 0 {
            continue;
        }
        let sz = u64::from(align4(cmn_size(b)));
        if off + sz > size {
            return Sys::fail(d::EINVAL_);
        }
        let p_off = off as usize;
        let p = &data[p_off..p_off + sz as usize];
        off += sz;
        match 1u32 << b {
            0x400 => {
                // ATTR_CMN_MODTIME
                let sec = i64::from_ne_bytes(p[0..8].try_into().unwrap());
                let nsec = i64::from_ne_bytes(p[8..16].try_into().unwrap());
                ts[1] = normalize_timespec(sec, nsec);
                has_times = true;
            }
            0x1000 => {
                // ATTR_CMN_ACCTIME
                let sec = i64::from_ne_bytes(p[0..8].try_into().unwrap());
                let nsec = i64::from_ne_bytes(p[8..16].try_into().unwrap());
                ts[0] = normalize_timespec(sec, nsec);
                has_times = true;
            }
            0x200 | 0x800 | 0x2000 | 0x10000000 => {
                // CRTIME, CHGTIME, BKUPTIME, ADDEDTIME
                has_times = true;
                dropped |= 1u32 << b;
            }
            0x8000 => {
                new_uid = u32::from_ne_bytes(p[0..4].try_into().unwrap());
                has_uid = true;
                owner_given = true;
            }
            0x10000 => {
                new_gid = u32::from_ne_bytes(p[0..4].try_into().unwrap());
                has_gid = true;
                owner_given = true;
            }
            0x20000 => {
                new_mode = u32::from_ne_bytes(p[0..4].try_into().unwrap());
                has_mode = true;
                mode_given = true;
            }
            0x40000 => {
                new_flags = u32::from_ne_bytes(p[0..4].try_into().unwrap());
                has_flags = true;
            }
            0x400000 => {
                // ATTR_CMN_EXTENDED_SECURITY (kauth_filesec)
                let ref_off = i32::from_ne_bytes(p[0..4].try_into().unwrap());
                let ref_len = u32::from_ne_bytes(p[4..8].try_into().unwrap());
                let start = p_off as i64 + i64::from(ref_off);
                if ref_off < 0 || start + d::kFilesecHeader as i64 > size as i64 {
                    return Sys::fail(d::EINVAL_);
                }
                let start_u = start as usize;
                let magic = u32::from_ne_bytes(data[start_u..start_u + 4].try_into().unwrap());
                let count = u32::from_ne_bytes(data[start_u + 36..start_u + 40].try_into().unwrap());
                match d::filesec_size(magic, count) {
                    Some(whole) if whole as u64 == u64::from(ref_len) && start as u64 + whole as u64 <= size => {}
                    _ => return Sys::fail(d::EINVAL_),
                }
                dropped |= 1u32 << b;
            }
            _ => dropped |= 1u32 << b,
        }
    }
    if vol & 0x2000 != 0 {
        if off + 8 > size {
            return Sys::fail(d::EINVAL_);
        }
        ilog!(kMissing, "setattrlist: a volume's name is not kept");
        return Sys::fail(d::ENOTSUP_);
    }
    if file & K_FILE_SET != 0 {
        return Sys::fail(d::EINVAL_);
    }
    if dropped != 0 {
        ilog!(kMissing, "setattrlist: common attributes %#x are not kept", dropped);
    }

    // Authorize, against the file as it is.
    let cr = proc::cred_copy();
    d::apply_guest_mode(&mut st, Some(host_path), FD, FOLLOW, true, true);
    let is_link = (st.st_mode & libc::S_IFMT) == libc::S_IFLNK;
    let root = cr.euid == 0;
    let owner = root || is_link || st.st_uid == cr.euid;
    if has_times && !owner && ((options & K_FSOPT_UTIMES_NULL) == 0 || !guest_may_write(&st, &cr)) {
        return Sys::fail(d::EACCES_);
    }
    new_mode &= 0o7777;
    if has_mode && new_mode == (st.st_mode as u32 & 0o7777) {
        has_mode = false;
    }
    if has_mode && !owner {
        return Sys::fail(d::EACCES_);
    }
    if is_link {
        has_flags = false;
    }
    let old_flags = if is_link { 0 } else { d::get_guest_flags(Some(host_path), FD, FOLLOW) };
    if has_flags {
        if new_flags == old_flags {
            has_flags = false;
        } else if !owner || (!root && ((new_flags ^ old_flags) & 0xffff0000) != 0) {
            return Sys::fail(d::EPERM_);
        }
    }
    if has_uid && new_uid == st.st_uid {
        has_uid = false;
    }
    if has_gid && new_gid == st.st_gid {
        has_gid = false;
    }
    if has_uid && !root {
        return Sys::fail(d::EPERM_);
    }
    if has_gid && !root && (!owner || new_gid != cr.egid) {
        return Sys::fail(d::EPERM_);
    }
    let s_isuid = libc::S_ISUID as u32;
    let s_isgid = libc::S_ISGID as u32;
    if has_mode
        && !root
        && (((new_mode & s_isuid) != 0 && (if has_uid { new_uid } else { st.st_uid }) != cr.euid)
            || ((new_mode & s_isgid) != 0 && (if has_gid { new_gid } else { st.st_gid }) != cr.egid))
    {
        return Sys::fail(d::EPERM_);
    }
    if owner_given && !mode_given && (st.st_mode as u32 & (s_isuid | s_isgid)) != 0 && !is_link {
        new_mode = (st.st_mode as u32 & 0o7777) & !(s_isuid | s_isgid);
        has_mode = true;
    }
    const K_NO_CHANGE: u32 = 0x2 | 0x4 | 0x20000 | 0x40000;
    if (old_flags & K_NO_CHANGE) != 0
        && !(has_flags && ((new_flags ^ old_flags) & K_NO_CHANGE) != 0)
        && (has_times || has_mode || has_uid || has_gid || has_flags)
    {
        return Sys::fail(d::EPERM_);
    }

    if (has_uid || has_gid) && !is_link {
        let e = d::set_owner(
            Some(host_path),
            FD,
            if has_uid { new_uid } else { st.st_uid },
            if has_gid { new_gid } else { st.st_gid },
            FOLLOW,
            false,
        );
        if e != 0 {
            return Sys::fail(e);
        }
    }
    if has_mode {
        let e = d::set_guest_mode(Some(host_path), FD, new_mode, FOLLOW);
        if e != 0 {
            return Sys::fail(e);
        }
    }
    if has_flags {
        let e = revision::set_flags(Some(host_path), held, new_flags);
        if e != 0 {
            return Sys::fail(e);
        }
    }
    if ts[0].tv_nsec != libc::UTIME_OMIT || ts[1].tv_nsec != libc::UTIME_OMIT {
        if libc::utimensat(libc::AT_FDCWD, host_path.as_ptr(), ts.as_ptr(), 0) != 0 {
            return Sys::fail(d::err(errno()));
        }
    }
    Sys::ok(0)
}

unsafe fn do_setattrlist_call(n: c_int, a: &[u64], hp: &mut PathBuf) -> Sys {
    if n == B_fsetattrlist {
        let fd = a[0] as c_int;
        let held = if fd < 0 { -1 } else { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if held < 0 {
            return Sys::fail(d::EBADF_);
        }
        let mut link = [0u8; 32];
        let mut target = [0u8; 8];
        libc::snprintf(link.as_mut_ptr().cast(), link.len(), c"/proc/self/fd/%d".as_ptr(), held);
        let res = if libc::readlink(link.as_ptr().cast(), target.as_mut_ptr().cast(), target.len()) > 0
            && target[0] != b'/'
        {
            Sys::fail(d::EINVAL_)
        } else if d::is_read_only_fd(held) {
            Sys::fail(d::EROFS_)
        } else {
            do_setattrlist(held, a[1], a[2], a[3], a[4])
        };
        libc::close(held);
        return res;
    }
    let isat = n == B_setattrlistat;
    let dirfd = if isat { a[0] as i64 } else { i64::from(d::AT_FDCWD_) };
    let opts = if isat { a[5] } else { a[4] };
    if opts & K_FSOPT_RESTRICTED_LOOKUP != 0 {
        ilog!(
            kMissing,
            "%s: lookup options %#llx are not kept",
            bsd_name(n).as_ptr(),
            opts & K_FSOPT_RESTRICTED_LOOKUP
        );
        return Sys::fail(d::ENOTSUP_);
    }
    let mut name = [0u8; K_DARWIN_PATH_MAX];
    let e = copy_in_path(a[usize::from(isat)], &mut name);
    if e != 0 {
        return Sys::fail(e);
    }
    let name_c = cbuf(&name);
    let len = name_c.to_bytes().len();
    let dir_only = len > 0 && name_c.to_bytes()[len - 1] == b'/';
    let follow = dir_only || (opts & K_FSOPT_NO_FOLLOW) == 0;
    if name_c.to_bytes().first() != Some(&b'/') && (dirfd as i32) != d::AT_FDCWD_ {
        let mut ds = zeroed::<libc::stat>();
        if libc::fstat(dirfd as c_int, &mut ds) != 0 {
            return Sys::fail(d::EBADF_);
        }
        if (ds.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Sys::fail(d::ENOTDIR_);
        }
    }
    let e = at_path(dirfd as c_int, name_c, follow, hp, None);
    if e != 0 {
        return Sys::fail(e);
    }
    if crate::bsd::sandbox::host_path_denied(cbuf(hp), true) {
        return Sys::fail(d::EPERM_);
    }
    if d::is_read_only_host_path(cbuf(hp)) {
        return Sys::fail(d::EROFS_);
    }
    let open_flags = libc::O_PATH
        | libc::O_CLOEXEC
        | if follow { 0 } else { libc::O_NOFOLLOW }
        | if dir_only { libc::O_DIRECTORY } else { 0 };
    let held = libc::open(hp.as_ptr().cast(), open_flags);
    if held < 0 {
        return Sys::fail(d::err(errno()));
    }
    let res = do_setattrlist(
        held,
        a[if isat { 2 } else { 1 }],
        a[if isat { 3 } else { 2 }],
        a[if isat { 4 } else { 3 }],
        opts,
    );
    libc::close(held);
    res
}

// Preserve XATTR_NOFOLLOW throughout path resolution and the host call.
// Linux rejects user.* on a link. Squirrel expects ENOATTR when it removes
// quarantine from a link, including one opened with O_SYMLINK.
unsafe fn change_xattr(n: c_int, a: &[u64], hp: &mut PathBuf) -> Sys {
    let name = CStr::from_ptr(a[1] as *const c_char);
    let mut nm = [0u8; 256];
    let e = xattr_name(name, &mut nm);
    if e != 0 {
        return Sys::fail(e);
    }
    let set = matches!(n, B_setxattr | B_fsetxattr);
    // AppleFSCompression truncates the data fork once this succeeds.
    // There is no decmpfs read path here, so keep the original fork.
    if set && name == c"com.apple.decmpfs" {
        return Sys::fail(d::ENOTSUP_);
    }
    let by_fd = matches!(n, B_fsetxattr | B_fremovexattr);
    let options = if set { a[5] } else { a[2] };
    let nofollow = options & 1 != 0;
    let fd = a[0] as c_int;
    let sealed = if by_fd {
        d::is_read_only_fd(fd)
    } else {
        let e = at(d::AT_FDCWD_, a[0], !nofollow, hp, None);
        if e != 0 {
            return Sys::fail(e);
        }
        if crate::bsd::sandbox::host_path_denied(cbuf(hp), true) {
            return Sys::fail(d::EPERM_);
        }
        d::is_read_only_host_path(cbuf(hp))
    };
    if sealed {
        return Sys::fail(d::EROFS_);
    }
    let path = hp.as_ptr().cast();
    let attr = nm.as_ptr().cast();
    if set {
        let value = a[2] as *const c_void;
        let size = a[3] as usize;
        let flags = match options & 6 {
            2 => libc::XATTR_CREATE,
            4 => libc::XATTR_REPLACE,
            6 => return Sys::fail(d::EINVAL_),
            _ => 0,
        };
        let result = if by_fd {
            libc::fsetxattr(fd, attr, value, size, flags)
        } else if nofollow {
            libc::lsetxattr(path, attr, value, size, flags)
        } else {
            libc::setxattr(path, attr, value, size, flags)
        };
        return if result < 0 && errno() == libc::EOPNOTSUPP { Sys::ok(0) } else { host(result) };
    }
    let result = if by_fd {
        libc::fremovexattr(fd, attr)
    } else if nofollow {
        libc::lremovexattr(path, attr)
    } else {
        libc::removexattr(path, attr)
    };
    if result == 0 {
        return Sys::ok(0);
    }
    let saved = errno();
    if matches!(saved, libc::ENODATA | libc::EOPNOTSUPP) {
        return Sys::fail(d::ENOATTR_);
    }
    if (by_fd && saved == libc::EBADF) || (!by_fd && nofollow && saved == libc::EPERM) {
        let mut st = zeroed::<libc::stat>();
        let rc = if by_fd { libc::fstat(fd, &mut st) } else { libc::lstat(path, &mut st) };
        if rc == 0 && st.st_mode & libc::S_IFMT == libc::S_IFLNK {
            return Sys::fail(d::ENOATTR_);
        }
    }
    Sys::fail(d::err(saved))
}

fn xattr_name(darwin_name: &CStr, out: &mut [u8]) -> c_int {
    if revision::reserved(darwin_name) {
        return d::EACCES_;
    }
    let n = unsafe { libc::snprintf(out.as_mut_ptr().cast(), out.len(), c"user.%s".as_ptr(), darwin_name.as_ptr()) };
    if n > 0 && (n as usize) < out.len() {
        0
    } else {
        d::ENAMETOOLONG_
    }
}

unsafe fn sanitize_ipc_name(src: u64, out: &mut [u8; 256]) {
    let bytes = CStr::from_ptr(src as *const c_char).to_bytes();
    let n = bytes.len().min(out.len() - 1);
    for (dst, &b) in out[..n].iter_mut().zip(&bytes[..n]) {
        *dst = if b == b'/' { b'_' } else { b };
    }
    out[n] = 0;
}

unsafe fn do_utimes(n: c_int, a: &[u64], hp: &mut PathBuf) -> Sys {
    let mut tv = [zeroed::<libc::timeval>(); 2];
    let mut ts = [zeroed::<libc::timespec>(); 2];
    let has_times = a[1] != 0;
    if has_times {
        let raw = read_unaligned(a[1] as *const [u8; 32]);
        let Ok([(sec0, usec0), (sec1, usec1)]) = crate::jailbreak::decode_darwin_timeval_pair(&raw) else {
            return Sys::fail(d::EINVAL_);
        };
        tv[0] = libc::timeval { tv_sec: sec0 as libc::time_t, tv_usec: usec0 as libc::suseconds_t };
        tv[1] = libc::timeval { tv_sec: sec1 as libc::time_t, tv_usec: usec1 as libc::suseconds_t };
        ts[0] = libc::timespec { tv_sec: sec0 as libc::time_t, tv_nsec: (i64::from(usec0) * 1000) as libc::c_long };
        ts[1] = libc::timespec { tv_sec: sec1 as libc::time_t, tv_nsec: (i64::from(usec1) * 1000) as libc::c_long };
    }
    if n == B_futimes {
        let fd = a[0] as c_int;
        if d::is_read_only_fd(fd) {
            return Sys::fail(d::EROFS_);
        }
        return host(libc::futimens(fd, if has_times { ts.as_ptr() } else { null() }));
    }
    let e = at(d::AT_FDCWD_, a[0], true, hp, None);
    if e != 0 {
        return Sys::fail(e);
    }
    if crate::bsd::sandbox::host_path_denied(cbuf(hp), true) {
        return Sys::fail(d::EPERM_);
    }
    if d::is_read_only_host_path(cbuf(hp)) {
        return Sys::fail(d::EROFS_);
    }
    host(libc::utimes(hp.as_ptr().cast(), if has_times { tv.as_ptr() } else { null() }))
}

/// macOS `Quarantine` MAC syscall calls 80..=83 (`qtn_file_init_with_path` / `apply_to_path` /
/// `init_with_fd` / `apply_to_fd`). Calls 80/81 take a path, 82/83 a descriptor.
pub fn quarantine_file(call: u32, arg: u64) -> Sys {
    #[repr(C)]
    struct QuarantineFileArgs {
        file: u64,
        size: u64,
        data: u64,
    }
    let mut args = QuarantineFileArgs { file: 0, size: 0, data: 0 };
    if !copy_in(core::ptr::addr_of_mut!(args).cast(), arg, size_of::<QuarantineFileArgs>()) {
        return Sys::fail(d::EFAULT_);
    }
    let write = (call & 1) != 0;
    let held = unsafe {
        if call >= 82 {
            if args.file > i32::MAX as u64 {
                return Sys::fail(d::EBADF_);
            }
            let mut proc_fd = [0u8; 32];
            libc::snprintf(
                proc_fd.as_mut_ptr().cast(),
                proc_fd.len(),
                c"/proc/self/fd/%d".as_ptr(),
                args.file as c_int,
            );
            let h = libc::open(proc_fd.as_ptr().cast(), libc::O_PATH | libc::O_CLOEXEC);
            if h < 0 {
                return Sys::fail(d::EBADF_);
            }
            h
        } else {
            let mut gpath = [0u8; K_DARWIN_PATH_MAX];
            let mut hp = [0u8; path::kMax];
            let e = copy_in_path(args.file, &mut gpath);
            if e != 0 {
                return Sys::fail(e);
            }
            let g_cstr = cbuf(&gpath);
            let dir_only = g_cstr.to_bytes().ends_with(b"/");
            let e = path::resolve(g_cstr, true, &mut hp, None, None);
            if e != 0 {
                return Sys::fail(e);
            }
            if crate::bsd::sandbox::host_path_denied(cbuf(&hp), write) {
                return Sys::fail(d::EPERM_);
            }
            let h = libc::open(
                hp.as_ptr().cast(),
                libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC | if dir_only { libc::O_DIRECTORY } else { 0 },
            );
            if h < 0 {
                return Sys::fail(d::err(errno()));
            }
            h
        }
    };
    let res = unsafe { quarantine_attr(held, write, args.size, args.data) };
    unsafe { libc::close(held) };
    res
}

unsafe fn quarantine_attr(held: c_int, write: bool, size: u64, data: u64) -> Sys {
    let mut file = [0u8; 32];
    let mut hp = [0u8; path::kMax];
    libc::snprintf(file.as_mut_ptr().cast(), file.len(), c"/proc/self/fd/%d".as_ptr(), held);
    let len = libc::readlink(file.as_ptr().cast(), hp.as_mut_ptr().cast(), hp.len() - 1);
    if len < 0 {
        return Sys::fail(d::err(errno()));
    }
    hp[len as usize] = 0;
    let root = path::root().to_bytes();
    let hp_bytes = cbuf(&hp).to_bytes();
    if root.is_empty() || !hp_bytes.strip_prefix(root).is_some_and(|rest| rest.is_empty() || rest[0] == b'/') {
        return Sys::fail(d::EBADF_);
    }
    let mut st: libc::stat = zeroed();
    if libc::fstat(held, &mut st) != 0 {
        return Sys::fail(d::err(errno()));
    }
    if !matches!(st.st_mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFDIR) {
        return Sys::fail(d::ENOTSUP_);
    }
    const NAME: &CStr = c"user.com.apple.quarantine";
    let mut buf = [0u8; 384];
    buf[0] = b'q';
    buf[1] = b'/';
    if write {
        if d::is_read_only_host_path(cbuf(&hp)) {
            return Sys::fail(d::EROFS_);
        }
        if size <= 3 || size as usize > buf.len() {
            return Sys::fail(d::EINVAL_);
        }
        if !copy_in(buf.as_mut_ptr().cast(), data, size as usize) {
            return Sys::fail(d::EFAULT_);
        }
        let sz = size as usize;
        if &buf[..2] != b"q/" || buf[..sz].iter().position(|&b| b == 0) != Some(sz - 1) {
            return Sys::fail(d::EINVAL_);
        }
        d::apply_guest_mode(&mut st, Some(cbuf(&file)), -1, true, true, true);
        let cr = proc::cred_copy();
        if cr.euid != st.st_uid && !guest_may_write(&st, &cr) {
            return Sys::fail(d::EACCES_);
        }
        return host(libc::setxattr(file.as_ptr().cast(), NAME.as_ptr(), buf.as_ptr().add(2).cast(), sz - 3, 0));
    }
    let mut cap = 0u64;
    if !copy_in(core::ptr::addr_of_mut!(cap).cast(), size, size_of::<u64>()) {
        return Sys::fail(d::EFAULT_);
    }
    let n = libc::getxattr(file.as_ptr().cast(), NAME.as_ptr(), buf.as_mut_ptr().add(2).cast(), buf.len() - 3);
    if n < 0 {
        let e = errno();
        if e == libc::ENODATA || e == libc::ENOTSUP {
            return Sys::fail(d::ENOATTR_);
        }
        return Sys::fail(d::err(e));
    }
    let n = n as usize;
    if n == 0 || buf[2..2 + n].contains(&0) {
        return Sys::fail(d::EINVAL_);
    }
    buf[2 + n] = 0;
    let used = (n + 3) as u64;
    if cap < used {
        return Sys::fail(d::ERANGE_);
    }
    if !copy_out(data, buf.as_ptr().cast(), used as usize)
        || !copy_out(size, core::ptr::addr_of!(used).cast(), size_of::<u64>())
    {
        return Sys::fail(d::EFAULT_);
    }
    Sys::ok(0)
}

/// The descriptors of one poll or select: on the stack up to 64, as nearly every call is, else on the heap.
struct PollSet {
    near: [libc::pollfd; 64],
    far: Vec<libc::pollfd>,
    len: usize,
}

impl PollSet {
    fn new() -> Self {
        PollSet { near: [libc::pollfd { fd: -1, events: 0, revents: 0 }; 64], far: Vec::new(), len: 0 }
    }

    fn push(&mut self, f: libc::pollfd) {
        if self.len < self.near.len() {
            self.near[self.len] = f;
        } else {
            if self.far.is_empty() {
                self.far.extend_from_slice(&self.near);
            }
            self.far.push(f);
        }
        self.len += 1;
    }

    fn fds(&mut self) -> &mut [libc::pollfd] {
        if self.far.is_empty() {
            &mut self.near[..self.len]
        } else {
            &mut self.far
        }
    }

    /// poll(2) on them. Returns how many are ready, or -1 and errno.
    fn poll(&mut self, timeout: c_int) -> c_int {
        let fds = self.fds();
        // SAFETY: the slice is this set's own.
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) }
    }
}

unsafe fn do_poll(a: &[u64]) -> Sys {
    // (struct pollfd*, nfds, timeout ms): the layout and the low event bits are Linux's.
    let nfds = a[1] as u32;
    if nfds > 4096 {
        return Sys::fail(d::EINVAL_);
    }
    let gfds = a[0] as *mut libc::pollfd;
    let mut fds = PollSet::new();
    for i in 0..nfds as usize {
        let mut f = read_unaligned(gfds.add(i));
        f.events = (f.events & 0x3f) | if (f.events & 0xc0) != 0 { libc::POLLIN } else { 0 };
        fds.push(f);
    }
    let r = fds.poll(a[2] as c_int);
    if r < 0 {
        return Sys::fail(d::err(errno()));
    }
    for (i, f) in fds.fds().iter().enumerate() {
        let mut g = read_unaligned(gfds.add(i));
        let mut ev = f.revents & 0x3f;
        if (ev & libc::POLLIN) != 0 && (g.events & 0x40) != 0 {
            ev |= 0x40; // POLLRDNORM
        }
        g.revents = ev;
        write_unaligned(gfds.add(i), g);
    }
    Sys::ok(r as u64)
}

unsafe fn do_select(c: &mut Ctx, n: c_int, a: &[u64]) -> Sys {
    // (nd, fd_set* in, ou, ex, timeout): timeval for select, timespec (and a signal
    // mask) for pselect. The sets are bit arrays in both systems.
    let nd = a[0] as c_int;
    if !(0..=4096).contains(&nd) {
        return Sys::fail(d::EINVAL_);
    }
    let ps = n == B_pselect || n == B_pselect_nocancel;
    let sets: [*mut u8; 3] = [
        if a[1] != 0 { a[1] as *mut u8 } else { null_mut() },
        if a[2] != 0 { a[2] as *mut u8 } else { null_mut() },
        if a[3] != 0 { a[3] as *mut u8 } else { null_mut() },
    ];
    let mut timeout = -1 as c_int;
    if a[4] != 0 {
        let sec = read_unaligned(a[4] as *const i64);
        let sub = if ps {
            read_unaligned((a[4] + 8) as *const i64)
        } else {
            i64::from(read_unaligned((a[4] + 8) as *const i32)) * 1000
        };
        if sec < 0 || !(0..1_000_000_000).contains(&sub) {
            return Sys::fail(d::EINVAL_);
        }
        let ms = sec.saturating_mul(1000).saturating_add((sub + 999_999) / 1_000_000);
        timeout = ms.min(i64::from(c_int::MAX)) as c_int;
    }
    const K_EV: [i16; 3] = [libc::POLLIN, libc::POLLOUT, libc::POLLPRI];
    let mut fds = PollSet::new();
    for fd in 0..nd {
        let mut ev = 0i16;
        for k in 0..3 {
            if !sets[k].is_null() && ((*sets[k].add((fd / 8) as usize) >> (fd % 8)) & 1) != 0 {
                ev |= K_EV[k];
            }
        }
        if ev != 0 {
            fds.push(libc::pollfd { fd, events: ev, revents: 0 });
        }
    }
    let r = if ps && a[5] != 0 {
        let mut mask = 0u32;
        if !copy_in((&raw mut mask).cast(), a[5], size_of::<u32>()) {
            return Sys::fail(d::EFAULT_);
        }
        crate::signals::guest_masked_poll(c.th, mask, fds.fds(), timeout)
    } else {
        fds.poll(timeout)
    };
    if r < 0 {
        return Sys::fail(d::err(errno()));
    }
    let set_bytes = (nd as usize + 31) / 32 * 4;
    for &set in &sets {
        if !set.is_null() && set_bytes != 0 {
            core::ptr::write_bytes(set, 0, set_bytes);
        }
    }
    let mut ready = 0u64;
    for f in fds.fds().iter() {
        if (f.revents & libc::POLLNVAL) != 0 {
            return Sys::fail(d::EBADF_);
        }
        for k in 0..3 {
            // An error or hangup makes the descriptor readable and writable, as select reports it.
            let hit = if k == 2 { libc::POLLPRI } else { K_EV[k] | libc::POLLERR | libc::POLLHUP };
            if !sets[k].is_null() && (f.events & K_EV[k]) != 0 && (f.revents & hit) != 0 {
                *sets[k].add((f.fd / 8) as usize) |= 1u8 << (f.fd % 8);
                ready += 1;
            }
        }
    }
    Sys::ok(ready)
}

fn sem_host_path(src: u64, dir: &CStr, hp: &mut [u8]) -> c_int {
    let mut safe = [0u8; 256];
    let err = copy_in_path(src, &mut safe);
    if err != 0 {
        return err;
    }
    let len = cbuf(&safe).to_bytes().len();
    if len == 0 {
        return d::EINVAL_;
    }
    for b in &mut safe[..len] {
        if *b == b'/' {
            *b = b'_';
        }
    }
    // SAFETY: both inputs are terminated and snprintf is bounded by the destination.
    let written =
        unsafe { libc::snprintf(hp.as_mut_ptr().cast(), hp.len(), c"%s/sem-%s".as_ptr(), dir.as_ptr(), safe.as_ptr()) };
    if written < 0 || written as usize >= hp.len() {
        return d::ENAMETOOLONG_;
    }
    0
}

unsafe fn do_sem_open(n: c_int, a: &[u64], hdir: &CStr, hp: &mut PathBuf) -> Sys {
    // POSIX named semaphores: a counter in a file every process can map, kept beside
    // the shared memory objects (so they too last until the next boot). The guest's
    // sem_t* is the descriptor.
    let err = sem_host_path(a[0], hdir, hp);
    if err != 0 {
        return Sys::fail(err);
    }
    if n == B_sem_unlink {
        return host(libc::unlink(hp.as_ptr().cast()));
    }
    libc::mkdir(hdir.as_ptr(), 0o777);
    let oflag = a[1] as c_int;
    let create = oflag & d::O_CREAT_ != 0;
    let exclusive = create && oflag & d::O_EXCL_ != 0;
    let flags = libc::O_RDWR | libc::O_CLOEXEC;
    let fd = libc::open(hp.as_ptr().cast(), flags);
    if fd >= 0 && exclusive {
        libc::close(fd);
        return Sys::fail(d::EEXIST_);
    }
    if fd >= 0 || !create || errno() != libc::ENOENT {
        return host(fd);
    }

    // Each caller initializes its own counter before publishing it. Use a short
    // sibling name so that even a full-length semaphore can be created.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut tmp = [0u8; path::kMax];
    for _ in 0..256 {
        let n = libc::snprintf(
            tmp.as_mut_ptr().cast(),
            tmp.len(),
            c"%s/.sem-%d-%llu".as_ptr(),
            hdir.as_ptr(),
            libc::getpid(),
            NEXT.fetch_add(1, Relaxed) as libc::c_ulonglong,
        );
        if n < 0 || n as usize >= tmp.len() {
            return Sys::fail(d::ENAMETOOLONG_);
        }
        let fd = libc::open(tmp.as_ptr().cast(), flags | libc::O_CREAT | libc::O_EXCL, 0o666 as libc::c_uint);
        if fd < 0 {
            if errno() == libc::EEXIST {
                continue;
            }
            return host(fd);
        }
        let value = (a[3] as u32).to_ne_bytes();
        let written = libc::pwrite(fd, value.as_ptr().cast(), value.len(), 0);
        // Android policy disallows hard links here. RENAME_NOREPLACE selects
        // the one creator whose fully initialized file becomes visible.
        let error = if written != value.len() as isize {
            if written < 0 {
                errno()
            } else {
                libc::EIO
            }
        } else if libc::ftruncate(fd, 4096) != 0
            || libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                tmp.as_ptr(),
                libc::AT_FDCWD,
                hp.as_ptr(),
                1u32, // RENAME_NOREPLACE
            ) != 0
        {
            errno()
        } else {
            return host(fd);
        };
        libc::close(fd);
        libc::unlink(tmp.as_ptr().cast());
        if error == libc::EEXIST && !exclusive {
            return host(libc::open(hp.as_ptr().cast(), flags));
        }
        return Sys::fail(d::err(error));
    }
    Sys::fail(d::EIO_)
}

unsafe fn do_sem_op(n: c_int, a: &[u64]) -> Sys {
    let m = libc::mmap(null_mut(), 4096, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, a[0] as c_int, 0);
    if m == libc::MAP_FAILED {
        return Sys::fail(d::EINVAL_);
    }
    let w = &*(m as *const AtomicU32);
    let res = if n == B_sem_post {
        w.fetch_add(1, SeqCst);
        // This word counts permits. wake_all would increment it again as a sequence number.
        shm::futex_wake_all(w);
        Sys::ok(0)
    } else {
        loop {
            let v = w.load(SeqCst);
            if v > 0 {
                if w.compare_exchange_weak(v, v - 1, SeqCst, SeqCst).is_ok() {
                    break Sys::ok(0);
                }
            } else if n == B_sem_trywait {
                break Sys::fail(d::EAGAIN_);
            } else if crate::signals::thread_ending() {
                break Sys::fail(d::EINTR_);
            } else {
                shm::wait(w, 0, -1, None);
            }
        }
    };
    libc::munmap(m, 4096);
    res
}

unsafe fn do_setid(n: c_int, a: &[u64]) -> Sys {
    // XNU's rules: the superuser sets any id (setuid/setgid set all three); others
    // only switch between their real and saved ids.
    let gid = matches!(n, B_setgid | B_setegid | B_setregid);
    let (ok, cr) = proc::change_ids(|cr| {
        let root = cr.euid == 0;
        let (r, e, sv) =
            if gid { (&mut cr.rgid, &mut cr.egid, &mut cr.svgid) } else { (&mut cr.ruid, &mut cr.euid, &mut cr.svuid) };
        let allowed = |v: u32, r: u32, sv: u32| root || v == r || v == sv;
        let v = a[0] as u32;
        if matches!(n, B_setreuid | B_setregid) {
            let nr = a[0] as u32;
            let ne = a[1] as u32;
            if (nr != u32::MAX && !allowed(nr, *r, *sv)) || (ne != u32::MAX && !allowed(ne, *r, *sv)) {
                false
            } else {
                if nr != u32::MAX {
                    *r = nr;
                }
                if ne != u32::MAX {
                    *e = ne;
                }
                if nr != u32::MAX || (ne != u32::MAX && ne != *r) {
                    *sv = *e;
                }
                true
            }
        } else if !allowed(v, *r, *sv) {
            false
        } else {
            if matches!(n, B_seteuid | B_setegid) || !root {
                *e = v;
            } else {
                *r = v;
                *e = v;
                *sv = v;
            }
            true
        }
    });
    if !ok {
        return Sys::fail(d::EPERM_);
    }
    ilog!(kTrap, "  cred uid %u/%u/%u gid %u/%u/%u", cr.ruid, cr.euid, cr.svuid, cr.rgid, cr.egid, cr.svgid);
    Sys::ok(0)
}
