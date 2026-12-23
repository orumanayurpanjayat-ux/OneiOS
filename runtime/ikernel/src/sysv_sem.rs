// SPDX-License-Identifier: GPL-3.0-or-later

//! System V semaphore sets (semget, semctl, semop), iDroid #3635. They live in the shared arena: the phone's kernel
//! may have no System V IPC, and its namespace is not the guest's. Numbers and layouts are Darwin's
//! (bsd/sys/{ipc,sem}.h, 64-bit UNIX03).

use core::ffi::{c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::{addr_of, addr_of_mut, null_mut};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};

use crate::bsd_sysctl::{copy_in, copy_out};
use crate::darwin as d;
use crate::proc;
use crate::shm;
use crate::signals::{thread_ending, wait_interruptibly, Waited};
use crate::trap::Sys;

const kSets: usize = 128;
const kSems: usize = 64;
const kOps: usize = 32;
const kMax: i32 = 32767;
const kRecords: usize = 1024;

const kCreate: i32 = 0o1000;
const kExclusive: i32 = 0o2000;
const kNowait: i16 = 0o4000;
const kUndo: i16 = 0o10000;

const kTooBig: c_int = 7; // E2BIG
const kBadIndex: c_int = 27; // EFBIG
const kRemoved: c_int = 90; // EIDRM

// semctl's commands.
const kRemove: i32 = 0;
const kSet: i32 = 1;
const kStat: i32 = 2;
const kGetNcnt: i32 = 3;
const kGetPid: i32 = 4;
const kGetVal: i32 = 5;
const kGetAll: i32 = 6;
const kGetZcnt: i32 = 7;
const kSetVal: i32 = 8;
const kSetAll: i32 = 9;

/// struct sembuf.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Op {
    index: u16,
    delta: i16,
    flags: i16,
}

/// struct semid_ds.
#[repr(C, packed(4))]
#[derive(Clone, Copy, Default)]
struct Info {
    uid: u32,
    gid: u32,
    creator: u32,
    group: u32,
    mode: u16,
    seq: u16,
    key: i32,
    reserved: i32,
    count: u16,
    operation: i64,
    pad: i32,
    change: i64,
    unused: [i32; 5],
}
const _: () = assert!(size_of::<Op>() == 6 && size_of::<Info>() == 72 && offset_of!(Info, operation) == 32);

type Values = [u16; kSems];

#[repr(C)]
struct SemSet {
    info: Info, // count 0: free
    values: Values,
    last: [i32; kSems],
    /// Sleepers wait on this word. A slot is never given back to the arena, so it outlives its set.
    changed: AtomicU32,
}

/// What a process's end adds to a semaphore (SEM_UNDO). pid 0: free.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Adjustment {
    pid: i32,
    id: i32,
    index: i32,
    delta: i32,
}

/// A thread asleep in semop, with its process: one that died must not stay in GETNCNT. pid 0: free.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Waiter {
    pid: i32,
    id: i32,
    index: i32,
    zero: i32,
}

#[repr(C)]
struct Table {
    lock: shm::Lock,
    sets: [SemSet; kSets],
    undo: [Adjustment; kRecords],
    waiters: [Waiter; kRecords],
}

static TABLE: AtomicPtr<Table> = AtomicPtr::new(null_mut());

/// The table's contents, while its lock is held.
struct Held {
    _hold: shm::Hold<'static>,
    t: *mut Table,
}

fn hold() -> Option<Held> {
    let t = TABLE.load(Ordering::Acquire);
    if t.is_null() {
        return None;
    }
    // SAFETY: the table lives in the arena for good.
    Some(Held { _hold: shm::Hold::new(unsafe { &(*t).lock }), t })
}

impl Held {
    fn sets(&mut self) -> &mut [SemSet; kSets] {
        // SAFETY: the lock is held, and `changed`, which sleepers read without it, is atomic.
        unsafe { &mut *addr_of_mut!((*self.t).sets) }
    }
    fn undo(&mut self) -> &mut [Adjustment; kRecords] {
        // SAFETY: the lock is held.
        unsafe { &mut *addr_of_mut!((*self.t).undo) }
    }
    fn waiters(&mut self) -> &mut [Waiter; kRecords] {
        // SAFETY: the lock is held.
        unsafe { &mut *addr_of_mut!((*self.t).waiters) }
    }

