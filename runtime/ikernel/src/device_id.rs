// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/device_id.h, kernel/device_id.cpp. Per-installation device identity persisted on the
//! writable Data volume (/private/var/db/idroid/device-identity) and shared by every kernel
//! consumer: IOKit / DeviceTree (serial, MLB, IOPlatformUUID, unique-chip-id, MAC addresses),
//! gethostuuid(), and network interface link addresses (en0).
//!
//! Never reads host hardware IMEI, serial numbers, or device identifiers.

use core::ffi::{c_char, c_int, CStr};
use core::sync::atomic::{AtomicBool, Ordering};
use std::ffi::CString;

use crate::global::{cbuf, Global};
use crate::path;
use crate::sys::{errno, set_errno};

const K_REL_PATH: &CStr = c"/private/var/db/idroid/device-identity";
const K_LOCK_REL_PATH: &CStr = c"/private/var/db/idroid/.device-identity.lock";
const K_SERIAL_FIRST: &[u8] = b"CDFGHJKMNP";
const K_SERIAL_CHARS: &[u8] = b"0123456789ACDEFGHJKLMNPQRTUVWXYZ";

const K_FALLBACK_UUID: [u8; 16] =
    [0x6B, 0x0E, 0x3C, 0x9A, 0x1D, 0x27, 0x4F, 0x2A, 0x9C, 0x11, 0xD2, 0x7A, 0x00, 0x00, 0x00, 0x01];
const K_FALLBACK_UUID_STR: &CStr = c"6B0E3C9A-1D27-4F2A-9C11-D27A00000001";
const K_FALLBACK_MAC_UUID: [u8; 16] =
    [0x6B, 0x0E, 0x3C, 0x9A, 0xDA, 0xC0, 0x4F, 0x2A, 0x9C, 0x11, 0xDA, 0xC0, 0x00, 0x00, 0x00, 0x01];
const K_FALLBACK_MAC_UUID_STR: &CStr = c"6B0E3C9A-DAC0-4F2A-9C11-DAC000000001";
const K_FALLBACK_MAC_WIFI: [u8; 6] = [0x02, 0xd2, 0x7a, 0x00, 0x00, 0x01];
const K_FALLBACK_MAC_BT: [u8; 6] = [0x02, 0xd2, 0x7a, 0x00, 0x00, 0x02];
const K_FALLBACK_MAC_ETH: [u8; 6] = [0x02, 0xd2, 0x7a, 0x00, 0x00, 0x03];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Data {
    pub serial: [u8; 33],     // uppercase ASCII alphanumeric (12 chars when generated), NUL-terminated
    pub mlb: [u8; 33],        // uppercase ASCII alphanumeric (17 chars when generated), NUL-terminated
    pub uuid_str: [u8; 37],   // uppercase RFC 4122 UUID string, NUL-terminated
    pub uuid_bytes: [u8; 16], // raw 16-byte UUID for gethostuuid()
    pub ecid: u64,            // non-zero 64-bit unique-chip-id
    pub mac_wifi: [u8; 6],    // LAA unicast Wi-Fi / en0 MAC
    pub mac_bt: [u8; 6],      // LAA unicast Bluetooth MAC
    pub mac_eth: [u8; 6],     // LAA unicast Ethernet MAC
}

impl Data {
    pub const fn zeroed() -> Self {
        Self {
            serial: [0; 33],
            mlb: [0; 33],
            uuid_str: [0; 37],
            uuid_bytes: [0; 16],
            ecid: 0,
            mac_wifi: [0; 6],
            mac_bt: [0; 6],
            mac_eth: [0; 6],
        }
    }
}

impl Default for Data {
    fn default() -> Self {
        Self::zeroed()
    }
}

static G_DATA: Global<Data> = Global::new(Data::zeroed());
static G_ACTIVE: AtomicBool = AtomicBool::new(false);
static G_READ_FAILED: AtomicBool = AtomicBool::new(false);

