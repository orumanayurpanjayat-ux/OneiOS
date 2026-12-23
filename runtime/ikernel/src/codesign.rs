// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/codesign.cpp (G7). Code signatures of guest executables: the identifier, team ID and entitlements from the
//! Mach-O's embedded signature (LC_CODE_SIGNATURE superblob), for csops. These are guest compatibility
//! categories. The loader does not verify CMS or use them to authorize host operations.

use core::ffi::{c_int, CStr};

use crate::darwin as d;
use crate::global::{cbuf, copy_cstr, cstrlen, find, Global};
use crate::lock::{Hold, Lock};
use crate::trap::{Ctx, Sys};
use crate::{path, proc};

fn be32(p: &[u8]) -> u32 {
    (u32::from(p[0]) << 24) | (u32::from(p[1]) << 16) | (u32::from(p[2]) << 8) | u32::from(p[3])
}
fn le32(p: &[u8]) -> u32 {
    u32::from_le_bytes([p[0], p[1], p[2], p[3]])
}
/// be32 at off in b, 0 past its end (the C++ reads whatever follows there).
fn be32_at(b: &[u8], off: usize) -> u32 {
    if off.checked_add(4).is_some_and(|e| e <= b.len()) {
        be32(&b[off..])
    } else {
        0
    }
}

/// Minimal SHA-256 (FIPS 180-4) for computing CS_OPS_CDHASH from CodeDirectory blobs.
fn sha256(data: &[u8], out: &mut [u8; 32]) {
    const kK: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
        0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
        0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
        0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
        0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
        0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
        0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let compress = |h: &mut [u32; 8], blk: &[u8]| {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = be32(&blk[i * 4..]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut dd, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let S1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(S1).wrapping_add(ch).wrapping_add(kK[i]).wrapping_add(w[i]);
            let S0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = S0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = dd.wrapping_add(t1);
            dd = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, v) in h.iter_mut().zip([a, b, c, dd, e, f, g, hh]) {
            *x = x.wrapping_add(v);
        }
    };
    let len = data.len();
    let mut off = 0;
    while off + 64 <= len {
        compress(&mut h, &data[off..off + 64]);
        off += 64;
    }
    let mut tail = [0u8; 128];
    let rem = len - off;
    tail[..rem].copy_from_slice(&data[off..]);
    tail[rem] = 0x80;
    let total = if rem < 56 { 64 } else { 128 };
    let bits = (len as u64).wrapping_mul(8);
    for i in 0..8 {
        tail[total - 1 - i] = (bits >> (i * 8)) as u8;
    }
    compress(&mut h, &tail[..64]);
    if total == 128 {
        compress(&mut h, &tail[64..]);
    }
    for i in 0..8 {
        out[i * 4..i * 4 + 4].copy_from_slice(&h[i].to_be_bytes());
    }
}

struct Sig {
    hash: u32,
    path: [u8; 512],
    ident: [u8; 256],
    team: [u8; 64],
    cd_flags: u32,
    slice_offset: u64,
    cdhash: [u8; 20],
    has_cdhash: bool,
    superblob: Vec<u8>, // CS_SuperBlob (0xfade0cc0) for CS_OPS_BLOB
    ents: Vec<u8>,      // XML entitlements blob, with its header
    der: Vec<u8>,       // DER entitlements blob, with its header
}

impl Sig {
    const fn new() -> Self {
        Sig {
            hash: 0,
            path: [0; 512],
            ident: [0; 256],
            team: [0; 64],
            cd_flags: 0,
            slice_offset: 0,
            cdhash: [0; 20],
            has_cdhash: false,
            superblob: Vec::new(),
            ents: Vec::new(),
            der: Vec::new(),
        }
    }
}

const kCache: usize = 512;
static g_sig_mu: Lock = Lock::new();
struct Cache {
    sigs: [Sig; kCache],
    next: usize,
    count: usize,
}
static g_cache: Global<Cache> = Global::new(Cache { sigs: [const { Sig::new() }; kCache], next: 0, count: 0 });

