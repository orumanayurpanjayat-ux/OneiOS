// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/sandbox.h, kernel/sandbox.cpp. Per-boot HMAC-SHA256 sandbox extension tokens,
//! guest `sandbox_check` file queries, container isolation, and macOS non-container file
//! extensions (`com.apple.app-sandbox.read` / `read-write`).
//! These answers confer no access to host files or changes to host credentials.

use super::{bsd_fs, bsd_sysctl, d, path, proc, Sys};
use crate::global::cbuf;
use crate::shm;
use crate::sys::errno;
use core::ffi::{c_int, CStr};
use core::mem::size_of;
use core::sync::atomic::{AtomicPtr, Ordering};
use sha2::{Digest, Sha256};
use std::sync::{Mutex, MutexGuard};

pub const K_KEY_LEN: usize = 32;
pub const K_MAX_TOKEN_LEN: usize = 2048;
pub const K_MAX_CLASS_LEN: usize = 128;
pub const K_MAX_SUBJECT_LEN: usize = 1024;
pub const K_MAX_EXTENSIONS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    ReadOnly,
    ReadWrite,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenFields {
    pub target_pid: i32, // <= 0: generic/untargeted; > 0: bound to this guest PID
    pub ty: u32,         // Darwin SANDBOX_EXTENSION_TYPE_* (0 = file)
    pub flags: u64,
    pub ext_class: Vec<u8>,
    pub subject: Vec<u8>,
}

#[repr(C)]
struct SharedKey {
    key: [u8; K_KEY_LEN],
    ready: bool,
}

static SHARED_KEY: AtomicPtr<SharedKey> = AtomicPtr::new(core::ptr::null_mut());
static FALLBACK_KEY: std::sync::OnceLock<[u8; K_KEY_LEN]> = std::sync::OnceLock::new();

struct Grant {
    path: Vec<u8>,
    access: Access,
    handle: Option<i64>,
}

pub(crate) struct Policy {
    grants: Vec<Grant>,
    exceptions: Vec<Grant>,
    next_handle: i64,
    container_manager: bool,
    bypass: bool,
    exe_path: Vec<u8>,
}

static POLICY: Mutex<Policy> = Mutex::new(Policy {
    grants: Vec::new(),
    exceptions: Vec::new(),
    next_handle: 1,
    container_manager: false,
    bypass: false,
    exe_path: Vec::new(),
});

pub(crate) fn lock() -> MutexGuard<'static, Policy> {
    POLICY.lock().unwrap_or_else(|e| e.into_inner())
}