    fn lookup(&mut self, id: i32) -> Option<&mut SemSet> {
        let slot = (id & 0xffff) as usize;
        let s = self.sets().get_mut(slot)?;
        (s.info.count != 0 && id == identifier(slot, &s.info)).then_some(s)
    }

    /// The word of a set's slot, with the arena's lifetime.
    fn word(&self, id: i32) -> &'static AtomicU32 {
        // SAFETY: only called for an id that lookup found; the arena is never unmapped.
        unsafe { &*addr_of!((*self.t).sets[(id & 0xffff) as usize].changed) }
    }

    fn clear_undo(&mut self, id: i32, index: Option<i32>) {
        self.undo()
            .iter_mut()
            .filter(|u| u.pid != 0 && u.id == id && index.is_none_or(|i| i == u.index))
            .for_each(|u| *u = Adjustment::default());
    }

    /// Adds a call's adjustments to the process's. It finds room for all of them before it changes one.
    fn adjust(&mut self, pid: i32, id: i32, deltas: &[i32; kSems]) -> c_int {
        let mut next = *deltas;
        let mut free = 0;
        for u in self.undo().iter() {
            if u.pid == 0 {
                free += 1;
            } else if u.pid == pid && u.id == id {
                next[u.index as usize] += u.delta;
                free += 1;
            }
        }
        if next.iter().any(|v| !(-kMax..=kMax).contains(v)) {
            return d::ERANGE_;
        }
        if free < next.iter().filter(|v| **v != 0).count() {
            return d::ENOSPC_;
        }
        let undo = self.undo();
        undo.iter_mut().filter(|u| u.pid == pid && u.id == id).for_each(|u| *u = Adjustment::default());
        let mut slots = undo.iter_mut().filter(|u| u.pid == 0);
        for (index, delta) in next.iter().enumerate().filter(|(_, v)| **v != 0) {
            if let Some(slot) = slots.next() {
                *slot = Adjustment { pid, id, index: index as i32, delta: *delta };
            }
        }
        0
    }
}

fn identifier(slot: usize, info: &Info) -> i32 {
    (i32::from(info.seq) << 16) | slot as i32
}

fn now() -> i64 {
    // SAFETY: time(NULL) has no preconditions.
    i64::from(unsafe { libc::time(null_mut()) })
}

#[derive(Clone, Copy)]
struct Who {
    uid: u32,
    gid: u32,
    pid: i32,
}

fn who() -> Who {
    // SAFETY: the calling thread's credential.
    let c = unsafe { &*proc::cred() };
    Who { uid: c.euid, gid: c.egid, pid: proc::self_pid() }
}

fn permitted(i: &Info, who: Who, mask: u16) -> bool {
    let shift = if who.uid == 0 {
        return true;
    } else if who.uid == i.uid || who.uid == i.creator {
        6
    } else if who.gid == i.gid || who.gid == i.group {
        3
    } else {
        0
    };
    (i.mode >> shift) & mask == mask
}

/// In the first process, with the arena mapped.
pub fn init() {
    TABLE.store(shm::make::<Table>(1), Ordering::Release);
}

/// The process is gone, or ends: its sleepers leave the counts and its SEM_UNDO is done. Its parent must not see the
/// exit before, so the caller holds the process table's lock or has not reported the exit yet.
pub fn release(pid: i32) {
    if pid <= 0 {
        return;
    }
    let Some(mut t) = hold() else { return };
    t.waiters().iter_mut().filter(|w| w.pid == pid).for_each(|w| *w = Waiter::default());
    for at in 0..kRecords {
        let u = t.undo()[at];
        if u.pid != pid {
            continue;
        }
        t.undo()[at] = Adjustment::default();
        if let Some(s) = t.lookup(u.id) {
            let v = &mut s.values[u.index as usize];
            *v = (i32::from(*v) + u.delta).clamp(0, kMax) as u16;
            shm::wake_all(&s.changed);
        }
    }
}