fn path_hash(s: &CStr) -> u32 {
    let mut h: u32 = 2166136261;
    for &p in s.to_bytes() {
        h = (h ^ u32::from(p)).wrapping_mul(16777619);
    }
    h
}

/// pread that reports only a full read (the C++ compares the count with n).
fn pread_full(fd: c_int, buf: &mut [u8], off: u64) -> bool {
    // SAFETY: buf is writable for its length.
    let r = unsafe { libc::pread(fd, buf.as_mut_ptr().cast(), buf.len(), off as libc::off_t) };
    r == buf.len() as isize
}

/// The C string at off in b (up to its NUL or b's end).
fn cstr_at(b: &[u8], off: usize) -> &[u8] {
    let s = &b[off.min(b.len())..];
    &s[..cstrlen(s)]
}

/// Reads the signature of a (thin or fat) arm64e Mach-O.
fn load(guest_path: &CStr, s: &mut Sig) -> bool {
    let mut hp = [0u8; path::kMax];
    if path::resolve(guest_path, true, &mut hp, None, None) != 0 {
        return false;
    }
    // SAFETY: hp is NUL-terminated by resolve.
    let fd = unsafe { libc::open(hp.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    let mut h = [0u8; 32];
    let mut base: u64 = 0;
    let mut ok = false;
    if pread_full(fd, &mut h, 0) && be32(&h) == 0xCAFEBABE {
        // fat: pick arm64
        let n = be32(&h[4..]);
        let mut i = 0;
        while i < n && i < 8 {
            let mut a = [0u8; 20];
            if !pread_full(fd, &mut a, 8 + u64::from(i) * 20) {
                break;
            }
            if be32(&a) == 0x0100000C {
                base = u64::from(be32(&a[8..]));
                if (be32(&a[4..]) & 0xff) == 2 {
                    break;
                }
            }
            i += 1;
        }
        // SAFETY: h holds 32 bytes.
        unsafe { libc::pread(fd, h.as_mut_ptr().cast(), 32, base as libc::off_t) };
    }
    if le32(&h) == 0xFEEDFACF {
        s.slice_offset = base;
        let ncmds = le32(&h[16..]);
        let sz = le32(&h[20..]) as usize;
        let mut cmds = vec![0u8; sz];
        if pread_full(fd, &mut cmds, base + 32) {
            let mut off = 0usize;
            let mut i = 0;
            while i < ncmds && off + 8 <= sz {
                let cmd = le32(&cmds[off..]);
                let csz = le32(&cmds[off + 4..]) as usize;
                if cmd == 0x1d && off + 16 <= sz {
                    // LC_CODE_SIGNATURE
                    let dataoff = u64::from(le32(&cmds[off + 8..]));
                    let datasize = le32(&cmds[off + 12..]) as usize;
                    let mut blob = vec![0u8; datasize];
                    if pread_full(fd, &mut blob, base + dataoff) && datasize >= 12 && be32(&blob) == 0xfade0cc0 {
                        let slen = be32(&blob[4..]) as usize;
                        if slen >= 12 && slen <= datasize {
                            s.superblob = blob[..slen].to_vec();
                        }
                        let count = be32(&blob[8..]);
                        let mut best_sha256 = false;
                        for k in 0..count as usize {
                            let typ = be32_at(&blob, 12 + k * 8);
                            let boff = be32_at(&blob, 16 + k * 8) as usize;
                            if boff + 8 > datasize {
                                continue;
                            }
                            let magic = be32(&blob[boff..]);
                            let blen = be32(&blob[boff + 4..]) as usize;
                            if boff + blen > datasize {
                                continue;
                            }
                            let b = &blob[boff..boff + blen];
                            if magic == 0xfade0c02 && (typ == 0 || (0x1000..0x1005).contains(&typ)) {
                                let htype = if blen > 37 { b[37] } else { 0 };
                                if typ == 0 {
                                    let version = be32_at(b, 8);
                                    s.cd_flags = be32_at(b, 12);
                                    let ioff = be32_at(b, 20) as usize;
                                    if ioff < blen {
                                        copy_cstr(&mut s.ident, cstr_at(b, ioff));
                                    }
                                    if version >= 0x20200 {
                                        let toff = be32_at(b, 48) as usize;
                                        if toff != 0 && toff < blen {
                                            copy_cstr(&mut s.team, cstr_at(b, toff));
                                        }
                                    }
                                    ok = true;
                                }
                                if htype == 2 && (!s.has_cdhash || !best_sha256) {
                                    let mut digest = [0u8; 32];
                                    sha256(b, &mut digest);
                                    s.cdhash.copy_from_slice(&digest[..20]);
                                    s.has_cdhash = true;
                                    best_sha256 = true;
                                }
                            } else if magic == 0xfade7171 {
                                s.ents = b.to_vec();
                            } else if magic == 0xfade7172 {
                                s.der = b.to_vec();
                            }
                        }
                    }
                }
                off += csz;
                i += 1;
            }
        }
    }
    // SAFETY: fd is ours.
    unsafe { libc::close(fd) };
    ok
}

/// Under g_sig_mu.
fn sig_of(guest_path: &CStr) -> &'static Sig {
    // SAFETY: g_cache is only touched under g_sig_mu, which every caller holds.
    let c = unsafe { &mut *g_cache.get() };
    let h = path_hash(guest_path);
    for i in 0..c.count {
        if c.sigs[i].hash == h && cbuf(&c.sigs[i].path) == guest_path {
            return &c.sigs[i];
        }
    }
    let idx = c.next % kCache;
    c.next += 1;
    if c.count < kCache {
        c.count += 1;
    }
    let s = &mut c.sigs[idx];
    *s = Sig::new();
    s.hash = h;
    copy_cstr(&mut s.path, guest_path.to_bytes());
    load(guest_path, s);
    s
}

fn copy_token(start: &[u8], usize_: u64, uaddr: u64) -> c_int {
    let mut fake = [0u8; 8];
    if usize_ < 8 {
        return d::ERANGE_;
    }
    // SAFETY: uaddr is the guest's buffer of usize_ bytes (guest memory is this process's), as the C++ writes it.
    unsafe {
        if start.is_empty() {
            core::ptr::copy_nonoverlapping(fake.as_ptr(), uaddr as *mut u8, 8);
            return 0;
        }
        let length = start.len() as u32;
        if usize_ < u64::from(length) {
            fake[4..].copy_from_slice(&length.to_be_bytes());
            core::ptr::copy_nonoverlapping(fake.as_ptr(), uaddr as *mut u8, 8);
            return d::ERANGE_;
        }
        core::ptr::copy_nonoverlapping(start.as_ptr(), uaddr as *mut u8, start.len());
    }
    0
}

fn value_start<'a>(xml: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let needle = [b"<key>".as_slice(), key, b"</key>"].concat();
    let start = find(xml, &needle)?;
    Some(xml[start + needle.len()..].trim_ascii_start())
}

