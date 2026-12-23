// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/shm.h, kernel/shm.cpp (G4). Kernel memory shared by every guest process: one memfd mapped by the first
//! ikernel process before anything else and inherited by fork at the same address, so pointers
//! into it are valid in every process. Holds the IPC tables, messages and the process
//! table. Locks and futexes in it are process-shared.

use core::cell::Cell;
use core::ffi::{c_int, c_long, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use crate::global::Global;
use crate::sys::{errno, FUTEX_WAIT_PRIVATE, FUTEX_WAKE_PRIVATE};

// Arena: a header, then memory handed out in size classes (powers of two from 32 bytes to
// 1 MiB, each with a free list) and, above that, whole runs of pages from a bump pointer
// (large blocks are kept on their own free list by exact page count).
const kArenaSize: u64 = 8u64 << 30; // virtual; pages are allocated on touch
const kClasses: usize = 16; // 32 << 0 .. 32 << 15 (1 MiB)
const kPunched: u64 = 1; // low bit of a queued large block whose tail pages were discarded

/// Header in front of every allocation.
#[repr(C)]
struct Block {
    size: u64,        // class size or page-run size (low bit kPunched when queued with discarded tail)
    next: *mut Block, // free list link
}

#[repr(C, align(64))]
struct SizeClass {
    lock: Lock,
    head: *mut Block,
}

#[repr(C)]
struct Header {
    lock: Lock,
    bump: u64, // offset of the first unused byte
    classes: [SizeClass; kClasses],
    free_large: *mut Block,
}

static g_hdr: Global<*mut Header> = Global::new(ptr::null_mut());
static g_base: Global<*mut u8> = Global::new(ptr::null_mut());
static g_page: AtomicU64 = AtomicU64::new(4096);

fn class_of(n: usize) -> c_int {
    let mut c: usize = 32;
    for i in 0..kClasses as c_int {
        if n <= c {
            return i;
        }
        c <<= 1;
    }
    -1
}

const kWaiters: u32 = crate::sys::FUTEX_WAITERS;
const kTid: u32 = crate::sys::FUTEX_TID_MASK;
// How long a locker sleeps before it looks whether the owner still exists.
const kOwnerCheckNs: c_long = 100 * 1000 * 1000;
const kLookUs: u64 = 4; // brief spin for short critical sections without starving preempted holders

#[cfg(target_arch = "aarch64")]
#[inline]
fn ticks() -> u64 {
    let t: u64;
    // SAFETY: reads the virtual counter, which EL0 may read on Linux.
    unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) t, options(nomem, nostack)) };
    t
}
#[cfg(target_arch = "aarch64")]
#[inline]
fn tick_rate() -> u64 {
    let f: u64;
    // SAFETY: reads the counter frequency, which EL0 may read on Linux.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    f
}
#[cfg(target_arch = "aarch64")]
#[inline]
fn cpu_yield() {
    // SAFETY: a hint instruction.
    unsafe { core::arch::asm!("yield", options(nomem, nostack)) };
}

// Host (test) builds: the same counter from CLOCK_MONOTONIC in nanoseconds.
#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn ticks() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: plain system call into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}
#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn tick_rate() -> u64 {
    1_000_000_000
}
#[cfg(not(target_arch = "aarch64"))]
#[inline]
fn cpu_yield() {
    core::hint::spin_loop();
}

