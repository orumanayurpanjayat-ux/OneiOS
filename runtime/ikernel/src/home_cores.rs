// SPDX-License-Identifier: GPL-3.0-or-later

//! Faster cores for the work SpringBoard's main thread does between a touch and the first frame the compositor
//! begins (iDroid #3668): no frame exists yet, so no frame hint speaks for it. Only the deadline crosses processes;
//! SpringBoard places its own thread. The slow cores are left out of the thread's own affinity, inside whatever
//! cpuset and frequency limits the thermal code set, for 80 ms at most, and the thread gets its cores back then.
//! Explicit --p-cores / --e-cores lists can also narrow a program's inherited set at exec (iDroid #3886).

mod programs;
pub use programs::Programs;

use core::ffi::c_void;
use core::mem::{size_of, zeroed};
use core::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::shm;

const kLimitMs: u32 = 80;
pub const kSpringBoard: &[u8] = b"/System/Library/CoreServices/SpringBoard.app/SpringBoard";

/// The end of the current request in monotonic milliseconds, 0 without one. In the shared arena; null when off.
static UNTIL: AtomicPtr<AtomicU32> = AtomicPtr::new(core::ptr::null_mut());
static FAST: OnceLock<Option<libc::cpu_set_t>> = OnceLock::new();
static POLICY: OnceLock<programs::Policy> = OnceLock::new();

fn until() -> Option<&'static AtomicU32> {
    // SAFETY: null, or a word of the arena, which is never freed.
    unsafe { UNTIL.load(Ordering::Acquire).as_ref() }
}

fn now_ms() -> u32 {
    // SAFETY: clock_gettime fills the local.
    unsafe {
        let mut ts: libc::timespec = zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        (ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000) as u32
    }
}

fn remaining(end: u32, now: u32) -> u32 {
    let left = end.wrapping_sub(now); // the milliseconds wrap
    if end != 0 && left <= kLimitMs {
        left
    } else {
        0
    }
}

fn cpu_list(list: &str) -> Vec<usize> {
    let mut cpus = Vec::new();
    for word in list.split(|c: char| c == ',' || c.is_ascii_whitespace()).filter(|w| !w.is_empty()) {
        let (a, b) = word.split_once('-').unwrap_or((word, word));
        if let (Ok(a), Ok(b)) = (a.parse::<usize>(), b.parse::<usize>()) {
            cpus.extend((a..=b).take(1024).filter(|c| *c < libc::CPU_SETSIZE as usize));
        }
    }
    cpus
}

/// Require at least 10% spread. Policies within 5% of the slowest form the efficiency cluster.
fn efficiency_ceiling(policies: &[(u64, Vec<usize>)]) -> Option<u64> {
    let slowest = policies.iter().map(|p| p.0).min()?;
    let fastest = policies.iter().map(|p| p.0).max()?;
    if slowest == 0 || fastest - slowest < slowest.div_ceil(10) {
        return None;
    }
    Some(slowest + slowest / 20)
}

/// SpringBoard's transient placement requires at least two faster cores.
fn fast_of(policies: &[(u64, Vec<usize>)]) -> Option<libc::cpu_set_t> {
    let ceiling = efficiency_ceiling(policies)?;
    // SAFETY: a cpu_set_t is plain bits; every index is below CPU_SETSIZE.
    unsafe {
        let mut set: libc::cpu_set_t = zeroed();
        for (_, cpus) in policies.iter().filter(|p| p.0 > ceiling) {
            cpus.iter().for_each(|c| libc::CPU_SET(*c, &mut set));
        }
        (libc::CPU_COUNT(&set) >= 2).then_some(set)
    }
}

fn read_policies(root: &Path, frequency: &str, configured: Option<usize>) -> Vec<(u64, Vec<usize>)> {
    let Ok(dir) = std::fs::read_dir(root.join("cpufreq")) else { return Vec::new() };
    dir.flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("policy"))
        .filter_map(|e| {
            let khz = std::fs::read_to_string(e.path().join(frequency)).ok()?.trim().parse().ok()?;
            let list = match std::fs::read_to_string(e.path().join("related_cpus")) {
                Ok(list) => list,
                Err(_) if configured.is_some() => std::fs::read_to_string(e.path().join("affected_cpus")).ok()?,
                Err(_) => return None,
            };
            let mut cpus = cpu_list(&list);
            if let Some(n) = configured {
                if khz == 0 {
                    return None;
                }
                cpus.retain(|c| *c < n);
                cpus.sort_unstable();
                cpus.dedup();
            }
            (!cpus.is_empty()).then_some((khz, cpus))
        })
        .collect()
}