/// The guest App Sandbox accepts either a single string or an array.
/// Stop at the end of this value and keep the same 2 KiB whole-string
/// budget as iDroid, including one terminator per accepted string.
pub(crate) fn string_values(xml: &[u8], key: &[u8], mut visit: impl FnMut(&[u8])) {
    let Some(mut rest) = value_start(xml, key) else { return };
    let array = rest.starts_with(b"<array>");
    if array {
        rest = &rest[7..];
    }
    let mut remaining = 2048;
    while let Some(body) = rest.trim_ascii_start().strip_prefix(b"<string>") {
        let Some(len) = find(body, b"</string>") else { break };
        if len + 1 > remaining || body[..len].contains(&b'<') {
            break;
        }
        remaining -= len + 1;
        visit(&body[..len]);
        if !array {
            break;
        }
        rest = &body[len + 9..];
    }
}

pub(crate) fn bool_value(xml: &[u8], key: &[u8]) -> bool {
    value_start(xml, key).is_some_and(|v| v.starts_with(b"<true/>") || v.starts_with(b"<true />"))
}

/// Read all file grants under a single signature cache lookup. The callback
/// must not re-enter this cache or hold the process-table lock.
pub(crate) fn read_entitlements(exe: &CStr, visit: impl FnOnce(&[u8])) {
    let _lock = Hold::new(&g_sig_mu);
    if let Some(body) = sig_of(exe).ents.get(8..) {
        visit(body);
    }
}