fn fill_random(dst: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < dst.len() {
        // SAFETY: getrandom writes at most dst.len() - done bytes into dst[done..].
        let n = unsafe { libc::getrandom(dst.as_mut_ptr().add(done).cast(), dst.len() - done, 0) };
        if n > 0 {
            done += n as usize;
            continue;
        }
        if n < 0 && errno() == libc::EINTR {
            continue;
        }
        break;
    }
    if done == dst.len() {
        return true;
    }
    // SAFETY: plain /dev/urandom open/read/close fallback.
    let fd = unsafe { libc::open(c"/dev/urandom".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    while done < dst.len() {
        let n = unsafe { libc::read(fd, dst.as_mut_ptr().add(done).cast(), dst.len() - done) };
        if n > 0 {
            done += n as usize;
            continue;
        }
        if n < 0 && errno() == libc::EINTR {
            continue;
        }
        unsafe { libc::close(fd) };
        return false;
    }
    unsafe { libc::close(fd) };
    true
}

fn random_choice(alphabet: &[u8]) -> Option<u8> {
    let count = alphabet.len() as u32;
    let limit = 256u32 - (256u32 % count);
    let mut b = [0u8; 1];
    loop {
        if !fill_random(&mut b) {
            return None;
        }
        if u32::from(b[0]) < limit {
            return Some(alphabet[(u32::from(b[0]) % count) as usize]);
        }
    }
}

fn generate_alpha_code(len: usize, dst: &mut [u8]) -> bool {
    let Some(first) = random_choice(K_SERIAL_FIRST) else { return false };
    dst[0] = first;
    for slot in &mut dst[1..len] {
        let Some(ch) = random_choice(K_SERIAL_CHARS) else { return false };
        *slot = ch;
    }
    dst[len] = 0;
    true
}

fn format_uuid(b: &[u8; 16], out: &mut [u8; 37]) {
    let s = format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    );
    out[..36].copy_from_slice(s.as_bytes());
    out[36] = 0;
}

fn generate_uuid_v4(bytes: &mut [u8; 16], out: &mut [u8; 37]) -> bool {
    if !fill_random(bytes) {
        return false;
    }
    bytes[6] = (bytes[6] & 0x0F) | 0x40; // RFC 4122 version 4
    bytes[8] = (bytes[8] & 0x3F) | 0x80; // RFC 4122 variant 1
    format_uuid(bytes, out);
    true
}

fn hex_val(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'A'..=b'F' => Some(c - b'A' + 10),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

fn parse_code(s: &[u8], dst: &mut [u8]) -> bool {
    if s.is_empty() || s.len() >= dst.len() {
        return false;
    }
    for (i, &c) in s.iter().enumerate() {
        if !c.is_ascii_alphanumeric() {
            return false;
        }
        dst[i] = c.to_ascii_uppercase();
    }
    dst[s.len()] = 0;
    true
}

fn parse_uuid(s: &[u8], bytes: &mut [u8; 16], str_out: &mut [u8; 37]) -> bool {
    if s.len() != 36 {
        return false;
    }
    let mut bi = 0usize;
    let mut all_zero = true;
    let mut i = 0usize;
    while i < 36 {
        if matches!(i, 8 | 13 | 18 | 23) {
            if s[i] != b'-' {
                return false;
            }
            i += 1;
            continue;
        }
        let (Some(hi), Some(lo)) = (hex_val(s[i]), hex_val(s[i + 1])) else { return false };
        if bi >= 16 {
            return false;
        }
        let v = (hi << 4) | lo;
        bytes[bi] = v;
        bi += 1;
        if v != 0 {
            all_zero = false;
        }
        i += 2;
    }
    if bi != 16 || all_zero {
        return false;
    }
    format_uuid(bytes, str_out);
    true
}

fn parse_ecid(s: &[u8]) -> Option<u64> {
    if s.is_empty() || s.len() > 16 {
        return None;
    }
    let mut v = 0u64;
    for &c in s {
        v = (v << 4) | u64::from(hex_val(c)?);
    }
    (v != 0).then_some(v)
}

fn parse_mac(s: &[u8], out: &mut [u8; 6]) -> bool {
    if s.len() != 17 {
        return false;
    }
    let mut all_zero = true;
    for i in 0..6 {
        if i > 0 && s[i * 3 - 1] != b':' {
            return false;
        }
        let (Some(hi), Some(lo)) = (hex_val(s[i * 3]), hex_val(s[i * 3 + 1])) else { return false };
        out[i] = (hi << 4) | lo;
        if out[i] != 0 {
            all_zero = false;
        }
    }
    !all_zero && (out[0] & 0x01) == 0 // reject zero / multicast
}

fn trim(mut s: &[u8]) -> &[u8] {
    while let Some(&b) = s.first() {
        if matches!(b, b' ' | b'\t' | b'\r') {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&b) = s.last() {
        if matches!(b, b' ' | b'\t' | b'\r') {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn ensure_dir(dir: &CStr) -> bool {
    // SAFETY: plain stat/mkdir/chmod on NUL-terminated path.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::stat(dir.as_ptr(), &mut st) == 0 {
            return (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
        }
        if libc::mkdir(dir.as_ptr(), 0o755) != 0 && errno() != libc::EEXIST {
            return false;
        }
        libc::chmod(dir.as_ptr(), 0o755);
        true
    }
}

fn write_file_atomic(dst: &CStr, data: &[u8]) -> bool {
    let mut tmp = dst.to_bytes().to_vec();
    tmp.extend_from_slice(b".tmp.XXXXXX\0");
    // SAFETY: tmp is a mutable NUL-terminated template ending in XXXXXX.
    let fd = unsafe { libc::mkstemp(tmp.as_mut_ptr().cast::<c_char>()) };
    if fd < 0 {
        return false;
    }
    // SAFETY: fd is an open temporary file; tmp is NUL-terminated.
    unsafe {
        libc::fchmod(fd, 0o644);
        let mut off = 0usize;
        while off < data.len() {
            let w = libc::write(fd, data.as_ptr().add(off).cast(), data.len() - off);
            if w < 0 {
                if errno() == libc::EINTR {
                    continue;
                }
                let err = errno();
                libc::close(fd);
                libc::unlink(tmp.as_ptr().cast());
                set_errno(err);
                return false;
            }
            off += w as usize;
        }
        let synced = libc::fsync(fd) == 0;
        let sync_err = if synced { 0 } else { errno() };
        let closed = libc::close(fd) == 0;
        let close_err = if closed { 0 } else { errno() };
        if !synced || !closed {
            libc::unlink(tmp.as_ptr().cast());
            set_errno(if !synced { sync_err } else { close_err });
            return false;
        }
        if libc::rename(tmp.as_ptr().cast(), dst.as_ptr()) != 0 {
            let err = errno();
            libc::unlink(tmp.as_ptr().cast());
            set_errno(err);
            return false;
        }
    }
    true
}

fn ensure_xart_gigalocker(uuid: &CStr) {
    let mut xarts_dir = [0u8; path::kMax];
    if path::resolve(c"/private/xarts", true, &mut xarts_dir, None, None) != 0 {
        return;
    }
    // SAFETY: plain stat/open/fchmod/close on NUL-terminated host paths.
    unsafe {
        let mut st: libc::stat = core::mem::zeroed();
        if libc::stat(xarts_dir.as_ptr().cast(), &mut st) != 0 || (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return;
        }
        let mut gl_path = cbuf(&xarts_dir).to_bytes().to_vec();
        gl_path.push(b'/');
        gl_path.extend_from_slice(uuid.to_bytes());
        gl_path.extend_from_slice(b".gl\0");
        let fd = libc::open(gl_path.as_ptr().cast(), libc::O_CREAT | libc::O_WRONLY | libc::O_CLOEXEC, 0o644);
        if fd >= 0 {
            libc::fchmod(fd, 0o644);
            libc::close(fd);
        }
    }
}

pub fn generate() -> Option<Data> {
    let mut d = Data::zeroed();
    if !generate_alpha_code(12, &mut d.serial) {
        return None;
    }
    if !generate_alpha_code(17, &mut d.mlb) {
        return None;
    }
    if !generate_uuid_v4(&mut d.uuid_bytes, &mut d.uuid_str) {
        return None;
    }
    loop {
        let mut eb = [0u8; 8];
        if !fill_random(&mut eb) {
            return None;
        }
        let mut v = 0u64;
        for (i, &b) in eb[..6].iter().enumerate() {
            v |= u64::from(b) << (i * 8);
        }
        if v != 0 {
            d.ecid = v;
            break;
        }
    }
    loop {
        if !fill_random(&mut d.mac_wifi) {
            return None;
        }
        d.mac_wifi[0] = (d.mac_wifi[0] & 0xFC) | 0x02; // locally administered, unicast
        if d.mac_wifi[1..].iter().any(|&b| b != 0) {
            break;
        }
    }
    d.mac_bt = d.mac_wifi;
    d.mac_bt[5] = d.mac_wifi[5].wrapping_add(1);
    d.mac_eth = d.mac_wifi;
    d.mac_eth[5] = d.mac_wifi[5].wrapping_add(2);
    Some(d)
}

pub fn format(id: &Data) -> String {
    format!(
        "serial={}\nmlb={}\nuuid={}\necid={:016X}\nmac_wifi={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}\nmac_bt={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}\nmac_eth={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}\n",
        cbuf(&id.serial).to_string_lossy(),
        cbuf(&id.mlb).to_string_lossy(),
        cbuf(&id.uuid_str).to_string_lossy(),
        id.ecid,
        id.mac_wifi[0], id.mac_wifi[1], id.mac_wifi[2], id.mac_wifi[3], id.mac_wifi[4], id.mac_wifi[5],
        id.mac_bt[0], id.mac_bt[1], id.mac_bt[2], id.mac_bt[3], id.mac_bt[4], id.mac_bt[5],
        id.mac_eth[0], id.mac_eth[1], id.mac_eth[2], id.mac_eth[3], id.mac_eth[4], id.mac_eth[5],
    )
}

pub fn parse(text: &[u8]) -> Option<Data> {
    let mut d = Data::zeroed();
    let (mut have_serial, mut have_mlb, mut have_uuid, mut have_ecid) = (false, false, false, false);
    let (mut have_wifi, mut have_bt, mut have_eth) = (false, false, false);

    for raw_line in text.split(|&b| b == b'\n') {
        let line = trim(raw_line);
        if line.is_empty() || line[0] == b'#' {
            continue;
        }
        let Some(eq) = line.iter().position(|&b| b == b'=') else { continue };
        let k = trim(&line[..eq]);
        let v = trim(&line[eq + 1..]);
        match k {
            b"serial" => {
                if !parse_code(v, &mut d.serial) {
                    return None;
                }
                have_serial = true;
            }
            b"mlb" => {
                if !parse_code(v, &mut d.mlb) {
                    return None;
                }
                have_mlb = true;
            }
            b"uuid" => {
                if !parse_uuid(v, &mut d.uuid_bytes, &mut d.uuid_str) {
                    return None;
                }
                have_uuid = true;
            }
            b"ecid" => {
                d.ecid = parse_ecid(v)?;
                have_ecid = true;
            }
            b"mac_wifi" => {
                if !parse_mac(v, &mut d.mac_wifi) {
                    return None;
                }
                have_wifi = true;
            }
            b"mac_bt" => {
                if !parse_mac(v, &mut d.mac_bt) {
                    return None;
                }
                have_bt = true;
            }
            b"mac_eth" => {
                if !parse_mac(v, &mut d.mac_eth) {
                    return None;
                }
                have_eth = true;
            }
            _ => {}
        }
    }
    (have_serial && have_mlb && have_uuid && have_ecid && have_wifi && have_bt && have_eth).then_some(d)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadStatus {
    Ok,
    NotFound,
    Malformed,
    IoError,
}

fn load_file(file_path: &CStr) -> (LoadStatus, Data) {
    // SAFETY: plain open/read/close on NUL-terminated path.
    unsafe {
        let fd = libc::open(file_path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            let st = if errno() == libc::ENOENT { LoadStatus::NotFound } else { LoadStatus::IoError };
            return (st, Data::zeroed());
        }
        let mut buf = [0u8; 4096];
        let mut total = 0usize;
        loop {
            if total == buf.len() {
                libc::close(fd);
                return (LoadStatus::Malformed, Data::zeroed());
            }
            let n = libc::read(fd, buf.as_mut_ptr().add(total).cast(), buf.len() - total);
            if n > 0 {
                total += n as usize;
                continue;
            }
            if n == 0 {
                break;
            }
            if errno() == libc::EINTR {
                continue;
            }
            let err = errno();
            libc::close(fd);
            set_errno(err);
            return (LoadStatus::IoError, Data::zeroed());
        }
        libc::close(fd);
        if total == 0 {
            return (LoadStatus::Malformed, Data::zeroed());
        }
        match parse(&buf[..total]) {
            Some(d) => (LoadStatus::Ok, d),
            None => (LoadStatus::Malformed, Data::zeroed()),
        }
    }
}

fn acquire_lock(lock_path: &CStr) -> c_int {
    // SAFETY: plain open/fchmod/flock on NUL-terminated path.
    unsafe {
        let fd = libc::open(lock_path.as_ptr(), libc::O_CREAT | libc::O_RDWR | libc::O_CLOEXEC, 0o644);
        if fd < 0 {
            return -1;
        }
        libc::fchmod(fd, 0o644);
        while libc::flock(fd, libc::LOCK_EX) != 0 {
            if errno() == libc::EINTR {
                continue;
            }
            let err = errno();
            libc::close(fd);
            set_errno(err);
            return -1;
        }
        fd
    }
}

fn release_lock(fd: c_int) {
    if fd < 0 {
        return;
    }
    // SAFETY: fd is an open lock file descriptor.
    unsafe {
        libc::flock(fd, libc::LOCK_UN);
        libc::close(fd);
    }
}

/// Loads `<root>/private/var/db/idroid/device-identity`, generating and atomically persisting
/// a fresh clean-room identity if absent or confirmed malformed (only when `<root>/private/var`
/// exists). Call once at startup before the first fork.
pub fn init() {
    let mut created = false;
    init_with(Some(&mut created));
}

pub fn init_with(mut created: Option<&mut bool>) {
    if let Some(flag) = created.as_deref_mut() {
        *flag = false;
    }
    G_ACTIVE.store(false, Ordering::Release);
    G_READ_FAILED.store(false, Ordering::Release);
    // SAFETY: called single-threaded at startup (or serialized in tests).
    unsafe { *G_DATA.get() = Data::zeroed() };

    let mut hp = [0u8; path::kMax];
    if path::resolve(K_REL_PATH, true, &mut hp, None, None) != 0 {
        return;
    }
    let hp_c = cbuf(&hp);

    let (st, loaded) = load_file(hp_c);
    if st == LoadStatus::Ok {
        unsafe { *G_DATA.get() = loaded };
        G_ACTIVE.store(true, Ordering::Release);
        ensure_xart_gigalocker(cbuf(&loaded.uuid_str));
        return;
    }
    if st == LoadStatus::IoError {
        G_READ_FAILED.store(true, Ordering::Release);
        logf!("ikernel: cannot read device identity at %s (errno %d); preserving file", hp_c.as_ptr(), errno());
        return;
    }

    // Only create a persisted identity when the root actually has a Data volume (/private/var).
    let mut var_dir = [0u8; path::kMax];
    if path::resolve(c"/private/var", true, &mut var_dir, None, None) != 0 {
        return;
    }
    let mut vst: libc::stat = unsafe { core::mem::zeroed() };
    if unsafe { libc::stat(var_dir.as_ptr().cast(), &mut vst) } != 0 || (vst.st_mode & libc::S_IFMT) != libc::S_IFDIR {
        return;
    }

    let mut db_dir = [0u8; path::kMax];
    let mut idroid_dir = [0u8; path::kMax];
    let mut lock_path = [0u8; path::kMax];
    if path::resolve(c"/private/var/db", true, &mut db_dir, None, None) != 0
        || path::resolve(c"/private/var/db/idroid", true, &mut idroid_dir, None, None) != 0
        || path::resolve(K_LOCK_REL_PATH, true, &mut lock_path, None, None) != 0
        || !ensure_dir(cbuf(&db_dir))
        || !ensure_dir(cbuf(&idroid_dir))
    {
        logf!("ikernel: cannot prepare device identity directory under %s; keeping legacy identity", var_dir.as_ptr());
        return;
    }

    let lock_fd = acquire_lock(cbuf(&lock_path));
    if lock_fd < 0 {
        logf!("ikernel: cannot lock %s (errno %d); keeping legacy identity", lock_path.as_ptr(), errno());
        return;
    }

    // Re-check under the lock so concurrent initializers reload the winning identity.
    let (st, loaded) = load_file(hp_c);
    if st == LoadStatus::Ok {
        release_lock(lock_fd);
        unsafe { *G_DATA.get() = loaded };
        G_ACTIVE.store(true, Ordering::Release);
        ensure_xart_gigalocker(cbuf(&loaded.uuid_str));
        return;
    }
    if st == LoadStatus::IoError {
        let err = errno();
        release_lock(lock_fd);
        G_READ_FAILED.store(true, Ordering::Release);
        logf!("ikernel: cannot read device identity at %s under lock (errno %d); preserving file", hp_c.as_ptr(), err);
        return;
    }

    let Some(fresh) = generate() else {
        let err = errno();
        release_lock(lock_fd);
        logf!(
            "ikernel: cannot generate device identity for %s (errno %d); keeping legacy identity",
            hp_c.as_ptr(),
            err
        );
        return;
    };
    let text = format(&fresh);
    if !write_file_atomic(hp_c, text.as_bytes()) {
        let err = errno();
        release_lock(lock_fd);
        logf!("ikernel: cannot persist device identity at %s (errno %d); keeping legacy identity", hp_c.as_ptr(), err);
        return;
    }

    release_lock(lock_fd);
    unsafe { *G_DATA.get() = fresh };
    G_ACTIVE.store(true, Ordering::Release);
    ensure_xart_gigalocker(cbuf(&fresh.uuid_str));
    if let Some(flag) = created {
        *flag = true;
    }
}

/// Invalidates MobileGestalt's on-disk cache when the active persisted identity differs from
/// the last identity applied to a normal boot (tracked beside root in device-identity.applied).
pub fn sync_mobilegestalt_cache(root: &CStr) -> bool {
    if !active() || root.is_empty() {
        return false;
    }
    let mut d = root.to_bytes().to_vec();
    while d.len() > 1 && d.last() == Some(&b'/') {
        d.pop();
    }
    if let Some(slash) = d.iter().rposition(|&b| b == b'/') {
        d.truncate(if slash != 0 { slash } else { 1 });
    } else {
        d = b".".to_vec();
    }
    let mut marker = if d == b"/" { Vec::new() } else { d };
    marker.extend_from_slice(b"/device-identity.applied");
    let Ok(marker_c) = CString::new(marker.clone()) else { return false };

    let data = get();
    let want = format!("{} {}\n", cbuf(&data.serial).to_string_lossy(), cbuf(&data.uuid_str).to_string_lossy());
    if let Ok(last) = std::fs::read_to_string(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&marker)) {
        if last == want {
            return false;
        }
    }

    let mut cache = root.to_bytes().to_vec();
    cache.extend_from_slice(
        b"/private/var/containers/Shared/SystemGroup/systemgroup.com.apple.mobilegestaltcache/Library/Caches/com.apple.MobileGestalt.plist",
    );
    let Ok(cache_c) = CString::new(cache) else { return false };
    // SAFETY: cache_c is a valid NUL-terminated path.
    let unlinked = unsafe { libc::unlink(cache_c.as_ptr()) == 0 || errno() == libc::ENOENT };
    if unlinked {
        return write_file_atomic(&marker_c, want.as_bytes());
    }
    false
}

#[cfg(test)]
pub fn reset_for_test() {
    G_ACTIVE.store(false, Ordering::Release);
    G_READ_FAILED.store(false, Ordering::Release);
    // SAFETY: test-only reset.
    unsafe { *G_DATA.get() = Data::zeroed() };
}

pub fn active() -> bool {
    G_ACTIVE.load(Ordering::Acquire)
}

pub fn read_failed() -> bool {
    G_READ_FAILED.load(Ordering::Acquire)
}

pub fn get() -> &'static Data {
    // SAFETY: initialized once at startup before the first fork.
    unsafe { &*G_DATA.get() }
}

pub fn serial(is_mac: bool, is_pad: bool) -> &'static CStr {
    if active() {
        return cbuf(&get().serial);
    }
    if is_mac {
        c"C02MAC00IDRD"
    } else if is_pad {
        c"F2LXJ0NN0J31"
    } else {
        c"F2LXJ0NN0D27"
    }
}

pub fn mlb() -> &'static CStr {
    if active() {
        cbuf(&get().mlb)
    } else {
        c"C07D27000000000AB"
    }
}

pub fn uuid_str(is_mac: bool) -> &'static CStr {
    if active() {
        cbuf(&get().uuid_str)
    } else if is_mac {
        K_FALLBACK_MAC_UUID_STR
    } else {
        K_FALLBACK_UUID_STR
    }
}

pub fn uuid_bytes(is_mac: bool) -> &'static [u8; 16] {
    if active() {
        &get().uuid_bytes
    } else if is_mac {
        &K_FALLBACK_MAC_UUID
    } else {
        &K_FALLBACK_UUID
    }
}