/// Called in the first process, with the arena mapped.
pub fn init(programs: Programs) {
    let home = crate::features::on(crate::features::Feature::HomeCores);
    let configured = programs.configured();
    if !home && configured.is_none() {
        return;
    }
    let root = Path::new("/sys/devices/system/cpu");
    let policies = read_policies(root, "cpuinfo_max_freq", configured);
    if home && FAST.get_or_init(|| fast_of(&policies)).is_some() {
        UNTIL.store(shm::make::<AtomicU32>(1), Ordering::Release);
    }
    if let Some(n) = configured {
        if let Some(policy) = programs.detect(root, n, &policies) {
            let _ = POLICY.set(policy);
        }
    }
}

/// The first finger went down.
pub fn begin() {
    if let Some(until) = until() {
        until.store(now_ms().wrapping_add(kLimitMs).max(1), Ordering::SeqCst);
        shm::futex_wake_all(until);
    }
}

/// The finger went up, or the compositor begins a frame.
pub fn end() {
    let Some(until) = until() else { return };
    if until.load(Ordering::SeqCst) != 0 && until.swap(0, Ordering::SeqCst) != 0 {
        shm::futex_wake_all(until);
    }
}

/// Narrow to a cluster only if that leaves at least two allowed cores and takes some away.
fn choose(cluster: &libc::cpu_set_t, allowed: &libc::cpu_set_t) -> Option<libc::cpu_set_t> {
    // SAFETY: plain bits.
    unsafe {
        let mut both: libc::cpu_set_t = zeroed();
        for c in 0..libc::CPU_SETSIZE as usize {
            if libc::CPU_ISSET(c, cluster) && libc::CPU_ISSET(c, allowed) {
                libc::CPU_SET(c, &mut both);
            }
        }
        (libc::CPU_COUNT(&both) >= 2 && !libc::CPU_EQUAL(&both, allowed)).then_some(both)
    }
}

fn affinity(tid: libc::pid_t) -> Option<libc::cpu_set_t> {
    // SAFETY: the call fills the local.
    unsafe {
        let mut set: libc::cpu_set_t = zeroed();
        (libc::sched_getaffinity(tid, size_of::<libc::cpu_set_t>(), &mut set) == 0).then_some(set)
    }
}

fn set_affinity(tid: libc::pid_t, set: &libc::cpu_set_t) -> bool {
    // SAFETY: the call reads the set.
    unsafe { libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), set) == 0 }
}

struct Placement {
    main: libc::pid_t,
    /// The thread's cores before the first placement. The kernel cuts them to the cpuset of the moment when they
    /// are given back, so a cpuset that thermal code narrowed and widened again does not stay with the thread.
    own: libc::cpu_set_t,
    /// The cores it was put on, while it is.
    placed: Option<libc::cpu_set_t>,
    /// SpringBoard is what this process runs (an exec can leave the watcher behind).
    enabled: bool,
}

impl Placement {
    fn place(&mut self, fast: &libc::cpu_set_t) {
        if !self.enabled || self.placed.is_some() {
            return;
        }
        let Some(allowed) = affinity(self.main) else { return };
        if POLICY.get().is_some() {
            // Preserve any change to the program's selection since exec.
            self.own = allowed;
        }
        self.placed = choose(fast, &allowed).filter(|set| set_affinity(self.main, set));
    }

    fn restore(&mut self) {
        let Some(set) = self.placed else { return };
        let current = affinity(self.main);
        let explicit = POLICY.get().is_some();
        if explicit && current.is_none() {
            return;
        }
        // SAFETY: plain bits.
        let outside = current.is_some_and(|now| unsafe {
            if explicit {
                return !libc::CPU_EQUAL(&set, &now);
            }
            // A core that is not of the placement: somebody else changed the affinity. (Fewer: the cpuset shrank.)
            (0..libc::CPU_SETSIZE as usize).any(|c| libc::CPU_ISSET(c, &now) && !libc::CPU_ISSET(c, &set))
        });
        if !outside && !set_affinity(self.main, &self.own) {
            logf!("home-cores: cannot restore the affinity (errno %d)", crate::sys::errno());
            return;
        }
        self.placed = None;
    }
}