/// The value of an entitlement in a program's signature, read from the XML form
/// (<key>NAME</key> followed by the value): "" when the entitlement is absent or false, the
/// text of its first string when it is a string or a list of strings, "true" otherwise.
/// out.len() is the C++ cap.
pub fn entitlement(guest_path: &CStr, key: &CStr, out: &mut [u8]) -> bool {
    out[0] = 0;
    let _lock = Hold::new(&g_sig_mu);
    let s = sig_of(guest_path);
    if s.ents.len() <= 8 {
        return false;
    }
    let mut want = [0u8; 200];
    // SAFETY: snprintf writes within want.
    let n = unsafe { libc::snprintf(want.as_mut_ptr().cast(), want.len(), c"<key>%s</key>".as_ptr(), key.as_ptr()) };
    let n = (n.max(0) as usize).min(want.len() - 1);
    let body = &s.ents[8..];
    let Some(at) = find(body, &want[..n]) else { return false };
    let end = s.ents.len();
    let mut p = 8 + at + n;
    let e = &s.ents;
    let skip = |p: &mut usize, tag: &[u8]| {
        while *p < end && matches!(e[*p], b' ' | b'\n' | b'\t' | b'\r') {
            *p += 1;
        }
        if end - *p < tag.len() || &e[*p..*p + tag.len()] != tag {
            return false;
        }
        *p += tag.len();
        true
    };
    if skip(&mut p, b"<false/>") {
        return false;
    }
    skip(&mut p, b"<array>");
    if skip(&mut p, b"<string>") {
        let mut len = find(&e[p..], b"</string>").unwrap_or(0);
        if len >= out.len() {
            len = out.len() - 1;
        }
        out[..len].copy_from_slice(&e[p..p + len]);
        out[len] = 0;
    } else {
        copy_cstr(out, b"true");
    }
    true
}

const CS_PLATFORM_BINARY: u32 = 0x0400_0000;
const CS_BASE: u32 = 0x1 | 0x100 | 0x200 | 0x800 | 0x1000 | 0x2000 | 0x4000 | 0x2000000 | 0x20000000;

fn system_binary(path: &[u8]) -> bool {
    let under = |dir: &[u8]| path.strip_prefix(dir).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"));
    (under(b"/System") && !under(b"/System/Volumes/Data"))
        || (under(b"/usr") && !under(b"/usr/local"))
        || under(b"/bin")
        || under(b"/sbin")
}

fn non_system_category(path: &[u8], sig: &Sig) -> u32 {
    let container = path.starts_with(b"/private/var/containers/Bundle/Application/")
        || path.starts_with(b"/var/containers/Bundle/Application/");
    let team = cbuf(&sig.team);
    if team == c"" && (!container || cbuf(&sig.ident).to_bytes().starts_with(b"com.apple.")) {
        1 // Includes migrated Apple apps with no team.
    } else if team == c"IDROIDAPPS" || sig.cd_flags & 2 != 0 {
        3 // Development / ad hoc.
    } else {
        4 // Non-platform fallback where the store is unknown.
    }
}