/// Does thread `tid` (of any process) still run? /proc/<tid>/stat: "pid (comm) state ...";
/// a zombie (a main thread that ended, a process nobody has reaped yet) holds nothing.
fn thread_alive(tid: u32) -> bool {
    let mut path = [0u8; 40];
    let mut buf = [0u8; 256];
    // SAFETY: snprintf/open/read/close on local buffers of the stated sizes.
    unsafe {
        libc::snprintf(path.as_mut_ptr().cast(), path.len(), c"/proc/%u/stat".as_ptr(), tid);
        let fd = libc::open(path.as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
        if fd < 0 {
            let e = errno();
            return e != libc::ENOENT && e != libc::ESRCH; // cannot tell: assume it runs
        }
        let n = libc::read(fd, buf.as_mut_ptr().cast(), buf.len() - 1);
        libc::close(fd);
        if n <= 0 {
            return false;
        }
        let s = &buf[..n as usize];
        match s.iter().rposition(|&b| b == b')') {
            Some(i) => !(s.get(i + 1) == Some(&b' ') && matches!(s.get(i + 2), Some(b'Z') | Some(b'X'))),
            None => true,
        }
    }
}

fn futex(w: *const AtomicU32, op: c_int, val: u32, ts: *const libc::timespec) -> c_long {
    // SAFETY: futex(2) only reads the word at w and *ts.
    unsafe { libc::syscall(libc::SYS_futex, w, op, val, ts, ptr::null::<c_void>(), 0) }
}

// Process-local exit coordination (iDroid #2174). The count covers one entry per
// active thread. An existing holder must still be able to allocate or release
// shared objects under another lock while the process is shutting down.
const STOPPING: u32 = 1 << 31;
static ACTIVE: AtomicU32 = AtomicU32::new(0);
#[cfg(test)]
pub static DRAIN_STARTED: AtomicU32 = AtomicU32::new(0);
#[cfg(test)]
pub static PARKED: AtomicU32 = AtomicU32::new(0);
thread_local! {
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub fn reset_after_fork() {
    ACTIVE.store(0, Ordering::Relaxed);
    DEPTH.set(0);
}

#[cold]
pub fn park_for_exit() -> ! {
    #[cfg(test)]
    wake_all(&PARKED);
    // Only this process's exit_group ends the wait. Retry on signal interruption.
    static PARK: AtomicU32 = AtomicU32::new(0);
    loop {
        futex(&PARK, FUTEX_WAIT_PRIVATE, 0, ptr::null());
    }
}

#[inline]
fn enter_lock(tid: u32, relay: Option<&AtomicU32>) {
    let depth = DEPTH.get();
    if depth == 0 {
        let old = ACTIVE.fetch_add(1, Ordering::AcqRel);
        if old & STOPPING != 0 && !crate::proc::owns_exit(tid) {
            // Hand a consumed wake to another process while this thread is
            // still counted, before the exiting thread can call exit_group.
            if let Some(word) = relay {
                futex_wake_one(word);
            }
            leave_outer_lock();
        }
    }
    DEPTH.set(depth + 1);
}

#[inline]
fn leave_outer_lock() {
    let prev = ACTIVE.fetch_sub(1, Ordering::AcqRel);
    if prev & STOPPING != 0 {
        if prev & !STOPPING <= 2 {
            futex(&ACTIVE, FUTEX_WAKE_PRIVATE, 1, ptr::null());
        }
        crate::proc::stay_if_ending();
    }
}

#[inline]
fn leave_lock() {
    let remaining = DEPTH.get() - 1;
    DEPTH.set(remaining);
    if remaining == 0 {
        leave_outer_lock();
    }
}

/// Keep the caller's current outer lock counted across deferred post-unlock work.
pub struct DeferredExit;

pub fn defer_exit() -> DeferredExit {
    debug_assert_ne!(DEPTH.get(), 0);
    DEPTH.set(DEPTH.get() + 1);
    DeferredExit
}

impl Drop for DeferredExit {
    fn drop(&mut self) {
        leave_lock();
    }
}

/// The exit owner blocks new critical sections and gives sibling holders up to
/// 50 ms to finish. A stalled process outside ours cannot prevent return to One UI.
pub fn quiesce_others() {
    let mut current = ACTIVE.fetch_or(STOPPING, Ordering::AcqRel) | STOPPING;
    #[cfg(test)]
    wake_all(&DRAIN_STARTED);
    let own = u32::from(DEPTH.get() != 0);
    if current & !STOPPING <= own {
        return;
    }
    let start = std::time::Instant::now();
    let budget = std::time::Duration::from_millis(50);
    while current & !STOPPING > own {
        let left = budget.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        let timeout = libc::timespec { tv_sec: 0, tv_nsec: left.subsec_nanos() as c_long };
        if futex(&ACTIVE, FUTEX_WAIT_PRIVATE, current, &timeout) < 0 && errno() == libc::ETIMEDOUT {
            break;
        }
        current = ACTIVE.load(Ordering::Acquire);
    }
}

/// A futex lock that works across processes (shared, not private, futexes). The word
/// holds the owner's thread id: if a process dies holding the lock (SIGKILL from launchd,
/// a crash inside the kernel), a locker that has waited a while finds the owner gone and
/// takes it. (Not Linux's robust futex list: Android's seccomp filter for app processes
/// rejects set_robust_list.) Lives in the arena: #[repr(C)], zero is unlocked.
#[repr(C)]
#[derive(Default)]
pub struct Lock {
    pub s_: AtomicU32,
}

static kLimit: AtomicU64 = AtomicU64::new(0);

impl Lock {
    pub const fn new() -> Self {
        Self { s_: AtomicU32::new(0) }
    }

    pub fn lock(&self) {
        // SAFETY: gettid has no precondition.
        let tid = unsafe { libc::gettid() } as u32;
        enter_lock(tid, None);
        let mut waited = false;
        let mut looked = false;
        loop {
            let mut v = self.s_.load(Ordering::Relaxed);
            if (v & kTid) == 0 {
                // Free: take it. After a wait keep the waiters bit, others may still sleep on it.
                let nv = tid | if waited || (v & kWaiters) != 0 { kWaiters } else { 0 };
                if self.s_.compare_exchange_weak(v, nv, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    return;
                }
                continue;
            }
            if !looked {
                // Short spin for uncontended-microsecond critical sections; sleep quickly if the
                // holder is preempted or doing heavier work.
                looked = true;
                let mut limit = kLimit.load(Ordering::Relaxed);
                if limit == 0 {
                    let l = tick_rate() * kLookUs / 1000000;
                    limit = if l != 0 { l } else { 1 };
                    kLimit.store(limit, Ordering::Relaxed);
                }
                let t0 = ticks();
                loop {
                    cpu_yield();
                    v = self.s_.load(Ordering::Relaxed);
                    if !((v & kTid) != 0 && ticks() - t0 < limit) {
                        break;
                    }
                }
                continue;
            }
            if (v & kWaiters) == 0 {
                if self.s_.compare_exchange_weak(v, v | kWaiters, Ordering::Relaxed, Ordering::Relaxed).is_err() {
                    continue;
                }
                v |= kWaiters;
            }
            // Only outermost waiters hold no other shared state. Exclude them
            // from the drain while blocked, then check exit before taking the lock.
            let suspend = DEPTH.get() == 1 && !crate::proc::owns_exit(tid);
            if suspend {
                leave_lock();
            }
            let ts = libc::timespec { tv_sec: 0, tv_nsec: kOwnerCheckNs };
            let r = futex(&self.s_, libc::FUTEX_WAIT, v, &ts);
            let timed_out = r < 0 && errno() == libc::ETIMEDOUT;
            if suspend {
                enter_lock(tid, (r == 0).then_some(&self.s_));
            }
            waited = true;
            if timed_out && !thread_alive(v & kTid) {
                // The owner died holding it (SIGKILL from launchd, a crash inside the kernel):
                // whoever replaces the dead owner's word has the lock.
                if self.s_.compare_exchange(v, tid | kWaiters, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    logf!("ikernel: recovered a lock whose owner (thread %u) died", v & kTid);
                    return;
                }
            }
        }
    }

    pub fn unlock(&self) {
        let v = self.s_.swap(0, Ordering::Release);
        if (v & kWaiters) != 0 {
            futex(&self.s_, libc::FUTEX_WAKE, 1, ptr::null());
        }
        leave_lock();
    }
}

/// struct Hold: holds the shared lock for its scope.
pub struct Hold<'a> {
    pub l_: &'a Lock,
}

impl<'a> Hold<'a> {
    pub fn new(l: &'a Lock) -> Self {
        l.lock();
        Self { l_: l }
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        self.l_.unlock();
    }
}

// Shared futex helpers.

/// Wakes waiters on *word without modifying *word (for unlock-before-wake after incrementing under lock).
pub fn futex_wake_one(w: &AtomicU32) {
    futex(w, libc::FUTEX_WAKE, 1, ptr::null());
}

pub fn futex_wake_all(w: &AtomicU32) {
    futex(w, libc::FUTEX_WAKE, c_int::MAX as u32, ptr::null());
}

pub fn wake_all(w: &AtomicU32) {
    w.fetch_add(1, Ordering::Release);
    futex_wake_all(w);
}

/// Waits while *word == expect; timeout_ns < 0: forever. Returns false on timeout.
/// interrupted, when given, says a signal ended the wait (futex EINTR) rather than a
/// wake: the caller decides whether to re-enter or report it, as XNU's abortable waits do.
pub fn wait(w: &AtomicU32, expect: u32, timeout_ns: i64, interrupted: Option<&mut bool>) -> bool {
    let ts;
    let mut tp: *const libc::timespec = ptr::null();
    if timeout_ns >= 0 {
        ts = libc::timespec {
            tv_sec: (timeout_ns / 1000000000) as libc::time_t,
            tv_nsec: (timeout_ns % 1000000000) as c_long,
        };
        tp = &ts;
    }
    let r = futex(w, libc::FUTEX_WAIT, expect, tp);
    let e = errno();
    if let Some(i) = interrupted {
        *i = r < 0 && e == libc::EINTR;
    }
    !(r < 0 && e == libc::ETIMEDOUT)
}

/// Maps the arena (call once, in the first process).
pub fn init() {
    // SAFETY: memfd/ftruncate/mmap/madvise/close system calls; the header is written into fresh zeroed memfd pages.
    let (fd, p, page) = unsafe {
        let fd = libc::syscall(libc::SYS_memfd_create, c"ikernel-shared".as_ptr(), 1 /*MFD_CLOEXEC*/) as c_int;
        let trunc_ok = fd >= 0 && libc::ftruncate(fd, kArenaSize as libc::off_t) == 0;
        let p = if trunc_ok {
            libc::mmap(
                ptr::null_mut(),
                kArenaSize as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED | libc::MAP_NORESERVE,
                fd,
                0,
            )
        } else {
            libc::MAP_FAILED
        };
        if fd >= 0 {
            libc::close(fd);
        }
        let page = libc::sysconf(libc::_SC_PAGESIZE);
        (if trunc_ok { fd } else { -1 }, p, page)
    };
    if fd < 0 {
        fatal!("shared arena: memfd");
    }
    if p == libc::MAP_FAILED {
        fatal!("shared arena: mmap");
    }
    let page = if page > 0 { page as u64 } else { 4096 };
    g_page.store(page, Ordering::Relaxed);
    // Exclude the 8 GiB sparse memfd arena from Linux core dumps so an unlimited RLIMIT_CORE
    // never faults sparse zero holes into unreclaimable shmem.
    // SAFETY: p is the valid kArenaSize mapping just returned by mmap.
    unsafe {
        libc::madvise(p, kArenaSize as usize, libc::MADV_DONTDUMP);
        *g_base.get() = p.cast();
        let hdr = p.cast::<Header>();
        *g_hdr.get() = hdr;
        hdr.write(Header {
            lock: Lock::new(),
            bump: 0,
            classes: [const { SizeClass { lock: Lock::new(), head: ptr::null_mut() } }; kClasses],
            free_large: ptr::null_mut(),
        });
        (*hdr).bump = (core::mem::size_of::<Header>() as u64 + 63) & !63u64;
    }
}

/// Allocation from the arena (zeroed). Thread- and process-safe.
pub fn alloc(n: usize) -> *mut c_void {
    alloc_impl(n, true)
}

/// Only for immediate full copies. Recycled bytes may belong to another process.
pub(crate) fn alloc_raw(n: usize) -> *mut c_void {
    alloc_impl(n, false)
}

fn alloc_impl(n: usize, zero_fill: bool) -> *mut c_void {
    if n > kArenaSize as usize - size_of::<Block>() {
        fatal!("shared arena allocation overflow");
    }
    let c = class_of(n + core::mem::size_of::<Block>());
    let page = g_page.load(Ordering::Relaxed);
    let mut b: *mut Block = ptr::null_mut();
    let mut fresh = false; // fresh arena memory is already zero (memfd pages)
    let mut punched = false;

    // SAFETY: g_hdr/g_base are set by init before any allocation; each size-class freelist is
    // guarded by its own lock, the bump pointer and large freelist by hdr.lock (lock order:
    // hdr.lock -> classes[c].lock). Once popped/allocated, the block belongs to the caller alone.
    unsafe {
        let hdr = *g_hdr.get();
        let base = *g_base.get();
        if c >= 0 {
            let ci = c as usize;
            let size = 32u64 << c;
            {
                let _h = Hold::new(&(*hdr).classes[ci].lock);
                let head = (*hdr).classes[ci].head;
                if !head.is_null() {
                    b = head;
                    (*hdr).classes[ci].head = (*b).next;
                    punched = (*b).size & kPunched != 0;
                }
            }
            if b.is_null() {
                let batch: u64 = if size <= 1024 { 4 } else { 1 };
                let _h = Hold::new(&(*hdr).lock);
                let mut total = size * batch;
                if (*hdr).bump + total > kArenaSize {
                    total = size;
                }
                if (*hdr).bump + total <= kArenaSize {
                    let off = (*hdr).bump;
                    (*hdr).bump += total;
                    b = base.add(off as usize).cast();
                    (*b).size = size;
                    fresh = true;
                    let mut extra_head: *mut Block = ptr::null_mut();
                    let mut extra_tail: *mut Block = ptr::null_mut();
                    let mut cur = off + size;
                    while cur < off + total {
                        let e = base.add(cur as usize).cast::<Block>();
                        (*e).size = size;
                        (*e).next = extra_head;
                        if extra_tail.is_null() {
                            extra_tail = e;
                        }
                        extra_head = e;
                        cur += size;
                    }
                    if !extra_head.is_null() {
                        // Publish spares before dropping hdr.lock so a concurrent refiller seeing
                        // bump exhausted is guaranteed to find any spares already on the class list.
                        let _ch = Hold::new(&(*hdr).classes[ci].lock);
                        (*extra_tail).next = (*hdr).classes[ci].head;
                        (*hdr).classes[ci].head = extra_head;
                    }
                } else {
                    let _ch = Hold::new(&(*hdr).classes[ci].lock);
                    let head = (*hdr).classes[ci].head;
                    if !head.is_null() {
                        b = head;
                        (*hdr).classes[ci].head = (*b).next;
                        punched = (*b).size & kPunched != 0;
                    }
                }
            }
            if !b.is_null() {
                (*b).size = size;
            }
        } else {
            let mask = page - 1;
            let size = (n as u64 + core::mem::size_of::<Block>() as u64 + mask) & !mask;
            let _h = Hold::new(&(*hdr).lock);
            let mut prev: *mut *mut Block = &mut (*hdr).free_large;
            let mut it = (*hdr).free_large;
            while !it.is_null() {
                if (*it).size & !kPunched == size {
                    punched = (*it).size & kPunched != 0;
                    *prev = (*it).next;
                    break;
                }
                prev = &mut (*it).next;
                it = (*it).next;
            }
            if !it.is_null() {
                b = it;
            } else {
                fresh = true;
                (*hdr).bump = ((*hdr).bump + mask) & !mask;
                if (*hdr).bump + size <= kArenaSize {
                    b = base.add((*hdr).bump as usize).cast();
                    (*hdr).bump += size;
                }
            }
            if !b.is_null() {
                (*b).size = size;
            }
        }
    }
    if b.is_null() {
        fatal!("shared arena exhausted");
    }
    // The block is the caller's alone by now: cleared without holding any arena lock.
    // SAFETY: b is a valid Block allocated above and exclusively owned by this caller.
    unsafe {
        (*b).next = ptr::null_mut();
        let r = b.add(1).cast::<c_void>();
        if zero_fill && !fresh {
            let bytes = if punched { n.min(page as usize - size_of::<Block>()) } else { n };
            ptr::write_bytes(r.cast::<u8>(), 0, bytes);
        }
        r
    }
}

/// Zeroes [p, p+len) of arena memory, giving whole pages back to the system.
pub fn zero(p: *mut c_void, len: usize) {
    let page = g_page.load(Ordering::Relaxed) as usize;
    let mask = page - 1;
    let a = p as usize;
    let e = a + len;
    let pa = (a + mask) & !mask;
    let pe = e & !mask;
    // SAFETY: [p, p+len) is arena memory the caller owns.
    unsafe {
        if pe <= pa {
            ptr::write_bytes(p.cast::<u8>(), 0, len);
            return;
        }
        ptr::write_bytes(p.cast::<u8>(), 0, pa - a);
        if libc::madvise(pa as *mut c_void, pe - pa, libc::MADV_REMOVE) != 0 {
            ptr::write_bytes(pa as *mut u8, 0, pe - pa);
        }
        ptr::write_bytes(pe as *mut u8, 0, e - pe);
    }
}

pub fn free(p: *mut c_void) {
    free_with(p, |tail, size| {
        // SAFETY: the caller still owns this page-aligned block.
        unsafe { libc::madvise(tail, size, libc::MADV_REMOVE) == 0 }
    });
}

fn free_with(p: *mut c_void, discard: impl FnOnce(*mut c_void, usize) -> bool) {
    if p.is_null() {
        return;
    }
    let page = g_page.load(Ordering::Relaxed);
    // SAFETY: p came from alloc: a Block sits in front of it.
    unsafe {
        let b = p.cast::<Block>().sub(1);
        let raw_size = (*b).size & !kPunched;
        let c = class_of(raw_size as usize);
        let small = c >= 0 && (32u64 << c) == raw_size;
        // Give tail pages back to the memfd (before the lock: the block is still the caller's
        // alone) only for large (> 1 MiB) blocks. Size-class blocks (<= 1 MiB) stay warm on their
        // sharded freelists so hot Mach OOL / graphics / IPC churn never triggers MADV_REMOVE TLB
        // shootdowns or minor page-fault storms mid-frame.
        let punched =
            !small && raw_size > page && discard(b.cast::<u8>().add(page as usize).cast(), (raw_size - page) as usize);
        let hdr = *g_hdr.get();
        if small {
            let ci = c as usize;
            let _h = Hold::new(&(*hdr).classes[ci].lock);
            if punched {
                (*b).size = raw_size | kPunched;
            }
            (*b).next = (*hdr).classes[ci].head;
            (*hdr).classes[ci].head = b;
        } else {
            let _h = Hold::new(&(*hdr).lock);
            if punched {
                (*b).size = raw_size | kPunched;
            }
            (*b).next = (*hdr).free_large;
            (*hdr).free_large = b;
        }
    }
}

/// make<T>(count): count zeroed T in the arena (C++ default count 1).
pub fn make<T>(count: usize) -> *mut T {
    alloc(core::mem::size_of::<T>() * count).cast()
}

#[cfg(test)]
pub static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!(class_of(1), 0);
        assert_eq!(class_of(32), 0);
        assert_eq!(class_of(33), 1);
        assert_eq!(class_of(1 << 20), 15);
        assert_eq!(class_of((1 << 20) + 1), -1);
    }

    #[test]
    fn arena_alloc_free_reuse() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init();
        let a = alloc(10).cast::<u8>();
        // SAFETY: 10 bytes of fresh arena memory.
        unsafe {
            assert_eq!(*a, 0);
            *a = 7;
        }
        free(a.cast());
        let b = alloc(10).cast::<u8>();
        assert_eq!(a, b);
        // SAFETY: reused block, cleared by alloc.
        unsafe { assert_eq!(*b, 0) };
        let big = alloc(3 << 20);
        assert_eq!(big as usize & 4095, 16);
        free(big);
        assert_eq!(alloc(3 << 20), big);
    }

    #[test]
    fn arena_reuse_zeroes_dirty_raw_bytes_even_when_discard_fails() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init();
        for n in [1, 23, 65_537, 2 << 20] {
            let p = alloc_raw(n);
            // SAFETY: the test owns all n bytes and reads them only after zeroed allocation.
            unsafe { ptr::write_bytes(p.cast::<u8>(), 0x5a, n) };
            free_with(p, |_, _| false);
            let q = alloc(n);
            assert_eq!(q, p);
            assert!(unsafe { std::slice::from_raw_parts(q.cast::<u8>(), n) }.iter().all(|&v| v == 0));
            free(q);
        }
    }

    #[test]
    fn arena_reuse_preserves_discarded_pages() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init();
        const N: usize = 2 << 20;
        let p = alloc(N);
        // SAFETY: the large block owns its initial page and N bytes of page-aligned tail.
        unsafe {
            ptr::write_bytes(p.cast::<u8>(), 0xa5, N);
            free(p);
            let tail = p.cast::<Block>().sub(1).cast::<u8>().add(4096);
            let resident = || {
                let mut pages = [0u8; N / 4096];
                assert_eq!(libc::mincore(tail.cast(), N, pages.as_mut_ptr()), 0);
                pages.iter().filter(|p| **p & 1 != 0).count()
            };
            let discarded = libc::sysconf(libc::_SC_PAGESIZE) == 4096 && resident() == 0;
            let q = alloc(N);
            assert_eq!(p, q);
            if discarded {
                assert_eq!(resident(), 0);
            }
            assert!(std::slice::from_raw_parts(q.cast::<u8>(), N).iter().all(|&v| v == 0));
            free(q);
        }
    }

    #[test]
    fn arena_reuse_keeps_size_class_blocks_warm_without_madvise_faults() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init();
        const N: usize = 200 * 1024; // 256 KiB size class (<= 1 MiB)
        let m1 = alloc(N);
        let mut discard_called = false;
        // SAFETY: m1 owns N bytes of arena memory.
        unsafe {
            ptr::write_bytes(m1.cast::<u8>(), 0xa5, N);
            free_with(m1, |_, _| {
                discard_called = true;
                true
            });
            assert!(!discard_called, "hot size-class blocks must stay warm without MADV_REMOVE");
            let m2 = alloc(N);
            assert_eq!(m2, m1);
            assert!(std::slice::from_raw_parts(m2.cast::<u8>(), N).iter().all(|&v| v == 0));
            free(m2);
        }
    }

    #[test]
    fn sharded_classes_multithreaded_alloc_free() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        init();
        let threads: Vec<_> = (0..6)
            .map(|tid| {
                std::thread::spawn(move || {
                    let sizes = [16usize, 48, 200, 900, 4000, 65_536];
                    for iter in 0..400 {
                        let sz = sizes[(tid + iter) % sizes.len()];
                        let p = alloc(sz).cast::<u8>();
                        assert!(!p.is_null());
                        // SAFETY: caller exclusively owns [p, p+sz).
                        unsafe {
                            assert_eq!(*p, 0);
                            assert_eq!(*p.add(sz - 1), 0);
                            let tag = ((tid * 31 + iter) & 0xff) as u8 | 1;
                            *p = tag;
                            *p.add(sz - 1) = tag;
                            assert_eq!(*p, tag);
                            assert_eq!(*p.add(sz - 1), tag);
                        }
                        free(p.cast());
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
    }

    #[test]
    fn shared_lock_and_wait() {
        let l = Lock::new();
        {
            let _h = Hold::new(&l);
            assert_ne!(l.s_.load(Ordering::Relaxed) & kTid, 0);
        }
        assert_eq!(l.s_.load(Ordering::Relaxed), 0);
        let w = AtomicU32::new(1);
        assert!(!wait(&w, 1, 1_000_000, None));
        assert!(wait(&w, 2, 1_000_000, None));
    }
}