pub fn get(key: i32, count: i32, flags: i32) -> Sys {
    let me = who();
    let Some(mut t) = hold() else { return Sys::fail(d::ENOSYS_) };
    if proc::ending() {
        return Sys::fail(d::EINTR_);
    }
    let mut empty = None;
    for (slot, s) in t.sets().iter().enumerate() {
        if s.info.count == 0 {
            empty = empty.or(Some(slot));
            continue;
        }
        if key == 0 || { s.info.key } != key {
            continue;
        }
        return if !permitted(&s.info, me, (flags >> 6) as u16 & 6) {
            Sys::fail(d::EACCES_)
        } else if count < 0 || count > i32::from(s.info.count) {
            Sys::fail(d::EINVAL_)
        } else if flags & kCreate != 0 && flags & kExclusive != 0 {
            Sys::fail(d::EEXIST_)
        } else {
            Sys::ok(identifier(slot, &s.info) as u64)
        };
    }
    if key != 0 && flags & kCreate == 0 {
        return Sys::fail(d::ENOENT_);
    }
    if count < 1 || count as usize > kSems {
        return Sys::fail(d::EINVAL_);
    }
    let Some(slot) = empty else { return Sys::fail(d::ENOSPC_) };
    let s = &mut t.sets()[slot];
    s.info = Info {
        uid: me.uid,
        gid: me.gid,
        creator: me.uid,
        group: me.gid,
        mode: flags as u16 & 0o777,
        seq: (s.info.seq + 1) & 0x7fff,
        key,
        count: count as u16,
        change: now(),
        ..Info::default()
    };
    s.values = [0; kSems];
    s.last = [0; kSems];
    Sys::ok(identifier(slot, &s.info) as u64)
}

pub fn control(id: i32, index: i32, command: i32, arg: u64) -> Sys {
    let me = who();
    let Some(mut t) = hold() else { return Sys::fail(d::ENOSYS_) };
    if proc::ending() {
        return Sys::fail(d::EINTR_);
    }
    let Some(s) = t.lookup(id) else { return Sys::fail(d::EINVAL_) };
    if matches!(command, kRemove | kSet) {
        if me.uid != 0 && me.uid != s.info.uid && me.uid != s.info.creator {
            return Sys::fail(d::EPERM_);
        }
    } else if !permitted(&s.info, me, if matches!(command, kSetVal | kSetAll) { 2 } else { 4 }) {
        return Sys::fail(d::EACCES_);
    }
    let count = usize::from(s.info.count);
    if matches!(command, kGetNcnt | kGetPid | kGetVal | kGetZcnt | kSetVal) && !(0..count as i32).contains(&index) {
        return Sys::fail(d::EINVAL_);
    }
    let at = index as usize;
    match command {
        kRemove => {
            s.info.count = 0;
            t.clear_undo(id, None);
        }
        kSet => {
            let mut next = Info::default();
            if !copy_in((&raw mut next).cast(), arg, size_of::<Info>()) {
                return Sys::fail(d::EFAULT_);
            }
            s.info.uid = next.uid;
            s.info.gid = next.gid;
            s.info.mode = next.mode & 0o777;
        }
        kStat => {
            return if copy_out(arg, (&raw const s.info).cast(), size_of::<Info>()) {
                Sys::ok(0)
            } else {
                Sys::fail(d::EFAULT_)
            };
        }
        kGetNcnt | kGetZcnt => {
            let zero = i32::from(command == kGetZcnt);
            let n = t.waiters().iter().filter(|w| w.pid != 0 && w.id == id && w.index == index && w.zero == zero);
            return Sys::ok(n.count() as u64);
        }
        kGetPid => return Sys::ok(s.last[at] as u64),
        kGetVal => return Sys::ok(u64::from(s.values[at])),
        kGetAll => {
            return if copy_out(arg, s.values.as_ptr().cast::<c_void>(), count * size_of::<u16>()) {
                Sys::ok(0)
            } else {
                Sys::fail(d::EFAULT_)
            };
        }
        kSetVal => {
            if arg as u32 > kMax as u32 {
                return Sys::fail(d::ERANGE_);
            }
            s.values[at] = arg as u16;
            s.last[at] = me.pid;
            t.clear_undo(id, Some(index));
        }
        kSetAll => {
            let mut v: Values = [0; kSems];
            if !copy_in(v.as_mut_ptr().cast(), arg, count * size_of::<u16>()) {
                return Sys::fail(d::EFAULT_);
            }
            if v.iter().any(|v| i32::from(*v) > kMax) {
                return Sys::fail(d::ERANGE_);
            }
            s.values = v;
            s.last[..count].fill(me.pid);
            t.clear_undo(id, None);
        }
        _ => return Sys::fail(d::EINVAL_),
    }
    // (by slot: IPC_RMID has already freed it)
    let s = &mut t.sets()[(id & 0xffff) as usize];
    s.info.change = now();
    shm::wake_all(&s.changed);
    Sys::ok(0)
}