fn fill_random_key(out: &mut [u8; K_KEY_LEN]) -> bool {
    let mut got = 0usize;
    while got < K_KEY_LEN {
        // SAFETY: getrandom fills out[got..].
        let n = unsafe { libc::getrandom(out.as_mut_ptr().add(got).cast(), K_KEY_LEN - got, 0) };
        if n > 0 {
            got += n as usize;
            continue;
        }
        if n < 0 && errno() == libc::EINTR {
            continue;
        }
        break;
    }
    if got == K_KEY_LEN {
        return true;
    }
    let fd = unsafe { libc::open(c"/dev/urandom".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    if fd < 0 {
        return false;
    }
    while got < K_KEY_LEN {
        let n = unsafe { libc::read(fd, out.as_mut_ptr().add(got).cast(), K_KEY_LEN - got) };
        if n > 0 {
            got += n as usize;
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

/// Generates the per-boot HMAC-SHA256 key in shared memory (call once before the first fork).
pub fn init() {
    let ptr = shm::make::<SharedKey>(1);
    if ptr.is_null() {
        fatal!("sandbox: cannot allocate shared HMAC key");
    }
    let mut key = [0u8; K_KEY_LEN];
    if !fill_random_key(&mut key) {
        fatal!("sandbox: cannot generate per-boot HMAC key");
    }
    // SAFETY: ptr is a freshly allocated SharedKey in shm, initialized before any fork.
    unsafe {
        (*ptr).key = key;
        (*ptr).ready = true;
    }
    SHARED_KEY.store(ptr, Ordering::Release);
}

fn active_key() -> [u8; K_KEY_LEN] {
    let ptr = SHARED_KEY.load(Ordering::Acquire);
    if !ptr.is_null() {
        // SAFETY: init() wrote key and set ready=true before publishing ptr.
        let sk = unsafe { &*ptr };
        if sk.ready {
            return sk.key;
        }
    }
    *FALLBACK_KEY.get_or_init(|| {
        let mut key = [0u8; K_KEY_LEN];
        let _ = fill_random_key(&mut key);
        key
    })
}

fn ct_memeq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut kblock = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        kblock[..32].copy_from_slice(&digest);
    } else {
        kblock[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    let mut ipad = [0u8; 64];
    for i in 0..64 {
        ipad[i] = kblock[i] ^ 0x36;
    }
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    let mut opad = [0u8; 64];
    for i in 0..64 {
        opad[i] = kblock[i] ^ 0x5c;
    }
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn compute_token_mac(key: &[u8; K_KEY_LEN], f: &TokenFields) -> [u8; 32] {
    const DOMAIN: &[u8] = b"idroid-sbx-ext-v1\0";
    let mut msg = Vec::with_capacity(DOMAIN.len() + 24 + f.ext_class.len() + f.subject.len());
    msg.extend_from_slice(DOMAIN);
    msg.extend_from_slice(&(f.target_pid as u32).to_le_bytes());
    msg.extend_from_slice(&f.ty.to_le_bytes());
    msg.extend_from_slice(&f.flags.to_le_bytes());
    msg.extend_from_slice(&(f.ext_class.len() as u32).to_le_bytes());
    msg.extend_from_slice(&f.ext_class);
    msg.extend_from_slice(&(f.subject.len() as u32).to_le_bytes());
    msg.extend_from_slice(&f.subject);
    hmac_sha256(key, &msg)
}

fn hex_nibble(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(10 + (c - b'a')),
        _ => None,
    }
}

fn parse_hex_bytes(s: &[u8], out: &mut [u8]) -> bool {
    if s.len() < out.len() * 2 {
        return false;
    }
    for (i, slot) in out.iter_mut().enumerate() {
        let (Some(hi), Some(lo)) = (hex_nibble(s[i * 2]), hex_nibble(s[i * 2 + 1])) else { return false };
        *slot = (hi << 4) | lo;
    }
    true
}

fn parse_hex_u32(s: &[u8]) -> Option<u32> {
    if s.len() < 8 {
        return None;
    }
    let mut v = 0u32;
    for &b in &s[..8] {
        v = (v << 4) | u32::from(hex_nibble(b)?);
    }
    Some(v)
}

fn parse_hex_u64(s: &[u8]) -> Option<u64> {
    if s.len() < 16 {
        return None;
    }
    let mut v = 0u64;
    for &b in &s[..16] {
        v = (v << 4) | u64::from(hex_nibble(b)?);
    }
    Some(v)
}

pub fn issue_token(key: &[u8; K_KEY_LEN], f: &TokenFields) -> Option<Vec<u8>> {
    if f.ext_class.is_empty()
        || f.ext_class.len() >= K_MAX_CLASS_LEN
        || f.subject.len() >= K_MAX_SUBJECT_LEN
        || f.ext_class.contains(&b';')
    {
        return None;
    }
    let mac = compute_token_mac(key, f);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut mac_hex = [0u8; 64];
    for (i, &b) in mac.iter().enumerate() {
        mac_hex[i * 2] = HEX[(b >> 4) as usize];
        mac_hex[i * 2 + 1] = HEX[(b & 0xf) as usize];
    }
    let header = format!(
        "{};00;{:08x};00000000;{:08x};{:016x};",
        core::str::from_utf8(&mac_hex).unwrap(),
        f.ty,
        f.target_pid as u32,
        f.flags
    );
    let total = header.len() + f.ext_class.len() + 6 + f.subject.len() + 1;
    if total > K_MAX_TOKEN_LEN {
        return None;
    }
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&f.ext_class);
    out.extend_from_slice(b";01;0;");
    out.extend_from_slice(&f.subject);
    out.push(0);
    Some(out)
}

pub fn verify_token(key: &[u8; K_KEY_LEN], tok: &[u8], consumer_pid: i32) -> Option<TokenFields> {
    if tok.is_empty() || tok.len() > K_MAX_TOKEN_LEN {
        return None;
    }
    let s = tok.strip_suffix(&[0]).unwrap_or(tok);
    const HEADER_LEN: usize = 112;
    if s.len() < HEADER_LEN + 7 || s.contains(&0) {
        return None;
    }
    let mut got_mac = [0u8; 32];
    if !parse_hex_bytes(&s[..64], &mut got_mac) {
        return None;
    }
    if &s[64..68] != b";00;" {
        return None;
    }
    let ty = parse_hex_u32(&s[68..76])?;
    if &s[76..86] != b";00000000;" {
        return None;
    }
    let raw_pid = parse_hex_u32(&s[86..94])?;
    if s[94] != b';' {
        return None;
    }
    let flags = parse_hex_u64(&s[95..111])?;
    if s[111] != b';' {
        return None;
    }
    let rest = &s[HEADER_LEN..];
    let cls_end = rest.iter().position(|&b| b == b';')?;
    if cls_end == 0 || cls_end >= K_MAX_CLASS_LEN {
        return None;
    }
    let after_cls = &rest[cls_end..];
    let subj = after_cls.strip_prefix(b";01;0;")?;
    if subj.len() >= K_MAX_SUBJECT_LEN {
        return None;
    }
    let parsed = TokenFields {
        target_pid: raw_pid as i32,
        ty,
        flags,
        ext_class: rest[..cls_end].to_vec(),
        subject: subj.to_vec(),
    };
    let want_mac = compute_token_mac(key, &parsed);
    if !ct_memeq(&got_mac, &want_mac) {
        return None;
    }
    if parsed.target_pid > 0 && parsed.target_pid != consumer_pid {
        return None;
    }
    Some(parsed)
}

fn within(name: &[u8], base: &[u8]) -> bool {
    let base = if base.len() > 1 { base.strip_suffix(b"/").unwrap_or(base) } else { base };
    let name = if name.len() > 1 { name.strip_suffix(b"/").unwrap_or(name) } else { name };
    base == b"/" || name.strip_prefix(base).is_some_and(|tail| tail.is_empty() || tail.starts_with(b"/"))
}

fn normalized(path: &[u8]) -> Option<Vec<u8>> {
    if !path.starts_with(b"/") || path.contains(&0) {
        return None;
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    for component in path.split(|&b| b == b'/') {
        match component {
            b"" | b"." => continue,
            b".." => return None,
            _ => parts.push(component),
        }
    }
    let mut out = Vec::with_capacity(path.len() + 8);
    if matches!(parts.first(), Some(&b"var" | &b"tmp" | &b"etc")) {
        out.extend_from_slice(b"/private");
    }
    for part in parts {
        out.push(b'/');
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    Some(out)
}

fn normalize_resolve_dotdot(path: &[u8]) -> Option<Vec<u8>> {
    if !path.starts_with(b"/") || path.contains(&0) {
        return None;
    }
    let mut parts: Vec<&[u8]> = Vec::new();
    for component in path.split(|&b| b == b'/') {
        match component {
            b"" | b"." => continue,
            b".." => {
                parts.pop();
            }
            _ => parts.push(component),
        }
    }
    let mut out = Vec::with_capacity(path.len() + 8);
    if matches!(parts.first(), Some(&b"var" | &b"tmp" | &b"etc")) {
        out.extend_from_slice(b"/private");
    }
    for part in parts {
        out.push(b'/');
        out.extend_from_slice(part);
    }
    if out.is_empty() {
        out.push(b'/');
    }
    Some(out)
}

fn container_root(name: &[u8]) -> Option<&[u8]> {
    let suffix = if let Some(user) = name.strip_prefix(b"/Users/") {
        let boundary = user.iter().position(|&b| b == b'/')?;
        user[boundary..].strip_prefix(b"/Library/Containers/")?
    } else {
        name.strip_prefix(b"/private/var/mobile/Containers/Data/Application/")
            .or_else(|| name.strip_prefix(b"/private/var/containers/Data/Application/"))?
    };
    let id = suffix.split(|&b| b == b'/').next()?;
    (!id.is_empty()).then(|| &name[..name.len() - suffix.len() + id.len()])
}

fn protected_store(path: &[u8]) -> bool {
    within(path, b"/private/var/Keychains") || within(path, b"/private/var/keybags")
}

fn is_potentially_protected_path(p: &[u8]) -> bool {
    if !p.starts_with(b"/") {
        return false;
    }
    if p.starts_with(b"//") || p.windows(3).any(|w| w == b"/..") {
        return true;
    }
    p.starts_with(b"/private/var/mobile/Containers/Data/Application/")
        || p.starts_with(b"/private/var/containers/Data/Application/")
        || p.starts_with(b"/Users/")
        || p.starts_with(b"/private/var/Keychains")
        || p.starts_with(b"/private/var/keybags")
        || p.starts_with(b"/var/")
}

pub fn classify_extension(ext_class: &[u8], ty: u32, subject: &[u8]) -> Access {
    if ext_class.is_empty() || !subject.starts_with(b"/") {
        return Access::None;
    }
    if ext_class == b"com.apple.sandbox.container" {
        return Access::ReadWrite;
    }
    if ext_class.ends_with(b".read-write")
        || ext_class.ends_with(b".read-write-delete")
        || ext_class.windows(12).any(|w| w == b".read-write.")
    {
        return Access::ReadWrite;
    }
    if ext_class.ends_with(b".read")
        || ext_class.ends_with(b".read-only")
        || ext_class.ends_with(b".read-metadata")
        || ext_class.ends_with(b".execute")
    {
        return Access::ReadOnly;
    }
    if ty == 0 {
        if ext_class.windows(5).any(|w| w == b"write") {
            return Access::ReadWrite;
        }
        if ext_class.windows(4).any(|w| w == b"read" || w == b"exec") {
            return Access::ReadOnly;
        }
    }
    Access::None
}

impl Policy {
    fn grant_exception(&mut self, path: &[u8], writable: bool) {
        if let Some(path) = normalized(path) {
            self.exceptions.push(Grant {
                path,
                access: if writable { Access::ReadWrite } else { Access::ReadOnly },
                handle: None,
            });
        }
    }

    fn add_extension(&mut self, access: Access, path: &[u8]) -> Option<i64> {
        if self.grants.len() >= K_MAX_EXTENSIONS {
            return None;
        }
        let norm = if access != Access::None { normalize_resolve_dotdot(path)? } else { Vec::new() };
        let h = self.next_handle;
        self.next_handle = if self.next_handle == i64::MAX { 1 } else { self.next_handle + 1 };
        self.grants.push(Grant { path: norm, access, handle: Some(h) });
        Some(h)
    }

    fn grant_handle(&mut self, handle: i64, access: Access, path: &[u8]) -> bool {
        let Some(norm) = normalize_resolve_dotdot(path) else { return false };
        for g in &mut self.grants {
            if g.handle == Some(handle) {
                g.access = access;
                g.path = norm;
                return true;
            }
        }
        false
    }

    fn release_handle(&mut self, handle: i64) -> bool {
        if handle <= 0 {
            return false;
        }
        let before = self.grants.len();
        self.grants.retain(|g| g.handle != Some(handle));
        self.grants.len() != before
    }

    fn allows_extensions(&self, name: &[u8], write: bool) -> bool {
        self.grants
            .iter()
            .any(|g| g.access != Access::None && (!write || g.access == Access::ReadWrite) && within(name, &g.path))
    }

    fn allows_exceptions(&self, name: &[u8], write: bool) -> bool {
        !protected_store(name)
            && self.exceptions.iter().any(|g| (!write || g.access == Access::ReadWrite) && within(name, &g.path))
    }

    fn allows(&self, name: &[u8], write: bool) -> bool {
        self.bypass || self.allows_extensions(name, write) || self.allows_exceptions(name, write)
    }
}

fn read_policy(xml: &[u8], policy: &mut Policy) {
    for (write, key) in [
        (false, b"com.apple.security.temporary-exception.files.absolute-path.read-only".as_slice()),
        (true, b"com.apple.security.temporary-exception.files.absolute-path.read-write"),
    ] {
        crate::codesign::string_values(xml, key, |path| policy.grant_exception(path, write));
    }
    policy.container_manager =
        [c"com.apple.private.security.container-manager", c"com.apple.private.sandbox.container-manager"]
            .iter()
            .any(|key| crate::codesign::bool_value(xml, key.to_bytes()));
    policy.bypass = policy.container_manager
        || [c"com.apple.private.security.no-sandbox", c"com.apple.private.security.storage.AppDataContainers"]
            .iter()
            .any(|key| crate::codesign::bool_value(xml, key.to_bytes()));
}

pub fn on_exec(exe: &CStr) {
    let mut policy = Policy {
        grants: Vec::new(),
        exceptions: Vec::new(),
        next_handle: 1,
        container_manager: false,
        bypass: false,
        exe_path: exe.to_bytes().to_vec(),
    };
    crate::codesign::read_entitlements(exe, |xml| read_policy(xml, &mut policy));
    let bypass = policy.bypass;
    *lock() = policy;
    proc::set_sandbox_bypass(bypass);
}

fn target_requires_extension(self_container: &[u8], guest_path: &[u8]) -> Option<Vec<u8>> {
    let self_norm = normalize_resolve_dotdot(self_container)?;
    let self_root = container_root(&self_norm)?;
    let target_norm = normalize_resolve_dotdot(guest_path)?;
    if let Some(target_root) = container_root(&target_norm) {
        return (target_root != self_root).then_some(target_norm);
    }
    protected_store(&target_norm).then_some(target_norm)
}

fn evaluate_guest_path_denied(guest_path: &[u8], need_write: bool) -> bool {
    let euid = proc::cred_copy().euid;
    if euid == 0 || !is_potentially_protected_path(guest_path) {
        return false;
    }
    let mut owner = [0u8; bsd_fs::K_DARWIN_PATH_MAX];
    if !proc::container_of_pid(0, &mut owner) {
        return false;
    }
    let Some(norm) = target_requires_extension(cbuf(&owner).to_bytes(), guest_path) else {
        return false;
    };
    !lock().allows(&norm, need_write)
}

/// True when the current containerized non-root process is denied access to `host_path`.
pub fn host_path_denied(host_path: &CStr, need_write: bool) -> bool {
    let h = host_path.to_bytes();
    if h.is_empty() {
        return false;
    }
    let root = path::root().to_bytes();
    let guest = if root.len() > 1 {
        let Some(rest) = h.strip_prefix(root) else { return false };
        if rest.is_empty() {
            b"/".as_slice()
        } else if rest.starts_with(b"/") {
            rest
        } else {
            return false;
        }
    } else if h.starts_with(b"/") {
        h
    } else {
        return false;
    };
    evaluate_guest_path_denied(guest, need_write)
}

pub fn guest_path_denied(guest_path: &CStr, need_write: bool) -> bool {
    evaluate_guest_path_denied(guest_path.to_bytes(), need_write)
}

/// Whether the caller may assign container paths (call 0x42) or issue `com.apple.sandbox.container`
/// tokens (call 5).
pub fn caller_may_manage_containers() -> bool {
    let euid = proc::cred_copy().euid;
    if euid == 0 {
        return true;
    }
    let policy = lock();
    if policy.container_manager || policy.bypass {
        return true;
    }
    let exe = policy.exe_path.clone();
    drop(policy);
    let mut self_container = [0u8; bsd_fs::K_DARWIN_PATH_MAX];
    if proc::container_of_pid(0, &mut self_container) {
        if let Some(norm) = normalize_resolve_dotdot(cbuf(&self_container).to_bytes()) {
            if container_root(&norm).is_some() {
                return false;
            }
        }
    }
    matches!(
        exe.as_slice(),
        b"/usr/libexec/secinitd"
            | b"/usr/libexec/containermanagerd"
            | b"/usr/libexec/containermanagerd_system"
            | b"/sbin/launchd"
    )
}

fn resolve_subject_canonical(subject: &CStr) -> Option<Vec<u8>> {
    let s = subject.to_bytes();
    if !s.starts_with(b"/") {
        return None;
    }
    let mut hp = [0u8; path::kMax];
    let mut canon = [0u8; path::kMax];
    if path::resolve(subject, true, &mut hp, Some(&mut canon), None) == 0 && canon[0] == b'/' {
        return normalize_resolve_dotdot(cbuf(&canon).to_bytes());
    }
    normalize_resolve_dotdot(s)
}

pub fn issue_extension(
    ext_class: &CStr,
    ty: u32,
    subject: &CStr,
    flags: u64,
    target_pid: i32,
) -> Result<Vec<u8>, c_int> {
    let cls = ext_class.to_bytes();
    let subj = subject.to_bytes();
    if cls.is_empty() || cls.len() >= K_MAX_CLASS_LEN || subj.len() >= K_MAX_SUBJECT_LEN || cls.contains(&b';') {
        return Err(d::EINVAL_);
    }
    let is_container = cls == b"com.apple.sandbox.container";
    let token_subject = if is_container {
        if !caller_may_manage_containers() {
            return Err(d::EPERM_);
        }
        subj.to_vec()
    } else {
        let mode = classify_extension(cls, ty, subj);
        if mode != Access::None {
            let Some(canon) = resolve_subject_canonical(subject) else { return Err(d::EINVAL_) };
            if evaluate_guest_path_denied(&canon, mode == Access::ReadWrite) {
                return Err(d::EPERM_);
            }
            canon
        } else {
            subj.to_vec()
        }
    };
    let fields = TokenFields { target_pid, ty, flags, ext_class: cls.to_vec(), subject: token_subject };
    let key = active_key();
    issue_token(&key, &fields).ok_or(d::EINVAL_)
}

pub fn consume_extension(tok: &[u8]) -> Result<(i64, Option<Vec<u8>>), c_int> {
    let key = active_key();
    let Some(fields) = verify_token(&key, tok, proc::self_pid()) else {
        return Err(d::EINVAL_);
    };
    let is_container = fields.ext_class == b"com.apple.sandbox.container";
    let mode =
        if is_container { Access::None } else { classify_extension(&fields.ext_class, fields.ty, &fields.subject) };
    let handle = lock().add_extension(mode, &fields.subject).ok_or(d::ENOMEM_)?;
    let container = is_container.then_some(fields.subject);
    Ok((handle, container))
}

pub fn assign_container(handle: i64, path: &CStr) {
    if !proc::consume_container(path) {
        return;
    }
    lock().grant_handle(handle, Access::ReadWrite, path.to_bytes());
}

pub fn release_handle(handle: i64) -> c_int {
    if handle <= 0 {
        return d::EINVAL_;
    }
    if lock().release_handle(handle) {
        0
    } else {
        d::ENOENT_
    }
}

pub fn release(arg: u64) -> Sys {
    let mut handle = 0i64;
    if !bsd_sysctl::copy_in(core::ptr::addr_of_mut!(handle).cast(), arg, size_of::<i64>()) {
        return Sys::fail(d::EFAULT_);
    }
    let e = release_handle(handle);
    if e != 0 {
        Sys::fail(e)
    } else {
        Sys::ok(0)
    }
}

fn check_path(pid: i32, guest: &CStr, write: bool) -> Result<bool, c_int> {
    let current = pid == 0 || pid == proc::self_pid();
    let mut other = proc::Cred::default();
    let uid = if current {
        proc::cred_copy().euid
    } else if proc::cred_of_pid(pid, &mut other) {
        other.euid
    } else {
        return Err(d::ESRCH_);
    };
    let mut owner = [0; bsd_fs::K_DARWIN_PATH_MAX];
    if uid == 0 || !proc::container_of_pid(pid, &mut owner) {
        return Ok(false);
    }
    let mut host = [0; path::kMax];
    let mut canonical = [0; path::kMax];
    let resolved =
        if path::resolve(guest, true, &mut host, Some(&mut canonical), None) == 0 { cbuf(&canonical) } else { guest };
    let Some(target) = target_requires_extension(cbuf(&owner).to_bytes(), resolved.to_bytes()) else {
        return Ok(false);
    };
    if !current {
        if proc::sandbox_bypass_of_pid(pid) {
            return Ok(false);
        }
        return Err(d::ENOTSUP_);
    }
    Ok(!lock().allows(&target, write))
}

fn denied(args: [u64; 3], addr: u64) -> Result<bool, c_int> {
    let pid = args[1] as i32;
    if args[2] == 0 {
        return Ok(if pid == 0 { proc::self_sandboxed() } else { proc::sandboxed(pid) });
    }
    let mut operation = [0; 1024];
    let err = bsd_fs::copy_in_path(args[2], &mut operation);
    if err != 0 {
        return Err(err);
    }
    let op = cbuf(&operation).to_bytes();
    let write = op.starts_with(b"file-write");
    if !write && !op.starts_with(b"file-read") {
        return Ok(false);
    }
    let mut filter = [0u64; 2];
    if !bsd_sysctl::copy_in(filter.as_mut_ptr().cast(), addr + 24, 16) || filter[0] & 0xff != 1 || filter[1] == 0 {
        return Ok(false);
    }
    let mut name = [0; 1024];
    let err = bsd_fs::copy_in_path(filter[1], &mut name);
    if err != 0 {
        return Err(err);
    }
    check_path(pid, cbuf(&name), write)
}

pub fn check(addr: u64) -> Sys {
    let mut args = [0u64; 3];
    if !bsd_sysctl::copy_in(args.as_mut_ptr().cast(), addr, 24) {
        return Sys::fail(d::EFAULT_);
    }
    let denied = match denied(args, addr) {
        Ok(result) => u64::from(result),
        Err(e) => return Sys::fail(e),
    };
    if !bsd_sysctl::copy_out(args[0], core::ptr::from_ref(&denied).cast(), 8) {
        return Sys::fail(d::EFAULT_);
    }
    Sys::ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bsd, gen, trap::Ctx};
    use std::ptr::null_mut;

    #[test]
    fn temporary_exceptions_do_not_reach_credentials_or_siblings() {
        let mut policy = Policy {
            grants: Vec::new(),
            exceptions: Vec::new(),
            next_handle: 1,
            container_manager: false,
            bypass: false,
            exe_path: Vec::new(),
        };
        read_policy(
            br#"
          <key>com.apple.security.temporary-exception.files.absolute-path.read-only</key>
          <array><string>relative</string><string>/Users/u/Library/Containers/A/</string><string>/var/mobile/Library/</string></array>
          <key>com.apple.security.temporary-exception.files.absolute-path.read-write</key><string>/Users/u/Library/Containers/B/</string>
        "#,
            &mut policy,
        );
        assert_eq!(policy.exceptions.len(), 3);
        let timeline = b"/Users/u/Library/Containers/A/Data/SystemData/com.apple.chrono";
        assert!(policy.allows(timeline, false));
        assert!(!policy.allows(timeline, true));
        assert!(!policy.allows(b"/Users/u/Library/Containers/A2/Data", false));
        assert!(policy.allows(b"/Users/u/Library/Containers/B/Data", true));
        assert!(policy.allows(b"/private/var/mobile/Library", false));
        assert!(normalized(b"/var/../var").is_none());
        policy.grant_exception(b"/", true);
        assert!(policy.allows(timeline, true));
        for store in [b"/private/var/Keychains/keychain-2.db".as_slice(), b"/private/var/keybags"] {
            assert!(!policy.allows(store, false));
            assert!(!policy.allows(store, true));
        }
    }

    #[test]
    fn hmac_tokens_reject_tampering_and_wrong_pid() {
        let key = [0x42u8; K_KEY_LEN];
        let fields = TokenFields {
            target_pid: 27,
            ty: 0,
            flags: 0,
            ext_class: b"com.apple.app-sandbox.read".to_vec(),
            subject: b"/Users/darwin/Library/Containers/two/Data".to_vec(),
        };
        let mut tok = issue_token(&key, &fields).expect("token");
        assert_eq!(verify_token(&key, &tok, 27), Some(fields));
        assert!(verify_token(&key, &tok, 28).is_none());
        tok[0] = if tok[0] == b'0' { b'1' } else { b'0' };
        assert!(verify_token(&key, &tok, 27).is_none());
    }

    #[test]
    fn consume_keeps_the_first_container_supports_file_extensions_and_enforces_manager_gate() {
        if !crate::kevent::tests::isolated_kevent_test() {
            return;
        }
        crate::shm::init();
        init();
        proc::init_first(27);
        crate::path::set_root(c"/tmp");
        let page = crate::vm::test_guest_page();
        let syscall = |call: u64, fields: &[u64]| {
            assert!(bsd_sysctl::copy_out(page, fields.as_ptr().cast(), std::mem::size_of_val(fields)));
            let mut ctx = Ctx { uc: null_mut(), th: null_mut() };
            bsd::bsd(&mut ctx, gen::B___mac_syscall, &[c"Sandbox".as_ptr() as u64, call, page])
        };
        let put = |off: u64, bytes: &CStr| {
            assert!(bsd_sysctl::copy_out(page + off, bytes.as_ptr().cast(), bytes.to_bytes_with_nul().len()));
            page + off
        };
        // Issue as root (e.g. secinitd/containermanagerd), then switch back to user 501:20.
        let issue_as_root = |cls: &CStr, home: &CStr| {
            if proc::assumed_identity() {
                assert_eq!(proc::assume_identity(proc::kAuthIdNone, 0), 0);
            }
            let class = put(128, cls);
            let path = put(1536, home);
            assert_eq!(syscall(5, &[class, 0, path, 0, page + 4096, 27, 0]), Sys::ok(0));
            assert_eq!(proc::assume_identity(501, 20), 0);
            // SAFETY: the successful issue wrote a terminated token inside the test page.
            unsafe { CStr::from_ptr((page + 4096) as *const _).to_bytes_with_nul().len() as u64 }
        };
        let check = |name: &CStr, write: bool| {
            let op = put(128, if write { c"file-write-data" } else { c"file-read-data" });
            let path = put(1536, name);
            assert_eq!(syscall(2, &[page + 64, 27, op, 1, path]), Sys::ok(0));
            // SAFETY: call 2 wrote its aligned u64 result to this test page.
            unsafe { ((page + 64) as *const u64).read() != 0 }
        };
        let own = c"/Users/darwin/Library/Containers/one/Data";
        let other = c"/Users/darwin/Library/Containers/two/Data";
        let out = page + 8192;
        // SAFETY: out is aligned in our page and the preceding consume wrote this handle.
        let handle = || unsafe { (out as *const u64).read() };
        let n = issue_as_root(c"com.apple.sandbox.container", own);
        assert_eq!(syscall(6, &[page + 4096, n, out]), Sys::ok(0));
        assert_eq!(syscall(7, &[handle()]), Sys::ok(0));
        assert!(!check(own, true));
        assert!(check(other, false));
        assert!(host_path_denied(c"/tmp/Users/darwin/Library/Containers/two/Data", false));

        // Containerized non-root process cannot issue container tokens or set container paths (call 0x42).
        let cls = put(128, c"com.apple.sandbox.container");
        let p = put(1536, other);
        assert_eq!(syscall(5, &[cls, 0, p, 0, page + 4096, 27, 0]), Sys::fail(d::EPERM_));
        assert_eq!(syscall(0x42, &[27, 1, p]), Sys::fail(d::EPERM_));

        // macOS non-container read-only file extension allows read but denies write.
        let n_ro = issue_as_root(c"com.apple.app-sandbox.read", other);
        assert_eq!(syscall(6, &[page + 4096, n_ro, out]), Sys::ok(0));
        assert!(!check(other, false));
        assert!(check(other, true));
        assert!(!host_path_denied(c"/tmp/Users/darwin/Library/Containers/two/Data", false));
        assert!(host_path_denied(c"/tmp/Users/darwin/Library/Containers/two/Data", true));
        assert_eq!(syscall(7, &[handle()]), Sys::ok(0));
        assert!(check(other, false));

        // macOS non-container read-write file extension allows both read and write.
        let n_rw = issue_as_root(c"com.apple.app-sandbox.read-write", other);
        assert_eq!(syscall(6, &[page + 4096, n_rw, out]), Sys::ok(0));
        assert!(!check(other, true));
        assert_eq!(syscall(7, &[handle()]), Sys::ok(0));
        assert!(check(other, false));

        // Second container token grants RW via handle without replacing own container.
        let n = issue_as_root(c"com.apple.sandbox.container", other);
        assert_eq!(syscall(6, &[page + 4096, n, 1]), Sys::fail(d::EFAULT_));
        assert!(check(other, false));
        assert_eq!(syscall(6, &[page + 4096, n, out]), Sys::ok(0));
        assert!(!check(other, true));
        assert!(!check(own, true));
        assert!(check(c"/Users/darwin/Library/Containers/two/Data2", false));
        assert_eq!(syscall(4, &[27, 0, page + 10240, 1024]), Sys::ok(0));
        // SAFETY: call 4 wrote the caller's C string in this region.
        assert_eq!(unsafe { CStr::from_ptr((page + 10240) as *const _) }, own);
        assert_eq!(syscall(7, &[handle()]), Sys::ok(0));
        assert!(check(other, false));
        assert!(!check(own, true));

        let mut long = other.to_bytes().to_vec();
        long.push(b'/');
        long.resize(1023, b'a');
        let long = std::ffi::CString::new(long).unwrap();
        let n = issue_as_root(c"com.apple.sandbox.container", &long);
        assert_eq!(syscall(6, &[page + 4096, n, out]), Sys::ok(0));
        assert!(!check(&long, true));
        assert!(check(other, false));
        on_exec(c"/missing-sandbox-test-executable");
        assert!(check(&long, true));
        assert!(!check(own, true));
    }
}
