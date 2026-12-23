// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/kevent.h, kernel/kevent.cpp (G5). kqueue/kevent: knotes for mach ports and port sets, timers, user events
//! and file descriptors (through a host epoll), on plain kqueues and on the process's workqueue
//! kqueue, whose events are delivered to workqueue threads (WQ_FLAG_THREAD_KEVENT).
//!
//! The tables are one `Global<State>` guarded by g_lock, as the C++'s file-scope arrays are. A knote or kqueue is
//! fetched again (`kn(i)`, `kqp(q)`) after any place g_lock is dropped, so no reference lives across another thread's
//! writes.

use core::cell::Cell;
use core::ffi::{c_int, c_long, c_uint, c_ulonglong, c_void};
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use crate::bsd_net;
use crate::commpage;
use crate::darwin as d;
use crate::global::Global;
use crate::ipc;
use crate::lock::{futex_call, Lock};
use crate::proc;
use crate::shm;
use crate::signals::{create_host_thread, current_thread};
use crate::sys::{errno, FUTEX_WAIT_PRIVATE, FUTEX_WAKE_PRIVATE};
use crate::threads;
use crate::trap::{Ctx, Sys};

const EVFILT_READ: i16 = -1;
const EVFILT_WRITE: i16 = -2;
const EVFILT_VNODE: i16 = -4;
const EVFILT_PROC: i16 = -5;
const EVFILT_SIGNAL: i16 = -6;
const EVFILT_TIMER: i16 = -7;
const EVFILT_MACHPORT: i16 = -8;
const EVFILT_FS: i16 = -9;
const EVFILT_USER: i16 = -10;
const EVFILT_VM: i16 = -12;
const EVFILT_SOCK: i16 = -13;
const EVFILT_MEMORYSTATUS: i16 = -14;
const EVFILT_EXCEPT: i16 = -15;
const EVFILT_WORKLOOP: i16 = -17;

// Darwin bsd/sys/event_private.h. The two halves of a connected stream can close independently.
const NOTE_READCLOSED: u32 = 0x2;
const NOTE_WRITECLOSED: u32 = 0x4;
const NOTE_CONNECTED: u32 = 0x800;
const NOTE_DISCONNECTED: u32 = 0x1000;

const EV_ADD: u16 = 0x1;
const EV_DELETE: u16 = 0x2;
const EV_ENABLE: u16 = 0x4;
const EV_DISABLE: u16 = 0x8;
const EV_ONESHOT: u16 = 0x10;
const EV_CLEAR: u16 = 0x20;
const EV_RECEIPT: u16 = 0x40;
const EV_DISPATCH: u16 = 0x80;
const EV_UDATA_SPECIFIC: u16 = 0x100;
const EV_ERROR: u16 = 0x4000;
const EV_EOF: u16 = 0x8000;

const KEVENT_FLAG_IMMEDIATE: u32 = 0x1;
const KEVENT_FLAG_ERROR_EVENTS: u32 = 0x2;
const KEVENT_FLAG_STACK_DATA: u32 = 0x8;
const KEVENT_FLAG_WORKQ: u32 = 0x20;
const KEVENT_FLAG_WORKQ_MANAGER: u32 = 0x200;
const KEVENT_FLAG_WORKLOOP: u32 = 0x400;

const NOTE_TRIGGER: u32 = 0x01000000;
const kManagerQos: i32 = 0x02000000; // _PTHREAD_PRIORITY_EVENT_MANAGER_FLAG
fn is_manager(qos: i32) -> bool {
    qos & kManagerQos != 0
}
const MACH_RCV_MSG: u32 = 0x2;

/// kevent_qos_s, the widest form; the narrow ones convert to it.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Kev {
    pub ident: u64,
    pub filter: i16,
    pub flags: u16,
    pub qos: i32,
    pub udata: u64,
    pub fflags: u32,
    pub xflags: u32,
    pub data: i64,
    pub ext: [u64; 4],
}
const _: () = assert!(core::mem::size_of::<Kev>() == 72);

impl Kev {
    const ZERO: Kev =
        Kev { ident: 0, filter: 0, flags: 0, qos: 0, udata: 0, fflags: 0, xflags: 0, data: 0, ext: [0; 4] };
}

#[derive(Clone, Copy)]
struct Knote {
    used: bool,
    kq: c_int,
    kev: Kev, // as registered (ident, filter, flags, fflags, data, udata, ext)
    enabled: bool,
    active: bool,  // condition holds / fired and not yet delivered
    counted: bool, // contributes to this queue's poll/select readiness
    fired: i64,    // timers: expirations; user: pending
    deadline: u64, // timers (mach absolute)
    interval: u64, // timers, in absolute ticks (0: one-shot)
    in_epoll: bool,
    edge_fd: c_int,
    port_key: u64,    // EVFILT_MACHPORT: the port or set it watches, whatever the name stands for later
    watch_token: u64, // identifies an epoll edge or Mach watch across slot reuse
    sock_state: u32,  // EVFILT_SOCK: observed levels, including a peer half-close
    wl_woken: bool,   // workloop sync waiter: SYNC_WAKE arrived
    p_execs: u32,     // EVFILT_PROC: the target's counters when last seen
    p_forks: u32,
    p_slot: u16,    // where it was in the process table
    p_pending: u32, // EVFILT_PROC: NOTE_* bits not yet delivered
    pressure_seen: u32,
    p_status: i32,      // its exit status
    busy: bool,         // being produced (g_lock may be dropped meanwhile)
    dying: bool,        // being dropped (g_lock may be dropped meanwhile)
    defer_delete: bool, // a delete was answered EINPROGRESS (the owner acknowledges)
    wait_token: u32,    // a SYNC_WAIT knote: its waiter's token (0 once the slot is reused)
    delivered: u32,     // events handed out (diagnostics)
    activations: u32,   // activate() calls: tells one that came while g_lock was dropped
    kq_prev: u16,       // 1-based intrusive doubly-linked list on owning Kq (0 = null)
    kq_next: u16,
    active_prev: u16, // 1-based circular doubly-linked list of enabled active knotes on owning Kq
    active_next: u16,
    in_active: bool,
}

impl Knote {
    const ZERO: Knote = Knote {
        used: false,
        kq: 0,
        kev: Kev::ZERO,
        enabled: false,
        active: false,
        counted: false,
        fired: 0,
        deadline: 0,
        interval: 0,
        in_epoll: false,
        edge_fd: -1,
        port_key: 0,
        watch_token: 0,
        sock_state: 0,
        wl_woken: false,
        p_execs: 0,
        p_forks: 0,
        p_slot: 0,
        p_pending: 0,
        pressure_seen: proc::PRESSURE_NORMAL,
        p_status: 0,
        busy: false,
        dying: false,
        defer_delete: false,
        wait_token: 0,
        delivered: 0,
        activations: 0,
        kq_prev: 0,
        kq_next: 0,
        active_prev: 0,
        active_next: 0,
        in_active: false,
    };
}

struct Kq {
    used: bool,
    workq: bool,
    fd: c_int,        // the eventfd that stands for this kqueue in the fd table
    active_refs: u32, // calls that can still refer to this slot after dropping g_lock
    ready_count: u32, // enabled active knotes on fd-backed queues, under g_lock
    seq: AtomicU32,
    waiters: u32,
    knote_head: u16,  // 1-based head of knotes attached to this Kq (0 = empty)
    active_head: u16, // 1-based circular head of enabled active knotes on this Kq (0 = empty)
    wl_id: u64,       // workloops: the dynamic kqueue id (libdispatch's wlh)
    servicing: bool,  // a workloop thread owns it
    servicer: u32,    // that thread's port
    requested: bool,  // a thread has been asked for and has not collected yet
    wl_qos: i32,
    owner: u32, // NOTE_WL_DISCOVER_OWNER: the thread holding the queue (no servicer
    // is started for the thread request while another thread owns it)
    owner_addr: u64, // dq_state that supplied this owner, zero for an explicit owner
    held: bool,      // made by kqueue_workloop_ctl and not destroyed yet
}

impl Kq {
    const ZERO: Kq = Kq {
        used: false,
        workq: false,
        fd: -1,
        active_refs: 0,
        ready_count: 0,
        seq: AtomicU32::new(0),
        waiters: 0,
        knote_head: 0,
        active_head: 0,
        wl_id: 0,
        servicing: false,
        servicer: 0,
        requested: false,
        wl_qos: 0,
        owner: 0,
        owner_addr: 0,
        held: false,
    };

    fn clear_owner(&mut self) {
        self.owner = 0;
        self.owner_addr = 0;
    }

    fn discover_owner(&mut self, addr: u64, state: u64) {
        let name = (state as u32) & !3; // low two bits are libdispatch flags
        if name == 0 {
            if addr != 0 && self.owner_addr == addr {
                self.clear_owner();
            }
        } else if self.servicing && self.servicer == (name | 3) {
            self.clear_owner(); // a servicer is never also the owner
        } else {
            self.owner = name | 3;
            self.owner_addr = addr;
        }
    }
}

const kMaxKnotes: usize = 16384;
const kMaxKqs: usize = 4096;
const kWlHash: usize = 8192; // power of 2, >= 2 * kMaxKqs
const NOTE_WL_THREAD_REQUEST: u32 = 0x1;
const NOTE_WL_SYNC_WAIT: u32 = 0x4;
const NOTE_WL_SYNC_WAKE: u32 = 0x8;
const NOTE_WL_END_OWNERSHIP: u32 = 0x20;
const NOTE_WL_DISCOVER_OWNER: u32 = 0x80;
const NOTE_WL_IGNORE_ESTALE: u32 = 0x100;
const NOTE_WL_DISCOVER_INTERMEDIATE: u32 = 0x200;

const kSockBits: usize = 65536;

// A sparse set of unconnected streams. A dup shares the socket's serial even
// after the original descriptor is closed, including above kSockBits.
#[derive(Clone, Copy)]
struct WaitingSocket {
    // Descriptor numbers have a zero upper word. A fileport key always
    // includes a nonzero generation there, including after slot reuse.
    key: u64,
    serial: u64,
}

/// The C++'s file-scope tables, all guarded by g_lock.
struct State {
    // Only timers with a pending deadline, including disabled timers that accumulate expirations.
    timers: [u64; kMaxKnotes.div_ceil(64)],
    // The EVFILT_PROC and EVFILT_MEMORYSTATUS knotes: all that a process event is looked up for.
    process_watches: [u64; kMaxKnotes.div_ceil(64)],
    // Published under g_lock by the timer thread. A cancelled deadline
    // still guarantees a rescan at that time.
    timer_next: u64,
    timer_wake_ns: Option<u64>, // host monotonic bound, independent of the guest counter
    wl_watch_armed: bool,
    wl_waiters: [u32; kMaxKnotes],
    knotes: [Knote; kMaxKnotes],
    /// One past the highest knote slot this process has used (slots are handed out lowest
    /// first, so the used ones sit at the bottom): what a scan of the table has to cover. The
    /// table is megabytes; a process has tens to hundreds of knotes.
    knote_end: c_int,
    free_knote_hint: c_int,
    kqs: [Kq; kMaxKqs],
    queue_fds: Vec<(c_int, c_int)>, // (descriptor, queue), including all dup aliases
    kq_end: c_int,
    /// Open-addressed map from workloop id (wl_id != 0) to kq index + 1 (0 = empty, -1 = tombstone).
    wl_hash: [i32; kWlHash],
    wl_tombstones: c_int,
    workq_kq: c_int,
    epoll: c_int,
    epoll_thread: libc::pthread_t,
    sock_connecting: [u64; kSockBits / 64],
    waiting: [WaitingSocket; kMaxKnotes],
    nwaiting: usize,
    next_socket: u64,
    watch_generation: u64,
    timer_thread: libc::pthread_t,
    threads_started: bool,
    proc_thread: libc::pthread_t,
    wl_stall: [u8; kMaxKqs],
    wl_ready: [i32; kMaxKqs], // wl_watchdog's `static int32_t ready[kMaxKqs]`
    busy_waiters: u32,
    collecting_thread: u32, // the workloop thread collecting now (under g_lock)
    next_token: u32,        // apply_workloop's `static uint32_t next_token`
}

static g_state: Global<State> = Global::new(State {
    timers: [0; kMaxKnotes.div_ceil(64)],
    process_watches: [0; kMaxKnotes.div_ceil(64)],
    timer_next: u64::MAX,
    timer_wake_ns: None,
    wl_watch_armed: false,
    wl_waiters: [0; kMaxKnotes],
    knotes: [Knote::ZERO; kMaxKnotes],
    knote_end: 0,
    free_knote_hint: 0,
    kqs: [Kq::ZERO; kMaxKqs],
    queue_fds: Vec::new(),
    kq_end: 0,
    wl_hash: [0; kWlHash],
    wl_tombstones: 0,
    workq_kq: -1,
    epoll: -1,
    epoll_thread: 0,
    sock_connecting: [0; kSockBits / 64],
    waiting: [WaitingSocket { key: 0, serial: 0 }; kMaxKnotes],
    nwaiting: 0,
    next_socket: 0,
    watch_generation: 0,
    timer_thread: 0,
    threads_started: false,
    proc_thread: 0,
    wl_stall: [0; kMaxKqs],
    wl_ready: [0; kMaxKqs],
    busy_waiters: 0,
    collecting_thread: 0,
    next_token: 0,
});

/// Per-knote sync-wait futexes so NOTE_WL_SYNC_WAKE wakes only its own waiter instead of
/// thundering-herding every thread sleeping on any workloop in the process.
static g_wl_seq: [AtomicU32; kMaxKnotes] = [const { AtomicU32::new(0) }; kMaxKnotes];
static g_lock: Lock = Lock::new();
static g_timer_seq: AtomicU32 = AtomicU32::new(0);
static g_busy_seq: AtomicU32 = AtomicU32::new(0);
// Sticky across exec. A forked child has a different guest pid, so it starts parked.
static g_proc_watch_pid: AtomicU32 = AtomicU32::new(0);

/// The tables. Callers hold g_lock (or run before other threads, after fork).
#[inline]
fn st() -> &'static mut State {
    // SAFETY: g_lock guards the state, as in the C++.
    unsafe { &mut *g_state.get() }
}
#[inline]
fn kn(i: c_int) -> &'static mut Knote {
    &mut st().knotes[i as usize]
}
#[inline]
fn kqp(q: c_int) -> &'static mut Kq {
    &mut st().kqs[q as usize]
}

/// Collects futex wakes under g_lock and flushes them after g_lock is released so woken
/// threads don't immediately contend on g_lock.
struct KevWakeBatch {
    items: [(*const AtomicU32, bool); KevWakeBatch::kMax],
    n: usize,
}

impl KevWakeBatch {
    const kMax: usize = 32;
    const fn new() -> Self {
        Self { items: [(ptr::null(), false); Self::kMax], n: 0 }
    }
    fn push(&mut self, w: *const AtomicU32, all: bool) {
        for it in &mut self.items[..self.n] {
            if it.0 == w {
                if all {
                    it.1 = true;
                }
                return;
            }
        }
        if self.n < Self::kMax {
            self.items[self.n] = (w, all);
            self.n += 1;
        } else {
            futex_call(w.cast(), FUTEX_WAKE_PRIVATE, if all { c_int::MAX } else { 1 }, ptr::null());
        }
    }
    fn flush(&mut self) {
        for it in &self.items[..self.n] {
            futex_call(it.0.cast(), FUTEX_WAKE_PRIVATE, if it.1 { c_int::MAX } else { 1 }, ptr::null());
        }
        self.n = 0;
    }
}

std::thread_local! {
    static g_kev_wakes: Cell<*mut KevWakeBatch> = const { Cell::new(ptr::null_mut()) };
}

fn queue_wake(w: &AtomicU32, all: bool) {
    let b = g_kev_wakes.with(|c| c.get());
    if !b.is_null() {
        // SAFETY: b is the batch of a KevHold alive on this thread.
        unsafe { (*b).push(w, all) };
    } else {
        futex_call(w.as_ptr().cast(), FUTEX_WAKE_PRIVATE, if all { c_int::MAX } else { 1 }, ptr::null());
    }
}

fn temp_unlock() {
    let b = g_kev_wakes.with(|c| c.get());
    g_lock.unlock();
    // SAFETY: as in queue_wake.
    if !b.is_null() && unsafe { (*b).n } > 0 {
        unsafe { (*b).flush() };
    }
}

/// struct KevHold: g_lock for its scope, wakes batched until it is released. The batch lives in the caller's frame
/// (kev_hold!) so its address stays put while the thread-local points at it.
struct KevHold {
    batch: *mut KevWakeBatch,
    prev: *mut KevWakeBatch,
}

impl KevHold {
    fn new(batch: &mut KevWakeBatch) -> Self {
        let prev = g_kev_wakes.with(|c| c.get());
        g_lock.lock();
        let batch: *mut KevWakeBatch = batch;
        g_kev_wakes.with(|c| c.set(batch));
        Self { batch, prev }
    }
}

impl Drop for KevHold {
    fn drop(&mut self) {
        let prev = self.prev;
        g_kev_wakes.with(|c| c.set(prev));
        g_lock.unlock();
        // SAFETY: the batch is declared before the hold in the same frame (kev_hold!), so it outlives it.
        unsafe { (*self.batch).flush() };
    }
}

macro_rules! kev_hold {
    () => {
        let mut __kev_batch = KevWakeBatch::new();
        let __kev_hold = KevHold::new(&mut __kev_batch);
    };
}

fn wl_slot_hash(mut id: u64) -> u32 {
    id ^= id >> 30;
    id = id.wrapping_mul(0xbf58476d1ce4e5b9);
    id ^= id >> 27;
    (id as u32) & (kWlHash as u32 - 1)
}

fn wl_hash_rebuild() {
    let s = st();
    for v in s.wl_hash.iter_mut() {
        if *v != 0 {
            *v = 0;
        }
    }
    s.wl_tombstones = 0;
    for i in 0..s.kq_end as usize {
        if !s.kqs[i].used || s.kqs[i].wl_id == 0 {
            continue;
        }
        let mut h = wl_slot_hash(s.kqs[i].wl_id) as usize;
        while s.wl_hash[h] > 0 {
            h = (h + 1) & (kWlHash - 1);
        }
        s.wl_hash[h] = i as i32 + 1;
    }
}

fn wl_hash_find(id: u64) -> c_int {
    if id == 0 {
        return -1;
    }
    let s = st();
    let mut h = wl_slot_hash(id) as usize;
    for _probe in 0..kWlHash {
        let v = s.wl_hash[h];
        if v == 0 {
            return -1;
        }
        if v > 0 && s.kqs[v as usize - 1].used && s.kqs[v as usize - 1].wl_id == id {
            return v - 1;
        }
        h = (h + 1) & (kWlHash - 1);
    }
    -1
}

fn wl_hash_insert(id: u64, kq: c_int) {
    if id == 0 {
        return;
    }
    let s = st();
    if s.wl_tombstones > (kWlHash / 4) as c_int {
        wl_hash_rebuild();
    }
    let mut h = wl_slot_hash(id) as usize;
    let mut first_tomb: isize = -1;
    for _probe in 0..kWlHash {
        let v = s.wl_hash[h];
        if v == 0 {
            if first_tomb >= 0 {
                s.wl_hash[first_tomb as usize] = kq + 1;
                s.wl_tombstones -= 1;
            } else {
                s.wl_hash[h] = kq + 1;
            }
            return;
        }
        if v < 0 && first_tomb < 0 {
            first_tomb = h as isize;
        }
        h = (h + 1) & (kWlHash - 1);
    }
    wl_hash_rebuild();
}

fn ns_to_abs(ns: u64) -> u64 {
    (u128::from(ns) * u128::from(commpage::kTimebaseDenom) / u128::from(commpage::kTimebaseNumer)) as u64
}

fn arm_wl_watchdog() {
    if !st().wl_watch_armed {
        st().wl_watch_armed = true;
        kick_timers();
    }
}

/// Atomic fast-path metadata so untracked close(fd) and idle socket hooks skip g_lock (iDroid #1251).
static g_ever_tracked_fd: [core::sync::atomic::AtomicU64; 16] = [const { core::sync::atomic::AtomicU64::new(0) }; 16];
static g_nwaiting_atomic: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

#[inline]
fn mark_tracked_fd(fd: c_int) {
    if (0..1024).contains(&fd) {
        g_ever_tracked_fd[(fd as usize) >> 6].fetch_or(1u64 << (fd & 63), Ordering::Release);
    }
}

#[inline]
fn is_tracked_fd(fd: c_int) -> bool {
    !(0..1024).contains(&fd)
        || (g_ever_tracked_fd[(fd as usize) >> 6].load(Ordering::Acquire) & (1u64 << (fd & 63))) != 0
}

#[inline]
fn sync_waiting_count() {
    g_nwaiting_atomic.store(st().nwaiting, Ordering::Release);
}

fn active_list_insert(i: c_int) {
    let k = kn(i);
    if k.in_active || !k.used || !k.enabled || !k.active || k.dying {
        return;
    }
    let idx = (i + 1) as u16;
    let q = kqp(k.kq);
    let head = q.active_head;
    if head == 0 {
        k.active_prev = idx;
        k.active_next = idx;
        q.active_head = idx;
    } else {
        let tail = kn(head as c_int - 1).active_prev;
        k.active_prev = tail;
        k.active_next = head;
        kn(tail as c_int - 1).active_next = idx;
        kn(head as c_int - 1).active_prev = idx;
    }
    k.in_active = true;
}

fn active_list_remove(i: c_int) {
    let k = kn(i);
    if !k.in_active {
        return;
    }
    let idx = (i + 1) as u16;
    let prev = k.active_prev;
    let next = k.active_next;
    let q = kqp(k.kq);
    if prev == idx {
        q.active_head = 0;
    } else {
        kn(prev as c_int - 1).active_next = next;
        kn(next as c_int - 1).active_prev = prev;
        if q.active_head == idx {
            q.active_head = next;
        }
    }
    k.active_prev = 0;
    k.active_next = 0;
    k.in_active = false;
}

fn sync_active(i: c_int) {
    let k = kn(i);
    if k.used && k.enabled && k.active && !k.dying {
        active_list_insert(i);
    } else {
        active_list_remove(i);
    }
    sync_readiness(kn(i));
}

/// Called with g_lock held when a knote's condition becomes true.
fn activate(i: c_int) {
    let k = kn(i);
    if !k.used {
        return;
    }
    k.active = true;
    k.activations = k.activations.wrapping_add(1);
    if !k.enabled {
        return;
    }
    sync_active(i);
    let k = kn(i);
    let kqi = k.kq;
    let qos = k.kev.qos;
    let q = kqp(kqi);
    if q.wl_id != 0 {
        arm_wl_watchdog();
        if !q.servicing && !q.requested && q.owner == 0 {
            q.requested = true;
            threads::workloop_request(q.wl_id, q.wl_qos);
        }
    } else if q.workq {
        threads::kevent_request(is_manager(qos));
    } else {
        signal_kq(kqi);
    }
}