fn validation_category(path: &CStr) -> u32 {
    if system_binary(path.to_bytes()) {
        return 1;
    }
    let _lock = Hold::new(&g_sig_mu);
    non_system_category(path.to_bytes(), sig_of(path))
}

/// Reads the SHA-256 CDHash (first 20 bytes) from a Mach-O `LC_CODE_SIGNATURE` superblob
/// at `(offset, size)` in `fd`, matching XNU's `executable_cdhash`.
pub fn parse_cdhash_at(fd: c_int, offset: u64, size: u32) -> Option<[u8; 20]> {
    let datasize = size as usize;
    if datasize < 12 || datasize > (32 << 20) {
        return None;
    }
    let mut blob = vec![0u8; datasize];
    if !pread_full(fd, &mut blob, offset) || be32(&blob) != 0xfade0cc0 {
        return None;
    }
    let count = be32(&blob[8..]) as usize;
    if count > 64 {
        return None;
    }
    let mut cdhash = [0u8; 20];
    let mut has_cdhash = false;
    let mut best_sha256 = false;
    for k in 0..count {
        let typ = be32_at(&blob, 12 + k * 8);
        let boff = be32_at(&blob, 16 + k * 8) as usize;
        if boff + 8 > datasize {
            continue;
        }
        let magic = be32(&blob[boff..]);
        let blen = be32(&blob[boff + 4..]) as usize;
        if blen < 8 || boff.checked_add(blen).is_none_or(|end| end > datasize) {
            continue;
        }
        if magic == 0xfade0c02 && (typ == 0 || (0x1000..0x1005).contains(&typ)) {
            let b = &blob[boff..boff + blen];
            let htype = if blen > 37 { b[37] } else { 0 };
            if htype == 2 && (!has_cdhash || !best_sha256) {
                let mut digest = [0u8; 32];
                sha256(b, &mut digest);
                cdhash.copy_from_slice(&digest[..20]);
                has_cdhash = true;
                best_sha256 = true;
            }
        }
    }
    has_cdhash.then_some(cdhash)
}