pub fn ecid() -> u64 {
    if active() {
        get().ecid
    } else {
        0x001A2B3C4D5E6F70
    }
}

pub fn mac_wifi() -> &'static [u8; 6] {
    if active() {
        &get().mac_wifi
    } else {
        &K_FALLBACK_MAC_WIFI
    }
}

pub fn mac_bt() -> &'static [u8; 6] {
    if active() {
        &get().mac_bt
    } else {
        &K_FALLBACK_MAC_BT
    }
}

pub fn mac_eth() -> &'static [u8; 6] {
    if active() {
        &get().mac_eth
    } else {
        &K_FALLBACK_MAC_ETH
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;
    use std::sync::Mutex;

    static TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn generate_format_and_parse_round_trip() {
        let id = generate().expect("generate identity");
        assert_eq!(cbuf(&id.serial).to_bytes().len(), 12);
        assert_eq!(cbuf(&id.mlb).to_bytes().len(), 17);
        assert_eq!(cbuf(&id.uuid_str).to_bytes().len(), 36);
        assert_eq!(id.uuid_bytes[6] & 0xF0, 0x40);
        assert_eq!(id.uuid_bytes[8] & 0xC0, 0x80);
        assert_ne!(id.ecid, 0);
        assert_eq!(id.mac_wifi[0] & 0x03, 0x02); // LAA unicast
        let text = format(&id);
        let parsed = parse(text.as_bytes()).expect("parse formatted identity");
        assert_eq!(parsed, id);
    }

    #[test]
    fn persisted_uuid_is_stable_across_reboots_and_distinct_from_fallback() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        reset_for_test();
        assert!(!active());
        assert_eq!(uuid_bytes(false), &K_FALLBACK_UUID);
        assert_eq!(uuid_bytes(true), &K_FALLBACK_MAC_UUID);
        assert_ne!(uuid_bytes(false), uuid_bytes(true));

        let dir = std::env::temp_dir().join(format!("ikernel-device-id-{}", std::process::id()));
        let root = dir.join("rootfs");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(root.join("private/var")).unwrap();
        let root_c = CString::new(root.as_os_str().as_bytes()).unwrap();
        path::set_root(&root_c);

        let mut created = false;
        init_with(Some(&mut created));
        assert!(created);
        assert!(active());
        let first_uuid = *uuid_bytes(true);
        let first_serial = serial(true, false).to_owned();
        let first_ecid = ecid();
        assert_eq!(uuid_bytes(false), &first_uuid);

        // Second boot against the same root reloads the exact same persisted identity.
        reset_for_test();
        let mut created2 = true;
        init_with(Some(&mut created2));
        assert!(!created2);
        assert!(active());
        assert_eq!(*uuid_bytes(true), first_uuid);
        assert_eq!(serial(true, false), first_serial.as_c_str());
        assert_eq!(ecid(), first_ecid);

        // MobileGestalt cache invalidation triggers once for a new identity, then stays clean.
        let cache = root.join(
            "private/var/containers/Shared/SystemGroup/systemgroup.com.apple.mobilegestaltcache/Library/Caches/com.apple.MobileGestalt.plist",
        );
        std::fs::create_dir_all(cache.parent().unwrap()).unwrap();
        std::fs::write(&cache, b"old-gestalt").unwrap();
        assert!(sync_mobilegestalt_cache(&root_c));
        assert!(!cache.exists());
        std::fs::write(&cache, b"fresh-gestalt").unwrap();
        assert!(!sync_mobilegestalt_cache(&root_c));
        assert!(cache.exists());

        reset_for_test();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