/// A process-local lock serializes image replacement, fork and the transient touch watcher.
pub struct Placements {
    home: Option<Placement>,
    image: Option<programs::SavedAffinity>,
}

static PLACEMENT: Mutex<Placements> = Mutex::new(Placements { home: None, image: None });
/// The process the placement belongs to: a fork inherits the mutex's bytes, but not the watcher.
static OWNER: AtomicU32 = AtomicU32::new(0);

fn placement() -> MutexGuard<'static, Placements> {
    PLACEMENT.lock().unwrap_or_else(|e| e.into_inner())
}

/// A thread or a process inherits its creator's affinity, so the placement ends before one is made, and the watcher
/// stays out until it is.
pub fn before_clone() -> Option<MutexGuard<'static, Placements>> {
    guard_clone(false)
}

/// Even a fork by a worker must copy the mutex while we hold it, so the child can release
/// its copy. A watcher holding the parent's lock at fork would never release the child's.
pub fn before_fork() -> Option<MutexGuard<'static, Placements>> {
    guard_clone(true)
}

fn guard_clone(fork: bool) -> Option<MutexGuard<'static, Placements>> {
    // SAFETY: getpid and gettid have no preconditions.
    let (pid, tid) = unsafe { (libc::getpid(), libc::gettid()) };
    let owner = OWNER.load(Ordering::Acquire) == pid as u32;
    let main = owner && pid == tid;
    let guard_fork = fork && (owner || POLICY.get().is_some());
    if !main && !guard_fork {
        return None;
    }
    let mut p = placement();
    if main {
        if let Some(p) = &mut p.home {
            p.restore();
        }
    }
    Some(p)
}

impl Placements {
    /// Finish a touch placement before changing the underlying affinity. Rebuild the watcher's
    /// restore target from the new image, even on an exec that reuses the SpringBoard process.
    fn enter(&mut self, tid: libc::pid_t, owner: bool, selected: bool, policy: Option<&programs::Policy>, path: &[u8]) {
        if owner {
            if let Some(home) = &mut self.home {
                // Without program lists the existing watcher can keep its original restore target.
                if policy.is_none() {
                    home.enabled = selected;
                    if !selected {
                        home.restore();
                    }
                    return;
                }
                home.enabled = false;
                if home.main == tid {
                    home.restore();
                    if home.placed.is_some() {
                        return;
                    }
                }
            }
        }
        // A fork inherits the image placement, but its parent's watcher belongs to another process.
        self.home = None;
        if let Some(policy) = policy {
            programs::apply(&mut self.image, policy.select(path));
        }
        if selected {
            self.home = affinity(tid).map(|own| Placement { main: tid, own, placed: None, enabled: true });
        }
    }
}

/// The process enters a program.
pub fn on_exec(path: &[u8]) {
    let policy = POLICY.get();
    let home = until().is_some();
    if !home && policy.is_none() {
        return;
    }
    // SAFETY: getpid and gettid have no preconditions.
    let (pid, tid) = unsafe { (libc::getpid(), libc::gettid()) };
    let owner = OWNER.load(Ordering::Acquire) == pid as u32;
    let selected = home && pid == tid && path == kSpringBoard;
    if !owner && !selected && policy.is_none() {
        return;
    }
    {
        let mut p = placement();
        p.enter(tid, owner, selected, policy, path);
        if owner || p.home.is_none() {
            return;
        }
    }
    // SAFETY: the watcher takes no argument and is never joined.
    let err = unsafe {
        let mut thread: libc::pthread_t = zeroed();
        let err = crate::signals::create_host_thread(&mut thread, core::ptr::null(), watch_main, core::ptr::null_mut());
        if err == 0 {
            libc::pthread_detach(thread);
        }
        err
    };
    if err != 0 {
        logf!("home-cores: cannot start the watcher (error %d)", err);
        return;
    }
    OWNER.store(pid as u32, Ordering::Release);
}

extern "C" fn watch_main(_: *mut c_void) -> *mut c_void {
    if let (Some(until), Some(Some(fast))) = (until(), FAST.get()) {
        loop {
            watch_once(until, fast);
        }
    }
    core::ptr::null_mut()
}