/// csops(pid, ops, useraddr, usersize) / csops_audittoken(..., token) (declared in bsd.cpp).
pub fn csops(_c: &mut Ctx, a: &[u64], with_audit_token: bool) -> Sys {
    let pid = a[0] as i32;
    let ops = a[1] as u32;
    let uaddr = a[2];
    let usize_ = a[3];
    let target_pid = if pid != 0 { pid } else { proc::self_pid() };
    if with_audit_token && a[4] != 0 {
        let mut tok = [0i32; 8];
        if !crate::trap::copy_in(tok.as_mut_ptr().cast(), a[4], core::mem::size_of_val(&tok)) {
            return Sys::fail(d::EFAULT_);
        }
        if tok[5] != target_pid || tok[7] != 1 {
            return Sys::fail(d::ESRCH_);
        }
    }
    let mut gpath_buf = [0u8; 512];
    if !proc::path_of(target_pid, &mut gpath_buf) {
        return Sys::fail(d::ESRCH_);
    }
    let gpath = cbuf(&gpath_buf);
    // SAFETY (every write below): uaddr is the guest's buffer of usize_ bytes; the C++ writes it directly.
    let put = |src: &[u8], at: u64| unsafe {
        core::ptr::copy_nonoverlapping(src.as_ptr(), (uaddr + at) as *mut u8, src.len());
    };
    match ops {
        0 => {
            // Keep the validated entitlement flags. Foundation distinguishes
            // third-party archives by CS_PLATFORM_BINARY, even without a team.
            let flags = CS_BASE | if validation_category(gpath) == 1 { CS_PLATFORM_BINARY } else { 0 };
            if usize_ >= 4 {
                put(&flags.to_ne_bytes(), 0);
            }
            Sys::ok(0)
        }
        5 => {
            // CDHASH
            if usize_ < 20 {
                return Sys::fail(d::ERANGE_);
            }
            let _lock = Hold::new(&g_sig_mu);
            let s = sig_of(gpath);
            if s.has_cdhash {
                put(&s.cdhash, 0);
            } else {
                put(&[0u8; 20], 0);
            }
            Sys::ok(0)
        }
        6 => {
            // PIDOFFSET: Mach-O slice offset inside a fat binary (off_t)
            if usize_ < 8 {
                return Sys::fail(d::ERANGE_);
            }
            let _lock = Hold::new(&g_sig_mu);
            let s = sig_of(gpath);
            put(&s.slice_offset.to_ne_bytes(), 0);
            Sys::ok(0)
        }
        10 => {
            // BLOB: embedded CS_SuperBlob (0xfade0cc0)
            let _lock = Hold::new(&g_sig_mu);
            let s = sig_of(gpath);
            if s.superblob.is_empty() {
                return Sys::fail(d::ENOENT_);
            }
            let e = copy_token(&s.superblob, usize_, uaddr);
            if e != 0 {
                Sys::fail(e)
            } else {
                Sys::ok(0)
            }
        }
        7 | 16 => {
            // ENTITLEMENTS_BLOB, DER_ENTITLEMENTS_BLOB
            let _lock = Hold::new(&g_sig_mu);
            let s = sig_of(gpath);
            let e = if ops == 7 { copy_token(&s.ents, usize_, uaddr) } else { copy_token(&s.der, usize_, uaddr) };
            if e != 0 {
                Sys::fail(e)
            } else {
                Sys::ok(0)
            }
        }
        11 | 14 => {
            // IDENTITY, TEAMID
            let _lock = Hold::new(&g_sig_mu);
            let s = sig_of(gpath);
            let id = if ops == 11 { cbuf(&s.ident) } else { cbuf(&s.team) };
            if id.is_empty() {
                return Sys::fail(d::ENOENT_);
            }
            if usize_ < 8 {
                return Sys::fail(d::ERANGE_);
            }
            let idb = id.to_bytes_with_nul();
            let idlen = idb.len() as u32;
            let len = idlen + 8;
            let mut fake = [0u8; 8];
            fake[4..].copy_from_slice(&len.to_be_bytes());
            put(&fake, 0);
            if usize_ < u64::from(len) {
                return Sys::fail(d::ERANGE_);
            }
            put(idb, 8);
            Sys::ok(0)
        }
        17 => {
            let cat = validation_category(gpath);
            if usize_ >= 4 {
                put(&cat.to_ne_bytes(), 0);
            }
            Sys::ok(0)
        }
        1 | 2 | 3 | 8 | 9 | 12 | 13 | 15 => Sys::ok(0), // mark/clear operations
        _ => {
            ilog!(kMissing, "csops op %u", ops);
            Sys::fail(d::EINVAL_)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_values_stop_at_key_and_whole_string_boundaries() {
        let strings = |xml: &[u8]| {
            let mut values = Vec::new();
            string_values(xml, b"x", |s| values.push(s.to_vec()));
            values
        };
        assert_eq!(strings(b"<key>x</key> \n <string>/one</string><string>/two</string>"), [b"/one"]);
        assert_eq!(
            strings(b"<key>x</key><array><string>/one</string>\n<string>/two</string></array><key>y</key><string>/</string>"),
            [b"/one", b"/two"]
        );
        let large = format!("<key>x</key><array><string>{}</string><string>/</string></array>", "a".repeat(2047));
        assert_eq!(strings(large.as_bytes()), [vec![b'a'; 2047]]);
        let large = large.replace(">a", ">aa");
        assert!(strings(large.as_bytes()).is_empty());
        assert!(strings(b"<key>x</key><string>/</array><key>y</key><string>z</string>").is_empty());
        assert!(bool_value(b"<key>x</key> \n<true/>", b"x"));
        assert!(!bool_value(b"<key>x</key><false/><key>y</key><true/>", b"x"));
    }

    #[test]
    fn platform_and_store_categories_distinguish_teamless_apps_from_migrated_firmware() {
        let mut sig = Sig::new();
        for path in [
            b"/var/containers/Bundle/Application/X/Foo.app/Foo".as_slice(),
            b"/private/var/containers/Bundle/Application/Y/Bar.app/Bar",
        ] {
            copy_cstr(&mut sig.team, b"");
            copy_cstr(&mut sig.ident, b"com.applelike.Third");
            sig.cd_flags = 0;
            assert_eq!(non_system_category(path, &sig), 4);
            sig.cd_flags = 2;
            assert_eq!(non_system_category(path, &sig), 3);
            copy_cstr(&mut sig.ident, b"com.apple.weather");
            assert_eq!(non_system_category(path, &sig), 1);
            copy_cstr(&mut sig.team, b"THIRDPARTY");
            sig.cd_flags = 0;
            assert_eq!(non_system_category(path, &sig), 4);
            copy_cstr(&mut sig.team, b"IDROIDAPPS");
            assert_eq!(non_system_category(path, &sig), 3);
        }
        for p in [c"/usr/bin/app", c"/bin/sh", c"/sbin/init", c"/System/Library/Tool", c"/usr/locality"] {
            assert!(system_binary(p.to_bytes()));
            assert_eq!(validation_category(p), 1);
        }
        for p in [c"/usr/local/bin/app", c"/System/Volumes/Data/App", c"/usrX", c"/bin2/sh", c"/sbin2"] {
            assert!(!system_binary(p.to_bytes()));
        }
        assert_eq!(CS_BASE & CS_PLATFORM_BINARY, 0);
        assert_eq!(CS_BASE & 0x4000, 0x4000);
    }

    #[test]
    fn sha256_known_vectors() {
        let mut out = [0u8; 32];
        sha256(b"abc", &mut out);
        assert_eq!(out[..4], [0xba, 0x78, 0x16, 0xbf]);
        assert_eq!(out[28..], [0xf2, 0x00, 0x15, 0xad]);
        // Two-block padding (56..63 byte remainder).
        sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq", &mut out);
        assert_eq!(out[..4], [0x24, 0x8d, 0x6a, 0x61]);
        assert_eq!(out[28..], [0x19, 0xdb, 0x06, 0xc1]);
    }

    #[test]
    fn csops_audittoken_validates_pid_and_version() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        proc::init_first(42);
        let page = crate::vm::test_guest_page();
        let mut ctx = Ctx { uc: core::ptr::null_mut(), th: core::ptr::null_mut() };
        // Invalid pointer fails with EFAULT.
        assert_eq!(csops(&mut ctx, &[42, 0, page, 4, 1], true), Sys::fail(d::EFAULT_));
        // Wrong pid in tok[5] fails with ESRCH.
        let bad_pid: [i32; 8] = [-1, 0, 0, 0, 0, 99, 100000, 1];
        assert!(crate::trap::copy_out(page + 64, bad_pid.as_ptr().cast(), 32));
        assert_eq!(csops(&mut ctx, &[42, 0, page, 4, page + 64], true), Sys::fail(d::ESRCH_));
        // Wrong pidversion in tok[7] fails with ESRCH.
        let bad_ver: [i32; 8] = [-1, 0, 0, 0, 0, 42, 100000, 2];
        assert!(crate::trap::copy_out(page + 64, bad_ver.as_ptr().cast(), 32));
        assert_eq!(csops(&mut ctx, &[42, 0, page, 4, page + 64], true), Sys::fail(d::ESRCH_));
        // Matching tok[5] == 42 and tok[7] == 1 succeeds.
        let good: [i32; 8] = [-1, 0, 0, 0, 0, 42, 100000, 1];
        assert!(crate::trap::copy_out(page + 64, good.as_ptr().cast(), 32));
        assert_eq!(csops(&mut ctx, &[42, 0, page, 4, page + 64], true), Sys::ok(0));
    }
}