// On an ordinary queue the nonblocking eventfd is level-triggered for
// poll/select. Only write on empty -> nonempty, so an EV_CLEAR watcher on
// this queue sees one edge until the last active knote drains. Never scan
// the full knote list here. Both transitions run under g_lock.
fn sync_readiness(k: &mut Knote) {
    let ready = k.used && k.enabled && k.active && !k.dying;
    if k.counted == ready {
        return;
    }
    let q = kqp(k.kq);
    if q.fd < 0 {
        k.counted = false;
        return;
    }
    k.counted = ready;
    if ready {
        q.ready_count += 1;
        if q.ready_count != 1 {
            return;
        }
    } else {
        q.ready_count -= 1;
        if q.ready_count != 0 {
            return;
        }
    }
    let mut value = 1u64;
    loop {
        // SAFETY: the queue owns a nonblocking eventfd and value holds
        // exactly the eight bytes required by eventfd on both paths.
        let rc = unsafe {
            if ready {
                libc::write(q.fd, (&raw const value).cast(), 8)
            } else {
                libc::read(q.fd, (&raw mut value).cast(), 8)
            }
        };
        if rc >= 0 || errno() != libc::EINTR {
            break;
        }
    }
}

fn signal_kq(kq: c_int) {
    let q = kqp(kq);
    if q.workq {
        return; // activate() asks for the right kind of workqueue thread
    }
    q.seq.fetch_add(1, Ordering::Release);
    if q.waiters > 0 {
        queue_wake(&q.seq, true);
    }
}

// Watchers can deliver a snapshot after EV_DELETE and reuse of this slot.
// The low 16 bits identify the knote and the remaining bits its registration.
fn next_watch_token(i: c_int) -> u64 {
    let s = st();
    s.watch_generation = s.watch_generation.wrapping_add(1);
    (1u64 << 63) | (s.watch_generation << 16) | (i as u32 as u64)
}

fn mach_watch_is_live(i: c_int, cookie: u64) -> bool {
    if i as usize >= kMaxKnotes {
        return false;
    }
    let k = kn(i);
    k.used && !k.dying && k.kev.filter == EVFILT_MACHPORT && k.watch_token == cookie
}

fn port_ready_locked(cookie: u64) {
    let i = cookie as u16 as c_int;
    if !mach_watch_is_live(i, cookie) {
        return;
    }
    if crate::log::log_on(crate::log::Log::kTrap) {
        let k = kn(i);
        let q = kqp(k.kq);
        logf!(
            "  port ready: knote %d used %d ident %#llx filter %d enabled %d flags %#x kq %d wl %#llx servicing %d (port %#x) requested %d owner %#x",
            i,
            k.used as c_int,
            k.kev.ident,
            k.kev.filter as c_int,
            k.enabled as c_int,
            k.kev.flags as c_uint,
            k.kq,
            q.wl_id,
            q.servicing as c_int,
            q.servicer,
            q.requested as c_int,
            q.owner
        );
    }
    activate(i);
}

fn port_ready(cookie: u64) {
    // From the IPC watcher thread: do not call back into the IPC layer here.
    kev_hold!();
    port_ready_locked(cookie);
}

fn ports_ready_batch(cookies: &[u64]) {
    if cookies.is_empty() {
        return;
    }
    // Single g_lock acquisition for the entire watch_main batch (iDroid #1251).
    kev_hold!();
    for &cookie in cookies {
        port_ready_locked(cookie);
    }
}

fn set_sock_connecting(fd: c_int, v: bool) {
    if fd < 0 || fd as usize >= kSockBits {
        return;
    }
    let bit = 1u64 << (fd & 63);
    let s = st();
    if v {
        s.sock_connecting[(fd >> 6) as usize] |= bit;
    } else {
        s.sock_connecting[(fd >> 6) as usize] &= !bit;
    }
}

fn waiting_socket(fd: c_int) -> u64 {
    waiting_key(fd as u32 as u64)
}

fn waiting_key(key: u64) -> u64 {
    let s = st();
    for w in &s.waiting[..s.nwaiting] {
        if w.key == key {
            return w.serial;
        }
    }
    0
}

fn forget_socket(fd: c_int) {
    forget_key(fd as u32 as u64);
}

fn forget_key(key: u64) {
    let s = st();
    for i in 0..s.nwaiting {
        if s.waiting[i].key != key {
            continue;
        }
        s.nwaiting -= 1;
        s.waiting[i] = s.waiting[s.nwaiting];
        sync_waiting_count();
        return;
    }
}

fn connect_started(fd: c_int) -> bool {
    (fd as usize) < kSockBits && (st().sock_connecting[(fd >> 6) as usize] & (1u64 << (fd & 63))) != 0
}

fn socket_watch_ready(fd: c_int) -> bool {
    if connect_started(fd) {
        return true;
    }
    if fd < 0 || waiting_socket(fd) != 0 {
        return false;
    }
    // TCP_INFO also sees SYN_SENT on inherited or duplicated streams before
    // getpeername succeeds. Its first byte is the Linux TCP state.
    // SAFETY: both queries receive a length bounded by the destination object.
    unsafe {
        let mut state: u8 = 0;
        let mut size: libc::socklen_t = 1;
        if libc::getsockopt(fd, libc::IPPROTO_TCP, libc::TCP_INFO, (&raw mut state).cast(), &mut size) == 0 && size == 1
        {
            const TCP_CLOSE: u8 = 7;
            const TCP_LISTEN: u8 = 10;
            if matches!(state, TCP_CLOSE | TCP_LISTEN) {
                return false;
            }
            set_sock_connecting(fd, true);
            return true;
        }
        // Non-TCP descriptors, including Unix stream socketpairs.
        let mut ss: libc::sockaddr_storage = core::mem::zeroed();
        let mut len = core::mem::size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        libc::getpeername(fd, (&mut ss as *mut libc::sockaddr_storage).cast(), &mut len) == 0
    }
}

fn epoll_events(k: &Knote) -> u32 {
    if k.kev.filter == EVFILT_READ {
        return (libc::EPOLLIN | libc::EPOLLRDHUP) as u32;
    }
    if k.kev.filter == EVFILT_WRITE {
        return libc::EPOLLOUT as u32;
    }
    if k.kev.filter == EVFILT_SOCK {
        if k.sock_state & NOTE_DISCONNECTED != 0 {
            return 0;
        }
        let mut events = if k.sock_state & NOTE_CONNECTED == 0 { libc::EPOLLOUT } else { 0 };
        if k.kev.fflags & !k.sock_state & NOTE_READCLOSED != 0 {
            events |= libc::EPOLLRDHUP;
        }
        // RDHUP remains asserted after a peer FIN. Wait only for full close from then on.
        if events == 0 && k.kev.fflags & (NOTE_DISCONNECTED | NOTE_WRITECLOSED) != 0 {
            events = libc::EPOLLHUP;
        }
        return events as u32;
    }
    0
}

/// epoll has one registration per fd. Network.framework watches the same socket
/// for incoming data and completion of a nonblocking connect at the same time.
fn update_epoll(fd: c_int) {
    let s = st();
    if s.epoll < 0 {
        return;
    }
    let mut ev = libc::epoll_event { events: 0, u64: fd as u32 as u64 };
    for i in 0..s.knote_end as usize {
        let k = &s.knotes[i];
        if !k.used || k.dying || !k.in_epoll || k.kev.ident != fd as u64 {
            continue;
        }
        ev.events |= epoll_events(k);
    }
    // SAFETY: plain epoll_ctl calls on this process's epoll.
    unsafe {
        if ev.events == 0 {
            libc::epoll_ctl(s.epoll, libc::EPOLL_CTL_DEL, fd, ptr::null_mut());
            return;
        }
        ev.events |= libc::EPOLLONESHOT as u32;
        if libc::epoll_ctl(s.epoll, libc::EPOLL_CTL_MOD, fd, &mut ev) != 0 {
            libc::epoll_ctl(s.epoll, libc::EPOLL_CTL_ADD, fd, &mut ev);
        }
    }
}

// EPOLL_CTL_MOD polls again, so sharing the one-shot registration with
// EV_CLEAR would replay writable events every time the read side is armed.
fn persistent_edge(flags: u16) -> bool {
    (flags & (EV_CLEAR | EV_ONESHOT | EV_DISPATCH)) == EV_CLEAR
}

const kEdgeFdMin: c_int = 900;

fn register_edge(i: c_int, fd: c_int) -> c_int {
    let ident = kn(i).kev.ident as c_int;
    // Reserve the private duplicate at EV_ADD, so any allocation error reaches
    // the caller. Defer EPOLL_CTL_ADD itself until connect or listen.
    if waiting_socket(ident) != 0 {
        let k = kn(i);
        k.edge_fd = fd;
        k.watch_token = 0;
        return 0;
    }
    let err = arm_edge(i, fd, libc::EPOLL_CTL_ADD);
    if err == 0 {
        kn(i).edge_fd = fd;
    }
    err
}

/// Watches the private duplicate `fd` under a new token: epoll reports it once if it is ready now (CTL_ADD and
/// CTL_MOD both look), and an event still on its way under the old token is dropped.
fn arm_edge(i: c_int, fd: c_int, op: c_int) -> c_int {
    let token = next_watch_token(i);
    let mut ev = libc::epoll_event { events: epoll_events(kn(i)) | (libc::EPOLLET as u32), u64: token };
    // SAFETY: plain epoll_ctl on this process's epoll.
    if unsafe { libc::epoll_ctl(st().epoll, op, fd, &mut ev) } < 0 {
        return d::err(errno());
    }
    kn(i).watch_token = token;
    0
}

fn watch_edge(i: c_int) -> c_int {
    let ident = kn(i).kev.ident as c_int;
    // SAFETY: plain fcntl dup above kEdgeFdMin.
    let fd = unsafe { libc::fcntl(ident, libc::F_DUPFD_CLOEXEC, kEdgeFdMin) };
    if fd < 0 {
        return d::err(errno());
    }
    let err = register_edge(i, fd);
    if err != 0 {
        // SAFETY: fd was just allocated above.
        unsafe { libc::close(fd) };
    }
    err
}

fn unwatch_edge(i: c_int) {
    let epoll = st().epoll;
    let k = kn(i);
    // SAFETY: k.edge_fd is the private duplicate owned by this knote.
    unsafe {
        libc::epoll_ctl(epoll, libc::EPOLL_CTL_DEL, k.edge_fd, ptr::null_mut());
        libc::close(k.edge_fd);
    }
    k.edge_fd = -1;
    k.watch_token = 0;
}

// Ordinary registration data is a nonnegative fd. Edge registrations set bit 63.
const kNetworkEvent: u64 = 1u64 << 62;

extern "C" fn epoll_main(_: *mut c_void) -> *mut c_void {
    let mut evs = [libc::epoll_event { events: 0, u64: 0 }; 64];
    loop {
        // SAFETY: epoll_wait writes at most 64 events.
        let n = unsafe { libc::epoll_wait(st().epoll, evs.as_mut_ptr(), 64, -1) };
        if n < 0 {
            continue;
        }
        kev_hold!();
        for e in &evs[..n as usize] {
            if e.u64 == kNetworkEvent {
                // The registration path takes the network lock before the kevent lock.
                temp_unlock();
                bsd_net::necp_route_event();
                g_lock.lock();
                continue;
            }
            let fd = e.u64 as u32 as c_int;
            let events = e.events;
            if (e.u64 >> 63) != 0 {
                let j = fd & 0xffff;
                let k = kn(j);
                if k.watch_token != e.u64 {
                    continue;
                }
                if events & (libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0 {
                    k.kev.flags |= EV_EOF;
                }
                activate(j);
                continue;
            }
            for j in 0..st().knote_end {
                let k = kn(j);
                if !k.used || k.dying || !k.in_epoll || k.kev.ident != fd as u64 {
                    continue;
                }
                let ready = epoll_events(k);
                let errhup = (libc::EPOLLERR | libc::EPOLLHUP) as u32;
                if events & (ready | errhup) == 0 {
                    continue;
                }
                k.in_epoll = false;
                if k.kev.filter == EVFILT_SOCK {
                    // A FIN can arrive with unread response data. Keep the connection usable in the
                    // reverse direction and leave any pending SO_ERROR for the guest to consume.
                    let previous = k.sock_state;
                    if events & errhup != 0 {
                        k.sock_state = NOTE_DISCONNECTED | NOTE_READCLOSED | NOTE_WRITECLOSED;
                    } else {
                        k.sock_state |= NOTE_CONNECTED;
                        if events & libc::EPOLLRDHUP as u32 != 0 {
                            k.sock_state |= NOTE_READCLOSED;
                        }
                    }
                    if k.sock_state & !previous & k.kev.fflags == 0 {
                        k.in_epoll = epoll_events(k) != 0;
                        continue;
                    }
                } else if if k.kev.filter == EVFILT_READ {
                    events & (libc::EPOLLHUP | libc::EPOLLRDHUP) as u32 != 0
                } else {
                    events & libc::EPOLLHUP as u32 != 0
                } {
                    k.kev.flags |= EV_EOF;
                }
                activate(j);
            }
            update_epoll(fd);
        }
    }
}

/// A free knote slot, or -1. The caller attaches it via attach_knote().
fn free_knote() -> c_int {
    let s = st();
    for j in s.free_knote_hint as usize..kMaxKnotes {
        if !s.knotes[j].used {
            if j as c_int >= s.knote_end {
                s.knote_end = j as c_int + 1;
            }
            s.free_knote_hint = j as c_int + 1;
            return j as c_int;
        }
    }
    for j in 0..s.free_knote_hint as usize {
        if !s.knotes[j].used {
            s.free_knote_hint = j as c_int + 1;
            return j as c_int;
        }
    }
    -1
}

fn attach_knote(i: c_int, kq: c_int) {
    let head = kqp(kq).knote_head;
    let k = kn(i);
    k.used = true;
    k.kq = kq;
    k.kq_prev = 0;
    k.kq_next = head;
    if head != 0 {
        kn(head as c_int - 1).kq_prev = (i + 1) as u16;
    }
    kqp(kq).knote_head = (i + 1) as u16;
}

fn detach_knote(i: c_int) {
    let k = kn(i);
    if !k.used {
        return;
    }
    let (prev, next) = (k.kq_prev, k.kq_next);
    if prev != 0 {
        kn(prev as c_int - 1).kq_next = next;
    } else {
        kqp(k.kq).knote_head = next;
    }
    if next != 0 {
        kn(next as c_int - 1).kq_prev = prev;
    }
    k.kq_prev = 0;
    k.kq_next = 0;
    k.used = false;
    sync_active(i);
    if k.kev.filter == EVFILT_TIMER {
        disarm_timer(i);
    }
    remove_process_watch(i);
    if i < st().free_knote_hint {
        st().free_knote_hint = i;
    }
}

fn read_u64(addr: u64) -> u64 {
    // SAFETY: a guest address libdispatch handed the kernel (memcpy in the C++).
    unsafe { ptr::read_unaligned(addr as *const u64) }
}

/// The thread holding a workloop's drain lock right now (0: free), read from the dispatch
/// queue state its thread request names (low 32 bits: owner port | DLOCK bits).
fn wl_lock_owner(kq: c_int) -> u32 {
    let mut cur = kqp(kq).knote_head;
    while cur != 0 {
        let k = kn(cur as c_int - 1);
        if k.kev.filter == EVFILT_WORKLOOP && (k.kev.fflags & NOTE_WL_THREAD_REQUEST) != 0 && k.kev.ext[1] != 0 {
            let cur_v = read_u64(k.kev.ext[1]);
            let o = (cur_v as u32) & !3u32;
            return if o != 0 { o | 3 } else { 0 };
        }
        cur = k.kq_next;
    }
    0
}

/// A sync drain can finish after DISCOVER_OWNER without another poke.
/// Recheck only a pending thread request for the same queue state word.
/// A child queue, unreadable word or another holder cannot release it.
fn wl_unowned(kq: c_int) -> bool {
    let q = kqp(kq);
    if q.owner == 0 {
        return wl_lock_owner(kq) == 0;
    }
    if q.owner_addr == 0 {
        return false;
    }
    let mut cur = q.knote_head;
    while cur != 0 {
        let k = kn(cur as c_int - 1);
        cur = k.kq_next;
        if !k.enabled
            || !k.active
            || k.busy
            || k.kev.filter != EVFILT_WORKLOOP
            || k.kev.fflags & NOTE_WL_THREAD_REQUEST == 0
            || k.kev.ext[1] != q.owner_addr
        {
            continue;
        }
        let mut state = 0u64;
        if crate::bsd_sysctl::copy_in((&raw mut state).cast(), q.owner_addr, 8)
            && (state as u32) & !3 == 0
            && !wl_state_stale(&k.kev, state)
        {
            q.clear_owner();
            return true;
        }
        return false;
    }
    false
}

/// Watchdog for lost workloop wakeups: a workloop with deliverable events, no thread asked
/// for and no servicer, for two passes in a row, gets a thread (and its state is logged:
/// each such case is a kernel bug to find).
fn wl_watchdog_locked() -> bool {
    let s = st();
    // The first deliverable knote of each kqueue, in one pass over the knotes.
    for q in 0..s.kq_end as usize {
        s.wl_ready[q] = -1;
    }
    for i in 0..s.knote_end as usize {
        let n = &s.knotes[i];
        if n.used && n.enabled && n.active && !n.busy && n.kq >= 0 && n.kq < s.kq_end && s.wl_ready[n.kq as usize] < 0 {
            s.wl_ready[n.kq as usize] = i as i32;
        }
    }
    let mut active = false;
    for q in 0..s.kq_end {
        let qi = q as usize;
        let k = kqp(q);
        if !k.used || k.wl_id == 0 {
            s.wl_stall[qi] = 0;
            continue;
        }
        active |= s.wl_ready[qi] >= 0 || k.requested || k.servicing || k.owner != 0;
        let stalled = s.wl_ready[qi] >= 0 && !k.requested && !k.servicing && wl_unowned(q);
        if !stalled {
            s.wl_stall[qi] = 0;
            continue;
        }
        s.wl_stall[qi] += 1;
        if s.wl_stall[qi] < 2 {
            continue;
        }
        s.wl_stall[qi] = 0;
        let n = kn(s.wl_ready[qi]);
        logf!(
            "ikernel: workloop %#llx stalled (pid %d): knote %d ident %#llx filter %d, owner %#x: thread requested",
            k.wl_id,
            proc::self_pid(),
            s.wl_ready[qi],
            n.kev.ident,
            n.kev.filter as c_int,
            k.owner
        );
        k.requested = true;
        threads::workloop_request(k.wl_id, k.wl_qos);
    }
    active
}

fn disarm_timer(i: c_int) {
    st().timers[i as usize / 64] &= !(1 << (i % 64));
}

// Snapshot one word at a time under g_lock. Expiring a one-shot clears its
// bit without disturbing other pending timers or changing their slot order.
fn expire_armed(now: u64) -> u64 {
    let mut next = u64::MAX;
    for word in 0..(st().knote_end as usize).div_ceil(64) {
        let mut bits = st().timers[word];
        let base = (word * 64) as c_int;
        if bits == u64::MAX {
            next = next.min(expire_timers(now, base..base + 64));
        } else if bits != 0 {
            let slots = std::iter::from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                Some(base + bit as c_int)
            });
            next = next.min(expire_timers(now, slots));
        }
    }
    next
}

fn expire_timers(now: u64, timers: impl Iterator<Item = c_int>) -> u64 {
    let mut next = u64::MAX;
    for i in timers {
        let k = kn(i);
        debug_assert!(k.used && k.kev.filter == EVFILT_TIMER && k.deadline != 0);
        if k.deadline <= now {
            if k.interval != 0 {
                let missed = (now - k.deadline) / k.interval + 1;
                k.fired = k.fired.saturating_add(i64::try_from(missed).unwrap_or(i64::MAX));
                k.deadline = k.deadline.saturating_add(missed.saturating_mul(k.interval));
            } else {
                k.fired += 1;
                k.deadline = 0;
                disarm_timer(i);
            }
            activate(i);
        }
        let k = kn(i);
        if k.deadline != 0 && k.deadline < next {
            next = k.deadline;
        }
    }

    next
}

fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a writable timespec.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn wake_bound(now: u64, next: u64, mono_ns: u64) -> u64 {
    let delay = commpage::tick_time(next.saturating_sub(now), true);
    mono_ns.saturating_add((delay.tv_sec as u64).saturating_mul(1_000_000_000)).saturating_add(delay.tv_nsec as u64)
}

#[derive(Default)]
struct TimerSchedule {
    watchdog: Option<u64>,
    network: Option<u64>,
}

impl TimerSchedule {
    // Called with g_lock held. No timer, workloop or NECP descriptor means
    // an indefinite futex wait. A new source wakes the thread via g_timer_seq.
    fn scan(&mut self, now: u64, necp: bool) -> (u64, bool) {
        const SEC: u64 = commpage::kFrequency;
        let mut next = expire_armed(now);
        // A host relative futex wait can lag the guest counter after suspend.
        // Bound rechecks only when there is a pending guest timer.
        if next != u64::MAX {
            next = next.min(now.saturating_add(SEC));
        }
        if st().wl_watch_armed {
            let due = self.watchdog.get_or_insert_with(|| now.saturating_add(SEC));
            if now >= *due {
                st().wl_watch_armed = wl_watchdog_locked();
                *due = now.saturating_add(SEC);
            }
            if st().wl_watch_armed {
                next = next.min(*due);
            } else {
                self.watchdog = None;
            }
        }
        let mut route_due = false;
        if necp {
            let due = self.network.get_or_insert_with(|| now.saturating_add(3 * SEC));
            if now >= *due {
                route_due = true;
                *due = now.saturating_add(3 * SEC);
            }
            next = next.min(*due);
        } else {
            self.network = None;
        }
        st().timer_next = next;
        st().timer_wake_ns = (next != u64::MAX).then(|| wake_bound(now, next, monotonic_ns()));
        (next, route_due)
    }
}

extern "C" fn timer_main(_: *mut c_void) -> *mut c_void {
    let mut schedule = TimerSchedule::default();
    loop {
        // Read the sequence before checking NECP: the first open signals
        // without g_lock and can race us all the way up to FUTEX_WAIT.
        let seq = g_timer_seq.load(Ordering::Acquire);
        let (next, route_due) = {
            kev_hold!();
            schedule.scan(commpage::absolute_time(), bsd_net::necp_opened())
        };
        if route_due {
            // NECP may call watch_network with its lock held.
            bsd_net::necp_route_tick();
            continue;
        }
        let ts;
        let mut tp: *const libc::timespec = ptr::null();
        if next != u64::MAX {
            let now = commpage::absolute_time();
            if next <= now {
                continue;
            }
            ts = commpage::tick_time(next - now, true);
            tp = &ts;
        }
        futex_call(g_timer_seq.as_ptr().cast(), FUTEX_WAIT_PRIVATE, seq as c_int, tp);
    }
}

const NOTE_EXIT: u32 = 0x80000000;
const NOTE_FORK: u32 = 0x40000000;
const NOTE_EXEC: u32 = 0x20000000;
const NOTE_EXITSTATUS: u32 = 0x04000000;

fn add_process_watch(i: c_int) {
    st().process_watches[i as usize / 64] |= 1 << (i % 64);
}

/// The EVFILT_PROC and EVFILT_MEMORYSTATUS knotes, in slot order. Nothing is taken out or added while it runs.
fn process_watches() -> impl Iterator<Item = c_int> {
    (0..(st().knote_end as usize).div_ceil(64)).flat_map(|word| {
        let mut bits = st().process_watches[word];
        std::iter::from_fn(move || {
            (bits != 0).then(|| {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                (word * 64) as c_int + bit as c_int
            })
        })
    })
}