/// Sleeps until a touch, places the thread, and gives its cores back at the end of the request or its 80 ms.
fn watch_once(until: &AtomicU32, fast: &libc::cpu_set_t) {
    let end = until.load(Ordering::SeqCst);
    if end == 0 {
        shm::wait(until, 0, -1, None);
        return;
    }
    if let Some(p) = placement().home.as_mut() {
        if remaining(end, now_ms()) != 0 && until.load(Ordering::SeqCst) == end {
            p.place(fast);
        }
    }
    while until.load(Ordering::SeqCst) == end {
        let left = remaining(end, now_ms());
        if left == 0 {
            break;
        }
        shm::wait(until, end, i64::from(left) * 1_000_000, None);
    }
    if let Some(p) = placement().home.as_mut() {
        p.restore();
    }
    let _ = until.compare_exchange(end, 0, Ordering::SeqCst, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn set(cpus: &[usize]) -> libc::cpu_set_t {
        // SAFETY: plain bits.
        unsafe {
            let mut s: libc::cpu_set_t = zeroed();
            cpus.iter().for_each(|c| libc::CPU_SET(*c, &mut s));
            s
        }
    }

    pub(super) fn same(a: &libc::cpu_set_t, b: &libc::cpu_set_t) -> bool {
        // SAFETY: plain bits.
        unsafe { libc::CPU_EQUAL(a, b) }
    }

    #[test]
    fn only_the_slowest_cluster_is_left_out() {
        // SM8650: 2 A520, 3 + 2 A720, 1 X4.
        let s24 = [(2265600, vec![0, 1]), (3148800, vec![2, 3, 4]), (2956800, vec![5, 6]), (3302400, vec![7])];
        assert!(fast_of(&s24).is_some_and(|f| same(&f, &set(&[2, 3, 4, 5, 6, 7]))));
        assert!(fast_of(&[(2000000, vec![0, 1, 2, 3]), (2100000, vec![4, 5])]).is_none(), "one speed");
        assert!(fast_of(&[(1800000, vec![0, 1, 2]), (2800000, vec![3])]).is_none(), "one fast core is no choice");
        assert!(fast_of(&[]).is_none());
        assert_eq!(cpu_list("0-2,5 7\n"), [0, 1, 2, 5, 7]);
    }

    #[test]
    fn the_cpuset_limits_the_choice() {
        let fast = set(&[2, 3, 4]);
        assert!(choose(&fast, &set(&[0, 1, 2, 3])).is_some_and(|c| same(&c, &set(&[2, 3]))));
        assert!(choose(&fast, &set(&[0, 1, 2])).is_none(), "one left");
        assert!(choose(&fast, &set(&[2, 3])).is_none(), "nothing to take away");
    }

    #[test]
    fn a_request_is_bounded_across_the_wrap() {
        assert_eq!(remaining(0, 5), 0);
        assert_eq!(remaining(10, u32::MAX - 9), 20);
        assert_eq!(remaining(100, 101), 0);
        assert_eq!(remaining(1000, 100), 0);
    }

    #[test]
    fn a_thread_gets_its_cores_back() {
        // SAFETY: gettid has no precondition.
        let tid = unsafe { libc::gettid() };
        let own = affinity(tid).unwrap();
        let cpus: Vec<usize> =
            // SAFETY: plain bits.
            (0..libc::CPU_SETSIZE as usize).filter(|c| unsafe { libc::CPU_ISSET(*c, &own) }).collect();
        if cpus.len() < 3 {
            return;
        }
        let mut p = Placement { main: tid, own, placed: None, enabled: true };
        p.place(&set(&cpus[1..]));
        assert!(same(&affinity(tid).unwrap(), &set(&cpus[1..])));
        p.restore();
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &own));
        // Somebody else's change during the placement stands.
        p.place(&set(&cpus[1..]));
        assert!(set_affinity(tid, &set(&cpus[..1])));
        p.restore();
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &set(&cpus[..1])));
        assert!(set_affinity(tid, &own));
        p.enabled = false;
        p.place(&set(&cpus[1..]));
        assert!(p.placed.is_none() && same(&affinity(tid).unwrap(), &own));
    }
}