pub fn operate(id: i32, addr: u64, count: u64) -> Sys {
    if count > kOps as u64 {
        return Sys::fail(kTooBig);
    }
    let mut ops = [Op::default(); kOps];
    let ops = &mut ops[..count as usize];
    if !ops.is_empty() && !copy_in(ops.as_mut_ptr().cast(), addr, size_of::<Op>() * ops.len()) {
        return Sys::fail(d::EFAULT_);
    }
    run(id, ops)
}

enum Tried {
    Done(Values, Option<[i32; kSems]>),
    Wait { index: u16, zero: bool },
    Fail(c_int),
}

/// A whole batch on a copy of the values: nothing has changed when one of its operations cannot go on.
fn attempt(s: &SemSet, ops: &[Op]) -> Tried {
    let mut values = s.values;
    let mut undo = [0; kSems];
    let mut has_undo = false;
    for op in ops {
        if op.index >= s.info.count {
            return Tried::Fail(kBadIndex);
        }
        let v = &mut values[usize::from(op.index)];
        let next = i32::from(*v) + i32::from(op.delta);
        if next > kMax {
            return Tried::Fail(d::ERANGE_);
        }
        if next < 0 || op.delta == 0 && next != 0 {
            return if op.flags & kNowait != 0 {
                Tried::Fail(d::EAGAIN_)
            } else {
                Tried::Wait { index: op.index, zero: op.delta == 0 }
            };
        }
        *v = next as u16;
        if op.delta != 0 && op.flags & kUndo != 0 {
            has_undo = true;
            undo[usize::from(op.index)] -= i32::from(op.delta);
        }
    }
    Tried::Done(values, has_undo.then_some(undo))
}