/// A knote goes. With the last one on a process, its events stop waking this process's watcher. Idents that differ only
/// above the pid are separate knotes on one process, as in XNU's filt_procattach.
fn remove_process_watch(i: c_int) {
    let word = &mut st().process_watches[i as usize / 64];
    let bit = 1 << (i % 64);
    if *word & bit == 0 {
        return;
    }
    *word &= !bit;
    let gone = &kn(i).kev;
    let pid = gone.ident as i32;
    if gone.filter == EVFILT_PROC
        && !process_watches().any(|j| kn(j).kev.filter == EVFILT_PROC && kn(j).kev.ident as i32 == pid)
    {
        proc::unwatch_proc(pid);
    }
}

/// Brings the EVFILT_PROC and EVFILT_MEMORYSTATUS knotes up to date after a process event, reading the process table
/// in one hold of its lock for each batch of them. Called with g_lock held.
fn process_scan() {
    const BATCH: usize = 64;
    let pressure = proc::pressure_note();
    let mut knotes = [0; BATCH];
    let mut states = [proc::EventState::default(); BATCH];
    let mut n = 0;
    let flush = |knotes: &[c_int], states: &mut [proc::EventState]| {
        if !states.is_empty() {
            proc::event_states(states);
            for (&i, state) in knotes.iter().zip(states) {
                proc_check(i, state);
            }
        }
    };
    for i in process_watches() {
        let k = kn(i);
        if k.kev.filter == EVFILT_MEMORYSTATUS {
            if pressure_changed(k, pressure) {
                activate(i);
            } else if (k.counted || k.in_active) && !k.active {
                sync_active(i);
            }
            continue;
        }
        knotes[n] = i;
        states[n] = proc::EventState { pid: k.kev.ident as i32, slot: k.p_slot, ..Default::default() };
        n += 1;
        if n == BATCH {
            flush(&knotes, &mut states);
            n = 0;
        }
    }
    flush(&knotes[..n], &mut states[..n]);
}

/// Updates EVFILT_PROC knote i from its target's state; activates it if a note it asked for
/// happened. Called with g_lock held.
fn proc_check(i: c_int, state: &proc::EventState) {
    let k = kn(i);
    let mut notes = 0u32;
    let mut exited = true; // reaped meanwhile
    let mut status = k.p_status;
    if state.found {
        (k.p_slot, exited, status) = (state.slot, state.exited, state.status);
        if state.execs != k.p_execs {
            notes |= NOTE_EXEC;
            k.p_execs = state.execs;
        }
        if state.forks != k.p_forks {
            notes |= NOTE_FORK;
            k.p_forks = state.forks;
        }
    }
    if exited && (k.p_pending & NOTE_EXIT) == 0 && (k.kev.flags & EV_EOF) == 0 {
        notes |= NOTE_EXIT;
        k.p_status = status;
    }
    notes &= k.kev.fflags | NOTE_EXIT; // exit is always reported
    if notes == 0 {
        return;
    }
    k.p_pending |= notes;
    activate(i);
}

// Only the latest pressure state is actionable. In particular, cancel a queued
// warning if memory has already recovered while the watch was disabled.
fn pressure_changed(k: &mut Knote, note: u32) -> bool {
    if k.pressure_seen == note {
        return false;
    }
    k.pressure_seen = note;
    k.active = k.kev.fflags & note != 0;
    k.active
}

/// Wake a leaf's private watcher for its first child, process watch or pressure subscription.
pub fn watch_processes() {
    let pid = proc::self_pid() as u32;
    if pid > 1 && g_proc_watch_pid.swap(pid, Ordering::Release) != pid {
        queue_wake(&g_proc_watch_pid, true);
    }
}

extern "C" fn proc_main(_: *mut c_void) -> *mut c_void {
    let w = proc::events_word();
    let pid = proc::self_pid() as u32;
    if pid > 1 {
        loop {
            let seen = g_proc_watch_pid.load(Ordering::Acquire);
            if seen == pid {
                break;
            }
            futex_call(g_proc_watch_pid.as_ptr().cast(), FUTEX_WAIT_PRIVATE, seen as c_int, ptr::null());
        }
    }
    loop {
        let seq = w.load(Ordering::SeqCst);
        // Children that were killed: looked for whenever something happens to a process and,
        // while there are children, once a second.
        let children = proc::poll_children();
        {
            kev_hold!();
            process_scan();
        }
        // PID 1 samples pressure even before the first child is published.
        shm::wait(w, seq, if pid == 1 || children { 1000000000 } else { -1 }, None);
    }
}

fn start_threads() {
    let s = st();
    if s.threads_started {
        return;
    }
    s.threads_started = true;
    ipc::set_ready_batch_hook(ports_ready_batch);
    // SAFETY: plain system call.
    s.epoll = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
    create_host_thread(&mut s.epoll_thread, ptr::null(), epoll_main, ptr::null_mut());
    create_host_thread(&mut s.timer_thread, ptr::null(), timer_main, ptr::null_mut());
    create_host_thread(&mut s.proc_thread, ptr::null(), proc_main, ptr::null_mut());
}

fn kick_timers() {
    g_timer_seq.fetch_add(1, Ordering::Release);
    queue_wake(&g_timer_seq, false);
}

/// NECP's first open can happen while the timer thread is parked indefinitely.
pub fn wake_timers() {
    kick_timers();
}

fn epoll_arm(i: c_int) {
    let k = kn(i);
    if k.edge_fd >= 0 || k.in_epoll || epoll_events(k) == 0 {
        return;
    }
    // Linux polls a stream socket that was never connected as hung up (and writable). XNU's
    // read and write filters report nothing there (bsd/kern/uipc_socket.c, filt_soread_common and
    // filt_sowrite_common): Network.framework adds its filters before it connects, and an EV_EOF
    // then fails the connection at once (ENETDOWN, "The Internet connection appears to be
    // offline"). Armed once the socket connects or listens (socket_ready).
    if (k.kev.filter == EVFILT_READ || k.kev.filter == EVFILT_WRITE) && waiting_socket(k.kev.ident as c_int) != 0 {
        return;
    }
    k.in_epoll = true;
    update_epoll(k.kev.ident as c_int);
}

const NOTE_ABSOLUTE: u32 = 0x8;
const NOTE_MACHTIME: u32 = 0x100;

// XNU filt_timervalidate: a signed negative interval is an immediate one-shot.
// A wall deadline is converted to the Mach epoch once, at registration.
fn timer_params(c: &Kev) -> Result<(u64, u64), c_int> {
    let unit = match c.fflags & (NOTE_MACHTIME | 7) {
        0 => 1_000_000,
        1 => 1_000_000_000,
        2 => 1_000,
        4 => 1,
        NOTE_MACHTIME => 0,
        _ => return Err(d::EINVAL_),
    };
    if c.fflags & 0x10 != 0 && c.ext[1].checked_mul(unit).is_none() {
        return Err(d::ERANGE_);
    }
    let absolute = c.fflags & NOTE_ABSOLUTE != 0;
    if !absolute && c.data < 0 {
        return Ok((1, 0));
    }
    let value = c.data as u64;
    let ns = value.checked_mul(unit).ok_or(d::ERANGE_)?;
    if absolute {
        if unit == 0 {
            return Ok((value.max(1), 0));
        }
        let (wall, ticks) = commpage::wall_sample().ok_or(d::EIO_)?;
        let wall_ns = u64::try_from(wall.tv_sec)
            .ok()
            .and_then(|s| s.checked_mul(1_000_000_000))
            .and_then(|s| s.checked_add(wall.tv_nsec as u64))
            .ok_or(d::ERANGE_)?;
        return Ok((ticks.saturating_add(ns_to_abs(ns.saturating_sub(wall_ns))).max(1), 0));
    }
    let delta = if unit == 0 { value } else { ns_to_abs(ns) };
    let due = commpage::absolute_time().checked_add(delta).ok_or(d::ERANGE_)?;
    Ok((due.max(1), if c.flags & EV_ONESHOT == 0 { delta } else { 0 }))
}

fn timer_set(i: c_int, params: (u64, u64)) {
    let k = kn(i);
    (k.deadline, k.interval) = params;
    if k.kev.fflags & NOTE_ABSOLUTE != 0 {
        k.kev.flags |= EV_ONESHOT;
    }
    k.fired = 0;
    k.active = false;
    sync_active(i);
    st().timers[i as usize / 64] |= 1 << (i % 64);
    let earlier = params.0 < st().timer_next
        || st().timer_wake_ns.is_some_and(|bound| {
            // Suspend can advance the counter while CLOCK_MONOTONIC is paused.
            let now = commpage::absolute_time();
            let mono = monotonic_ns();
            st().timer_next <= now
                || bound <= mono
                || wake_bound(now, params.0.min(now.saturating_add(commpage::kFrequency)), mono) < bound
        });
    if earlier {
        // A wake is queued, so further registrations need no second wake
        // until the timer thread has taken its next snapshot under g_lock.
        st().timer_next = 0;
        st().timer_wake_ns = None;
        kick_timers();
    }
}

fn find(kq: c_int, ident: u64, filter: i16, udata: u64, udata_specific: bool) -> c_int {
    let mut cur = kqp(kq).knote_head;
    while cur != 0 {
        let i = cur as c_int - 1;
        let k = kn(i);
        if !k.dying && k.kev.ident == ident && k.kev.filter == filter && (!udata_specific || k.kev.udata == udata) {
            return i;
        }
        cur = k.kq_next;
    }
    -1
}

fn drop_knote(i: c_int) {
    if kn(i).edge_fd >= 0 {
        unwatch_edge(i);
    }
    let k = kn(i);
    // Out of service before g_lock is dropped below: no collector may produce it then.
    k.enabled = false;
    k.active = false;
    k.dying = true;
    sync_active(i);
    if k.kev.filter == EVFILT_MACHPORT {
        let name = k.kev.ident as u32;
        let cookie = k.watch_token;
        temp_unlock();
        ipc::clear_ready_hook(name, cookie);
        g_lock.lock();
    }
    let k = kn(i);
    if k.in_epoll {
        k.in_epoll = false;
        update_epoll(k.kev.ident as c_int);
    }
    detach_knote(i);
}

// Called with g_lock held. Registration and delivery may release the lock for IPC.
// The last close can disarm a busy knote, but only its user can finish the drop.
fn finish_busy(i: c_int) {
    kn(i).busy = false;
    if kn(i).used && kn(i).dying {
        drop_knote(i);
    } else {
        sync_active(i);
    }
    if st().busy_waiters > 0 {
        g_busy_seq.fetch_add(1, Ordering::Release);
        queue_wake(&g_busy_seq, true);
    }
}

/// Flight recorder: the last events delivered and changes applied in this process.
#[derive(Clone, Copy)]
struct Rec {
    what: u8,
    kq: c_int,
    ident: u64,
    filter: i16,
    flags: u16,
    fflags: u32,
    udata: u64,
    err: c_int,
}
const kRecs: usize = 160;
static g_recs: Global<[Rec; kRecs]> =
    Global::new([Rec { what: 0, kq: 0, ident: 0, filter: 0, flags: 0, fflags: 0, udata: 0, err: 0 }; kRecs]);
static g_rec_next: AtomicU32 = AtomicU32::new(0);

fn record(what: u8, kq: c_int, k: &Kev, err: c_int) {
    let i = g_rec_next.fetch_add(1, Ordering::SeqCst) as usize % kRecs;
    // SAFETY: a diagnostic ring written without a lock, as in the C++.
    unsafe {
        (*g_recs.get())[i] =
            Rec { what, kq, ident: k.ident, filter: k.filter, flags: k.flags, fflags: k.fflags, udata: k.udata, err };
    }
}

/// Applies one change; returns 0 or a Darwin errno.
/// An add of a Mach watch that is there already. Its name can stand for another port by now: then the old watch goes,
/// so that the add makes a new one and sees what is queued there (iDroid #3113). Returns the knote the add changes, -1:
/// it makes one.
fn retire_moved_watch(kq: c_int, c: &Kev, mut i: c_int) -> Result<c_int, c_int> {
    let udata_specific = c.flags & EV_UDATA_SPECIFIC != 0;
    // The last knote can go while the lock is dropped, and with it a workloop.
    kqp(kq).active_refs += 1;
    while i >= 0 {
        let cookie = kn(i).watch_token;
        temp_unlock();
        let current = ipc::ready_hook_key(c.ident as u32);
        g_lock.lock();
        if kqp(kq).fd == CLOSED_KQ {
            break;
        }
        if mach_watch_is_live(i, cookie) && (!udata_specific || kn(i).kev.udata == c.udata) {
            if current == 0 || current == kn(i).port_key {
                break;
            }
            if kn(i).busy {
                st().busy_waiters += 1;
                let seq = g_busy_seq.load(Ordering::Acquire);
                temp_unlock();
                futex_call(g_busy_seq.as_ptr().cast(), FUTEX_WAIT_PRIVATE, seq as c_int, ptr::null());
                g_lock.lock();
                st().busy_waiters -= 1;
            } else {
                drop_knote(i);
            }
            if kqp(kq).fd == CLOSED_KQ {
                break;
            }
        }
        // Another add can have won in either case.
        i = find(kq, c.ident, c.filter, c.udata, udata_specific);
    }
    let closed = kqp(kq).fd == CLOSED_KQ;
    put_queue(kq);
    if closed {
        Err(d::EBADF_)
    } else {
        Ok(i)
    }
}

fn apply(kq: c_int, c: &Kev) -> c_int {
    ilog!(
        kTrap,
        "  kev change kq %d ident %#llx filter %d flags %#x fflags %#x qos %#x data %lld ext %#llx/%#llx",
        kq,
        c.ident,
        c.filter as c_int,
        c.flags as c_uint,
        c.fflags,
        c.qos,
        c.data,
        c.ext[0],
        c.ext[1]
    );
    let udata_specific = c.flags & EV_UDATA_SPECIFIC != 0;
    let mut i = find(kq, c.ident, c.filter, c.udata, udata_specific);
    record(
        if c.flags & EV_DELETE != 0 {
            if i < 0 {
                b'd'
            } else {
                b'D'
            }
        } else {
            b'C'
        },
        kq,
        c,
        if i < 0 && (c.flags & EV_DELETE) != 0 { 2 } else { 0 },
    );
    if c.flags & EV_DELETE != 0 {
        if i < 0 {
            return d::ENOENT_;
        }
        // A knote being produced by another thread is deleted once that event is out.
        if kn(i).busy {
            st().busy_waiters += 1;
            while i >= 0 && kn(i).busy {
                let seq = g_busy_seq.load(Ordering::Acquire);
                temp_unlock();
                futex_call(g_busy_seq.as_ptr().cast(), FUTEX_WAIT_PRIVATE, seq as c_int, ptr::null());
                g_lock.lock();
                i = find(kq, c.ident, c.filter, c.udata, udata_specific);
            }
            st().busy_waiters -= 1;
        }
        if i < 0 {
            return 0; // dropped meanwhile (one-shot delivery)
        }
        // XNU (KN_DEFERDELETE): a dispatch knote that is disabled has an event out with its
        // owner; the delete is deferred until the owner acknowledges it (EV_DELETE|EV_ENABLE).
        const kDispatch2: u16 = EV_DISPATCH | EV_UDATA_SPECIFIC;
        if (c.flags & kDispatch2) == kDispatch2
            && (c.flags & EV_ENABLE) == 0
            && !kn(i).enabled
            && c.filter != EVFILT_WORKLOOP
        {
            kn(i).defer_delete = true;
            return d::EINPROGRESS_;
        }
        drop_knote(i);
        return 0;
    }
    if c.filter == EVFILT_MACHPORT && c.flags & EV_ADD != 0 && i >= 0 {
        match retire_moved_watch(kq, c, i) {
            Ok(now) => i = now,
            Err(err) => return err,
        }
    }
    // Check a replacement before mutating an existing timer or allocating a new one.
    let timer = if c.filter == EVFILT_TIMER && c.flags & EV_ADD != 0 {
        match timer_params(c) {
            Ok(params) => params,
            Err(err) => return err,
        }
    } else {
        (0, 0)
    };
    if i < 0 {
        if c.flags & EV_ADD == 0 {
            return d::ENOENT_;
        }
        i = free_knote();
        if i < 0 {
            return d::ENOMEM_;
        }
        *kn(i) = Knote::ZERO;
        attach_knote(i, kq);
        let k = kn(i);
        k.kev = *c;
        k.enabled = c.flags & EV_DISABLE == 0;
        match c.filter {
            EVFILT_MACHPORT => {
                ipc::set_ready_batch_hook(ports_ready_batch);
                let cookie = next_watch_token(i);
                kn(i).watch_token = cookie;
                kn(i).busy = true;
                temp_unlock();
                let key = ipc::set_ready_hook(c.ident as u32, port_ready, cookie);
                g_lock.lock();
                kn(i).port_key = key; // busy: the slot is still this knote's
                finish_busy(i);
                if kqp(kq).fd == CLOSED_KQ {
                    return d::EBADF_;
                }
                if key == 0 {
                    // The name has no receive right, or lost it just now. XNU refuses the watch.
                    if mach_watch_is_live(i, cookie) {
                        detach_knote(i);
                    }
                    return d::ENOENT_;
                }
                if mach_watch_is_live(i, cookie) && kn(i).enabled && kn(i).active {
                    activate(i);
                }
            }
            EVFILT_TIMER => timer_set(i, timer),
            EVFILT_READ | EVFILT_WRITE => {
                mark_tracked_fd(c.ident as c_int);
                // SAFETY: plain system call.
                if unsafe { libc::fcntl(c.ident as c_int, libc::F_GETFD) } < 0 {
                    detach_knote(i);
                    return d::EBADF_;
                }
                if persistent_edge(c.flags) {
                    let err = watch_edge(i);
                    if err != 0 {
                        detach_knote(i);
                    }
                    return err;
                }
                epoll_arm(i);
            }
            EVFILT_SOCK => {
                mark_tracked_fd(c.ident as c_int);
                // SAFETY: plain system call.
                if unsafe { libc::fcntl(c.ident as c_int, libc::F_GETFD) } < 0 {
                    detach_knote(i);
                    return d::EBADF_;
                }
                if socket_watch_ready(c.ident as c_int) {
                    epoll_arm(i);
                }
            }
            EVFILT_USER => {
                if c.fflags & NOTE_TRIGGER != 0 {
                    activate(i);
                }
            }
            EVFILT_MEMORYSTATUS => {
                add_process_watch(i);
                watch_processes();
                if pressure_changed(k, proc::pressure_note()) {
                    activate(i);
                }
            }
            EVFILT_PROC => {
                // Reads its state and has its events wake this process's watcher in one step.
                let Some(state) = proc::watch_proc(c.ident as i32) else {
                    detach_knote(i);
                    return d::ESRCH_;
                };
                k.p_execs = state.execs;
                k.p_forks = state.forks;
                k.p_status = state.status;
                k.p_slot = state.slot;
                add_process_watch(i);
                watch_processes();
                if state.exited {
                    k.p_pending = NOTE_EXIT;
                    activate(i);
                }
            }
            _ => {
                ilog!(kMissing, "kevent filter %d ident %llu: registered, never fires", c.filter as c_int, c.ident);
            }
        }
        return 0;
    }
    // Modify an existing knote.
    let k = kn(i);
    // XNU looks at a descriptor again when it is enabled or added again, also after EV_CLEAR took its last edge
    // (iDroid #2717).
    let again = c.flags & EV_ENABLE != 0 || (k.enabled && c.flags & EV_ADD != 0);
    if again && c.flags & EV_DISABLE == 0 && k.edge_fd >= 0 && k.watch_token != 0 && !k.active {
        let err = arm_edge(i, k.edge_fd, libc::EPOLL_CTL_MOD);
        if err != 0 {
            return err;
        }
    }
    if c.flags & EV_ADD != 0 {
        let k = kn(i);
        k.kev.udata = c.udata;
        // How events are delivered is settled for the lifetime of the registration (a descriptor's: iDroid #3847), and
        // with it the private duplicate of an EV_CLEAR watch.
        let keep = match c.filter {
            EVFILT_USER => EV_CLEAR,
            EVFILT_READ | EVFILT_WRITE => EV_CLEAR | EV_ONESHOT | EV_DISPATCH,
            _ => 0,
        };
        k.kev.flags = (k.kev.flags & (EV_EOF | keep)) | (c.flags & !keep);
        if c.filter == EVFILT_MEMORYSTATUS && k.kev.fflags != c.fflags {
            let added = c.fflags & !k.kev.fflags;
            k.kev.fflags = c.fflags;
            k.active &= c.fflags & k.pressure_seen != 0;
            if k.pressure_seen != proc::PRESSURE_NORMAL && added & k.pressure_seen != 0 {
                activate(i);
            }
        }
        if c.filter == EVFILT_SOCK && k.kev.fflags != c.fflags {
            // Re-enabling a watch does not replay a FIN. A newly subscribed level may
            // already be asserted even though there is no new epoll edge.
            let added = c.fflags & !k.kev.fflags;
            k.kev.fflags = c.fflags;
            if k.sock_state & c.fflags == 0 {
                k.active = false;
            }
            if k.sock_state & added != 0 {
                k.active = true;
            }
            if k.in_epoll {
                k.in_epoll = !k.active && epoll_events(k) != 0;
                update_epoll(c.ident as c_int);
            }
        }
        if c.filter == EVFILT_MACHPORT {
            k.kev.fflags = c.fflags;
            k.kev.ext[0] = c.ext[0];
            k.kev.ext[1] = c.ext[1];
        }
        if c.filter == EVFILT_TIMER {
            k.kev.fflags = c.fflags;
            k.kev.data = c.data;
            timer_set(i, timer);
        } else if matches!(c.filter, EVFILT_READ | EVFILT_WRITE) && c.flags & EV_DISABLE == 0 && k.enabled && !k.active
        {
            epoll_arm(i);
        }
    }
    if c.filter == EVFILT_USER {
        let ctrl = c.fflags & 0xc0000000;
        let ff = c.fflags & 0x00ffffff;
        if ctrl == 0x40000000 {
            k.kev.fflags &= ff; // NOTE_FFAND
        } else if ctrl == 0x80000000 {
            k.kev.fflags |= ff; // NOTE_FFOR
        } else if ctrl == 0xc0000000 {
            k.kev.fflags = ff; // NOTE_FFCOPY
        }
        if c.fflags & NOTE_TRIGGER != 0 {
            activate(i);
        }
    }
    if c.flags & EV_DISABLE != 0 {
        kn(i).enabled = false;
    }
    if c.flags & EV_ENABLE != 0 || (c.filter == EVFILT_SOCK && c.flags & (EV_ADD | EV_DISABLE) == EV_ADD) {
        let k = kn(i);
        k.enabled = true;
        if k.kev.filter == EVFILT_READ
            || k.kev.filter == EVFILT_WRITE
            // An accepted peer may have reset while an EV_DISPATCH notification
            // was outstanding. Rearm a known connection even without a live peer.
            || (k.kev.filter == EVFILT_SOCK
                && !k.active
                && (k.sock_state & NOTE_CONNECTED != 0 || socket_watch_ready(k.kev.ident as c_int)))
        {
            epoll_arm(i);
        }
        if k.kev.filter == EVFILT_MACHPORT {
            let mut sz = 0u32;
            let name = k.kev.ident as u32;
            let (cookie, key) = (k.watch_token, k.port_key);
            temp_unlock();
            let ready = ipc::peek_watched(name, key, &mut sz, None);
            g_lock.lock();
            if !mach_watch_is_live(i, cookie) {
                return 0;
            }
            if ready {
                kn(i).active = true;
            }
        }
        if kn(i).active {
            activate(i);
        }
    }
    sync_active(i);
    0
}

/// The debounce check of workloop changes: *addr & mask must still be value.
fn wl_stale(c: &Kev) -> bool {
    let addr = c.ext[1];
    if addr == 0 {
        return false;
    }
    wl_state_stale(c, read_u64(addr))
}

fn wl_state_stale(c: &Kev, cur: u64) -> bool {
    let mask = c.ext[2]; // XNU: (value at addr & mask) != (expected & mask); 0 never stale
    (cur & mask) != (c.ext[3] & mask)
}

/// For EVFILT_READ or EVFILT_WRITE on a socket or a pipe: whether a zero-timeout
/// poll still sees the descriptor ready (EOF and errors count as ready). Other
/// descriptors (kqueues, files, devices) keep the activation as it is.
fn ready_now(fd: c_int, filter: i16) -> bool {
    if fd < 0 || kq_from_fd(fd) >= 0 {
        return true;
    }
    // SAFETY: fstat writes one stat; poll gets one local pollfd and a zero timeout.
    unsafe {
        let mut sb: libc::stat = core::mem::zeroed();
        if libc::fstat(fd, &mut sb) != 0 {
            return true;
        }
        let kind = sb.st_mode & libc::S_IFMT;
        if kind != libc::S_IFSOCK && kind != libc::S_IFIFO {
            return true;
        }
        let want = if filter == EVFILT_READ { libc::POLLIN | libc::POLLRDHUP } else { libc::POLLOUT };
        let mut pfd = libc::pollfd { fd, events: want, revents: 0 };
        loop {
            let r = libc::poll(&mut pfd, 1, 0);
            if r >= 0 {
                return r > 0 && pfd.revents & (want | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0;
            }
            if errno() != libc::EINTR {
                return true;
            }
        }
    }
}

// Linux includes bookkeeping in SO_SNDBUF. XNU reports the available payload
// bytes, with at least one byte of space when the socket is reported writable.
fn send_space(fd: c_int) -> c_int {
    let mut buf: c_int = 0;
    let mut queued: c_int = 0;
    let mut len = size_of::<c_int>() as libc::socklen_t;
    // SAFETY: both destinations are writable ints of the indicated size.
    unsafe {
        if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_SNDBUF, (&raw mut buf).cast(), &mut len) != 0 {
            return 0;
        }
        if libc::ioctl(fd, libc::TIOCOUTQ, &raw mut queued) != 0 {
            queued = 0;
        }
    }
    (buf / 2).saturating_sub(queued).max(1)
}

/// Produces an event when the knote is still active.
/// Called with g_lock held; may drop it to receive a message.
fn produce(i: c_int, out: &mut Kev, data_top: Option<&mut u64>, data_bottom: u64, stack_data: bool) -> bool {
    let ok = produce_inner(i, out, data_top, data_bottom, stack_data);
    sync_active(i);
    ok
}

fn produce_inner(i: c_int, out: &mut Kev, data_top: Option<&mut u64>, data_bottom: u64, stack_data: bool) -> bool {
    let k = kn(i);
    *out = k.kev;
    out.flags = k.kev.flags & (EV_EOF | EV_ONESHOT | EV_CLEAR | EV_DISPATCH | EV_UDATA_SPECIFIC);
    out.data = 0;
    match k.kev.filter {
        EVFILT_TIMER => {
            out.data = k.fired;
            k.fired = 0;
            k.active = false;
        }
        EVFILT_SOCK => {
            out.fflags = k.sock_state & k.kev.fflags;
            out.data = if k.sock_state & NOTE_DISCONNECTED != 0 { 2 } else { 1 };
            k.active = false;
        }
        EVFILT_USER => {
            if k.kev.flags & EV_CLEAR != 0 {
                k.active = false;
            }
        }
        EVFILT_READ | EVFILT_WRITE => {
            let fd = k.kev.ident as c_int;
            if k.kev.filter == EVFILT_READ && k.kev.flags & EV_EOF == 0 && crate::bt::consumed_rx_notification(fd) {
                k.active = false;
                epoll_arm(i);
                return false;
            }
            let mut avail = if k.kev.filter == EVFILT_WRITE { send_space(fd) } else { 0 };
            let mut counted = k.kev.filter == EVFILT_READ;
            // SAFETY: FIONREAD writes an int; getsockopt writes at most len bytes.
            unsafe {
                if k.kev.filter == EVFILT_READ && libc::ioctl(fd, libc::FIONREAD, &mut avail) != 0 {
                    counted = false;
                    // A listening socket: the data is its queue's length in XNU, which Linux does not
                    // tell. One at least, or it would not be readable.
                    let mut listening: c_int = 0;
                    let mut len = core::mem::size_of::<c_int>() as libc::socklen_t;
                    avail = if libc::getsockopt(
                        fd,
                        libc::SOL_SOCKET,
                        libc::SO_ACCEPTCONN,
                        (&mut listening as *mut c_int).cast(),
                        &mut len,
                    ) == 0
                        && listening != 0
                    {
                        1
                    } else {
                        0
                    };
                }
            }
            // The activation came from an earlier epoll wakeup. Another thread can
            // drain the descriptor (or fill its send buffer) before this delivery,
            // and a re-registration re-polls a shared one-shot watch. XNU's
            // filt_soread and filt_sowrite look at the socket at delivery time, so
            // do the same: a descriptor that is no longer ready is not reported.
            // getaddrinfo's mdns module checks its shared mDNSResponder connection
            // with a zero-timeout kevent and then blocks in read(): a stale
            // EVFILT_READ there costs a 30 s DNS timeout per lookup.
            // A new event between this check and the rearm stays queued.
            if k.kev.flags & EV_EOF == 0 && !(counted && avail > 0) && !ready_now(fd, k.kev.filter) {
                k.active = false;
                epoll_arm(i);
                return false;
            }
            out.data = avail as i64;
            k.active = false;
        }
        EVFILT_MACHPORT => {
            let name = k.kev.ident as u32;
            let mut size = 0u32;
            let mut member = name;
            // g_lock is dropped to look at the port. A message that arrives meanwhile activates
            // the knote (port_ready), and what is found here must not undo that: the knote
            // stays active unless nothing arrived since.
            let seen = k.activations;
            let key = k.port_key;
            let (fflags, ext0, ext1) = (k.kev.fflags, k.kev.ext[0], k.kev.ext[1]);
            if fflags & MACH_RCV_MSG != 0 {
                let mut buf = ext0;
                let mut cap = ext1 as u32;
                let opts = fflags as u64 | 0x4 /*LARGE*/;
                let top = data_top.map(|t| t as *mut u64);
                if cap == 0 {
                    if let Some(t) = top {
                        // SAFETY: t is the caller's data_top.
                        cap = unsafe { *t - data_bottom } as u32;
                        buf = data_bottom; // filled from the bottom, then moved to the top
                    }
                }
                temp_unlock();
                let mut got = 0u32;
                let mut more = false;
                let r = ipc::receive_watched(name, key, opts, buf, cap, &mut got, Some(&mut member), Some(&mut more));
                if matches!(r, 0x10004002 | 0x10004003 | 0x10004009) {
                    // MACH_RCV_TIMED_OUT: another receiver took it. INVALID_NAME, PORT_DIED: the port it watched
                    // is gone. No event.
                    g_lock.lock();
                    let k = kn(i);
                    k.active = (r == 0x10004003) && k.activations != seen;
                    return false;
                }
                if r == 0 && stack_data && ext1 == 0 {
                    if let Some(t) = top {
                        let full = got + 68;
                        // SAFETY: the message lies in the caller's data buffer, below *t.
                        unsafe {
                            let dst = (*t - full as u64) & !7u64;
                            ptr::copy(buf as *const u8, dst as *mut u8, full as usize);
                            buf = dst;
                            *t = dst;
                        }
                    }
                }
                if r != 0 {
                    ilog!(
                        kMissing,
                        "machport knote %#x: receive %#llx (cap %u got %u, stack %d, ext %#llx/%#llx)",
                        name,
                        r,
                        cap,
                        got,
                        stack_data as c_int,
                        ext0,
                        ext1
                    );
                }
                out.fflags = r as u32;
                out.ext[0] = if r == 0 { buf } else { 0 };
                out.ext[1] = if r == 0 || r == 0x10004004 { got as u64 } else { 0 };
                out.data = if r == 0x10004004 { member as i64 } else { 0 }; // MACH_RCV_LARGE_IDENTITY
                g_lock.lock();
                let k = kn(i);
                k.active = more || k.activations != seen;
            } else {
                temp_unlock();
                let ready = ipc::peek_watched(name, key, &mut size, Some(&mut member));
                ilog!(
                    kTrap,
                    "  produce machport knote %d name %#x ready %d size %u fflags %#x ext %#llx/%#llx",
                    i,
                    name,
                    ready as c_int,
                    size,
                    fflags,
                    ext0,
                    ext1
                );
                if !ready {
                    g_lock.lock();
                    let k = kn(i);
                    k.active = k.activations != seen;
                    return false;
                }
                // Readiness only: the name of the port with a message; fflags carries receive
                // results, none here (the registration's fflags stay in the knote).
                out.data = member as i64;
                out.fflags = 0;
                g_lock.lock();
                let k = kn(i);
                k.active = true;
            }
        }
        EVFILT_MEMORYSTATUS => {
            k.active = false;
            out.fflags = k.pressure_seen & k.kev.fflags;
            return out.fflags != 0;
        }
        EVFILT_PROC => {
            let notes = k.p_pending;
            k.p_pending = 0;
            k.active = false;
            if notes == 0 {
                return false;
            }
            out.fflags = notes;
            if notes & NOTE_EXIT != 0 {
                if k.kev.fflags & NOTE_EXITSTATUS != 0 {
                    out.data = k.p_status as i64;
                }
                out.flags |= EV_EOF | EV_ONESHOT;
                k.kev.flags |= EV_EOF | EV_ONESHOT; // gone after this event (XNU)
            }
        }
        EVFILT_WORKLOOP => {
            k.active = false; // the thread request is being served
                              // The request's debounce (queue state address, mask, value) checked again now: a
                              // queue that went idle meanwhile must not get a thread (libdispatch asserts on it;
                              // it pokes again when it enqueues).
            if (k.kev.fflags & NOTE_WL_THREAD_REQUEST) != 0 && k.kev.ext[1] != 0 && wl_stale(&k.kev) {
                ilog!(kTrap, "  wl thread request %#llx stale at delivery: parked", k.kev.ident);
                return false;
            }
            if (k.kev.fflags & NOTE_WL_THREAD_REQUEST) != 0 && k.kev.ext[1] != 0 {
                // Drain-locked by a thread (a sync owner): no servicer meanwhile, as in XNU. The
                // request stays pending and is looked at again on the workloop's next change.
                let cur = read_u64(k.kev.ext[1]);
                let lock_owner = (cur as u32) & !3u32;
                if lock_owner != 0 && (lock_owner | 3) != st().collecting_thread {
                    k.active = true; // looked at again when the workloop changes (the unlock pokes it)
                    ilog!(kTrap, "  wl thread request %#llx held: queue owned by %#x", k.kev.ident, lock_owner | 3);
                    return false;
                }
            }
        }
        _ => k.active = false,
    }
    let k = kn(i);
    if k.kev.filter == EVFILT_WORKLOOP {
        return true;
    }
    const kDispatch2: u16 = EV_DISPATCH | EV_UDATA_SPECIFIC;
    if (k.kev.flags & EV_ONESHOT) != 0 && (k.kev.flags & kDispatch2) != kDispatch2 {
        drop_knote(i);
    } else if k.kev.flags & (EV_DISPATCH | EV_ONESHOT) != 0 {
        // XNU (EV_DISPATCH2 + ONESHOT): disabled, dropped by the owner's EV_DELETE.
        k.enabled = false;
    } else if k.kev.filter == EVFILT_READ || k.kev.filter == EVFILT_WRITE || k.kev.filter == EVFILT_SOCK {
        epoll_arm(i);
    }
    true
}

/// `manager`: -1 any knote, 0 the others, 1 the event manager's.
#[allow(clippy::too_many_arguments)]
fn collect(
    kq: c_int,
    out: &mut [Kev],
    max: c_int,
    mut data_top: Option<&mut u64>,
    data_bottom: u64,
    stack_data: bool,
    manager: c_int,
    skip_wl: bool,
) -> c_int {
    let mut n: c_int = 0;
    // Knotes already offered in this call. Only kept when a full batch delivered
    // nothing to the caller's last slot: produce can now drop a whole batch of
    // drained descriptors, and knotes past it must still be collected.
    let mut seen: Vec<c_int> = Vec::new();
    loop {
        let mut cands = [0 as c_int; 128];
        let mut nc = 0usize;
        let head = kqp(kq).active_head;
        if head != 0 {
            let mut cur = head;
            loop {
                let i = cur as c_int - 1;
                let k = kn(i);
                cur = k.active_next;
                if k.enabled
                    && k.active
                    && !k.busy
                    && (!skip_wl || k.kev.filter != EVFILT_WORKLOOP)
                    && (manager < 0 || is_manager(k.kev.qos) == (manager == 1))
                    && (seen.is_empty() || !seen.contains(&i))
                {
                    cands[nc] = i;
                    nc += 1;
                    if nc == 128 {
                        break;
                    }
                }
                if cur == head || cur == 0 {
                    break;
                }
            }
        }
        let mut ci = 0;
        while ci < nc && n < max {
            let i = cands[ci];
            ci += 1;
            let k = kn(i);
            if !k.used || k.kq != kq || !k.enabled || !k.active || k.busy {
                continue;
            }
            if skip_wl && k.kev.filter == EVFILT_WORKLOOP {
                continue;
            }
            if manager >= 0 && is_manager(k.kev.qos) != (manager == 1) {
                continue;
            }
            // Busy while produced: produce may drop g_lock (to receive a message), and the knote
            // must not be delivered twice or deleted under it.
            k.busy = true;
            let got = produce(i, &mut out[n as usize], data_top.as_deref_mut(), data_bottom, stack_data);
            if got {
                kn(i).delivered = kn(i).delivered.wrapping_add(1);
                record(b'E', kq, &out[n as usize], 0);
                n += 1;
            }
            finish_busy(i);
        }
        if nc < 128 || n >= max {
            return n;
        }
        seen.extend_from_slice(&cands[..nc]);
    }
}

fn kq_from_fd(fd: c_int) -> c_int {
    st().queue_fds.iter().find_map(|&(alias, q)| (alias == fd).then_some(q)).unwrap_or(-1)
}

pub fn is_kqueue(fd: c_int) -> bool {
    kev_hold!();
    kq_from_fd(fd) >= 0
}

// Workqueues and workloops use -1. A closed queue can be reused only after every
// waiter and any registration/delivery that temporarily dropped g_lock are gone.
const CLOSED_KQ: c_int = -2;

fn put_queue(kq: c_int) {
    let q = kqp(kq);
    q.active_refs -= 1;
    if q.fd == CLOSED_KQ && q.active_refs == 0 {
        debug_assert_eq!(q.knote_head, 0);
        debug_assert_eq!(q.waiters, 0);
        q.used = false;
    }
}

fn retire_knote(i: c_int) {
    if !kn(i).busy {
        drop_knote(i);
        return;
    }
    let k = kn(i);
    k.enabled = false;
    k.active = false;
    k.dying = true;
    sync_active(i);
    if k.edge_fd >= 0 {
        unwatch_edge(i);
    }
    if kn(i).in_epoll {
        kn(i).in_epoll = false;
        update_epoll(kn(i).kev.ident as c_int);
    }
}

fn release_queue_fd(fd: c_int) {
    let fds = &mut st().queue_fds;
    let Some(index) = fds.iter().position(|&(alias, _)| alias == fd) else { return };
    let (_, kq) = fds.swap_remove(index);
    if kqp(kq).fd != fd {
        return;
    }
    if let Some(&(other, _)) = st().queue_fds.iter().find(|&&(_, q)| q == kq) {
        kqp(kq).fd = other;
        return;
    }
    kqp(kq).fd = CLOSED_KQ;
    kqp(kq).active_refs += 1;
    // Stop collectors before dropping the lock for the first Mach unregister.
    signal_kq(kq);
    let mut cur = kqp(kq).knote_head;
    while cur != 0 {
        let i = cur as c_int - 1;
        cur = kn(i).kq_next;
        if !kn(i).dying {
            let unlocks = !kn(i).busy && kn(i).kev.filter == EVFILT_MACHPORT;
            retire_knote(i);
            if unlocks {
                cur = kqp(kq).knote_head;
            }
        }
    }
    put_queue(kq);
}

fn workq_kq() -> c_int {
    let s = st();
    if s.workq_kq < 0 {
        for i in 0..kMaxKqs as c_int {
            let q = kqp(i);
            if !q.used {
                q.used = true;
                q.workq = true;
                q.fd = -1;
                q.knote_head = 0;
                q.waiters = 0;
                s.workq_kq = i;
                if i >= s.kq_end {
                    s.kq_end = i + 1;
                }
                break;
            }
        }
    }
    s.workq_kq
}

/// Converts between the user forms and Kev.
fn load(addr: u64, which: c_int) -> Kev {
    let mut k = Kev::default();
    let p = addr as *const u8;
    // SAFETY: the guest's change list (memcpy in the C++).
    unsafe {
        if which == 374 {
            k = ptr::read_unaligned(p as *const Kev);
        } else {
            // kevent64_s: ident, filter, flags, fflags, data, udata, ext[2]; struct kevent: the first 32 bytes
            k.ident = ptr::read_unaligned(p as *const u64);
            k.filter = ptr::read_unaligned(p.add(8) as *const i16);
            k.flags = ptr::read_unaligned(p.add(10) as *const u16);
            k.fflags = ptr::read_unaligned(p.add(12) as *const u32);
            k.data = ptr::read_unaligned(p.add(16) as *const i64);
            k.udata = ptr::read_unaligned(p.add(24) as *const u64);
            if which == 369 {
                k.ext[0] = ptr::read_unaligned(p.add(32) as *const u64);
                k.ext[1] = ptr::read_unaligned(p.add(40) as *const u64);
            }
        }
    }
    k
}

fn stride(which: c_int) -> u32 {
    if which == 374 {
        72
    } else if which == 369 {
        48
    } else {
        32
    }
}

fn store(addr: u64, which: c_int, k: &Kev) {
    let p = addr as *mut u8;
    // SAFETY: the guest's event list (memcpy in the C++).
    unsafe {
        if which == 374 {
            ptr::write_unaligned(p as *mut Kev, *k);
        } else {
            ptr::write_unaligned(p as *mut u64, k.ident);
            ptr::write_unaligned(p.add(8) as *mut i16, k.filter);
            ptr::write_unaligned(p.add(10) as *mut u16, k.flags);
            ptr::write_unaligned(p.add(12) as *mut u32, k.fflags);
            ptr::write_unaligned(p.add(16) as *mut i64, k.data);
            ptr::write_unaligned(p.add(24) as *mut u64, k.udata);
            if which == 369 {
                ptr::write_unaligned(p.add(32) as *mut u64, k.ext[0]);
                ptr::write_unaligned(p.add(40) as *mut u64, k.ext[1]);
            }
        }
    }
}

/// A workloop is a dynamic kqueue: it exists while something refers to it (a knote, the
/// thread servicing or owning it, a thread request, kqueue_workloop_ctl's creation) and a
/// later kevent_id with its id makes a new one. The slots of those nothing refers to are
/// taken back when a new workloop finds none free.
fn reclaim_workloops() -> c_int {
    let mut freed = 0;
    let wq = st().workq_kq;
    for i in 0..st().kq_end {
        let q = kqp(i);
        if !q.used || q.workq || q.fd != -1 || i == wq {
            continue; // not a workloop
        }
        if q.held || q.servicing || q.requested || q.owner != 0 || q.knote_head != 0 || q.active_refs != 0 {
            continue;
        }
        q.used = false;
        q.wl_id = 0;
        freed += 1;
    }
    if freed > 0 {
        wl_hash_rebuild();
    }
    freed
}

fn find_workloop(id: u64, create: bool) -> c_int {
    if id != 0 {
        let hit = wl_hash_find(id);
        if hit >= 0 {
            return hit;
        }
    } else {
        for i in 0..st().kq_end {
            let q = kqp(i);
            if q.used && !q.workq && q.fd == -1 && q.wl_id == 0 {
                return i;
            }
        }
    }
    if !create {
        return -1;
    }
    for pass in 0..2 {
        if pass == 1 && reclaim_workloops() == 0 {
            break;
        }
        for i in 0..kMaxKqs as c_int {
            let q = kqp(i);
            if q.used {
                continue;
            }
            q.used = true;
            q.workq = false;
            q.fd = -1;
            q.knote_head = 0;
            q.active_head = 0;
            q.waiters = 0;
            q.wl_id = id;
            q.servicing = false;
            q.servicer = 0;
            q.requested = false;
            q.wl_qos = 0;
            q.clear_owner();
            q.held = false;
            if i >= st().kq_end {
                st().kq_end = i + 1;
            }
            wl_hash_insert(id, i);
            return i;
        }
    }
    ilog!(kMissing, "out of kqueues: %d workloops are all in use", kMaxKqs as c_int);
    -1
}

/// Pending work of a workloop nobody serves or owns gets a thread.
fn request_if_pending(kq: c_int) {
    let q = kqp(kq);
    if q.active_head != 0 {
        q.requested = true;
        arm_wl_watchdog();
        threads::workloop_request(q.wl_id, q.wl_qos);
    }
}

/// A new knote slot attached to kq with `kev`, or -1.
fn new_wl_knote(kq: c_int, kev: Option<&Kev>) -> c_int {
    let i = free_knote();
    if i < 0 {
        return -1;
    }
    *kn(i) = Knote::ZERO;
    attach_knote(i, kq);
    if let Some(c) = kev {
        kn(i).kev = *c;
    }
    i
}