fn run(id: i32, ops: &[Op]) -> Sys {
    let me = who();
    let mut waiter: Option<usize> = None;
    let mut interrupted = false;
    loop {
        let (word, seq);
        {
            let Some(mut t) = hold() else { return Sys::fail(d::ENOSYS_) };
            // The process's exit may already have undone this thread's work and freed its waiter's record.
            if proc::ending() {
                return Sys::fail(d::EINTR_);
            }
            let waited = waiter.take().map(|w| t.waiters()[w] = Waiter::default()).is_some();
            let Some(s) = t.lookup(id) else { return Sys::fail(if waited { kRemoved } else { d::EINVAL_ }) };
            if !permitted(&s.info, me, 2) {
                return Sys::fail(d::EACCES_);
            }
            if interrupted || thread_ending() {
                return Sys::fail(d::EINTR_);
            }
            match attempt(s, ops) {
                Tried::Fail(e) => return Sys::fail(e),
                Tried::Done(values, undo) => {
                    if let Some(undo) = undo {
                        let e = t.adjust(me.pid, id, &undo);
                        if e != 0 {
                            return Sys::fail(e);
                        }
                    }
                    let s = &mut t.sets()[(id & 0xffff) as usize];
                    ops.iter().for_each(|op| s.last[usize::from(op.index)] = me.pid);
                    s.info.operation = now();
                    if values != s.values {
                        s.values = values;
                        shm::wake_all(&s.changed);
                    }
                    return Sys::ok(0);
                }
                Tried::Wait { index, zero } => {
                    let Some(w) = t.waiters().iter().position(|w| w.pid == 0) else {
                        return Sys::fail(d::ENOSPC_);
                    };
                    t.waiters()[w] = Waiter { pid: me.pid, id, index: i32::from(index), zero: i32::from(zero) };
                    waiter = Some(w);
                    word = t.word(id);
                    seq = word.load(Ordering::SeqCst);
                }
            }
        }
        interrupted = wait_interruptibly(word, seq, -1) == Waited::Interrupted;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::PoisonError;

    fn op(index: u16, delta: i16, flags: i16) -> Op {
        Op { index, delta, flags }
    }

    fn fresh(count: i32) -> i32 {
        shm::init();
        crate::ipc::init(1);
        proc::init_first(1);
        init();
        let s = get(0, count, 0o600);
        assert_eq!(s.err, 0);
        s.v0 as i32
    }

    fn value(id: i32, index: i32) -> u64 {
        let s = control(id, index, kGetVal, 0);
        assert_eq!(s.err, 0);
        s.v0
    }

    fn until(mut f: impl FnMut() -> bool) {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !f() {
            assert!(std::time::Instant::now() < end, "waited too long");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_key_names_one_set() {
        let _guard = shm::TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        fresh(1);
        let s = get(77, 2, kCreate | kExclusive | 0o600);
        assert_eq!(s.err, 0);
        assert_eq!(get(77, 1, 0).v0, s.v0);
        assert_eq!(get(77, 3, kCreate | kExclusive | 0o600).err, d::EINVAL_);
        assert_eq!(get(77, 2, kCreate | kExclusive | 0o600).err, d::EEXIST_);
        assert_eq!(get(78, 1, 0).err, d::ENOENT_);
        assert_eq!(get(79, 65, kCreate).err, d::EINVAL_);
        let id = s.v0 as i32;
        assert_eq!(control(id, 0, kRemove, 0).err, 0);
        assert_eq!(control(id, 0, kGetVal, 0).err, d::EINVAL_);
        assert_eq!(get(77, 1, 0).err, d::ENOENT_);
        let again = get(77, 2, kCreate | 0o600);
        assert_ne!(again.v0, s.v0, "a removed set's id does not come back with its slot");
    }

    #[test]
    fn a_batch_happens_whole_or_not_at_all() {
        let _guard = shm::TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let id = fresh(2);
        assert_eq!(control(id, 0, kSetVal, 2).err, 0);
        assert_eq!(run(id, &[op(0, -1, 0), op(1, -1, kNowait)]).err, d::EAGAIN_);
        assert_eq!(value(id, 0), 2);
        assert_eq!(run(id, &[op(0, -1, 0), op(1, 1, 0), op(1, -1, 0)]).err, 0);
        assert_eq!((value(id, 0), value(id, 1)), (1, 0));
        assert_eq!(run(id, &[op(2, 1, 0)]).err, kBadIndex);
        assert_eq!(run(id, &[op(0, 32767, 0)]).err, d::ERANGE_);
        assert_eq!(operate(id, 0, 33).err, kTooBig);
        assert_eq!(control(id, 0, kSetVal, 32768).err, d::ERANGE_);
        assert_eq!(control(id, 0, kGetPid, 0).v0, 1);
        assert_eq!(control(id, 2, kGetVal, 0).err, d::EINVAL_);
        assert_eq!(control(id, 0, 10, 0).err, d::EINVAL_);
    }

    #[test]
    fn an_end_undoes_what_is_not_given_back() {
        let _guard = shm::TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let id = fresh(1);
        assert_eq!(run(id, &[op(0, 3, 0), op(0, -2, kUndo)]).err, 0);
        assert_eq!(run(id, &[op(0, 1, kUndo)]).err, 0);
        assert_eq!(value(id, 0), 2);
        release(1);
        assert_eq!(value(id, 0), 3);
        release(1);
        assert_eq!(value(id, 0), 3, "once");
        assert_eq!(run(id, &[op(0, -2, kUndo)]).err, 0);
        assert_eq!(control(id, 0, kSetVal, 9).err, 0);
        release(1);
        assert_eq!(value(id, 0), 9, "SETVAL clears the adjustments");
    }

    #[test]
    fn a_sleeper_wakes_for_a_change_and_a_removal() {
        let _guard = shm::TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let id = fresh(1);
        let sleeping = |command| control(id, 0, command, 0).v0;
        let t = std::thread::spawn(move || run(id, &[op(0, -2, 0)]).err);
        until(|| sleeping(kGetNcnt) == 1);
        assert_eq!(run(id, &[op(0, 1, 0)]).err, 0);
        assert_eq!(run(id, &[op(0, 1, 0)]).err, 0);
        assert_eq!(t.join().unwrap(), 0);
        assert_eq!((value(id, 0), sleeping(kGetNcnt)), (0, 0));

        assert_eq!(run(id, &[op(0, 1, 0)]).err, 0);
        let t = std::thread::spawn(move || run(id, &[op(0, 0, 0)]).err);
        until(|| sleeping(kGetZcnt) == 1);
        release(1); // of a killed process
        assert_eq!(sleeping(kGetZcnt), 0);
        assert_eq!(control(id, 0, kRemove, 0).err, 0);
        assert_eq!(t.join().unwrap(), kRemoved);
    }

    #[test]
    fn permissions_are_the_sets_mode() {
        let i = Info { uid: 501, gid: 20, creator: 502, group: 21, mode: 0o640, ..Info::default() };
        let can = |uid, gid, mask| permitted(&i, Who { uid, gid, pid: 2 }, mask);
        assert!(can(0, 0, 6) && can(501, 0, 6) && can(502, 0, 6));
        assert!(can(503, 20, 4) && can(503, 21, 4) && !can(503, 20, 2));
        assert!(!can(503, 22, 4));
    }
}