/// EVFILT_WORKLOOP changes. Called with g_lock held; SYNC_WAIT drops it while waiting.
fn apply_workloop(kq: c_int, c: &Kev) -> c_int {
    let q = kqp(kq);
    if crate::log::log_on(crate::log::Log::kTrap) {
        let cur = if c.ext[1] != 0 { read_u64(c.ext[1]) } else { 0 };
        logf!(
            "  wl %#llx change ident %#llx flags %#x fflags %#x qos %#x ext %#llx/%#llx/%#llx/%#llx cur %#llx",
            q.wl_id,
            c.ident,
            c.flags as c_uint,
            c.fflags,
            c.qos,
            c.ext[0],
            c.ext[1],
            c.ext[2],
            c.ext[3],
            cur
        );
    }
    // Debounce and owner discovery must use the same snapshot. An unlock or
    // handoff may race the change even with the kernel's own lock held.
    let state = if c.ext[1] != 0 { read_u64(c.ext[1]) } else { 0 };
    let stale = c.ext[1] != 0 && wl_state_stale(c, state);
    record(if stale { b'S' } else { b'W' }, kq, c, q.owner as c_int);
    if c.fflags & NOTE_WL_DISCOVER_INTERMEDIATE != 0 {
        // iOS 17+/27+ libdispatch emits fflags=0x388 (NOTE_WL_SYNC_WAKE | NOTE_WL_DISCOVER_OWNER |
        // NOTE_WL_IGNORE_ESTALE | 0x200) when waiting on a child queue targeting this workloop
        // whose intermediate owner may itself be sleeping in NOTE_WL_SYNC_WAIT on this workloop.
        // It is purely a turnstile QoS-inheritance hint (ext[1] points to the child queue's
        // dq_state, not the workloop's): we must not overwrite q.owner, create a stray knote, or
        // wake the intermediate thread prematurely.
        return 0;
    }
    if !stale && (c.fflags & NOTE_WL_DISCOVER_OWNER) != 0 && c.ext[1] != 0 {
        q.discover_owner(c.ext[1], state);
        if q.owner != 0 {
            arm_wl_watchdog();
        }
    }
    if c.fflags & NOTE_WL_END_OWNERSHIP != 0 {
        // XNU: NOTE_WL_IGNORE_ESTALE / ESTALE does not suppress NOTE_WL_END_OWNERSHIP.
        let th = current_thread();
        // SAFETY: th is this thread's block when not null.
        if !th.is_null() && q.owner == unsafe { (*th).thread_port().name } {
            q.clear_owner();
            arm_wl_watchdog();
        }
    }
    if q.owner == 0 && !q.servicing && !q.requested && wl_lock_owner(kq) == 0 {
        // Ownership ended (or was never held): pending work gets a thread now.
        request_if_pending(kq);
    }
    if stale {
        // XNU: with NOTE_WL_IGNORE_ESTALE a stale change is dropped silently (no activation).
        if c.fflags & NOTE_WL_IGNORE_ESTALE != 0 {
            return 0;
        }
        let cur = read_u64(c.ext[1]);
        ilog!(
            kMissing,
            "workloop %#llx stale: ident %#llx fflags %#x have %#llx want %#llx mask %#llx",
            q.wl_id,
            c.ident,
            c.fflags,
            cur,
            c.ext[3],
            c.ext[2]
        );
        return 70; // ESTALE
    }
    let mut i = find(kq, c.ident, EVFILT_WORKLOOP, 0, false);
    if c.fflags & NOTE_WL_THREAD_REQUEST != 0 {
        if c.flags & EV_DELETE != 0 {
            if i >= 0 {
                detach_knote(i);
            }
            return 0; // ASYNC_LEAVE: request withdrawn
        }
        if i < 0 {
            i = new_wl_knote(kq, None);
            if i < 0 {
                return d::ENOMEM_;
            }
        }
        kn(i).kev = *c;
        kn(i).enabled = true;
        if ((c.qos as u32) >> 8) & 0x3fff != 0 {
            kqp(kq).wl_qos = c.qos;
            activate(i);
        } else {
            // No QoS: the request stays registered but drives no thread (libdispatch parks it
            // this way when a sync owner took the queue).
            kn(i).active = false;
            sync_active(i);
            ilog!(kTrap, "  wl %#llx thread request parked (qos 0)", kqp(kq).wl_id);
        }
        return 0;
    }
    if c.fflags & NOTE_WL_SYNC_WAKE != 0 {
        if c.flags & EV_DELETE != 0 {
            // wake and drop: the waiter sees its knote gone and returns
            if i < 0 {
                return d::ENOENT_;
            }
            detach_knote(i);
            g_wl_seq[i as usize].fetch_add(1, Ordering::Release);
            if st().wl_waiters[i as usize] > 0 {
                queue_wake(&g_wl_seq[i as usize], true);
            }
            return 0;
        }
        if i < 0 {
            i = new_wl_knote(kq, Some(c));
            if i < 0 {
                return d::ENOMEM_;
            }
        }
        // The C++ tests `!(c.fflags & NOTE_WL_DISCOVER_OWNER) || c.ext[1] == 0 || true`: always.
        kn(i).wl_woken = true;
        g_wl_seq[i as usize].fetch_add(1, Ordering::Release);
        if st().wl_waiters[i as usize] > 0 {
            queue_wake(&g_wl_seq[i as usize], true);
        }
        return 0;
    }
    if c.fflags & NOTE_WL_SYNC_WAIT != 0 {
        if i < 0 {
            i = new_wl_knote(kq, Some(c));
            if i < 0 {
                return d::ENOMEM_;
            }
        }
        // The waker deletes the knote (EV_DELETE) and the slot may go to a new knote before
        // this thread runs again: the token tells this wait's knote from a later tenant.
        let s = st();
        s.next_token = s.next_token.wrapping_add(1);
        if s.next_token == 0 {
            s.next_token = s.next_token.wrapping_add(1);
        }
        let token = s.next_token;
        kn(i).wait_token = token;
        let mine = || kn(i).used && kn(i).wait_token == token;
        let mut ending = false;
        if mine() && !kn(i).wl_woken {
            st().wl_waiters[i as usize] += 1;
            while mine() && !kn(i).wl_woken {
                ending = crate::signals::thread_ending();
                if ending {
                    break;
                }
                let seq = g_wl_seq[i as usize].load(Ordering::Acquire);
                temp_unlock();
                futex_call(g_wl_seq[i as usize].as_ptr().cast(), FUTEX_WAIT_PRIVATE, seq as c_int, ptr::null());
                g_lock.lock();
            }
            st().wl_waiters[i as usize] -= 1;
        }
        if mine() {
            if ending {
                // Nobody waits here any more: the waker must not find the knote.
                detach_knote(i);
                return d::EINTR_;
            }
            kn(i).wl_woken = false;
        }
        return 0;
    }
    0 // DISCOVER / ownership updates
}

/// Workloops: a thread serves the workloop `id`. Applies `changes` (from
/// THREAD_WORKLOOP_RETURN when `returning`), then collects its events into list (the id
/// goes in the 8 bytes before it). 0 events: the workloop needs no thread now.
#[allow(clippy::too_many_arguments)]
pub fn workloop_collect(
    id: u64,
    changes: u64,
    nchanges: c_int,
    list: u64,
    data_buf: u64,
    data_size: u64,
    data_left: &mut u64,
    returning: bool,
    thread: u32,
) -> c_int {
    kev_hold!();
    let kq = find_workloop(id, true);
    // One servicer at a time: another thread finds nothing to do. Its request is spent
    // (the servicer rescans for work when it finishes), or later activations would see
    // a request outstanding forever and never ask for a thread. Its changes still apply:
    // a thread that served the queue earlier returns with the re-enables of what it handled.
    let other_servicer = kqp(kq).servicing && kqp(kq).servicer != thread;
    if !returning {
        kqp(kq).requested = false;
    }
    // Changes that fail come back to the thread as EV_ERROR events (libdispatch redrives
    // ESTALE ones), ahead of the ready events.
    let mut evs = [Kev::ZERO; 16];
    let mut nerr = 0usize;
    for i in 0..nchanges {
        let mut ch = load(changes + i as u64 * 72, 374);
        let err = if ch.filter == EVFILT_WORKLOOP { apply_workloop(kq, &ch) } else { apply(kq, &ch) };
        if err != 0 && nerr < 16 {
            ch.flags |= EV_ERROR;
            ch.data = err as i64;
            if ch.filter == EVFILT_WORKLOOP && ch.ext[1] != 0 {
                ch.ext[3] = read_u64(ch.ext[1]);
            }
            evs[nerr] = ch;
            nerr += 1;
        }
    }
    // A thread request fires once per poke (EV_ADD|EV_ENABLE); one still registered at
    // return does not ask for another round by itself.
    let mut top = data_buf + data_size;
    let write_out = |evs: &[Kev], n: usize| {
        // SAFETY: list is the worker's kevent_qos_s[16] with the kqueue_id_t before it.
        unsafe {
            ptr::copy_nonoverlapping(evs.as_ptr().cast::<u8>(), list as *mut u8, n * 72);
            ptr::write_unaligned((list - 8) as *mut u64, id);
        }
    };
    if other_servicer {
        // Only the failed changes go back; the servicer picks up what the changes enabled.
        write_out(&evs, nerr);
        *data_left = data_size;
        return nerr as c_int;
    }
    // The servicer is known before collecting: producing an event may drop g_lock, and a
    // second thread must not start serving the queue meanwhile.
    kqp(kq).servicing = true;
    kqp(kq).servicer = thread;
    // Owned by another thread: its thread request waits for the owner (XNU binds no
    // servicer then); other events still go to this thread.
    let skip_wl = kqp(kq).owner != 0 && kqp(kq).owner != thread;
    st().collecting_thread = thread;
    let n =
        nerr as c_int + collect(kq, &mut evs[nerr..], 16 - nerr as c_int, Some(&mut top), data_buf, true, -1, skip_wl);
    st().collecting_thread = 0;
    let q = kqp(kq);
    q.servicing = n > 0;
    q.servicer = if n > 0 { thread } else { 0 };
    if q.servicing {
        arm_wl_watchdog();
    }
    if n == 0 && !q.requested && q.owner == 0 && wl_lock_owner(kq) == 0 {
        // Work that arrived while it was being served gets a new thread.
        request_if_pending(kq);
    }
    write_out(&evs, n as usize); // kqueue_id_t before the list
    *data_left = top - data_buf;
    if n != 0 {
        ilog!(kTrap, "  wl %#llx served by port %#x", id, thread);
    }
    {
        let b = Kev { ident: id, filter: 0, flags: returning as u16, fflags: n as u32, ..Kev::ZERO };
        record(b'B', kq, &b, thread as c_int);
    }
    for e in &evs[..n as usize] {
        ilog!(kTrap, "  wl %#llx deliver ident %#llx filter %d fflags %#x", id, e.ident, e.filter as c_int, e.fflags);
    }
    n
}

/// Keep the currently served workloop bound to its worker when libpthread's
/// Mach name changes. The IPC lock has already been released at this point.
pub fn workloop_rebind_thread(id: u64, old: u32, new: u32) {
    if id == 0 || id == u64::MAX || old == 0 || old == new {
        return;
    }
    kev_hold!();
    let kq = find_workloop(id, false);
    if kq < 0 {
        return;
    }
    let q = kqp(kq);
    if q.servicing && q.servicer == old {
        q.servicer = new;
    }
    if q.owner == old {
        q.owner = new;
    }
}

pub fn socket_waiting(fd: c_int) {
    mark_tracked_fd(fd);
    kev_hold!();
    let s = st();
    if s.nwaiting < kMaxKnotes {
        s.next_socket = s.next_socket.wrapping_add(1);
        let n = s.nwaiting;
        s.waiting[n] = WaitingSocket { key: fd as u32 as u64, serial: s.next_socket };
        s.nwaiting = n + 1;
        sync_waiting_count();
    }
}

pub fn socket_duplicated(from: c_int, to: c_int) {
    if from < 0 || to < 0 || from == to {
        return;
    }
    if !is_tracked_fd(from) && !is_tracked_fd(to) {
        return;
    }
    kev_hold!();
    // dup2 in a SETEXEC spawn can replace the target without an earlier fd_closed.
    release_queue_fd(to);
    let queue = kq_from_fd(from);
    if queue >= 0 {
        mark_tracked_fd(to);
        st().queue_fds.push((to, queue));
    }
    forget_socket(to);
    // A nonblocking connect is already out of the waiting set before it has a peer.
    let connecting = connect_started(from);
    if connecting {
        mark_tracked_fd(to);
    }
    set_sock_connecting(to, connecting);
    let serial = waiting_socket(from);
    if serial != 0 {
        mark_tracked_fd(to);
        remember_socket(to as u32 as u64, serial);
    }
}

// Fileports hold an open description in the session keeper. An unconnected
// local stream still shares readiness with its dup aliases after close(fd).
pub fn socket_to_fileport(fd: c_int, key: u64) -> bool {
    if g_nwaiting_atomic.load(Ordering::Acquire) == 0 {
        return false;
    }
    kev_hold!();
    remember_socket(key, waiting_socket(fd))
}

pub fn socket_from_fileport(key: u64, fd: c_int) {
    if g_nwaiting_atomic.load(Ordering::Acquire) == 0 && !is_tracked_fd(fd) {
        return;
    }
    mark_tracked_fd(fd);
    kev_hold!();
    forget_socket(fd);
    remember_socket(fd as u32 as u64, waiting_key(key));
}

pub fn socket_fileport_gone(key: u64) {
    if g_nwaiting_atomic.load(Ordering::Acquire) == 0 {
        return;
    }
    kev_hold!();
    forget_key(key);
}

fn remember_socket(key: u64, serial: u64) -> bool {
    let s = st();
    if serial != 0 && s.nwaiting < kMaxKnotes {
        let n = s.nwaiting;
        s.waiting[n] = WaitingSocket { key, serial };
        s.nwaiting = n + 1;
        sync_waiting_count();
        return true;
    }
    false
}

// A connect or listen releases the read and write filters on every waiting descriptor
// for the same socket. Only connect arms EVFILT_SOCK. Called with g_lock held.
fn arm_waiting(fd: c_int, connecting: bool) -> bool {
    let serial = waiting_socket(fd);
    if serial == 0 {
        return false;
    }
    let mut j = st().nwaiting;
    while j > 0 {
        j -= 1;
        if st().waiting[j].serial != serial {
            continue;
        }
        let alias = st().waiting[j].key;
        let s = st();
        s.nwaiting -= 1;
        s.waiting[j] = s.waiting[s.nwaiting];
        sync_waiting_count();
        if alias > c_int::MAX as u64 {
            continue; // fileport only, with no local descriptor to arm
        }
        if connecting {
            set_sock_connecting(alias as c_int, true);
        }
        for i in 0..st().knote_end {
            let k = kn(i);
            if !k.used || k.dying || k.kev.ident != alias {
                continue;
            }
            if k.edge_fd >= 0 {
                let edge_fd = k.edge_fd;
                let err = register_edge(i, edge_fd);
                if err != 0 {
                    ilog!(kMissing, "kevent: arming edge fd %d failed: errno %d", edge_fd, err);
                }
            } else if k.kev.filter == EVFILT_READ
                || k.kev.filter == EVFILT_WRITE
                || (connecting && k.kev.filter == EVFILT_SOCK)
            {
                epoll_arm(i);
            }
        }
    }
    true
}

pub fn socket_ready(fd: c_int) {
    if g_nwaiting_atomic.load(Ordering::Acquire) == 0 {
        return;
    }
    kev_hold!();
    arm_waiting(fd, false);
}

pub fn socket_gone(fd: c_int) {
    if !is_tracked_fd(fd) {
        return;
    }
    kev_hold!();
    release_queue_fd(fd);
    set_sock_connecting(fd, false);
    forget_socket(fd);
}

pub fn socket_connecting(fd: c_int) {
    mark_tracked_fd(fd);
    kev_hold!();
    if arm_waiting(fd, true) {
        return;
    }
    set_sock_connecting(fd, true);
    for i in 0..st().knote_end {
        let k = kn(i);
        if k.used && !k.dying && k.kev.ident == fd as u64 && k.kev.filter == EVFILT_SOCK {
            epoll_arm(i);
        }
    }
}

/// The host file behind fd was replaced (dup3) while its knotes stay: registers the new one.
pub fn fd_replaced(fd: c_int) {
    if fd < 0 {
        return;
    }
    kev_hold!();
    forget_socket(fd);
    update_epoll(fd); // the old file's registration went with it: MOD fails, ADD takes the new one
                      // Loopback conversion replaces every alias, including the edge duplicate.
                      // Wait for that duplicate's own dup3 before registering the new socket.
    for i in 0..st().knote_end {
        let k = kn(i);
        if !k.used || k.edge_fd != fd {
            continue;
        }
        k.watch_token = 0;
        let err = register_edge(i, fd);
        if err != 0 {
            ilog!(kMissing, "kevent: restoring edge fd %d failed: errno %d", fd, err);
        }
        break;
    }
}

/// Before close or replacement: leave fd intact if moving an internal watch fails.
pub fn fd_closed(fd: c_int) -> c_int {
    if fd < 0 {
        return 0;
    }
    if fd < kEdgeFdMin && !is_tracked_fd(fd) {
        return 0;
    }
    kev_hold!();
    // A guest close or dup2 can target the private duplicate. Move the watch
    // while fd is still occupied, then leave fd itself to the caller.
    if fd >= kEdgeFdMin {
        for i in 0..st().knote_end {
            let k = kn(i);
            if !k.used || k.edge_fd != fd {
                continue;
            }
            let err = watch_edge(i);
            if err != 0 {
                return err;
            }
            // SAFETY: fd was the previous edge duplicate in this process's epoll.
            unsafe { libc::epoll_ctl(st().epoll, libc::EPOLL_CTL_DEL, fd, ptr::null_mut()) };
            break;
        }
    }
    release_queue_fd(fd);
    set_sock_connecting(fd, false);
    forget_socket(fd);
    for i in 0..st().knote_end {
        let k = kn(i);
        if !k.used || k.dying || k.kev.ident != fd as u64 {
            continue;
        }
        if k.kev.filter != EVFILT_READ && k.kev.filter != EVFILT_WRITE && k.kev.filter != EVFILT_SOCK {
            continue;
        }
        retire_knote(i);
    }
    0
}

/// In a new process: no knotes, kqueues or helper threads.
pub fn reset_after_fork() {
    // The fork's only remaining thread resets the inherited lock word.
    g_lock.reset();
    g_kev_wakes.with(|c| c.set(ptr::null_mut()));
    reset_queues();
    let s = st();
    if s.epoll >= 0 {
        // SAFETY: this process's epoll fd.
        unsafe { libc::close(s.epoll) };
    }
    s.epoll = -1;
    s.threads_started = false;
}

/// exec: no knotes or kqueues of the old image, whose guest threads have ended. The host's helper threads and their
/// epoll instance stay, so each watch is taken off the epoll first.
pub fn reset_after_exec() {
    kev_hold!();
    for i in 0..st().knote_end {
        if !kn(i).used {
            continue;
        }
        remove_process_watch(i);
        if kn(i).edge_fd >= 0 {
            unwatch_edge(i);
        }
        if kn(i).in_epoll {
            // SAFETY: plain epoll_ctl on this process's epoll.
            unsafe {
                libc::epoll_ctl(st().epoll, libc::EPOLL_CTL_DEL, kn(i).kev.ident as c_int, ptr::null_mut());
            }
        }
    }
    reset_queues();
    kick_timers();
}

/// Empties the tables. Called with g_lock held, or in a process with one thread.
fn reset_queues() {
    let s = st();
    s.busy_waiters = 0;
    for bits in &mut s.sock_connecting {
        if *bits != 0 {
            *bits = 0;
        }
    }
    // Spawn file actions can replace inherited descriptors without fd_closed.
    s.nwaiting = 0;
    g_nwaiting_atomic.store(0, Ordering::Relaxed);
    for w in &g_ever_tracked_fd {
        w.store(0, Ordering::Relaxed);
    }
    // Only what the parent used is written: the tables are megabytes, and a page that is
    // written becomes this process's own (every guest process is a fork of its parent).
    for i in 0..s.knote_end as usize {
        if s.knotes[i].used {
            if s.knotes[i].edge_fd >= 0 {
                // SAFETY: private duplicate owned by the parent's knote.
                unsafe { libc::close(s.knotes[i].edge_fd) };
            }
            s.knotes[i] = Knote::ZERO;
        }
        if s.wl_waiters[i] != 0 {
            s.wl_waiters[i] = 0;
        }
    }
    s.timers[..(s.knote_end as usize).div_ceil(64)].fill(0);
    s.process_watches[..(s.knote_end as usize).div_ceil(64)].fill(0);
    s.timer_next = u64::MAX;
    s.timer_wake_ns = None;
    s.wl_watch_armed = false;
    s.knote_end = 0;
    s.free_knote_hint = 0;
    for (fd, _) in s.queue_fds.drain(..) {
        // SAFETY: these are the inherited eventfds, including duplicates.
        unsafe { libc::close(fd) };
    }
    for i in 0..s.kq_end as usize {
        let q = &mut s.kqs[i];
        if !q.used {
            continue;
        }
        q.active_refs = 0;
        q.ready_count = 0;
        q.used = false;
        q.workq = false;
        q.fd = -1;
        q.knote_head = 0;
        q.active_head = 0;
        q.waiters = 0;
        q.wl_id = 0;
        q.servicing = false;
        q.servicer = 0;
        q.requested = false;
        q.wl_qos = 0;
        q.clear_owner();
        q.held = false;
    }
    if s.kq_end > 0 {
        for v in s.wl_hash.iter_mut() {
            if *v != 0 {
                *v = 0;
            }
        }
        s.wl_tombstones = 0;
        s.kq_end = 0;
    }
    s.workq_kq = -1;
}

/// Register the process's NECP notification source on the existing epoll thread.
pub fn watch_network(fd: c_int) -> bool {
    kev_hold!();
    start_threads();
    kick_timers();
    if fd < 0 {
        return true; // periodic checks only
    }
    let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: kNetworkEvent };
    // SAFETY: plain epoll_ctl on this process's epoll.
    unsafe { libc::epoll_ctl(st().epoll, libc::EPOLL_CTL_ADD, fd, &mut ev) == 0 }
}

pub fn kqueue_create() -> Sys {
    kev_hold!();
    start_threads();
    for i in 0..kMaxKqs as c_int {
        let q = kqp(i);
        if q.used {
            continue;
        }
        // SAFETY: plain system call.
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return Sys::fail(d::EMFILE_);
        }
        q.used = true;
        q.workq = false;
        q.fd = fd;
        q.ready_count = 0;
        q.knote_head = 0;
        q.active_head = 0;
        q.waiters = 0;
        st().queue_fds.push((fd, i));
        mark_tracked_fd(fd);
        if i >= st().kq_end {
            st().kq_end = i + 1;
        }
        return Sys::ok(fd as u64);
    }
    Sys::fail(d::ENOMEM_)
}

/// kqueue_workloop_ctl(cmd, options, params, size): KQ_WORKLOOP_CREATE (1) makes a
/// workloop with scheduling parameters ahead of its first kevent_id, DESTROY (2) ends it.
/// Without it libdispatch falls back to the Simulator path (a pthread root queue per such
/// workloop) whose drain expects a real workloop. Scheduling parameters are not applied.
pub fn workloop_ctl(a: &[u64]) -> Sys {
    // struct kqueue_workloop_params { int version, flags; uint64_t id; int pri, pol, cpu_percent, refill_ms; }
    if a[3] < 16 || a[2] == 0 {
        return Sys::fail(d::EINVAL_);
    }
    let id = read_u64(a[2] + 8);
    kev_hold!();
    match a[0] {
        1 => {
            if find_workloop(id, false) >= 0 {
                return Sys::fail(d::EEXIST_);
            }
            let q = find_workloop(id, true);
            if q < 0 {
                return Sys::fail(d::ENOMEM_);
            }
            kqp(q).held = true;
            Sys::ok(0)
        }
        2 => {
            // Its creation no longer holds it (libdispatch deletes its knotes first).
            let q = find_workloop(id, false);
            if q < 0 {
                return Sys::fail(d::ENOENT_);
            }
            kqp(q).held = false;
            Sys::ok(0)
        }
        _ => Sys::fail(d::EINVAL_),
    }
}

/// which: 363/369/374 (and 375, kevent_id).
/// kevent(kq, changelist, nchanges, eventlist, nevents, timeout)
/// kevent64(kq, changelist, nchanges, eventlist, nevents, flags, timeout)
/// kevent_qos(kq, changelist, nchanges, eventlist, nevents, data_out, data_available, flags)
pub fn kevent(c: &mut Ctx, which: c_int, a: &[u64]) -> Sys {
    let _ = c;
    let mut flags: u32 = if which == 369 {
        a[5] as u32
    } else if which == 374 {
        a[7] as u32
    } else {
        0
    };
    let timeout_ptr = if which == 363 {
        a[5]
    } else if which == 369 {
        a[6]
    } else {
        0
    };
    let nchanges = a[2] as c_int;
    let nevents = a[4] as c_int;
    if which == 375 {
        flags = a[7] as u32;
    }
    if which == 375 {
        // kevent_id(id, changelist, nchanges, eventlist, nevents, data_out, data_available, flags)
        let mut out: c_int = 0;
        let mut first_err: c_int = 0;
        kev_hold!();
        let wkq = find_workloop(a[0], true);
        if wkq < 0 {
            return Sys::fail(d::ENOMEM_);
        }
        for i in 0..nchanges {
            let ch = load(a[1] + i as u64 * 72, 374);
            let err = if ch.filter == EVFILT_WORKLOOP { apply_workloop(wkq, &ch) } else { apply(wkq, &ch) };
            if err != 0 {
                // As kevent: an error goes into the event list when there is room.
                if out < nevents {
                    let mut e = ch;
                    e.flags |= EV_ERROR;
                    e.data = err as i64;
                    if ch.filter == EVFILT_WORKLOOP && ch.ext[1] != 0 {
                        e.ext[3] = read_u64(ch.ext[1]); // the value seen
                    }
                    store(a[3] + out as u64 * 72, 374, &e);
                    out += 1;
                } else if first_err == 0 {
                    first_err = err;
                }
            }
        }
        if first_err != 0 && out == 0 {
            ilog!(kMissing, "kevent_id %#llx flags %#x: errno %d", a[0], flags, first_err);
            return Sys::fail(first_err);
        }
        return Sys::ok(out as u64);
    }
    let kq;
    let mut out: c_int = 0;
    {
        kev_hold!();
        start_threads();
        kq = if flags & (KEVENT_FLAG_WORKQ | KEVENT_FLAG_WORKQ_MANAGER) != 0 {
            workq_kq()
        } else {
            kq_from_fd(a[0] as c_int)
        };
        if kq < 0 {
            return Sys::fail(d::EBADF_);
        }
        kqp(kq).active_refs += 1;
        for i in 0..nchanges {
            if kqp(kq).fd == CLOSED_KQ {
                break;
            }
            let ch = load(a[1] + i as u64 * stride(which) as u64, which);
            let err = apply(kq, &ch);
            if (err != 0 || (ch.flags & EV_RECEIPT) != 0) && out < nevents {
                let mut e = ch;
                e.flags = EV_ERROR;
                e.data = err as i64;
                store(a[3] + out as u64 * stride(which) as u64, which, &e);
                out += 1;
            } else if err != 0 {
                ilog!(kMissing, "kevent change ident %llu filter %d: errno %d", ch.ident, ch.filter as c_int, err);
            }
        }
        let closed = kqp(kq).fd == CLOSED_KQ;
        if closed || out != 0 || nevents == 0 || (flags & KEVENT_FLAG_ERROR_EVENTS) != 0 || kqp(kq).workq {
            put_queue(kq);
            return if closed && out == 0 { Sys::fail(d::EBADF_) } else { Sys::ok(out as u64) };
        }
    }

    // Wait for events.
    let mut timeout_ns: i64 = -1;
    if flags & KEVENT_FLAG_IMMEDIATE != 0 {
        timeout_ns = 0;
    }
    if timeout_ptr != 0 {
        // SAFETY: the guest's struct timespec.
        let ts = unsafe { ptr::read_unaligned(timeout_ptr as *const [i64; 2]) };
        timeout_ns = ts[0].wrapping_mul(1000000000).wrapping_add(ts[1]);
    }
    let mut deadline = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    if timeout_ns > 0 {
        // SAFETY: only timed waits need a monotonic deadline.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut deadline) };
        deadline.tv_sec += (timeout_ns / 1000000000) as libc::time_t;
        deadline.tv_nsec += (timeout_ns % 1000000000) as c_long;
        if deadline.tv_nsec >= 1000000000 {
            deadline.tv_sec += 1;
            deadline.tv_nsec -= 1000000000;
        }
    }
    let mut data_top: u64 = 0;
    let mut data_bottom: u64 = 0;
    if which == 374 && a[5] != 0 && a[6] != 0 {
        let avail = read_u64(a[6]);
        data_bottom = a[5];
        data_top = a[5] + avail;
    }
    let mut evs = [Kev::ZERO; 64];
    let mut waiting = false;
    loop {
        let mut wait = None;
        let n;
        {
            kev_hold!();
            if waiting {
                kqp(kq).waiters -= 1;
            }
            if kqp(kq).fd == CLOSED_KQ {
                put_queue(kq);
                return Sys::fail(d::EBADF_);
            }
            let max = if nevents < 64 { nevents } else { 64 };
            let top = if data_top != 0 { Some(&mut data_top) } else { None };
            n = collect(kq, &mut evs, max, top, data_bottom, flags & KEVENT_FLAG_STACK_DATA != 0, -1, false);
            // collect can drop g_lock to receive a Mach message.
            if n == 0 && kqp(kq).fd == CLOSED_KQ {
                put_queue(kq);
                return Sys::fail(d::EBADF_);
            }
            if n == 0 && timeout_ns != 0 {
                let q = kqp(kq);
                wait = Some((q.seq.as_ptr(), q.seq.load(Ordering::Relaxed)));
                q.waiters += 1;
                #[cfg(test)]
                tests::waiter_registered();
            } else {
                put_queue(kq);
            }
        }
        if n > 0 {
            for (i, e) in evs[..n as usize].iter().enumerate() {
                store(a[3] + i as u64 * stride(which) as u64, which, e);
            }
            if which == 374 && a[6] != 0 {
                let left = data_top.wrapping_sub(data_bottom);
                // SAFETY: the guest's data_available word.
                unsafe { ptr::write_unaligned(a[6] as *mut u64, left) };
            }
            return Sys::ok(n as u64);
        }
        let Some((word, seq)) = wait else { return Sys::ok(0) };
        let rel;
        let mut tp: *const libc::timespec = ptr::null();
        if timeout_ns > 0 {
            let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: plain system call.
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
            let left = (deadline.tv_sec - now.tv_sec) as i64 * 1000000000 + (deadline.tv_nsec - now.tv_nsec) as i64;
            if left <= 0 {
                kev_hold!();
                kqp(kq).waiters -= 1;
                let closed = kqp(kq).fd == CLOSED_KQ;
                put_queue(kq);
                return if closed { Sys::fail(d::EBADF_) } else { Sys::ok(0) };
            }
            rel =
                libc::timespec { tv_sec: (left / 1000000000) as libc::time_t, tv_nsec: (left % 1000000000) as c_long };
            tp = &rel;
        }
        if crate::signals::thread_ending() {
            // The events stay for the queue's other threads, and the queue may go.
            kev_hold!();
            kqp(kq).waiters -= 1;
            put_queue(kq);
            return Sys::fail(d::EINTR_);
        }
        futex_call(word.cast(), FUTEX_WAIT_PRIVATE, seq as c_int, tp);
        waiting = true;
    }
}

fn apply_workq_changes(kq: c_int, changes: u64, nchanges: c_int) {
    for i in 0..nchanges {
        let ch = load(changes + i as u64 * 72, 374);
        let err = apply(kq, &ch);
        if err != 0 {
            ilog!(kMissing, "workq kevent change ident %llu filter %d: errno %d", ch.ident, ch.filter as c_int, err);
        }
    }
}

/// Workqueue side: called when a worker starts or returns with KEVENT. Applies `changes`
/// (kevent_qos_s[nchanges]) to the workqueue kqueue, then collects up to 16 ready events
/// into list (kevent_qos_s[16]); message data goes downwards from data_top. Returns the
/// count and the remaining data bytes in *data_left.
/// `manager`: collect only the knotes registered for the event manager (their qos has
/// _PTHREAD_PRIORITY_EVENT_MANAGER_FLAG), else only the others.
pub fn workq_collect(
    changes: u64,
    nchanges: c_int,
    list: u64,
    data_buf: u64,
    data_size: u64,
    data_left: &mut u64,
    manager: bool,
) -> c_int {
    kev_hold!();
    let kq = workq_kq();
    apply_workq_changes(kq, changes, nchanges);
    let mut top = data_buf + data_size;
    let mut evs = [Kev::ZERO; 16];
    let n = collect(kq, &mut evs, 16, Some(&mut top), data_buf, true, if manager { 1 } else { 0 }, false);
    // SAFETY: list is the worker's kevent_qos_s[16].
    unsafe { ptr::copy_nonoverlapping(evs.as_ptr().cast::<u8>(), list as *mut u8, n as usize * 72) };
    for e in &evs[..n as usize] {
        ilog!(
            kTrap,
            "  kev deliver ident %#llx filter %d flags %#x fflags %#x data %lld",
            e.ident,
            e.filter as c_int,
            e.flags as c_uint,
            e.fflags,
            e.data
        );
    }
    *data_left = top - data_buf;
    n
}

/// Applies changes to the workqueue kqueue only.
pub fn workq_apply(changes: u64, nchanges: c_int) {
    kev_hold!();
    let kq = workq_kq();
    apply_workq_changes(kq, changes, nchanges);
}

/// Whether the workqueue kqueue has deliverable events (a worker should be requested).
pub fn workq_pending(manager: bool) -> bool {
    kev_hold!();
    let wq = st().workq_kq;
    if wq < 0 {
        return false;
    }
    let head = kqp(wq).active_head;
    if head == 0 {
        return false;
    }
    let mut cur = head;
    loop {
        let k = kn(cur as c_int - 1);
        if k.enabled && k.active && !k.busy && is_manager(k.kev.qos) == manager {
            return true;
        }
        cur = k.active_next;
        if cur == head || cur == 0 {
            break;
        }
    }
    false
}

/// Every kqueue of this process with its workloop state and its knotes (crash reports).
fn dump_state() {
    let s = st();
    for q in 0..s.kq_end {
        let k = &s.kqs[q as usize];
        if !k.used {
            continue;
        }
        logf!(
            "  kq %d%s wl %#llx servicing %d servicer %#x requested %d owner %#x qos %d",
            q,
            if k.workq { c" (workq)" } else { c"" }.as_ptr(),
            k.wl_id,
            k.servicing as c_int,
            k.servicer,
            k.requested as c_int,
            k.owner,
            k.wl_qos
        );
        for i in 0..s.knote_end as usize {
            let n = &s.knotes[i];
            if !n.used || n.kq != q {
                continue;
            }
            logf!(
                "    knote ident %#llx filter %d flags %#x fflags %#x udata %#llx enabled %d active %d busy %d dying %d deferred %d delivered %u",
                n.kev.ident,
                n.kev.filter as c_int,
                n.kev.flags as c_uint,
                n.kev.fflags,
                n.kev.udata,
                n.enabled as c_int,
                n.active as c_int,
                n.busy as c_int,
                n.dying as c_int,
                n.defer_delete as c_int,
                n.delivered
            );
        }
    }
}

/// Logs this process's last delivered events and recent changes (for crash reports).
pub fn dump_recent() {
    dump_state();
    let end = g_rec_next.load(Ordering::SeqCst);
    let start = if end as usize > kRecs { end - kRecs as u32 } else { 0 };
    for j in start..end {
        // SAFETY: a diagnostic read of the ring, as in the C++.
        let r = unsafe { (*g_recs.get())[j as usize % kRecs] };
        logf!(
            "  kev %c kq %d ident %#llx filter %d flags %#x fflags %#x udata %#llx err/owner %#x%s",
            r.what as c_int,
            r.kq,
            r.ident as c_ulonglong,
            r.filter as c_int,
            r.flags as c_uint,
            r.fflags,
            r.udata,
            r.err,
            if r.what == b'd' { c" (no such knote)" } else { c"" }.as_ptr()
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {
    // Test a close racing actual futex waiters without depending on residual
    // poll readability (a trigger followed by a delete must leave none).
    thread_local! {
        static REGISTERED:std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>>=const{std::cell::RefCell::new(None)};
    }
    pub(super) fn waiter_registered() {
        if let Some(tx) = REGISTERED.with(|state| state.take()) {
            tx.send(()).unwrap();
        }
    }
    use super::*;

    #[test]
    fn pressure_edges_and_report_326_burst() {
        let mut k = Knote::ZERO;
        k.kev.fflags = 7;
        let mut step = |pct| {
            let note = proc::next_pressure(k.pressure_seen, pct);
            pressure_changed(&mut k, note).then_some(note)
        };
        assert_eq!(step(22), None);
        assert_eq!(step(15), Some(2));
        assert_eq!(step(16), None);
        let available = [640564, 558184, 544688, 563872, 530752, 538812, 627300, 660060];
        let edges: Vec<_> = available.into_iter().filter_map(|kb| step(kb * 100 / 11350576)).collect();
        assert_eq!(edges, [4]);
        assert_eq!(step(12), None);
        assert_eq!(step(13), Some(2));
        assert_eq!(step(19), Some(1));
        assert_eq!(step(20), None);
        k.kev.fflags = 2;
        assert!(pressure_changed(&mut k, 2));
        assert!(!pressure_changed(&mut k, 1));
        assert!(!k.active);
    }

    #[test]
    fn timer_deadlines_use_the_requested_clock_and_reject_overflow() {
        let params =
            |fflags, data| timer_params(&Kev { fflags, data, filter: EVFILT_TIMER, flags: EV_ADD, ..Kev::ZERO });
        assert_eq!(params(0, -1), Ok((1, 0)));
        assert_eq!(params(3, 1), Err(d::EINVAL_));
        assert_eq!(params(1, i64::MAX), Err(d::ERANGE_));
        assert_eq!(params(1 | NOTE_ABSOLUTE, i64::MAX), Err(d::ERANGE_));
        assert_eq!(params(NOTE_MACHTIME | NOTE_ABSOLUTE | 0x80, 12_345_678), Ok((12_345_678, 0)));
        assert_eq!(params(4, i64::MAX).unwrap().1, (i64::MAX as u128 * 3 / 125) as u64);
        assert_eq!(params(2, 1_000_000).unwrap().1, 24_000_000);
        let (wall, start) = commpage::wall_sample().unwrap();
        let wall_ns = wall.tv_sec as i64 * 1_000_000_000 + wall.tv_nsec as i64;
        let (due, interval) = params(NOTE_ABSOLUTE | 4, wall_ns + 1_000_000_000).unwrap();
        assert_eq!(interval, 0);
        assert!(due.abs_diff(start + 24_000_000) < 240_000);
        assert!(params(NOTE_ABSOLUTE | 4, wall_ns - 1).unwrap().0 <= commpage::absolute_time());
    }

    #[test]
    fn kev_forms_round_trip() {
        let k = Kev { ident: 7, filter: EVFILT_USER, flags: EV_ADD, fflags: 3, data: -2, udata: 9, ..Kev::ZERO };
        for which in [363, 369, 374] {
            let mut buf = [0u8; 72];
            store(buf.as_mut_ptr() as u64, which, &k);
            let l = load(buf.as_ptr() as u64, which);
            assert_eq!((l.ident, l.filter, l.flags, l.fflags, l.data, l.udata), (7, EVFILT_USER, EV_ADD, 3, -2, 9));
            assert_eq!(stride(which), [32, 48, 72][[363, 369, 374].iter().position(|&w| w == which).unwrap()]);
        }
    }

    #[test]
    fn workloop_hash() {
        assert!(wl_slot_hash(0x1234) < kWlHash as u32);
        assert_eq!(wl_slot_hash(42), wl_slot_hash(42));
    }

    #[test]
    fn workloop_discovery_requires_a_matching_unlock() {
        let mut q = Kq::ZERO;
        q.owner = 0x3603;
        q.discover_owner(8, 0);
        assert_eq!(q.owner, 0x3603); // no inferred release for an explicit owner
        q.discover_owner(8, 0x3601);
        q.discover_owner(16, 0);
        assert_eq!((q.owner, q.owner_addr), (0x3603, 8));
        q.discover_owner(8, 0x7402);
        assert_eq!(q.owner, 0x7403);
        q.discover_owner(8, 3); // libdispatch flags only
        assert_eq!((q.owner, q.owner_addr), (0, 0));
        q.servicing = true;
        q.servicer = 0x7403;
        q.discover_owner(8, 0x7400);
        assert_eq!((q.owner, q.owner_addr), (0, 0));
    }

    #[test]
    fn workloop_pending_thread_request_survives_sync_unlock_without_a_poke() {
        if !isolated_kevent_test() {
            return;
        }
        // SAFETY: anonymous guest-range hint without MAP_FIXED, used only in this child.
        let page = unsafe {
            libc::mmap(
                0x8a8000000usize as *mut _,
                16384,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        let addr = page as u64;
        assert!(crate::vm::range_in_guest(addr, 16384));
        let store_state = |state: u64| {
            // SAFETY: aligned word in the test page above, no concurrent accesses.
            unsafe { ptr::write_volatile(page.cast::<u64>(), state) }
        };
        let mask = 1u64 << 40;
        let request = Kev {
            ident: 0x4880,
            filter: EVFILT_WORKLOOP,
            flags: EV_ADD | EV_ENABLE,
            fflags: 0x191,
            qos: 2303,
            ext: [0, addr, mask, mask],
            ..Kev::ZERO
        };
        {
            kev_hold!();
            let id = find_workloop(request.ident, true);
            store_state(mask | 0x3601);
            assert_eq!(apply_workloop(id, &request), 0);
            assert_eq!(kqp(id).owner, 0x3603);
            assert!(!kqp(id).requested);
            assert!(wl_watchdog_locked());
            assert_eq!(st().wl_stall[id as usize], 0);
            store_state(mask | 0x7403); // another thread took the drain
            assert!(!wl_unowned(id));
            store_state(0); // request failed its debounce check
            assert!(!wl_unowned(id));
            store_state(mask | 1);
            assert!(wl_watchdog_locked());
            assert_eq!(st().wl_stall[id as usize], 1);
            assert_eq!(kqp(id).owner, 0);
        }
        // Simulate a worker arriving after the normal watchdog retry.
        let mut buf = [0u64; 1 + 16 * 9];
        let mut left = 0;
        let list = buf.as_mut_ptr() as u64 + 8;
        assert_eq!(workloop_collect(request.ident, 0, 0, list, 0, 0, &mut left, false, 0x7403), 1);
        assert_eq!(load(list, 374).ident, request.ident);
        assert_eq!(workloop_collect(request.ident, 0, 0, list, 0, 0, &mut left, true, 0x7403), 0);
        // SAFETY: this isolated test does not use the queue or page again.
        assert_eq!(unsafe { libc::munmap(page, 16384) }, 0);
    }

    #[test]
    fn stale_check() {
        let word: u64 = 0x10;
        let mut c = Kev { ext: [0, &word as *const u64 as u64, 0xff, 0x10], ..Kev::ZERO };
        assert!(!wl_stale(&c));
        c.ext[3] = 0x11;
        assert!(wl_stale(&c));
        c.ext[2] = 0; // mask 0: never stale
        assert!(!wl_stale(&c));
    }

    #[test]
    fn persistent_edge_classification() {
        assert!(persistent_edge(EV_CLEAR));
        assert!(persistent_edge(EV_ADD | EV_CLEAR));
        assert!(!persistent_edge(EV_ADD));
        assert!(!persistent_edge(EV_ADD | EV_CLEAR | EV_ONESHOT));
        assert!(!persistent_edge(EV_ADD | EV_CLEAR | EV_DISPATCH));
    }

    fn kevent_call(kq: c_int, changes: &[Kev], events: &mut [Kev], timeout_ms: i64) -> Sys {
        let mut ch_buf = vec![0u8; changes.len() * 48];
        for (i, ch) in changes.iter().enumerate() {
            store(ch_buf.as_mut_ptr() as u64 + (i * 48) as u64, 369, ch);
        }
        let mut ev_buf = vec![0u8; events.len() * 48];
        let ts = [timeout_ms / 1000, (timeout_ms % 1000) * 1_000_000];
        let mut ctx = Ctx { uc: ptr::null_mut(), th: ptr::null_mut() };
        let args = [
            kq as u64,
            if changes.is_empty() { 0 } else { ch_buf.as_ptr() as u64 },
            changes.len() as u64,
            if events.is_empty() { 0 } else { ev_buf.as_mut_ptr() as u64 },
            events.len() as u64,
            0,
            ts.as_ptr() as u64,
        ];
        let r = kevent(&mut ctx, 369, &args);
        if r.err == 0 {
            for i in 0..(r.v0 as usize).min(events.len()) {
                events[i] = load(ev_buf.as_ptr() as u64 + (i * 48) as u64, 369);
            }
        }
        r
    }

    fn test_ensure_epoll() {
        static INIT: std::sync::Once = std::sync::Once::new();
        INIT.call_once(|| {
            kev_hold!();
            let s = st();
            if !s.threads_started {
                s.threads_started = true;
                s.epoll = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
                assert!(s.epoll >= 0);
                create_host_thread(&mut s.epoll_thread, ptr::null(), epoll_main, ptr::null_mut());
            }
        });
    }

    #[test]
    fn idle_timer_schedule_tracks_only_live_sources() {
        if !isolated_kevent_test() {
            return;
        }
        kev_hold!();
        let mut schedule = TimerSchedule::default();
        let s = commpage::kFrequency;
        assert_eq!(schedule.scan(s, false), (u64::MAX, false));
        assert_eq!(st().timer_wake_ns, None);
        let seq = g_timer_seq.load(Ordering::Relaxed);
        arm_wl_watchdog();
        arm_wl_watchdog();
        assert_eq!(g_timer_seq.load(Ordering::Relaxed), seq + 1);
        assert_eq!(schedule.scan(s, false), (2 * s, false));
        // Nothing to service on the first watchdog pass. Keep NECP's
        // independent cadence until the final descriptor closes.
        assert_eq!(schedule.scan(2 * s, true), (5 * s, false));
        assert!(!st().wl_watch_armed);
        assert_eq!(schedule.scan(4 * s, true), (5 * s, false));
        assert_eq!(schedule.scan(5 * s, true), (8 * s, true));
        assert_eq!(schedule.scan(6 * s, false), (u64::MAX, false));
        let i = free_knote();
        attach_knote(i, 0);
        kn(i).kev.filter = EVFILT_TIMER;
        timer_set(i, (20 * s, 0));
        assert_eq!(schedule.scan(7 * s, false), (8 * s, false));
        // Model a suspended host with an already expired monotonic bound.
        st().timer_wake_ns = Some(0);
        let seq = g_timer_seq.load(Ordering::Relaxed);
        timer_set(i, (21 * s, 0));
        assert_eq!(g_timer_seq.load(Ordering::Relaxed), seq + 1);
        detach_knote(i);
        assert_eq!(schedule.scan(8 * s, false), (u64::MAX, false));
    }

    #[test]
    fn earlier_timer_wakes_leaf_without_enabling_global_process_watch() {
        if !isolated_kevent_test() {
            return;
        }
        shm::init();
        ipc::init(21);
        proc::init_first(21);
        let q = kqueue_create();
        assert_eq!(q.err, 0);
        let fd = q.v0 as c_int;
        let timer = Kev { ident: 1, filter: EVFILT_TIMER, flags: EV_ADD | EV_ONESHOT, data: 30_000, ..Kev::ZERO };
        assert_eq!(kevent_call(fd, &[timer], &mut [], 0), Sys::ok(0));
        let mut ev = [Kev::ZERO];
        assert_eq!(kevent_call(fd, &[Kev { data: 2, ..timer }], &mut ev, 500), Sys::ok(1));
        assert_eq!((ev[0].filter, ev[0].data), (EVFILT_TIMER, 1));
        let invalid = Kev { ident: 444, filter: EVFILT_PROC, flags: EV_ADD, fflags: NOTE_EXEC, ..Kev::ZERO };
        assert_eq!(kevent_call(fd, &[invalid], &mut ev, 0), Sys::ok(1));
        assert_eq!(ev[0].data, d::ESRCH_ as i64);
        assert_eq!(g_proc_watch_pid.load(Ordering::Acquire), 0);
        let pressure = Kev { ident: 0, filter: EVFILT_MEMORYSTATUS, flags: EV_ADD, fflags: 6, ..Kev::ZERO };
        assert_eq!(kevent_call(fd, &[pressure], &mut ev, 0), Sys::ok(0));
        assert_eq!(g_proc_watch_pid.load(Ordering::Acquire), 21);
        assert_eq!(fd_closed(fd), 0);
        unsafe { libc::close(fd) };
    }

    #[test]
    fn timer_rearm_only_interrupts_a_later_wait() {
        if !isolated_kevent_test() {
            return;
        }
        kev_hold!();
        let i = free_knote();
        attach_knote(i, 0);
        kn(i).kev.filter = EVFILT_TIMER;
        kn(i).enabled = false;
        timer_set(i, (200_000, 0));
        let seq = g_timer_seq.load(Ordering::Relaxed);
        let next = expire_armed(1);
        st().timer_next = next;
        timer_set(i, (200_000, 0));
        timer_set(i, (400_000, 0));
        assert_eq!(g_timer_seq.load(Ordering::Relaxed), seq);
        assert_eq!(expire_armed(200_000), 400_000);
        assert_eq!(kn(i).fired, 0);
        st().timer_next = 400_000;
        timer_set(i, (300_000, 0));
        assert_eq!(g_timer_seq.load(Ordering::Relaxed), seq.wrapping_add(1));
        assert_eq!(expire_armed(300_000), u64::MAX);
        assert_eq!(kn(i).fired, 1);
    }

    #[test]
    fn sparse_timer_expiry_rearm_and_slot_reuse() {
        if !isolated_kevent_test() {
            return;
        }
        kev_hold!();
        st().knote_end = kMaxKnotes as c_int;
        let last = kMaxKnotes as c_int - 1;
        for i in [0, 63, 64, last] {
            attach_knote(i, 0);
            kn(i).kev.filter = EVFILT_TIMER;
            kn(i).enabled = false;
            timer_set(i, (10, if i == 64 { 5 } else { 0 }));
        }
        timer_set(63, (30, 0));
        detach_knote(last);
        attach_knote(last, 0);
        kn(last).kev.filter = EVFILT_READ;
        assert_eq!(&st().timers[..2], &[1 | (1 << 63), 1]);
        assert_eq!(expire_armed(21), 25);
        assert_eq!(kn(64).fired, 3);
        assert_eq!(kn(0).fired, 1);
        assert_eq!(&st().timers[..2], &[1 << 63, 1]);
        timer_set(0, (22, 0));
        detach_knote(64);
        assert_eq!(expire_armed(22), 30);
        assert_eq!(expire_armed(30), u64::MAX);
        assert!(st().timers.iter().all(|&word| word == 0));
        for i in 128..192 {
            attach_knote(i, 0);
            kn(i).kev.filter = EVFILT_TIMER;
            kn(i).enabled = false;
            timer_set(i, (40, 0));
        }
        assert_eq!(expire_armed(39), 40);
        assert_eq!(expire_armed(40), u64::MAX);
        assert!(st().knotes[128..192].iter().all(|k| k.fired == 1));
    }

    #[test]
    #[ignore = "release-mode deadline selection microbenchmark"]
    fn timer_scan_bench() {
        use std::hint::black_box;
        use std::time::Instant;
        fn measure(mut scan: impl FnMut() -> u64) -> f64 {
            assert_eq!(scan(), 100);
            let mut samples = [0u128; 7];
            for sample in &mut samples {
                let start = Instant::now();
                for _ in 0..50_000 {
                    black_box(scan());
                }
                *sample = start.elapsed().as_nanos();
            }
            samples.sort_unstable();
            samples[3] as f64 / 50_000.0
        }
        kev_hold!();
        assert_eq!(st().knote_end, 0, "run timer_scan_bench alone");
        for (slots, count) in [(32, 1), (256, 4), (1024, 8), (256, 256)] {
            st().knote_end = slots;
            for i in 0..slots {
                kn(i).used = true;
                kn(i).kev.filter = EVFILT_READ;
                if i % (slots / count) == 0 {
                    kn(i).kev.filter = EVFILT_TIMER;
                    timer_set(i, (100, 0));
                }
            }
            let full = measure(|| {
                expire_timers(
                    black_box(1),
                    (0..st().knote_end).filter(|&i| {
                        let k = kn(i);
                        k.used && k.kev.filter == EVFILT_TIMER && k.deadline != 0
                    }),
                )
            });
            let indexed = measure(|| expire_armed(black_box(1)));
            eprintln!("{count}/{slots} timers: full {full:.1} ns, indexed {indexed:.1} ns");
            st().timers.fill(0);
            st().knotes[..slots as usize].fill(Knote::ZERO);
            st().knote_end = 0;
        }
    }

    // Keep synthetic table state and lifetime IPC watchers out of other tests.
    pub(crate) fn isolated_kevent_test() -> bool {
        const CHILD: &str = "IKERNEL_TEST_KEVENT_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_owned();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return false;
        }
        true
    }

    #[test]
    fn kqueue_churn_releases_user_timer_and_descriptor_watches() {
        if !isolated_kevent_test() {
            return;
        }
        test_ensure_epoll();
        let (rx, _tx) = std::os::unix::net::UnixStream::pair().unwrap();
        use std::os::fd::AsRawFd;
        let changes = [
            Kev { ident: 1, filter: EVFILT_USER, flags: EV_ADD | EV_RECEIPT, ..Kev::ZERO },
            Kev { ident: 2, filter: EVFILT_TIMER, data: 5000, flags: EV_ADD | EV_RECEIPT, ..Kev::ZERO },
            Kev { ident: rx.as_raw_fd() as u64, filter: EVFILT_READ, flags: EV_ADD | EV_RECEIPT, ..Kev::ZERO },
        ];
        for _ in 0..6000 {
            let queue = kqueue_create();
            assert_eq!(queue.err, 0);
            let fd = queue.v0 as c_int;
            let mut receipts = [Kev::ZERO; 3];
            assert_eq!(kevent_call(fd, &changes, &mut receipts, 0), Sys::ok(3));
            assert!(receipts.iter().all(|r| r.flags == EV_ERROR && r.data == 0));
            assert_eq!(fd_closed(fd), 0);
            unsafe { libc::close(fd) };
        }
        kev_hold!();
        assert!(st().timers.iter().all(|w| *w == 0));
        assert!(st().knotes.iter().all(|k| !k.used));
        assert!(st().kqs.iter().all(|q| !q.used));
    }

    #[test]
    fn poll_and_select_follow_enabled_events_across_aliases_and_partial_batches() {
        if !isolated_kevent_test() {
            return;
        }
        test_ensure_epoll();
        let fd = kqueue_create().v0 as c_int;
        // SAFETY: a live eventfd and an independent descriptor.
        let alias = unsafe { libc::dup(fd) };
        assert!(alias >= 0);
        socket_duplicated(fd, alias);
        let mut ctx = Ctx { uc: ptr::null_mut(), th: ptr::null_mut() };
        let off = 0i32;
        for (op, arg, value) in
            [(crate::gen::B_fcntl, 4, 0), (crate::gen::B_ioctl, 0x8004667e, (&raw const off) as u64)]
        {
            assert_eq!(crate::bsd::bsd(&mut ctx, op, &[alias as u64, arg, value]), Sys::ok(0));
            // SAFETY: fcntl reads status on the original open file description.
            assert_ne!(unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK, 0);
        }
        let check = |fd, ready: bool| {
            let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            assert!((0..libc::FD_SETSIZE as i32).contains(&fd));
            // SAFETY: all output buffers are live, fd fits and both waits have a zero timeout.
            unsafe {
                assert_eq!(libc::poll(&mut p, 1, 0), i32::from(ready));
                assert_eq!(p.revents & libc::POLLIN != 0, ready);
                let mut r = core::mem::zeroed::<libc::fd_set>();
                let mut t = libc::timeval { tv_sec: 0, tv_usec: 0 };
                libc::FD_SET(fd, &mut r);
                assert_eq!(libc::select(fd + 1, &mut r, ptr::null_mut(), ptr::null_mut(), &mut t), i32::from(ready));
                assert_eq!(libc::FD_ISSET(fd, &r), ready);
            }
        };
        let user =
            |ident| Kev { ident, filter: EVFILT_USER, flags: EV_ADD | EV_CLEAR, fflags: NOTE_TRIGGER, ..Kev::ZERO };
        check(fd, false);
        assert_eq!(kevent_call(fd, &[user(1), user(2), user(1)], &mut [], 0), Sys::ok(0));
        check(alias, true);
        assert_eq!(kevent_call(fd, &[], &mut [Kev::ZERO], 0), Sys::ok(1));
        check(fd, true);
        assert_eq!(fd_closed(fd), 0);
        unsafe { libc::close(fd) };
        assert_eq!(kevent_call(alias, &[], &mut [Kev::ZERO], 0), Sys::ok(1));
        check(alias, false);
        for (flags, fflags, ready) in
            [(0, NOTE_TRIGGER, true), (EV_DISABLE, 0, false), (EV_ENABLE, 0, true), (EV_DELETE, 0, false)]
        {
            assert_eq!(kevent_call(alias, &[Kev { flags, fflags, ..user(1) }], &mut [], 0), Sys::ok(0));
            check(alias, ready);
        }
        assert_eq!(kevent_call(alias, &[Kev { flags: EV_ADD, ..user(3) }], &mut [Kev::ZERO], 0), Sys::ok(1));
        check(alias, true);
        assert_eq!(fd_closed(alias), 0);
        unsafe { libc::close(alias) };
    }

    #[test]
    fn nested_clear_watch_gets_one_edge_until_the_inner_queue_drains() {
        if !isolated_kevent_test() {
            return;
        }
        test_ensure_epoll();
        let inner = kqueue_create().v0 as c_int;
        let outer = kqueue_create().v0 as c_int;
        let watch = Kev { ident: inner as u64, filter: EVFILT_READ, flags: EV_ADD | EV_CLEAR, ..Kev::ZERO };
        assert_eq!(kevent_call(outer, &[watch], &mut [], 0), Sys::ok(0));
        for (ident, expect) in [(1, 1), (2, 0), (3, 1)] {
            let change =
                Kev { ident, filter: EVFILT_USER, flags: EV_ADD | EV_CLEAR, fflags: NOTE_TRIGGER, ..Kev::ZERO };
            assert_eq!(kevent_call(inner, &[change], &mut [], 0), Sys::ok(0));
            assert_eq!(kevent_call(outer, &[], &mut [Kev::ZERO], if expect == 0 { 30 } else { 1000 }), Sys::ok(expect));
            if ident == 2 {
                assert_eq!(kevent_call(inner, &[], &mut [Kev::ZERO; 2], 0), Sys::ok(2));
            }
        }
        for fd in [outer, inner] {
            assert_eq!(fd_closed(fd), 0);
            unsafe { libc::close(fd) };
        }
    }

    #[test]
    fn kqueue_alias_survives_close_until_last_alias_wakes_all_waiters() {
        if !isolated_kevent_test() {
            return;
        }
        test_ensure_epoll();
        let queue = kqueue_create();
        assert_eq!(queue.err, 0);
        let fd = queue.v0 as c_int;
        let alias = unsafe { libc::dup(fd) };
        assert!(alias >= 0);
        socket_duplicated(fd, alias);
        let add = Kev { ident: 1, filter: EVFILT_USER, flags: EV_ADD | EV_CLEAR, ..Kev::ZERO };
        assert_eq!(kevent_call(fd, &[add], &mut [], 0), Sys::ok(0));
        assert_eq!(fd_closed(fd), 0);
        unsafe { libc::close(fd) };
        let start_waiter = || {
            let (tx, rx) = std::sync::mpsc::channel();
            let waiter = std::thread::spawn(move || {
                REGISTERED.with(|state| state.replace(Some(tx)));
                let trigger = Kev { flags: 0, fflags: NOTE_TRIGGER, ..add };
                let delete = Kev { flags: EV_DELETE, ..add };
                kevent_call(alias, &[trigger, delete], &mut [Kev::ZERO], 2000)
            });
            rx.recv_timeout(std::time::Duration::from_secs(1)).unwrap();
            waiter
        };
        let first = start_waiter();
        assert_eq!(kevent_call(alias, &[add], &mut [], 0), Sys::ok(0));
        let second = start_waiter();
        assert_eq!(fd_closed(alias), 0);
        unsafe { libc::close(alias) };
        let next = kqueue_create();
        assert_eq!(next.err, 0);
        assert_eq!(first.join().unwrap(), Sys::fail(d::EBADF_));
        assert_eq!(second.join().unwrap(), Sys::fail(d::EBADF_));
        assert_eq!(kevent_call(next.v0 as c_int, &[], &mut [Kev::ZERO], 0), Sys::ok(0));
        assert_eq!(fd_closed(next.v0 as c_int), 0);
        unsafe { libc::close(next.v0 as c_int) };
    }

    #[test]
    fn kqueue_replacement_and_child_reset_close_only_own_aliases() {
        if !isolated_kevent_test() {
            return;
        }
        // Model the one surviving thread after fork. No inherited helpers
        // should be running while reset_after_fork rebuilds g_lock.
        st().threads_started = true;
        let first = kqueue_create();
        let second = kqueue_create();
        assert_eq!((first.err, second.err), (0, 0));
        let (fd, other) = (first.v0 as c_int, second.v0 as c_int);
        let alias = unsafe { libc::dup(fd) };
        assert!(alias >= 0);
        socket_duplicated(fd, alias);
        assert!(is_kqueue(alias));
        let unrelated = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK) };
        assert!(unrelated >= 0);
        assert_eq!(unsafe { libc::dup2(unrelated, fd) }, fd);
        socket_gone(fd);
        assert!(!is_kqueue(fd));
        assert_eq!(unsafe { libc::dup2(alias, other) }, other);
        socket_duplicated(alias, other);
        assert!(is_kqueue(other));
        assert_eq!(st().kqs.iter().filter(|q| q.used).count(), 1);
        reset_after_fork();
        assert!(st().queue_fds.is_empty());
        unsafe {
            assert_eq!(libc::fcntl(alias, libc::F_GETFD), -1);
            assert_eq!(libc::fcntl(other, libc::F_GETFD), -1);
            assert!(libc::fcntl(fd, libc::F_GETFD) >= 0);
            libc::close(fd);
            libc::close(unrelated);
        }
    }

    #[test]
    fn user_readd_keeps_original_clear_mode() {
        test_ensure_epoll();
        for initial in [0, EV_CLEAR] {
            for replacement in [0, EV_CLEAR] {
                let queue = kqueue_create();
                assert_eq!(queue.err, 0);
                let fd = queue.v0 as c_int;
                let add = Kev { ident: 1, filter: EVFILT_USER, flags: EV_ADD | initial, ..Kev::ZERO };
                let trigger = Kev { flags: EV_ADD | replacement, fflags: NOTE_TRIGGER, ..add };
                let mut ev = [Kev::ZERO];
                assert_eq!(kevent_call(fd, &[add, trigger], &mut ev, 0), Sys::ok(1));
                assert_eq!(ev[0].flags & EV_CLEAR, initial);
                assert_eq!(kevent_call(fd, &[], &mut ev, 0), Sys::ok(u64::from(initial == 0)));
                assert_eq!(fd_closed(fd), 0);
                unsafe { libc::close(fd) };
            }
        }
    }

    /// tests/abi/kqrearm.c of iDroid, with the answers XNU gave.
    #[test]
    fn a_descriptor_added_again_keeps_how_its_events_are_delivered() {
        test_ensure_epoll();
        let pair = || {
            let mut s = [-1 as c_int; 2];
            assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, s.as_mut_ptr()) }, 0);
            (kqueue_create().v0 as c_int, s)
        };
        let end = |kq: c_int, s: [c_int; 2]| unsafe {
            fd_closed(kq);
            libc::close(kq);
            for fd in s {
                fd_closed(fd);
                libc::close(fd);
            }
        };
        let say = |fd: c_int| assert_eq!(unsafe { libc::write(fd, b"abc".as_ptr().cast(), 3) }, 3);
        let mut ev = [Kev::ZERO];
        for filter in [EVFILT_READ, EVFILT_WRITE] {
            let (kq, s) = pair();
            say(s[1]);
            let change = |flags| Kev { ident: s[0] as u64, filter, flags, ..Kev::ZERO };
            for flags in [EV_ADD | EV_CLEAR, EV_ADD | EV_CLEAR, EV_ADD, EV_ENABLE, EV_DISABLE, EV_ENABLE] {
                assert_eq!(kevent_call(kq, &[change(flags)], &mut [], 0), Sys::ok(0));
                if flags != EV_DISABLE {
                    assert_eq!(kevent_call(kq, &[], &mut ev, 1000), Sys::ok(1), "{filter} {flags:#x}");
                }
            }
            assert_eq!(kevent_call(kq, &[], &mut ev, 20), Sys::ok(0), "nothing is left of {filter}");
            end(kq, s);
        }
        for (filter, first, then, repeats) in [
            (EVFILT_READ, EV_CLEAR, 0, 0),
            (EVFILT_WRITE, 0, EV_CLEAR, 1),
            (EVFILT_READ, EV_ONESHOT, EV_CLEAR, 0),
            (EVFILT_WRITE, EV_DISPATCH, 0, 0),
        ] {
            let (kq, s) = pair();
            let add = Kev { ident: s[0] as u64, filter, flags: EV_ADD | first, ..Kev::ZERO };
            assert_eq!(kevent_call(kq, &[add], &mut [], 0), Sys::ok(0));
            let again = Kev { flags: EV_ADD | then, udata: 7, ..add };
            assert_eq!(kevent_call(kq, &[again], &mut [], 0), Sys::ok(0));
            say(s[1]);
            assert_eq!(kevent_call(kq, &[], &mut ev, 1000), Sys::ok(1));
            assert_eq!((ev[0].flags & (EV_CLEAR | EV_ONESHOT | EV_DISPATCH), ev[0].udata), (first, 7));
            assert_eq!(kevent_call(kq, &[], &mut ev, 50), Sys::ok(repeats), "{filter} {first:#x}");
            end(kq, s);
        }
    }

    #[test]
    fn closing_one_queue_preserves_other_mach_watch() {
        if !isolated_kevent_test() {
            return;
        }
        shm::init();
        ipc::init(1);
        proc::init_first(1);
        test_ensure_epoll();
        let first = kqueue_create();
        let second = kqueue_create();
        assert_eq!((first.err, second.err), (0, 0));
        let (fd, other) = (first.v0 as c_int, second.v0 as c_int);
        let port = ipc::port_allocate(1);
        let mut buf = [0u32; 32];
        let watch = Kev {
            filter: EVFILT_MACHPORT,
            ident: port as u64,
            flags: EV_ADD | EV_DISPATCH,
            fflags: MACH_RCV_MSG,
            ext: [buf.as_mut_ptr() as u64, size_of_val(&buf) as u64, 0, 0],
            ..Kev::ZERO
        };
        assert_eq!(kevent_call(fd, &[watch], &mut [], 0), Sys::ok(0));
        assert_eq!(kevent_call(other, &[watch], &mut [], 0), Sys::ok(0));
        assert_eq!(fd_closed(fd), 0);
        unsafe { libc::close(fd) };
        let mut message = [0u8; 24];
        message[20..].copy_from_slice(&100u32.to_ne_bytes());
        assert_eq!(ipc::kernel_send(port, 20, &message, 0), 0);
        assert_eq!(kevent_call(other, &[], &mut [Kev::ZERO], 500), Sys::ok(1));
        assert_eq!(buf[5], 100);
        assert_eq!(fd_closed(other), 0);
        unsafe { libc::close(other) };
    }

    #[test]
    fn a_mach_watch_follows_its_port_and_not_the_name() {
        if !isolated_kevent_test() {
            return;
        }
        shm::init();
        ipc::init(1);
        proc::init_first(1);
        test_ensure_epoll();
        let fd = kqueue_create().v0 as c_int;
        let mut buf = [0u32; 32];
        let mut ev = [Kev::ZERO];
        let port = ipc::port_allocate(1);
        let watch = Kev {
            filter: EVFILT_MACHPORT,
            ident: port as u64,
            flags: EV_ADD | EV_DISPATCH,
            fflags: MACH_RCV_MSG,
            ext: [buf.as_mut_ptr() as u64, size_of_val(&buf) as u64, 0, 0],
            ..Kev::ZERO
        };
        let mut message = [0u8; 24];
        let mut send = |v: u32| {
            message[20..].copy_from_slice(&v.to_ne_bytes());
            assert_eq!(ipc::kernel_send(port, 20, &message, 0), 0);
        };
        assert_eq!(kevent_call(fd, &[watch], &mut ev, 0), Sys::ok(0));
        let find_it = || (0..st().knote_end).find(|&j| kn(j).used && kn(j).kev.ident == port as u64);
        {
            // As if the name had been given to this port after the watch was made for another.
            kev_hold!();
            let i = find_it().unwrap();
            assert_ne!(kn(i).port_key, 0);
            kn(i).port_key ^= 1 << 32;
        }
        send(7);
        let enable = Kev { flags: EV_ENABLE | EV_DISPATCH, ..watch };
        assert_eq!(kevent_call(fd, &[enable], &mut ev, 0), Sys::ok(0), "another port's message");
        assert!(ipc::peek(port, &mut 0, None));
        // An add names the port that is there now, with what it has queued.
        assert_eq!(kevent_call(fd, &[watch], &mut ev, 500), Sys::ok(1));
        assert_eq!(buf[5], 7);
        {
            kev_hold!();
            assert_eq!(kn(find_it().unwrap()).port_key, ipc::ready_hook_key(port));
        }
        // Without a receive right there is nothing to watch, and no knote is left.
        let gone = Kev { ident: 0x7777, ..watch };
        assert_eq!(kevent_call(fd, &[gone], &mut ev, 0), Sys::ok(1));
        assert_eq!((ev[0].flags & EV_ERROR, ev[0].data), (EV_ERROR, i64::from(d::ENOENT_)));
        {
            kev_hold!();
            assert!(!(0..st().knote_end).any(|j| kn(j).used && kn(j).kev.ident == 0x7777));
        }
        assert_eq!(fd_closed(fd), 0);
        unsafe { libc::close(fd) };
    }

    #[test]
    fn machport_late_delete_keeps_the_replacement_receiving() {
        if !isolated_kevent_test() {
            return;
        }
        shm::init();
        ipc::init(1);
        proc::init_first(1);
        test_ensure_epoll();
        let queue = kqueue_create();
        assert_eq!(queue.err, 0);
        let fd = queue.v0 as c_int;
        let port = ipc::port_allocate(1);
        let mut buf = [0u32; 32];
        let mut ev = [Kev::ZERO];
        let watch = Kev {
            filter: EVFILT_MACHPORT,
            ident: port as u64,
            flags: EV_ADD | EV_DISPATCH | EV_UDATA_SPECIFIC,
            fflags: MACH_RCV_MSG,
            ext: [buf.as_mut_ptr() as u64, size_of_val(&buf) as u64, 0, 0],
            udata: 11,
            ..Kev::ZERO
        };
        let next = Kev { udata: 22, ..watch };
        let remove = Kev { flags: EV_DELETE | EV_ENABLE | EV_DISPATCH | EV_UDATA_SPECIFIC, ..watch };
        assert_eq!(kevent_call(fd, &[watch, next, remove], &mut ev, 0), Sys::ok(0));
        let mut message = [0u8; 24];
        message[20..].copy_from_slice(&42u32.to_ne_bytes());
        assert_eq!(ipc::kernel_send(port, 20, &message, 0), 0);
        assert_eq!(kevent_call(fd, &[], &mut ev, 500), Sys::ok(1));
        assert_eq!((ev[0].udata, ev[0].fflags, buf[5]), (22, 0, 42));
        assert!(!ipc::peek(port, &mut 0, None));

        // The opposite order also matters. Removing the newest watcher must
        // leave the older dispatch knote armed. Simulate an in-flight callback
        // after reuse of the temporary registration's slot.
        let again = Kev { flags: EV_ENABLE | EV_UDATA_SPECIFIC, ..next };
        let temporary = Kev { udata: 33, ..watch };
        assert_eq!(kevent_call(fd, &[again, temporary], &mut ev, 0), Sys::ok(0));
        let stale = {
            kev_hold!();
            let queue = kn((0..st().knote_end).find(|&j| kn(j).used && kn(j).kev.udata == 33).unwrap());
            queue.watch_token
        };
        let replacement = Kev { udata: 44, ..watch };
        assert_eq!(kevent_call(fd, &[Kev { udata: 33, ..remove }, replacement], &mut ev, 0), Sys::ok(0));
        port_ready(stale);
        {
            kev_hold!();
            let k = kn(stale as u16 as c_int);
            assert_eq!(k.kev.udata, 44);
            assert_ne!(k.watch_token, stale);
            assert!(!k.active);
        }
        assert_eq!(kevent_call(fd, &[Kev { udata: 44, ..remove }], &mut ev, 0), Sys::ok(0));
        message[20..].copy_from_slice(&43u32.to_ne_bytes());
        assert_eq!(ipc::kernel_send(port, 20, &message, 0), 0);
        assert_eq!(kevent_call(fd, &[], &mut ev, 500), Sys::ok(1));
        assert_eq!((ev[0].udata, ev[0].fflags, buf[5]), (22, 0, 43));
        assert!(!ipc::peek(port, &mut 0, None));
    }

    #[test]
    fn fileport_stream_follows_socket_readiness_even_after_fd_reuse() {
        let fd = 1100000;
        let alias = fd + 1;
        let key = (1u64 << 32) | fd as u64;
        let next = (2u64 << 32) | fd as u64;
        socket_waiting(fd);
        assert!(socket_to_fileport(fd, key));
        socket_gone(fd);
        socket_waiting(fd);
        assert!(socket_to_fileport(fd, next));
        socket_from_fileport(key, alias);
        socket_ready(alias);
        {
            kev_hold!();
            assert_eq!(waiting_key(key), 0);
            assert_ne!(waiting_key(next), 0);
            assert_eq!(waiting_key(next), waiting_socket(fd));
        }
        socket_fileport_gone(next);
        socket_gone(fd);
        socket_gone(alias);
    }

    #[test]
    fn consumed_wifi_event_is_rearmed_without_a_second_callback() {
        test_ensure_epoll();
        let kq_sys = kqueue_create();
        assert_eq!(kq_sys.err, 0);
        let kq = kq_sys.v0 as c_int;
        let mut pair = [-1; 2];
        // SAFETY: a private event socket and its peer, both closed below.
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET, 0, pair.as_mut_ptr()) }, 0);
        let [fd, peer] = pair;
        crate::wifi::mark_test_event_socket(fd);
        let mut ev = [Kev::ZERO];
        let read = Kev { ident: fd as u64, filter: EVFILT_READ, flags: EV_ADD | EV_DISPATCH, ..Kev::ZERO };
        assert_eq!(kevent_call(kq, &[read], &mut ev, 0).v0, 0);
        // The first dispatch drained the packet after epoll fired, before the next
        // call to produce. A pending read notification now has no backing message.
        let replayed = {
            kev_hold!();
            let i = find(kq_from_fd(kq), fd as u64, EVFILT_READ, 0, false);
            assert!(i >= 0);
            kn(i).active = true;
            kn(i).in_epoll = false;
            produce(i, &mut ev[0], None, 0, false)
        };
        // SAFETY: peer is owned by this test and the event is a complete header.
        assert_eq!(unsafe { libc::write(peer, [0u8; 24].as_ptr().cast(), 24) }, 24);
        let next = kevent_call(kq, &[], &mut ev, 250);
        crate::wifi::fd_closed(fd);
        fd_closed(kq);
        fd_closed(fd);
        fd_closed(peer);
        // SAFETY: close the three test descriptors.
        unsafe {
            libc::close(kq);
            libc::close(fd);
            libc::close(peer);
        }
        assert!(!replayed);
        assert_eq!((next.err, next.v0, ev[0].data), (0, 1, 24));
    }

    #[test]
    fn ev_clear_does_not_replay_and_survives_edge_fd_close() {
        test_ensure_epoll();
        let kq_sys = kqueue_create();
        assert_eq!(kq_sys.err, 0);
        let kq = kq_sys.v0 as c_int;
        let mut s = [-1 as c_int; 2];
        assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, s.as_mut_ptr()) }, 0);

        let mut ev = [Kev::ZERO; 2];
        let wch = Kev { ident: s[0] as u64, filter: EVFILT_WRITE, flags: EV_ADD | EV_CLEAR, ..Kev::ZERO };
        let r = kevent_call(kq, &[wch], &mut ev[..1], 1000);
        assert_eq!((r.err, r.v0), (0, 1));
        assert_eq!((ev[0].flags & EV_ERROR, ev[0].ident, ev[0].filter), (0, s[0] as u64, EVFILT_WRITE));

        // Arming EVFILT_READ must not replay the persistent EV_CLEAR write event.
        let rch = Kev { ident: s[0] as u64, filter: EVFILT_READ, flags: EV_ADD | EV_CLEAR, ..Kev::ZERO };
        let r = kevent_call(kq, &[rch], &mut ev[..1], 50);
        assert_eq!((r.err, r.v0), (0, 0));

        // Write triggers read once; a second poll does not replay before draining.
        assert_eq!(unsafe { libc::write(s[1], b"x".as_ptr().cast(), 1) }, 1);
        let r = kevent_call(kq, &[], &mut ev[..1], 1000);
        assert_eq!((r.err, r.v0), (0, 1));
        assert_eq!((ev[0].flags & EV_ERROR, ev[0].ident, ev[0].filter), (0, s[0] as u64, EVFILT_READ));
        let r = kevent_call(kq, &[], &mut ev[..1], 50);
        assert_eq!((r.err, r.v0), (0, 0));
        let mut byte = 0u8;
        assert_eq!(unsafe { libc::read(s[0], &mut byte as *mut u8 as *mut c_void, 1) }, 1);

        // Locate the read knote's private duplicate and simulate guest dup2 over it.
        let read_edge_fd = {
            kev_hold!();
            let q = kq_from_fd(kq);
            let idx = find(q, s[0] as u64, EVFILT_READ, 0, false);
            assert!(idx >= 0);
            kn(idx).edge_fd
        };
        assert!(read_edge_fd >= kEdgeFdMin);
        assert_eq!(fd_closed(read_edge_fd), 0);
        assert_eq!(unsafe { libc::dup2(s[1], read_edge_fd) }, read_edge_fd);

        // Read watch must still fire after its private duplicate was relocated.
        assert_eq!(unsafe { libc::write(s[1], b"y".as_ptr().cast(), 1) }, 1);
        let r = kevent_call(kq, &[], &mut ev[..1], 1000);
        assert_eq!((r.err, r.v0), (0, 1));
        assert_eq!((ev[0].flags & EV_ERROR, ev[0].ident, ev[0].filter), (0, s[0] as u64, EVFILT_READ));

        // Closing the kqueue drops its edge watches without closing the guest's fd at read_edge_fd.
        assert_eq!(fd_closed(kq), 0);
        unsafe {
            libc::close(kq);
            assert!(libc::fcntl(read_edge_fd, libc::F_GETFD) >= 0);
            libc::close(read_edge_fd);
            fd_closed(s[0]);
            fd_closed(s[1]);
            libc::close(s[0]);
            libc::close(s[1]);
        }
    }

    #[test]
    fn unconnected_stream_socket_filters_stay_quiet_until_ready_through_dup() {
        test_ensure_epoll();
        for edge in [false, true] {
            let kq = kqueue_create().v0 as c_int;
            let ls = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM | libc::SOCK_NONBLOCK, 0) };
            assert!(ls >= 0);
            socket_waiting(ls);
            let ls2 = unsafe { libc::dup(ls) };
            assert!(ls2 >= 0);
            socket_duplicated(ls, ls2);

            let mut addr: libc::sockaddr_in = unsafe { core::mem::zeroed() };
            addr.sin_family = libc::AF_INET as libc::sa_family_t;
            addr.sin_addr.s_addr = 0x7f000001u32.to_be();
            let mut sz = core::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            assert_eq!(unsafe { libc::bind(ls, (&addr as *const libc::sockaddr_in).cast(), sz) }, 0);
            assert_eq!(unsafe { libc::getsockname(ls, (&mut addr as *mut libc::sockaddr_in).cast(), &mut sz) }, 0);

            let mut ev = [Kev::ZERO; 2];
            let lch = Kev { ident: ls as u64, filter: EVFILT_READ, flags: EV_ADD | EV_ONESHOT, ..Kev::ZERO };
            let r = kevent_call(kq, &[lch], &mut ev[..1], 50);
            assert_eq!((r.err, r.v0), (0, 0), "unconnected listener must stay quiet");

            let c = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
            assert!(c >= 0);
            socket_waiting(c);
            let c2 = unsafe { libc::dup(c) };
            assert!(c2 >= 0);
            socket_duplicated(c, c2);

            let c_changes = [
                Kev {
                    ident: c as u64,
                    filter: EVFILT_READ,
                    flags: EV_ADD | if edge { EV_CLEAR } else { 0 },
                    ..Kev::ZERO
                },
                Kev {
                    ident: c as u64,
                    filter: EVFILT_WRITE,
                    flags: EV_ADD | if edge { EV_CLEAR } else { EV_ONESHOT },
                    ..Kev::ZERO
                },
            ];
            let r = kevent_call(kq, &c_changes, &mut ev, 50);
            assert_eq!((r.err, r.v0), (0, 0), "unconnected client must stay quiet");

            assert_eq!(unsafe { libc::listen(ls2, 4) }, 0);
            socket_ready(ls2);
            assert_eq!(unsafe { libc::connect(c2, (&addr as *const libc::sockaddr_in).cast(), sz) }, 0);
            socket_connecting(c2);

            let mut seen = 0u32;
            for _ in 0..2 {
                let r = kevent_call(kq, &[], &mut ev[..1], 1000);
                assert_eq!((r.err, r.v0), (0, 1));
                assert_eq!(ev[0].flags & (EV_ERROR | EV_EOF), 0);
                if ev[0].ident == ls as u64 && ev[0].filter == EVFILT_READ {
                    seen |= 1;
                } else if ev[0].ident == c as u64 && ev[0].filter == EVFILT_WRITE {
                    seen |= 2;
                }
            }
            assert_eq!(seen, 3);
            if edge {
                let r = kevent_call(kq, &[], &mut ev[..1], 50);
                assert_eq!((r.err, r.v0), (0, 0), "EV_CLEAR write must not replay");
            }

            let acc = unsafe { libc::accept(ls, ptr::null_mut(), ptr::null_mut()) };
            assert!(acc >= 0);
            assert_eq!(unsafe { libc::write(acc, b"z".as_ptr().cast(), 1) }, 1);
            let r = kevent_call(kq, &[], &mut ev[..1], 1000);
            assert_eq!((r.err, r.v0), (0, 1));
            assert_eq!(
                (ev[0].ident, ev[0].filter, ev[0].flags & (EV_ERROR | EV_EOF), ev[0].data),
                (c as u64, EVFILT_READ, 0, 1)
            );

            for fd in [acc, c2, c, ls2, ls, kq] {
                let _ = fd_closed(fd);
                unsafe { libc::close(fd) };
            }
        }
    }

    fn sock_pair() -> (c_int, std::net::TcpStream, std::net::TcpStream) {
        test_ensure_epoll();
        let kq = kqueue_create();
        assert_eq!(kq.err, 0);
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, _) = listener.accept().unwrap();
        (kq.v0 as c_int, client, server)
    }

    fn sock_watch(fd: c_int, mask: u32) -> Kev {
        Kev { ident: fd as u64, filter: EVFILT_SOCK, flags: EV_ADD | EV_CLEAR, fflags: mask, ..Kev::ZERO }
    }

    fn sock_event(kq: c_int, changes: &[Kev], want: Option<(u32, i64)>) {
        let mut ev = [Kev::ZERO];
        let r = kevent_call(kq, changes, &mut ev, if want.is_some() { 1000 } else { 30 });
        assert_eq!(r.err, 0);
        let got = (r.v0 == 1).then_some((ev[0].fflags, ev[0].data));
        assert_eq!(got, want);
    }

    #[test]
    fn sock_fin_preserves_unread_bytes_and_the_reverse_direction() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let (kq, mut client, mut server) = sock_pair();
        let fd = client.as_raw_fd();
        socket_connecting(fd);
        let watch = sock_watch(fd, 0x1006);
        sock_event(kq, &[watch], None);
        server.write_all(b"abcd").unwrap();
        server.shutdown(std::net::Shutdown::Write).unwrap();
        sock_event(kq, &[], Some((2, 1)));
        sock_event(kq, &[Kev { flags: EV_ENABLE, ..watch }], None);
        let mut bytes = [0; 4];
        client.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"abcd");
        client.write_all(b"efgh").unwrap();
        server.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"efgh");
        client.shutdown(std::net::Shutdown::Write).unwrap();
        sock_event(kq, &[], Some((0x1006, 2)));
        sock_event(kq, &[], None);
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn sock_accepted_and_changed_masks_distinguish_fin_from_disconnect() {
        use std::os::fd::AsRawFd;
        let (kq, client, server) = sock_pair();
        let fd = server.as_raw_fd();
        sock_event(kq, &[sock_watch(fd, 0x1800)], Some((0x800, 1)));
        client.shutdown(std::net::Shutdown::Write).unwrap();
        sock_event(kq, &[], None);
        sock_event(kq, &[sock_watch(fd, 0x1802)], Some((0x802, 1)));
        sock_event(kq, &[sock_watch(fd, 0x1802)], None);
        sock_event(kq, &[sock_watch(fd, 0x1000)], None);
        sock_event(kq, &[sock_watch(fd, 0x1002)], Some((2, 1)));
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn sock_connect_on_duplicate_arms_every_alias_and_forgets_replaced_descriptors() {
        use std::os::fd::AsRawFd;
        let (kq, client, server) = sock_pair();
        let fd = client.as_raw_fd();
        let alias = client.try_clone().unwrap();
        let other = alias.as_raw_fd();
        socket_waiting(fd);
        socket_duplicated(fd, other);
        sock_event(kq, &[sock_watch(fd, 0x800)], None);
        socket_connecting(other);
        sock_event(kq, &[], Some((0x800, 1)));
        let late = client.try_clone().unwrap();
        socket_duplicated(fd, late.as_raw_fd());
        if (late.as_raw_fd() as usize) < kSockBits {
            kev_hold!();
            assert!(connect_started(late.as_raw_fd()));
        }
        assert_eq!(fd_closed(other), 0);
        assert_eq!(fd_closed(fd), 0);
        sock_event(kq, &[sock_watch(late.as_raw_fd(), 0x1802)], Some((0x800, 1)));
        server.shutdown(std::net::Shutdown::Write).unwrap();
        sock_event(kq, &[], Some((0x802, 1)));
        socket_gone(late.as_raw_fd());
        {
            kev_hold!();
            assert!(!connect_started(late.as_raw_fd()));
        }
        assert_eq!(fd_closed(late.as_raw_fd()), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn high_socket_alias_tracks_connect_and_non_tcp_peer() {
        use std::os::fd::AsRawFd;
        test_ensure_epoll();
        let (socket, peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let fd = socket.as_raw_fd();
        // The constrained host lane has a hard limit of 1024. Exercise the
        // bitmap on that lane too, without owning an out-of-range descriptor.
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
        if limit.rlim_cur <= 1050 {
            kev_hold!();
            set_sock_connecting(1050, true);
            assert!(connect_started(1050));
            set_sock_connecting(1050, false);
            return;
        }
        let alias = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 1050) };
        assert!(alias >= 1050);
        let q = kqueue_create();
        assert_eq!(q.err, 0);
        let kq = q.v0 as c_int;
        socket_duplicated(fd, alias);
        sock_event(kq, &[sock_watch(alias, 0x1800)], Some((NOTE_CONNECTED, 1)));
        socket_connecting(fd);
        socket_duplicated(fd, alias);
        {
            kev_hold!();
            assert!(connect_started(alias));
        }
        drop(peer);
        sock_event(kq, &[], Some((NOTE_DISCONNECTED, 2)));
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(alias), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe {
            libc::close(alias);
            libc::close(kq);
        }
    }

    fn wait_active(fd: c_int, filter: i16) {
        for _ in 0..200 {
            {
                kev_hold!();
                let s = st();
                if s.knotes[..s.knote_end as usize]
                    .iter()
                    .any(|k| k.used && k.kev.ident == fd as u64 && k.kev.filter == filter && k.active)
                {
                    return;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("knote for fd {fd} never became active");
    }

    #[test]
    fn drained_socket_is_not_reported_readable() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let (kq, mut client, mut server) = sock_pair();
        let fd = server.as_raw_fd();
        let read = Kev { ident: fd as u64, filter: EVFILT_READ, flags: EV_ADD, ..Kev::ZERO };
        let mut ev = [Kev::ZERO];
        assert_eq!(kevent_call(kq, &[read], &mut ev, 0), Sys::ok(0));
        client.write_all(&[1]).unwrap();
        wait_active(fd, EVFILT_READ);
        // Another thread drains the socket after epoll activated the knote.
        let mut b = [0u8; 1];
        assert_eq!(server.read(&mut b).unwrap(), 1);
        // XNU looks at the socket at delivery time: nothing to report.
        assert_eq!(kevent_call(kq, &[], &mut ev, 0), Sys::ok(0));
        // The knote stays armed: the next byte is reported.
        client.write_all(&[2]).unwrap();
        assert_eq!(kevent_call(kq, &[], &mut ev, 1000), Sys::ok(1));
        assert_eq!((ev[0].ident, ev[0].filter, ev[0].data), (fd as u64, EVFILT_READ, 1));
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn a_full_batch_of_drained_sockets_does_not_hide_a_ready_one() {
        use std::io::{Read, Write};
        use std::os::fd::AsRawFd;
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) }, 0);
        if limit.rlim_cur < 1024 {
            return;
        }
        test_ensure_epoll();
        let q = kqueue_create();
        assert_eq!(q.err, 0);
        let kq = q.v0 as c_int;
        let mut pairs = Vec::new();
        for _ in 0..140 {
            pairs.push(std::os::unix::net::UnixStream::pair().unwrap());
        }
        let adds: Vec<Kev> = pairs
            .iter()
            .map(|(a, _)| Kev { ident: a.as_raw_fd() as u64, filter: EVFILT_READ, flags: EV_ADD, ..Kev::ZERO })
            .collect();
        let mut ev = [Kev::ZERO; 4];
        assert_eq!(kevent_call(kq, &adds, &mut ev, 0), Sys::ok(0));
        // 139 become readable and are drained again; the last one stays readable.
        for (a, b) in &mut pairs {
            b.write_all(&[1]).unwrap();
            wait_active(a.as_raw_fd(), EVFILT_READ);
        }
        let last = pairs.len() - 1;
        for (a, _) in &mut pairs[..last] {
            let mut x = [0u8; 1];
            assert_eq!(a.read(&mut x).unwrap(), 1);
        }
        assert_eq!(kevent_call(kq, &[], &mut ev, 0), Sys::ok(1));
        assert_eq!(ev[0].ident, pairs[last].0.as_raw_fd() as u64);
        for (a, _) in &pairs {
            assert_eq!(fd_closed(a.as_raw_fd()), 0);
        }
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn write_filter_reports_space_and_socket_dispatch_survives_peer_reset() {
        use std::os::fd::AsRawFd;
        let (kq, client, server) = sock_pair();
        let fd = server.as_raw_fd();
        let write = Kev { ident: fd as u64, filter: EVFILT_WRITE, flags: EV_ADD | EV_ONESHOT, ..Kev::ZERO };
        let mut ev = [Kev::ZERO];
        assert_eq!(kevent_call(kq, &[write], &mut ev, 1000), Sys::ok(1));
        assert!(ev[0].data > 0);
        let watch = Kev { flags: EV_ADD | EV_CLEAR | EV_DISPATCH, ..sock_watch(fd, 0x1806) };
        sock_event(kq, &[watch], Some((NOTE_CONNECTED, 1)));
        let reset = libc::linger { l_onoff: 1, l_linger: 0 };
        assert_eq!(
            unsafe {
                libc::setsockopt(
                    client.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_LINGER,
                    (&raw const reset).cast(),
                    size_of_val(&reset) as libc::socklen_t,
                )
            },
            0
        );
        drop(client);
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        assert_eq!(unsafe { libc::poll(&mut pfd, 1, 1000) }, 1);
        sock_event(kq, &[Kev { flags: EV_ENABLE, ..watch }], Some((0x1006, 2)));
        assert_eq!(server.take_error().unwrap().unwrap().raw_os_error(), Some(libc::ECONNRESET));
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }

    #[test]
    fn sock_reset_keeps_pending_error_for_guest() {
        use std::os::fd::AsRawFd;
        let (kq, client, server) = sock_pair();
        let fd = client.as_raw_fd();
        socket_connecting(fd);
        sock_event(kq, &[sock_watch(fd, 0x1006)], None);
        let reset = libc::linger { l_onoff: 1, l_linger: 0 };
        // SAFETY: the linger value is fully initialized and the socket is open.
        let result = unsafe {
            libc::setsockopt(
                server.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&raw const reset).cast(),
                size_of_val(&reset) as libc::socklen_t,
            )
        };
        assert_eq!(result, 0);
        drop(server);
        sock_event(kq, &[], Some((0x1006, 2)));
        assert_eq!(client.take_error().unwrap().unwrap().raw_os_error(), Some(libc::ECONNRESET));
        sock_event(kq, &[], None);
        assert_eq!(fd_closed(fd), 0);
        assert_eq!(fd_closed(kq), 0);
        unsafe { libc::close(kq) };
    }
}
