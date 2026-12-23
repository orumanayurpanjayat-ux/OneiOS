// SPDX-License-Identifier: GPL-3.0-or-later

//! Port of iDroid's `gpu/host/frame_hint.hpp` (tiann/iDroid 225b97ce; #2618, #3081, #3623): each frame's time against
//! the panel's refresh, for Android's performance hints.
//!
//! A frame of the compositor's crosses this process in stages: its command buffers, which the library takes from the
//! guest, turns into Vulkan work and submits; their completion, which the guest's swap waits for; and the swap's
//! present, whose surface the window draws. Each stage is short, and each runs on a thread of this process that wakes
//! for it, on a CPU the kernel's governor keeps slow while each thread's load looks light. The compositor draws into
//! two surfaces, and starts a frame only once the frame two before is off its surface: where the stages add up to
//! more than a refresh, the next frame starts a refresh late.
//!
//! So this process keeps one hint session of its threads, the way a game's renderer does, and reports for each present
//! the window drew how long the frame took from the compositor's swap (ikernel's SwapEnd) to the window's picture of
//! it. The target is three quarters of the refresh period. After an idle gap, or when a sparse cadence picks up, the
//! first report asks for extra headroom, while the log keeps the measured time. iOS's own frame threads (the thread that
//! gives the compositor's swaps and the main thread of each app, `gpulink::FRAME_THREAD`) go in a second session with
//! the same target. App CPU time can raise the guest report alone.
//!
//! **Who answers.** Android's `performance_hint` service lives in system_server, which a session stops; asking the NDK
//! for its manager would then wait forever. So the NDK is used only where that service is registered, and otherwise the
//! vendor's power HAL is asked directly ([`onehal::power`]), which is what the service itself does.
//!
//! **Never on the frame's path.** A present only hands its times to this module's own thread through a short queue, and
//! drops them when that is full. Scans of /proc and every binder call happen there. A service that is missing, has no
//! sessions, or dies gives one line, and then nothing is tried again.
//!
//! This is an ordinary session. Try every thread first, even on devices that advertise a smaller limit for graphics
//! pipeline sessions. Check for exits before shrinking a refused roster (iDroid #4143), then try the advertised
//! count if smaller and halve down to one. Prefer the thread reporting the frame, the window, the core translation
//! and display threads, then the frame-critical vGPU threads (those that
//! ran lately first, so that queues asleep since boot do not keep the lanes of the app in front out), then the host's
//! other threads. The library's background workers and the threads of background queues are never in it: their tier is
//! to stay slow.
//!
//! Never hand over more than 31 ids, however many threads there are: a refusal is recoverable, but one vendor's
//! powerhal copies the ids into a 128-byte field (31 ids and a count) without checking the count first, and a session of 45
//! overflowed it into a host kernel panic (#983). `onehal::power` holds the same limit at the call itself.
//!
//! A hint moves only what the vendor's HAL moves for any app. Two bounds are kept here: a thread a session turned
//! realtime is put back and the sessions end, and the sessions close when the return to One UI starts (SIGHUP) and at
//! SIGTERM.

mod guest;

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use onehal::power::{HintSession, PowerHal};

const K_SECOND_NS: i64 = 1_000_000_000;
const K_THREAD_REFRESH_NS: i64 = 2 * K_SECOND_NS;
const K_IDLE_GAP_NS: i64 = 250_000_000;
/// How often the frames' times are logged, and the most of them the median is of.
const K_NOTE_NS: i64 = 10 * K_SECOND_NS;
const K_TIMES: usize = 2048;
/// The most ids a session is ever handed (see the header): a vendor field of 128 bytes.
const K_MAX_SESSION_THREADS: usize = 31;
const _: () = assert!(K_MAX_SESSION_THREADS <= onehal::power::MAX_THREADS);
/// The most of iOS's threads kept as named: more than a session takes, so that one left out is there to take later.
const K_MAX_GUESTS: usize = 128;
/// The CPU ticks (10 ms each) between two scans with which a thread outside the session displaces a sleeping one in
/// it, and the fewer with which one inside keeps its place.
const K_PROMOTE_TICKS: u64 = 2;
const K_RETAIN_TICKS: u64 = 1;
/// The presents waiting for this module's thread. One that does not fit is not reported.
const K_QUEUE: usize = 32;
const K_CLOSE_WAIT: Duration = Duration::from_millis(500);

/// This module's own thread: no part of a frame.
const K_THREAD_NAME: &str = "frame-hint";

/// What a thread is, in the order a capped session takes them after the reporting thread (iDroid #1176, #3081).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ThreadKind {
    Window,
    Frame,
    Vgpu(VgpuRole),
    Host,
    /// Background work: never in a session.
    Library,
}

/// The vGPU's threads by role, in rank (iDroid #3081): its control and first ring, the decoders' lanes (and the
/// compositor's own queue, which upstream cannot tell apart), what serves them all, and the apps' queues.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum VgpuRole {
    Control,
    Lane,
    Other,
    Queue,
}

/// `rvg-*` are upstream's names, `rgfx-*` ours (patches/reims-vgpu/0007).
fn classify(comm: &str) -> ThreadKind {
    let worker = |prefix: &str| comm.strip_prefix(prefix).is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
    // Matches `<prefix><digits>` so indexed workers like `rvg-views-0` are distinct from background siblings
    // (`rvg-views-age`, `rvg-views-let-g`).
    let indexed = |prefix: &str| {
        comm.strip_prefix(prefix)
            .map(|rest| rest.trim_end_matches('\n'))
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    };
    let any = |prefixes: &[&str]| prefixes.iter().any(|p| comm.starts_with(p));
    if comm == K_THREAD_NAME || any(&["rgfx-q-bg", "rgfx-lane-bg"]) {
        ThreadKind::Library
    } else if any(&["reims-vgpu.wind"]) {
        ThreadKind::Window
    } else if any(&["m2v-submit", "m2v-complete", "gpu-service", "display-link", "scanout-link"]) {
        ThreadKind::Frame
    } else if any(&[
        "rvg-control",
        "rvg-refresh",
        "rvg-ring0-",
        "reims-vgpu.rt-h",
        "rgfx-ctrl",
        "rgfx-vbl",
        "rgfx-ring0",
    ]) {
        ThreadKind::Vgpu(VgpuRole::Control)
    } else if worker("rvg-lane") || any(&["rgfx-lane-", "rgfx-q-ui"]) {
        ThreadKind::Vgpu(VgpuRole::Lane)
    } else if worker("rvg-queue") || any(&["rgfx-q-"]) {
        ThreadKind::Vgpu(VgpuRole::Queue)
    } else if worker("rvg-helper")
        || indexed("rvg-views-")
        || any(&["rvg-surfaces-", "rvg-into-pages-", "reims-vgpu.page", "ImageReader-", "mali-event-hand"])
    {
        ThreadKind::Vgpu(VgpuRole::Other)
    } else if any(&["reims-vgpu", "rvg-", "rgfx-"]) {
        ThreadKind::Library
    } else {
        ThreadKind::Host
    }
}

/// One thread as a scan of /proc reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Thread {
    tid: i32,
    comm: String,
    /// utime + stime; None where the stat file could not be read.
    ticks: Option<u64>,
    realtime: bool,
}

/// A `/proc/.../stat` line: comm (it may hold spaces and parentheses), utime + stime, and whether the policy is
/// SCHED_FIFO or SCHED_RR.
fn parse_stat(text: &str) -> Option<(&str, u64, bool)> {
    let (open, end) = (text.find('(')?, text.rfind(')')?);
    let comm = text.get(open + 1..end)?;
    let rest = text[end + 1..].lines().next()?;
    if !rest.starts_with([' ', '\t']) {
        return None;
    }
    // The first field after comm is field 3.
    let fields: Vec<&str> = rest.split([' ', '\t']).filter(|f| !f.is_empty()).collect();
    let ticks = |i: usize| fields.get(i - 3)?.parse::<u64>().ok();
    let realtime = matches!(fields.get(41 - 3), Some(&"1" | &"2"));
    Some((comm, ticks(14)?.saturating_add(ticks(15)?), realtime))
}

/// A hint session, by the service's own number for it.
type Session = usize;

/// Who keeps the sessions.
trait Service {
    /// Its name and what it says of itself, for the log.
    fn describe(&self) -> String;
    /// Err: why not, for the log.
    fn create(&mut self, tids: &[i32], target_ns: i64) -> Result<Session, String>;
    fn update_target(&mut self, s: Session, target_ns: i64) -> bool;
    /// A frame that ended at `at_ns`.
    fn report(&mut self, s: Session, at_ns: i64, actual_ns: i64);
    fn close(&mut self, s: Session);
    /// Whether a session there is can be given other threads.
    fn has_set_threads(&self) -> bool;
    fn set_threads(&mut self, s: Session, tids: &[i32]) -> Result<(), String>;
    /// The size to try after a refusal; 0: not known.
    fn max_threads(&self) -> usize {
        0
    }
    fn notify_increase(&mut self, _: Session) {}
    /// Why it refuses every session, where it does.
    fn unsupported(&self) -> Option<String> {
        None
    }
    fn is_dead(&self) -> bool {
        false
    }
}

/// This process's threads and iOS's, as /proc tells of them.
trait Process {
    /// In order of their ids.
    fn threads(&mut self) -> Vec<Thread>;
    /// The thread still belongs to this process after the scan.
    fn host_alive(&mut self, tid: i32) -> bool;
    /// Any thread's; None once it is gone.
    fn thread(&mut self, tid: i32) -> Option<Thread>;
    /// Back to SCHED_OTHER.
    fn end_realtime(&mut self, tid: i32);
}

struct Proc;

fn read_thread(dir: &str, tid: i32) -> Option<Thread> {
    let stat = std::fs::read(format!("{dir}/{tid}/stat")).ok()?;
    let stat = String::from_utf8_lossy(&stat);
    let (comm, ticks, realtime) = parse_stat(&stat)?;
    Some(Thread { tid, comm: comm.to_owned(), ticks: Some(ticks), realtime })
}

impl Process for Proc {
    fn threads(&mut self) -> Vec<Thread> {
        let Ok(dir) = std::fs::read_dir("/proc/self/task") else { return Vec::new() };
        let mut threads: Vec<Thread> = dir
            .flatten()
            .filter_map(|e| e.file_name().to_str()?.parse().ok())
            .filter_map(|tid| read_thread("/proc/self/task", tid))
            .collect();
        threads.sort_by_key(|t| t.tid);
        threads
    }

    fn host_alive(&mut self, tid: i32) -> bool {
        // SAFETY: signal zero checks membership of our thread group without sending a signal.
        tid > 0 && unsafe { libc::syscall(libc::SYS_tgkill, libc::getpid(), tid, 0) == 0 }
    }

    fn thread(&mut self, tid: i32) -> Option<Thread> {
        read_thread("/proc", tid)
    }

    fn end_realtime(&mut self, tid: i32) {
        // SCHED_OTHER / SCHED_NORMAL (0; Android's libc crate does not name SCHED_OTHER).
        const SCHED_OTHER: libc::c_int = 0;
        // SAFETY: a zeroed sched_param is SCHED_OTHER's only one.
        unsafe { libc::sched_setscheduler(tid, SCHED_OTHER, &std::mem::zeroed()) };
    }
}

// ---- Android's performance_hint service, through the NDK --------------------------------------------------------

type GetManager = unsafe extern "C" fn() -> *mut c_void;
type CreateSession = unsafe extern "C" fn(*mut c_void, *const i32, usize, i64) -> *mut c_void;
type Durations = unsafe extern "C" fn(*mut c_void, i64) -> i32;
type CloseSession = unsafe extern "C" fn(*mut c_void);
type SetThreads = unsafe extern "C" fn(*mut c_void, *const i32, usize) -> i32;
type MaxThreads = unsafe extern "C" fn(*mut c_void) -> i32;
type PreferredRate = unsafe extern "C" fn(*mut c_void) -> i64;
type NotifyIncrease = unsafe extern "C" fn(*mut c_void, bool, bool, *const std::ffi::c_char) -> i32;

/// `performance_hint`, where Android's system_server runs beside this process. A session's number is its pointer.
struct Ndk {
    manager: *mut c_void,
    create: CreateSession,
    update_target: Durations,
    report: Durations,
    close: CloseSession,
    set_threads: Option<SetThreads>,         // API 34
    preferred_rate: Option<PreferredRate>,   // negative where the power HAL has no sessions
    max_threads: Option<MaxThreads>,         // API 36
    notify_increase: Option<NotifyIncrease>, // API 36
}

impl Ndk {
    /// None where the service is not registered, or this Android has no such functions.
    fn open() -> Option<Ndk> {
        // SAFETY: each symbol is taken with the signature the NDK's headers give it, and called only where it is there.
        unsafe {
            let binder = libc::dlopen(c"libbinder_ndk.so".as_ptr(), libc::RTLD_NOW);
            let lib = libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW);
            if binder.is_null() || lib.is_null() {
                return None;
            }
            macro_rules! f {
                ($lib:expr, $name:expr, $t:ty) => {{
                    let p = libc::dlsym($lib, $name.as_ptr());
                    (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, $t>(p))
                }};
            }
            // APerformanceHint_getManager waits for the service for as long as it takes: ask without waiting first.
            let check = f!(
                binder,
                c"AServiceManager_checkService",
                unsafe extern "C" fn(*const std::ffi::c_char) -> *mut c_void
            )?;
            let service = check(c"performance_hint".as_ptr());
            if service.is_null() {
                return None;
            }
            if let Some(release) = f!(binder, c"AIBinder_decStrong", CloseSession) {
                release(service);
            }
            let get_manager = f!(lib, c"APerformanceHint_getManager", GetManager)?;
            let hint = Ndk {
                create: f!(lib, c"APerformanceHint_createSession", CreateSession)?,
                update_target: f!(lib, c"APerformanceHint_updateTargetWorkDuration", Durations)?,
                report: f!(lib, c"APerformanceHint_reportActualWorkDuration", Durations)?,
                close: f!(lib, c"APerformanceHint_closeSession", CloseSession)?,
                set_threads: f!(lib, c"APerformanceHint_setThreads", SetThreads),
                preferred_rate: f!(lib, c"APerformanceHint_getPreferredUpdateRateNanos", PreferredRate),
                max_threads: f!(lib, c"APerformanceHint_getMaxGraphicsPipelineThreadsCount", MaxThreads),
                notify_increase: f!(lib, c"APerformanceHint_notifyWorkloadIncrease", NotifyIncrease),
                manager: get_manager(),
            };
            (!hint.manager.is_null()).then_some(hint)
        }
    }
}

// SAFETY (all below): the manager lives as long as the process, a session's number is a pointer `create` returned and
// `close` has not taken back, and a slice gives its own length.
impl Service for Ndk {
    fn describe(&self) -> String {
        "Android's performance_hint service".into()
    }
    fn create(&mut self, tids: &[i32], target_ns: i64) -> Result<Session, String> {
        let s = unsafe { (self.create)(self.manager, tids.as_ptr(), tids.len(), target_ns) };
        if s.is_null() {
            Err("no session".into())
        } else {
            Ok(s as Session)
        }
    }
    fn update_target(&mut self, s: Session, target_ns: i64) -> bool {
        unsafe { (self.update_target)(s as *mut c_void, target_ns) == 0 }
    }
    fn report(&mut self, s: Session, _: i64, actual_ns: i64) {
        unsafe { (self.report)(s as *mut c_void, actual_ns) };
    }
    fn close(&mut self, s: Session) {
        unsafe { (self.close)(s as *mut c_void) };
    }
    fn has_set_threads(&self) -> bool {
        self.set_threads.is_some()
    }
    fn set_threads(&mut self, s: Session, tids: &[i32]) -> Result<(), String> {
        let set = self.set_threads.ok_or("no setThreads")?;
        match unsafe { set(s as *mut c_void, tids.as_ptr(), tids.len()) } {
            0 => Ok(()),
            e => Err(format!("error {e}")),
        }
    }
    fn max_threads(&self) -> usize {
        self.max_threads.map_or(0, |max| unsafe { max(self.manager) }.max(0) as usize)
    }
    fn notify_increase(&mut self, s: Session) {
        if let Some(notify) = self.notify_increase {
            unsafe { notify(s as *mut c_void, true, true, c"oneios-resume".as_ptr()) };
        }
    }
    fn unsupported(&self) -> Option<String> {
        let rate = unsafe { self.preferred_rate?(self.manager) };
        (rate < 0).then(|| format!("the power HAL has no hint sessions (preferred rate {rate})"))
    }
}

// ---- the vendor's power HAL -------------------------------------------------------------------------------------

/// When a session's reports are due, as Android's own client decides it (frameworks/base performance_hint.cpp): each
/// frame over the target at once; under it, as often as the HAL asked for, with the frames between in the same call.
#[derive(Default)]
struct Pace {
    waiting: Vec<(i64, i64)>,
    first_met: i64,
    last_met: i64,
}

impl Pace {
    /// The frames to send now.
    fn add(&mut self, at_ns: i64, actual_ns: i64, target_ns: i64, every_ns: i64) -> Option<Vec<(i64, i64)>> {
        self.waiting.push((at_ns, actual_ns));
        if actual_ns >= target_ns {
            self.first_met = 0;
        } else {
            if self.first_met == 0 || self.last_met == 0 || at_ns - self.last_met > 2 * every_ns {
                self.first_met = at_ns;
            }
            if at_ns - self.first_met > every_ns
                && at_ns - self.last_met <= every_ns
                && self.waiting.len() < onehal::power::MAX_REPORTS
            {
                return None;
            }
            self.last_met = at_ns;
        }
        Some(std::mem::take(&mut self.waiting))
    }
}

struct Vendor {
    hal: PowerHal,
    sessions: HashMap<Session, (HintSession, i64, Pace)>,
    made: Session,
}

impl Vendor {
    fn open(device: Option<&str>) -> Result<Vendor, String> {
        Ok(Vendor { hal: PowerHal::open(device)?, sessions: HashMap::new(), made: 0 })
    }
}

impl Service for Vendor {
    fn describe(&self) -> String {
        format!(
            "the vendor's power HAL (version {}, a report every {:.1} ms{})",
            self.hal.version(),
            self.hal.preferred_rate_ns() as f64 / 1e6,
            if self.hal.has_set_threads() { "" } else { ", a new session for other threads" }
        )
    }
    fn create(&mut self, tids: &[i32], target_ns: i64) -> Result<Session, String> {
        let s = self.hal.create_session(tids, target_ns).map_err(onehal::error_text)?;
        self.made += 1;
        self.sessions.insert(self.made, (s, target_ns, Pace::default()));
        Ok(self.made)
    }
    fn update_target(&mut self, s: Session, target_ns: i64) -> bool {
        let Some((session, target, _)) = self.sessions.get_mut(&s) else { return false };
        let done = self.hal.update_target(session, target_ns).is_ok();
        if done {
            *target = target_ns;
        }
        done
    }
    fn report(&mut self, s: Session, at_ns: i64, actual_ns: i64) {
        let Some((session, target, pace)) = self.sessions.get_mut(&s) else { return };
        if let Some(frames) = pace.add(at_ns, actual_ns, *target, self.hal.preferred_rate_ns()) {
            let _ = self.hal.report(session, &frames);
        }
    }
    fn close(&mut self, s: Session) {
        if let Some((session, ..)) = self.sessions.remove(&s) {
            self.hal.close(session);
        }
    }
    fn has_set_threads(&self) -> bool {
        self.hal.has_set_threads()
    }
    fn set_threads(&mut self, s: Session, tids: &[i32]) -> Result<(), String> {
        let (session, ..) = self.sessions.get(&s).ok_or("no session")?;
        self.hal.set_threads(session, tids).map_err(onehal::error_text)
    }
    fn is_dead(&self) -> bool {
        self.hal.is_dead()
    }
}

/// The service this phone has now. Err: why there is none.
fn open_service() -> Result<Box<dyn Service>, String> {
    if let Some(ndk) = Ndk::open() {
        return Ok(Box::new(ndk));
    }
    Ok(Box::new(Vendor::open(None)?))
}

// ---- the sessions -----------------------------------------------------------------------------------------------

/// An eligible thread of this process, as one scan has it.
#[derive(Clone, Copy)]
struct Candidate {
    tid: i32,
    kind: ThreadKind,
    /// CPU ticks since the last scan.
    ticks: u64,
    reporter: bool,
    /// A vGPU thread that was not there at the last scan.
    fresh: bool,
}

struct Guest {
    tid: i32,
    /// As named: another name is another thread.
    comm: String,
    /// The thread that gives the compositor's swaps, not an app's main thread.
    compositor: bool,
    /// It was realtime before a session had it.
    realtime: bool,
}

/// This module's thread's own state: the sessions and what they are made of.
struct Sessions {
    say: fn(&str),
    service: Box<dyn Service>,
    process: Box<dyn Process>,
    /// Over: nothing more is asked for.
    off: bool,
    named: bool,
    refused: bool,
    session: Option<Session>,
    /// The session's, sorted.
    work: guest::Work,
    tids: Vec<i32>,
    /// This process's, as last read.
    all: Vec<i32>,
    threads_at: i64,
    reporter: i32,
    /// The vGPU threads' ticks at the last scan.
    ticks: HashMap<i32, u64>,
    has_ticks: bool,
    target_ns: i64,
    /// iOS's threads that carry the frame, oldest named first.
    guests: Vec<Guest>,
    guests_changed: bool,
    guests_at: i64,
    guest_session: Option<Session>,
    guest_tids: Vec<i32>,
    /// Those standing when the session was last asked for, in rank.
    guest_asked: Vec<i32>,
    guest_target_ns: i64,
    guest_refused: bool,
    last_report_at: i64,
    sparse_since: i64,
    since: i64,
    times: Vec<i64>,
}

fn is_shell(comm: &str) -> bool {
    comm == "SpringBoard"
}

impl Sessions {
    fn new(say: fn(&str), service: Box<dyn Service>, process: Box<dyn Process>) -> Sessions {
        Sessions {
            say,
            service,
            process,
            off: false,
            named: false,
            refused: false,
            session: None,
            tids: Vec::new(),
            all: Vec::new(),
            threads_at: -1,
            reporter: 0,
            ticks: HashMap::new(),
            work: Default::default(),
            has_ticks: false,
            target_ns: 0,
            guests: Vec::new(),
            guests_changed: false,
            guests_at: -1,
            guest_session: None,
            guest_tids: Vec::new(),
            guest_asked: Vec::new(),
            guest_target_ns: 0,
            guest_refused: false,
            last_report_at: -1,
            sparse_since: -1,
            since: 0,
            times: Vec::new(),
        }
    }

    fn log(&self, text: &str) {
        (self.say)(&format!("the frame hint: {text}"));
    }

    /// Nothing more for this process.
    fn end(&mut self, why: &str) {
        self.close();
        self.off = true;
        self.log(&format!("{why}; no more hints, the threads keep their own placement"));
    }

    fn close(&mut self) {
        for s in [self.session.take(), self.guest_session.take()].into_iter().flatten() {
            self.service.close(s);
        }
        self.tids.clear();
        self.guest_tids.clear();
    }

    /// A frame the window drew at `now`, `actual_ns` after the compositor's swap, against a refresh of `period_ns`.
    /// Nothing for a time of none, or one of a second or more (a guest that stood still, not a frame).
    fn report(&mut self, reporter: i32, now: i64, actual_ns: i64, period_ns: i64, copied: bool) {
        if self.off || actual_ns <= 0 || period_ns <= 0 || actual_ns >= K_SECOND_NS {
            return;
        }
        // A scan waits for the frame's report, so that a resume's headroom is not asked for late; the first one is
        // what the session is made of.
        if self.session.is_none() {
            self.target_ns = period_ns * 3 / 4;
        }
        if self.guest_session.is_none() {
            self.guest_target_ns = period_ns * 3 / 4;
        }
        let due = self.threads_at < 0 || now - self.threads_at >= K_THREAD_REFRESH_NS;
        let first = self.session.is_none();
        if due && first {
            self.update_threads(now, reporter);
        }
        if !self.off && (self.guests_changed || self.guests_at < 0 || now - self.guests_at >= K_THREAD_REFRESH_NS) {
            self.update_guests(now);
        }
        if !self.off && (self.session.is_some() || self.guest_session.is_some()) {
            self.send(now, actual_ns, period_ns);
            if copied {
                self.note(now, actual_ns);
            }
        }
        if !self.off && due && !first {
            self.update_threads(now, reporter);
        }
        if !self.off && self.service.is_dead() {
            self.end("the service died");
        }
    }

    fn send(&mut self, now: i64, actual_ns: i64, period_ns: i64) {
        let target = period_ns * 3 / 4;
        if let Some(s) = self.session {
            if target != self.target_ns && self.service.update_target(s, target) {
                self.target_ns = target;
            }
        }
        if let Some(s) = self.guest_session {
            if target != self.guest_target_ns && self.service.update_target(s, target) {
                self.guest_target_ns = target;
            }
        }
        // The Home Screen can keep sending small updates at 10 Hz. No single gap reaches the idle threshold there.
        // Request headroom once when the cadence picks up, never for the idle updates themselves. A slow frame that
        // spent most of the interval drawing is still work, so it breaks the idle run.
        let gap = if self.last_report_at < 0 { 0 } else { now - self.last_report_at };
        let active = gap > 0 && gap <= 50_000_000; // 30 Hz animation, not the idle Home Screen's ~100 ms updates
        let busy = actual_ns > gap / 2;
        let resume = gap > K_IDLE_GAP_NS
            || (active && self.sparse_since >= 0 && self.last_report_at - self.sparse_since > K_IDLE_GAP_NS);
        if gap <= 0 || active || gap > K_IDLE_GAP_NS || busy {
            self.sparse_since = -1;
        } else if self.sparse_since < 0 {
            self.sparse_since = self.last_report_at;
        }
        self.last_report_at = now;
        let reported = if resume { actual_ns.max(target * 2) } else { actual_ns };
        if let Some(s) = self.session {
            if resume {
                self.service.notify_increase(s);
            }
            self.service.report(s, now, reported);
        }
        if let Some(s) = self.guest_session {
            let cpu = self.work.sample(now, period_ns);
            if resume {
                self.service.notify_increase(s);
            }
            self.service.report(s, now, if resume { reported } else { reported.max(cpu) });
        }
    }

    // ---- this process's threads ----

    /// The threads a session may have, and the vGPU threads' ticks for the next scan.
    fn eligible(&self, threads: &[Thread], reporter: i32, prev_all: &[i32]) -> (Vec<Candidate>, HashMap<i32, u64>) {
        let mut next = HashMap::new();
        let mut out = Vec::with_capacity(threads.len());
        for t in threads {
            let mut c =
                Candidate { tid: t.tid, kind: classify(&t.comm), ticks: 0, reporter: t.tid == reporter, fresh: false };
            if c.reporter || c.kind == ThreadKind::Host || c.kind == ThreadKind::Window || c.kind == ThreadKind::Frame {
                out.push(c);
                continue;
            }
            if c.kind == ThreadKind::Library {
                continue;
            }
            let known = prev_all.binary_search(&t.tid).is_ok();
            c.fresh = !prev_all.is_empty() && !known;
            let before = self.ticks.get(&t.tid).copied();
            // A sample that could not be read leaves the baseline, or its whole life would count as new at the next.
            if let Some(n) = t.ticks.or(before) {
                next.insert(t.tid, n);
            }
            if let (Some(n), true) = (t.ticks, self.has_ticks) {
                match before {
                    Some(b) if n >= b => (c.fresh, c.ticks) = (false, n - b),
                    // Fewer than before: another thread with the id.
                    Some(_) => (c.fresh, c.ticks) = (true, n),
                    None if !known => (c.fresh, c.ticks) = (true, n),
                    None => {}
                }
            }
            out.push(c);
        }
        (out, next)
    }

    fn held(&self, tid: i32) -> bool {
        self.tids.binary_search(&tid).is_ok()
    }

    /// The order a session of fewer than all takes them in: the thread reporting the frame, the window, the core
    /// frame threads, the vGPU's, the host's others; within each, those in the session first. Of the vGPU's: those
    /// that ran lately, most first; then held/fresh control and lane threads; then held/fresh support, staged-copy,
    /// views, display-reader, and driver-event threads ahead of held sleeping queue threads; then the rest. So a
    /// pause in the frames moves nothing while lazily spawned non-queue workers still beat sleeping queues (iDroid #4390).
    fn ranked(&self, candidates: &[Candidate]) -> Vec<i32> {
        let mut order = candidates.to_vec();
        order.sort_by_cached_key(|c| {
            let held = self.held(c.tid);
            let (tier, band, ticks, role) = match c.kind {
                _ if c.reporter => (0, 0, 0, VgpuRole::Control),
                ThreadKind::Window => (1, 0, 0, VgpuRole::Control),
                ThreadKind::Frame => (2, 0, 0, VgpuRole::Control),
                ThreadKind::Vgpu(role) => {
                    let front = role <= VgpuRole::Lane;
                    let band = if c.ticks >= if held { K_RETAIN_TICKS } else { K_PROMOTE_TICKS } {
                        0
                    } else if held && front {
                        1
                    } else if c.fresh && front {
                        2
                    } else if held && role != VgpuRole::Queue {
                        3
                    } else if c.fresh && role != VgpuRole::Queue {
                        4
                    } else if held {
                        5
                    } else {
                        6
                    };
                    (3, band, if band == 0 { c.ticks } else { 0 }, role)
                }
                ThreadKind::Host | ThreadKind::Library => (4, 0, 0, VgpuRole::Control),
            };
            (tier, band, std::cmp::Reverse(ticks), role, !held, c.tid)
        });
        order.iter().map(|c| c.tid).collect()
    }

    /// Check membership only on a roster change, on the worker. Even the reporter can have exited
    /// since it queued the frame. Fill its slot from the next live candidate before calling Binder.
    fn try_threads(&mut self, want: &[i32], count: usize) -> Result<(), String> {
        let take: Vec<_> = want.iter().copied().filter(|&tid| self.process.host_alive(tid)).take(count).collect();
        if take.is_empty() || self.is_session(&take) {
            return Ok(());
        }
        if !self.service.has_set_threads() {
            if let Some(s) = self.session.take() {
                self.service.close(s);
            }
        }
        match self.session {
            Some(s) => self.service.set_threads(s, &take)?,
            None => {
                let target = if self.target_ns != 0 { self.target_ns } else { K_SECOND_NS / 60 };
                self.session = Some(self.service.create(&take, target)?);
                self.target_ns = target;
            }
        }
        self.tids = take;
        self.tids.sort_unstable();
        self.refused = false;
        self.name_service();
        if self.tids.len() < want.len() {
            self.log(&format!("the session takes {} of the {} threads", self.tids.len(), want.len()));
        }
        Ok(())
    }

    /// The one line that says who answers, at the first session.
    fn name_service(&mut self) {
        if !std::mem::replace(&mut self.named, true) {
            let (host, guest) = (self.tids.len(), self.guest_tids.len());
            self.log(&format!("{}; the first session has {} threads", self.service.describe(), host.max(guest)));
        }
    }

    fn is_session(&self, tids: &[i32]) -> bool {
        if self.session.is_none() || tids.len() != self.tids.len() {
            return false;
        }
        let mut sorted = tids.to_vec();
        sorted.sort_unstable();
        sorted == self.tids
    }

    /// The first try: every thread, or the preferred 31 of more. Returns how many were handed over.
    fn try_all(&mut self, candidates: &[Candidate]) -> (usize, Result<(), String>) {
        let want = if candidates.len() > K_MAX_SESSION_THREADS {
            self.ranked(candidates)
        } else {
            candidates.iter().map(|c| c.tid).collect()
        };
        let n = want.len().min(K_MAX_SESSION_THREADS);
        (n, self.try_threads(&want, n))
    }

    fn update_threads(&mut self, now: i64, reporter: i32) {
        self.threads_at = now;
        let threads = self.process.threads();
        if threads.is_empty() {
            return;
        }
        if self.ended_for_realtime(&threads) {
            return;
        }
        let prev_all = std::mem::take(&mut self.all);
        self.all = threads.iter().map(|t| t.tid).collect();
        let new_reporter = std::mem::replace(&mut self.reporter, reporter) != reporter;
        let next = self.refresh_session(threads, &prev_all, reporter, new_reporter);
        self.has_ticks |= !next.is_empty();
        self.ticks = next;
    }

    /// Brings the session to the threads there are. Returns their ticks.
    fn refresh_session(
        &mut self,
        threads: Vec<Thread>,
        prev_all: &[i32],
        reporter: i32,
        new_reporter: bool,
    ) -> HashMap<i32, u64> {
        let same = self.all == prev_all;
        let (mut candidates, mut next) = self.eligible(&threads, reporter, prev_all);
        let tids = |c: &[Candidate]| c.iter().map(|c| c.tid).collect::<Vec<_>>();
        if candidates.is_empty() || (same && self.session.is_none()) || self.is_session(&tids(&candidates)) {
            return next;
        }
        let mut want = Vec::new();
        if same {
            // An accepted size stands while the threads do. Its members change for a frame thread newly reporting, or
            // for a vGPU thread that ran and whose rank puts it in.
            let handoff = new_reporter
                && self.service.has_set_threads()
                && !self.held(reporter)
                && self.all.binary_search(&reporter).is_ok();
            let n = self.tids.len();
            if candidates.len() < n || (!handoff && candidates.len() == n) {
                return next;
            }
            want = self.ranked(&candidates);
            let selected = &want[..n];
            let promoted = |tid: &i32| {
                candidates.iter().any(|c| {
                    let ThreadKind::Vgpu(role) = c.kind else { return false };
                    c.tid == *tid
                        && !self.held(c.tid)
                        && (c.ticks >= K_PROMOTE_TICKS || (c.fresh && role != VgpuRole::Queue))
                })
            };
            if self.is_session(selected) || (!handoff && !selected.iter().any(promoted)) {
                return next;
            }
        } else if candidates.len() > K_MAX_SESSION_THREADS && self.tids.len() == K_MAX_SESSION_THREADS {
            // Only threads past the limit changed.
            if self.is_session(&self.ranked(&candidates)[..K_MAX_SESSION_THREADS]) {
                return next;
            }
        }
        let rotated = same && self.session.is_some();
        let size = self.tids.len();
        let (mut n, tried) = if rotated { (size, self.try_threads(&want, size)) } else { self.try_all(&candidates) };
        let Err(mut why) = tried else { return next };
        // A thread that ended between the scan and the call is refused too: once more with those alive now.
        let live = self.process.threads();
        let live_tids: Vec<i32> = live.iter().map(|t| t.tid).collect();
        if !live.is_empty() && live_tids != self.all {
            self.all = live_tids;
            (candidates, next) = self.eligible(&live, reporter, prev_all);
            if candidates.is_empty() || self.is_session(&tids(&candidates)) {
                return next;
            }
            let (count, tried) = self.try_all(&candidates);
            n = count;
            match tried {
                Ok(()) => return next,
                Err(e) => why = e,
            }
        } else if rotated && self.session.is_some() {
            // The session there was stands at its size.
            self.log_refused(n, &why);
            return next;
        }
        let first = n; // the largest count handed over, for the refusal line
        if n > 1 {
            want = self.ranked(&candidates);
            let cap = self.service.max_threads();
            while n > 1 {
                n = if cap != 0 && cap < n { cap } else { n.div_ceil(2) };
                match self.try_threads(&want, n) {
                    Ok(()) => return next,
                    Err(e) => why = e,
                }
            }
        }
        if self.session.is_none() {
            self.tids.clear();
            if let Some(none) = self.service.unsupported() {
                self.end(&none);
                return next;
            }
        }
        self.log_refused(first, &why);
        next
    }

    /// The one line for a refused session, for as long as none is taken.
    fn log_refused(&mut self, asked: usize, why: &str) {
        if !std::mem::replace(&mut self.refused, true) {
            self.log(&format!("the session of {asked} threads was refused ({why})"));
        }
    }

    /// No session may make a thread realtime: the bounds of that are ours (xnuhost's realtime.rs). Puts them back and
    /// ends the hints.
    fn ended_for_realtime(&mut self, threads: &[Thread]) -> bool {
        let raised: Vec<i32> = threads.iter().filter(|t| t.realtime && self.held(t.tid)).map(|t| t.tid).collect();
        if raised.is_empty() {
            return false;
        }
        self.end(&format!("a session made {} of our threads realtime", raised.len()));
        raised.iter().for_each(|&tid| self.process.end_realtime(tid));
        true
    }

    // ---- iOS's threads ----

    /// A thread of iOS's that carries the frame, `compositor` where it gives the compositor's swaps. Past
    /// [`K_MAX_GUESTS`] the app's named longest ago goes, never the compositor's (named once) or the newest
    /// SpringBoard's. One named again as what it is keeps its place, and the compositor's stays the compositor's.
    fn add_guest(&mut self, tid: i32, compositor: bool) {
        let Some(t) = self.process.thread(tid) else { return };
        if let Some(i) = self.guests.iter().position(|g| g.tid == tid) {
            if self.guests[i].comm == t.comm && (self.guests[i].compositor || !compositor) {
                return;
            }
            self.work.forget(tid);
            self.guests.remove(i);
        }
        self.guests.push(Guest { tid, comm: t.comm, compositor, realtime: t.realtime });
        if self.guests.len() > K_MAX_GUESTS {
            self.prune_guests();
        }
        if self.guests.len() > K_MAX_GUESTS {
            let shell = self.newest_shell();
            let oldest = self
                .guests
                .iter()
                .position(|g| !g.compositor && Some(g.tid) != shell)
                .or_else(|| self.guests.iter().position(|g| !g.compositor))
                .unwrap_or(0);
            self.guests.remove(oldest);
        }
        self.guests_changed = true;
    }

    fn newest_shell(&self) -> Option<i32> {
        self.guests.iter().rev().find(|g| !g.compositor && is_shell(&g.comm)).map(|g| g.tid)
    }

    /// Forgets those that are gone: one whose name changed is another thread. Returns those a session made realtime.
    fn prune_guests(&mut self) -> Vec<i32> {
        let mut raised = Vec::new();
        let (process, held) = (&mut self.process, &self.guest_tids);
        self.guests.retain(|g| {
            let Some(t) = process.thread(g.tid).filter(|t| t.comm == g.comm) else { return false };
            if t.realtime && !g.realtime && held.binary_search(&g.tid).is_ok() {
                raised.push(g.tid);
            }
            true
        });
        raised
    }

    /// The compositor's, which every frame crosses; the newest SpringBoard's, which draws Home, the Dynamic Island and
    /// the app switcher; then the apps' from the one named last.
    fn ranked_guests(&self) -> Vec<i32> {
        let shell = self.newest_shell();
        let newest = || self.guests.iter().rev();
        newest()
            .filter(|g| g.compositor)
            .map(|g| g.tid)
            .chain(shell)
            .chain(newest().filter(|g| !g.compositor && Some(g.tid) != shell).map(|g| g.tid))
            .collect()
    }

    fn try_guests(&mut self, ranked: &[i32], count: usize) -> Result<(), String> {
        let mut take = ranked[..count].to_vec();
        take.sort_unstable();
        if self.guest_session.is_some() && take == self.guest_tids {
            return Ok(());
        }
        match self.guest_session {
            Some(s) if self.service.has_set_threads() => self.service.set_threads(s, &take)?,
            old => {
                let target = [self.guest_target_ns, self.target_ns, K_SECOND_NS / 60].into_iter().find(|&t| t != 0);
                let target = target.unwrap_or(1);
                self.guest_session = Some(self.service.create(&take, target)?);
                self.guest_target_ns = target;
                if let Some(s) = old {
                    self.service.close(s);
                }
            }
        }
        self.guest_tids = take;
        self.guest_refused = false;
        self.name_service();
        let of = if count < ranked.len() { format!("{count} of ") } else { String::new() };
        self.log(&format!("a session of {of}iOS's {} threads", ranked.len()));
        Ok(())
    }

    /// Asked for only when those threads or their rank change, whatever came of asking the last time.
    fn update_guests(&mut self, now: i64) {
        self.refresh_guests(now);
        self.work.members(
            self.guests
                .iter()
                .filter(|g| !g.compositor && !is_shell(&g.comm) && self.guest_tids.binary_search(&g.tid).is_ok())
                .map(|g| g.tid)
                .collect(),
        );
    }

    /// Apply the same realtime guard and close an empty session on either scan.
    fn live_guests(&mut self) -> Option<Vec<i32>> {
        let raised = self.prune_guests();
        if !raised.is_empty() {
            self.end(&format!("a session made {} of iOS's threads realtime", raised.len()));
            raised.iter().for_each(|&tid| self.process.end_realtime(tid));
            return None;
        }
        if self.guests.is_empty() {
            if let Some(s) = self.guest_session.take() {
                self.service.close(s);
            }
            self.guest_asked.clear();
            self.guest_tids.clear();
            return None;
        }
        Some(self.ranked_guests())
    }

    fn refresh_guests(&mut self, now: i64) {
        self.guests_changed = false;
        self.guests_at = now;
        let Some(ranked) = self.live_guests() else { return };
        if ranked == self.guest_asked {
            return;
        }
        let asked = ranked.len().min(K_MAX_SESSION_THREADS);
        let Err(mut why) = self.try_guests(&ranked, asked) else {
            self.guest_asked = ranked;
            return;
        };

        // An app near the front may have exited during createSession or setThreads. Recheck once
        // before treating the refusal as a size limit. Changes beyond the cap need no second call.
        let Some(fresh) = self.live_guests() else { return };
        self.guest_asked.clone_from(&fresh);
        let first = fresh.len().min(K_MAX_SESSION_THREADS);
        if fresh[..first] != ranked[..asked] {
            let Err(err) = self.try_guests(&fresh, first) else { return };
            why = err;
        }
        let (mut n, cap) = (first, self.service.max_threads());
        while n > 1 {
            n = if cap != 0 && cap < n { cap } else { n.div_ceil(2) };
            let Err(err) = self.try_guests(&fresh, n) else { return };
            why = err;
        }
        if !std::mem::replace(&mut self.guest_refused, true) {
            self.log(&format!("iOS's {first} threads were refused ({why})"));
        }
    }

    /// Every ten seconds while frames are reported: how many, their median and longest time, and the target.
    fn note(&mut self, now: i64, actual_ns: i64) {
        if self.times.len() < K_TIMES {
            self.times.push(actual_ns);
        }
        if self.since == 0 {
            self.since = now;
        }
        if now - self.since < K_NOTE_NS {
            return;
        }
        self.times.sort_unstable();
        let ms = |ns: i64| ns as f64 / 1e6;
        self.log(&format!(
            "{} frames in {:.1} s took {:.1} ms from swap to picture at the median (longest {:.1}) against {:.2} ms; \
             {} + {} threads",
            self.times.len(),
            (now - self.since) as f64 / 1e9,
            ms(self.times[self.times.len() / 2]),
            ms(*self.times.last().unwrap()),
            ms(self.target_ns.max(self.guest_target_ns)),
            self.tids.len(),
            self.guest_tids.len()
        ));
        self.times.clear();
        self.since = now;
    }
}

// ---- the thread that keeps them ---------------------------------------------------------------------------------

struct Frame {
    copied: bool,
    reporter: i32,
    at_ns: i64,
    actual_ns: i64,
    period_ns: i64,
}

#[derive(Default)]
struct Shared {
    /// iOS's threads named since the worker last looked.
    guests: Mutex<Vec<(i32, bool)>>,
    closing: AtomicBool,
    /// The worker is done, and so are its sessions.
    done: Mutex<bool>,
    done_changed: Condvar,
}

type Opener = Box<dyn FnOnce() -> Result<Box<dyn Service>, String> + Send>;

struct Worker {
    frames: SyncSender<Option<Frame>>,
}

/// What the host holds. Nothing here waits for the service but [`FrameHint::close`], for half a second at most.
pub struct FrameHint {
    say: fn(&str),
    shared: Arc<Shared>,
    open: Mutex<Option<Opener>>,
    worker: OnceLock<Option<Worker>>,
}

impl FrameHint {
    /// `say` writes a line of the host's log.
    pub fn new(say: fn(&str)) -> FrameHint {
        Self::with(say, Box::new(open_service))
    }

    fn with(say: fn(&str), open: Opener) -> FrameHint {
        FrameHint { say, shared: Arc::default(), open: Mutex::new(Some(open)), worker: OnceLock::new() }
    }

    /// The calling thread saw the present succeed, `actual_ns` after the compositor's swap, against a refresh of
    /// `period_ns`. Only an explicit copy provides a swap-to-picture sample.
    pub fn report(&self, actual_ns: i64, period_ns: i64, copied: bool) {
        // SAFETY: gettid has no precondition.
        let reporter = unsafe { libc::syscall(libc::SYS_gettid) as i32 };
        self.send(Frame { copied, reporter, at_ns: crate::host::monotonic_ns() as i64, actual_ns, period_ns });
    }

    fn send(&self, frame: Frame) {
        if self.shared.closing.load(Ordering::Acquire) {
            return;
        }
        if let Some(w) = self.worker.get_or_init(|| self.start()) {
            let _ = w.frames.try_send(Some(frame));
        }
    }

    /// A thread of iOS's that carries the frame: it joins the guest's session at the next frame reported.
    pub fn add_guest(&self, tid: i32, compositor: bool) {
        if self.shared.closing.load(Ordering::Acquire) {
            return;
        }
        let mut guests = self.shared.guests.lock().unwrap_or_else(PoisonError::into_inner);
        // Frames stopped long ago, or never came.
        if guests.len() >= 2 * K_MAX_GUESTS {
            let app = guests.iter().position(|g| !g.1).unwrap_or(0);
            guests.remove(app);
        }
        guests.push((tid, compositor));
    }

    #[cfg(test)]
    pub(crate) fn pending_guests(&self) -> Vec<(i32, bool)> {
        self.shared.guests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    #[cfg(test)]
    pub(crate) fn is_closing(&self) -> bool {
        self.shared.closing.load(Ordering::Acquire)
    }

    fn start(&self) -> Option<Worker> {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner).take()?;
        let (frames, rx) = sync_channel(K_QUEUE);
        let (say, shared) = (self.say, Arc::clone(&self.shared));
        let spawned = std::thread::Builder::new().name(K_THREAD_NAME.into()).spawn(move || {
            work(say, &shared, &rx, open);
            *shared.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
            shared.done_changed.notify_all();
        });
        match spawned {
            Ok(_) => Some(Worker { frames }),
            Err(e) => {
                say(&format!("the frame hint: no thread for it: {e}"));
                None
            }
        }
    }

    /// Ends the sessions, for good: the return to One UI, or this process's end.
    pub fn close(&self) {
        self.shared.closing.store(true, Ordering::Release);
        let Some(Some(w)) = self.worker.get() else { return };
        // A full queue: the worker is at work, and sees `closing` at its next message.
        let _ = w.frames.try_send(None);
        let done = self.shared.done.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.shared.done_changed.wait_timeout_while(done, K_CLOSE_WAIT, |done| !*done);
    }
}

fn work(say: fn(&str), shared: &Shared, frames: &Receiver<Option<Frame>>, open: Opener) {
    let mut sessions = match open() {
        Ok(service) => Sessions::new(say, service, Box::new(Proc)),
        Err(why) => {
            say(&format!("the frame hint: none: {why}; the threads keep their own placement"));
            return;
        }
    };
    while let Ok(Some(f)) = frames.recv() {
        if shared.closing.load(Ordering::Acquire) {
            break;
        }
        for (tid, compositor) in std::mem::take(&mut *shared.guests.lock().unwrap_or_else(PoisonError::into_inner)) {
            sessions.add_guest(tid, compositor);
        }
        sessions.report(f.reporter, f.at_ns, f.actual_ns, f.period_ns, f.copied);
        if sessions.off {
            return;
        }
    }
    let open = sessions.session.is_some() || sessions.guest_session.is_some();
    sessions.close();
    if open {
        sessions.log("the sessions are closed");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    thread_local!(static LOG: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) });
    fn say(text: &str) {
        LOG.with(|l| l.borrow_mut().push(text.to_owned()));
    }
    fn logged(text: &str) -> usize {
        LOG.with(|l| l.borrow().iter().filter(|l| l.contains(text)).count())
    }

    /// The service and /proc in one.
    struct World {
        threads: Vec<Thread>,
        guests: Vec<(i32, &'static str)>,
        refuse_above: usize,
        cap: usize,
        set_threads: bool,
        unsupported: bool,
        dead: bool,
        raised: Vec<i32>,
        put_back: Vec<i32>,
        scans: usize,
        host_checks: usize,
        exit_after_scan: Option<i32>,
        on_refusal: Option<fn(&mut World)>,
        guest_reads: usize,
        made: Vec<Vec<i32>>,
        sets: Vec<(Session, Vec<i32>)>,
        targets: Vec<i64>,
        reports: Vec<i64>,
        closed: Vec<Session>,
        increases: usize,
    }

    impl World {
        fn set(&mut self, tid: i32, comm: &str, ticks: u64) {
            match self.threads.iter_mut().find(|t| t.tid == tid) {
                Some(t) => (t.comm, t.ticks) = (comm.into(), Some(ticks)),
                None => self.threads.push(Thread { tid, comm: comm.into(), ticks: Some(ticks), realtime: false }),
            }
            self.threads.sort_by_key(|t| t.tid);
        }
        fn run(&mut self, tid: i32, ticks: u64) {
            let t = self.threads.iter_mut().find(|t| t.tid == tid).unwrap();
            t.ticks = Some(t.ticks.unwrap() + ticks);
        }
        /// The count it advertises, and the most it takes.
        fn limit(&mut self, cap: usize, most: usize) {
            (self.cap, self.refuse_above) = (cap, most);
        }
        fn refuses(&mut self, count: usize) -> bool {
            if count <= self.refuse_above {
                return false;
            }
            if let Some(change) = self.on_refusal.take() {
                change(self);
            }
            true
        }
        fn asked(&self) -> Vec<usize> {
            self.made.iter().map(Vec::len).collect()
        }
    }

    #[derive(Clone)]
    struct Fake(Rc<RefCell<World>>);

    impl Service for Fake {
        fn describe(&self) -> String {
            "a test's service".into()
        }
        fn create(&mut self, tids: &[i32], target: i64) -> Result<Session, String> {
            let mut w = self.0.borrow_mut();
            w.targets.push(target);
            w.made.push(tids.to_vec());
            if w.refuses(tids.len()) || w.unsupported {
                return Err("error".into());
            }
            Ok(w.made.len())
        }
        fn update_target(&mut self, _: Session, target_ns: i64) -> bool {
            self.0.borrow_mut().targets.push(target_ns);
            true
        }
        fn report(&mut self, _: Session, _: i64, actual_ns: i64) {
            self.0.borrow_mut().reports.push(actual_ns);
        }
        fn close(&mut self, s: Session) {
            self.0.borrow_mut().closed.push(s);
        }
        fn has_set_threads(&self) -> bool {
            self.0.borrow().set_threads
        }
        fn set_threads(&mut self, s: Session, tids: &[i32]) -> Result<(), String> {
            let mut w = self.0.borrow_mut();
            w.sets.push((s, tids.to_vec()));
            if w.refuses(tids.len()) {
                return Err("error".into());
            }
            Ok(())
        }
        fn max_threads(&self) -> usize {
            self.0.borrow().cap
        }
        fn notify_increase(&mut self, _: Session) {
            self.0.borrow_mut().increases += 1;
        }
        fn unsupported(&self) -> Option<String> {
            self.0.borrow().unsupported.then(|| "no hint sessions".into())
        }
        fn is_dead(&self) -> bool {
            self.0.borrow().dead
        }
    }

    impl Process for Fake {
        fn threads(&mut self) -> Vec<Thread> {
            let mut w = self.0.borrow_mut();
            w.scans += 1;
            let raised = w.raised.clone();
            let snapshot =
                w.threads.iter().cloned().map(|t| Thread { realtime: raised.contains(&t.tid), ..t }).collect();
            if let Some(tid) = w.exit_after_scan.take() {
                w.threads.retain(|t| t.tid != tid);
            }
            snapshot
        }
        fn host_alive(&mut self, tid: i32) -> bool {
            let mut w = self.0.borrow_mut();
            w.host_checks += 1;
            w.threads.iter().any(|t| t.tid == tid)
        }
        fn thread(&mut self, tid: i32) -> Option<Thread> {
            let mut w = self.0.borrow_mut();
            w.guest_reads += 1;
            let realtime = w.raised.contains(&tid);
            let &(_, comm) = w.guests.iter().find(|g| g.0 == tid)?;
            Some(Thread { tid, comm: comm.into(), ticks: Some(0), realtime })
        }
        fn end_realtime(&mut self, tid: i32) {
            self.0.borrow_mut().put_back.push(tid);
        }
    }

    const REFRESH: i64 = 8_000_000;

    struct Rig {
        w: Rc<RefCell<World>>,
        hint: Sessions,
        now: i64,
        reporter: i32,
    }

    impl Rig {
        fn new(threads: &[(i32, &str)], reporter: i32) -> Rig {
            LOG.with(|l| l.borrow_mut().clear());
            let w = Rc::new(RefCell::new(World {
                threads: Vec::new(),
                guests: Vec::new(),
                refuse_above: usize::MAX,
                cap: 0,
                set_threads: true,
                unsupported: false,
                dead: false,
                raised: Vec::new(),
                put_back: Vec::new(),
                scans: 0,
                host_checks: 0,
                exit_after_scan: None,
                on_refusal: None,
                guest_reads: 0,
                made: Vec::new(),
                sets: Vec::new(),
                targets: Vec::new(),
                reports: Vec::new(),
                closed: Vec::new(),
                increases: 0,
            }));
            threads.iter().for_each(|(tid, comm)| w.borrow_mut().set(*tid, comm, 0));
            let hint = Sessions::new(say, Box::new(Fake(w.clone())), Box::new(Fake(w.clone())));
            Rig { w, hint, now: K_SECOND_NS, reporter }
        }
        fn hosts(tids: std::ops::RangeInclusive<i32>, reporter: i32) -> Rig {
            Rig::new(&tids.map(|t| (t, "host")).collect::<Vec<_>>(), reporter)
        }
        fn w(&self) -> std::cell::Ref<'_, World> {
            self.w.borrow()
        }
        fn wm(&self) -> std::cell::RefMut<'_, World> {
            self.w.borrow_mut()
        }
        /// A frame `after_ns` after the last one.
        fn frame(&mut self, after_ns: i64, actual_ns: i64) {
            self.now += after_ns;
            self.hint.report(self.reporter, self.now, actual_ns, REFRESH, true);
        }
        /// A frame with a scan.
        fn scan(&mut self) {
            self.frame(K_THREAD_REFRESH_NS, 5_000_000);
        }
        fn guest(&mut self, tid: i32, comm: &'static str, compositor: bool) {
            self.wm().guests.push((tid, comm));
            self.hint.add_guest(tid, compositor);
        }
        fn last_set(&self) -> Vec<i32> {
            let mut tids = self.w().sets.last().unwrap().1.clone();
            tids.sort_unstable();
            tids
        }
    }

    #[test]
    fn a_direct_present_informs_the_hal_without_claiming_a_copy_time() {
        let mut r = Rig::hosts(1..=3, 1);
        r.hint.report(r.reporter, r.now, 4_000_000, REFRESH, false);
        assert_eq!(r.w().reports, [4_000_000]);
        assert!(r.hint.times.is_empty());
        r.frame(REFRESH, 3_000_000);
        assert_eq!(r.hint.times, [3_000_000]);
    }

    #[test]
    fn a_frame_is_held_against_three_quarters_of_the_refresh() {
        let mut r = Rig::hosts(1..=3, 1);
        r.wm().cap = 2;
        r.frame(0, 5_000_000);
        assert_eq!(r.w().asked(), [3], "all the threads, whatever smaller count the service advertises");
        r.frame(K_IDLE_GAP_NS, 4_000_000);
        r.frame(K_IDLE_GAP_NS + 1, 4_000_000);
        r.frame(0, K_SECOND_NS);
        r.frame(0, 0);
        assert_eq!(r.w().targets, [6_000_000]);
        assert_eq!(r.w().reports, [5_000_000, 4_000_000, 12_000_000], "headroom after an idle gap alone");
        assert_eq!((r.w().increases, r.w().scans), (1, 1));
        r.scan();
        assert_eq!((r.w().scans, r.w().sets.len()), (2, 0), "the same threads change nothing");
        (0..4).for_each(|_| r.scan());
        assert_eq!(logged("against 6.00 ms; 3 + 0 threads"), 1);
        assert_eq!(logged("longest 5.0"), 1, "the log has the measured time");
        assert_eq!(logged("a test's service; the first session has 3 threads"), 1);
    }

    #[test]
    fn a_sparse_cadence_asks_for_headroom_once_it_picks_up() {
        let mut r = Rig::hosts(1..=1, 1);
        (0..6).for_each(|_| r.frame(100_000_000, 3_000_000));
        assert_eq!(r.w().increases, 0, "ten small updates a second ask for nothing");
        r.frame(8_000_000, 3_000_000);
        assert_eq!((r.w().increases, r.w().reports.last().copied()), (1, Some(12_000_000)));
        r.frame(8_000_000, 3_000_000);
        assert_eq!(r.w().increases, 1);
        // Frames that spent the interval drawing are no idle time.
        (0..6).for_each(|_| r.frame(100_000_000, 60_000_000));
        r.frame(8_000_000, 3_000_000);
        assert_eq!(r.w().increases, 1);
    }

    #[test]
    fn never_more_than_31_threads() {
        let mut r = Rig::hosts(101..=145, 130);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().asked(), [31]);
        assert_eq!((r.w().made[0][0], r.w().made[0][30]), (130, 131), "the reporter first");
        assert_eq!(logged("takes 31 of the 45 threads"), 1);
        (146..=150).for_each(|t| r.wm().set(t, "host", 0));
        r.scan();
        assert!(r.w().sets.is_empty(), "threads past the limit change nothing");
        r.wm().set(150, "gpu-service", 0);
        r.wm().set(151, "host", 0);
        r.scan();
        assert_eq!((r.w().sets[0].1.len(), r.w().sets[0].1[1]), (31, 150));
    }

    #[test]
    fn a_refusal_tries_the_advertised_count_then_halves() {
        let mut r = Rig::hosts(101..=146, 130);
        r.wm().limit(5, 5);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().asked(), [31, 5]);
        assert_eq!((r.w().made[1].len(), r.w().made[1][0]), (5, 130));
        (0..3).for_each(|_| r.scan());
        assert_eq!((r.w().made.len(), r.w().sets.len()), (2, 0), "not asked for again while the threads stand");

        let mut none = Rig::hosts(101..=110, 101);
        none.wm().refuse_above = 0;
        (0..4).for_each(|_| none.scan());
        assert_eq!(none.w().asked(), [10, 5, 3, 2, 1]);
        assert_eq!(logged("the session of 10 threads was refused (error)"), 1);
        none.wm().set(111, "host", 0);
        none.scan();
        assert_eq!((none.w().made.len(), logged("was refused")), (10, 1));
        assert!(!none.hint.off);
    }

    #[test]
    fn a_service_without_sessions_or_that_dies_is_the_end() {
        let mut r = Rig::hosts(1..=2, 1);
        r.wm().unsupported = true;
        r.guest(500, "WindowServer", true);
        (0..3).for_each(|_| r.scan());
        assert_eq!((r.w().asked(), r.w().scans), (vec![2, 1], 2));
        assert_eq!((logged("no hint sessions; no more hints"), logged("the frame hint")), (1, 1));

        let mut r = Rig::hosts(1..=2, 1);
        r.frame(0, 5_000_000);
        r.wm().dead = true;
        (0..3).for_each(|_| r.scan());
        assert!(r.hint.off && r.hint.session.is_none());
        assert_eq!((logged("died"), r.w().reports.len()), (1, 2));
    }

    #[test]
    fn without_set_threads_a_new_session_takes_the_old_ones_place() {
        let mut r = Rig::hosts(1..=3, 1);
        r.wm().set_threads = false;
        r.frame(0, 5_000_000);
        r.wm().set(4, "host", 0);
        r.scan();
        let w = r.w();
        assert_eq!((w.made.as_slice(), w.closed.as_slice()), (&[vec![1, 2, 3], vec![1, 2, 3, 4]][..], &[1][..]));
        assert!(w.sets.is_empty());
    }

    #[test]
    fn a_host_exit_after_the_scan_fills_the_slot_without_a_refusal_or_rescan() {
        let mut r = Rig::hosts(1..=2, 1);
        r.scan();
        (10..=42).for_each(|tid| r.wm().set(tid, "rvg-queue-7", 0));
        r.reporter = 42;
        r.wm().exit_after_scan = Some(42);
        r.scan();
        assert_eq!((r.w().scans, r.w().sets.len()), (2, 1));
        assert_eq!(r.last_set().len(), K_MAX_SESSION_THREADS);
        assert!(!r.last_set().contains(&42));
        let checked = r.w().host_checks;
        assert_eq!(checked, 2 + K_MAX_SESSION_THREADS + 1);
        r.scan();
        assert_eq!(r.w().host_checks, checked, "stable membership needs no extra liveness checks");
        r.wm().set_threads = false;
        r.wm().set(43, "gpu-service", 0);
        r.wm().exit_after_scan = Some(43);
        r.scan();
        assert!(r.w().closed.is_empty(), "keep the old session when only the newcomer exited");
        assert_eq!(r.w().asked(), [2]);
    }

    #[test]
    fn a_thread_that_ended_during_the_call_does_not_shrink_the_session() {
        let mut r = Rig::hosts(1..=4, 1);
        r.wm().refuse_above = 3;
        r.wm().on_refusal = Some(|w| w.threads.retain(|t| t.tid != 3));
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made, [vec![1, 2, 3, 4], vec![1, 2, 4]]);
        assert_eq!(logged("refused"), 0);
    }

    #[test]
    fn a_new_reporter_joins_a_capped_session_once() {
        let mut r =
            Rig::new(&[(101, "host"), (102, "host"), (103, "host"), (104, "host"), (105, "reims-vgpu.wind")], 101);
        r.wm().limit(3, 3);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made[1], [101, 105, 102]);
        r.reporter = 104;
        r.frame(K_SECOND_NS, 5_000_000);
        assert!(r.w().sets.is_empty(), "a handoff waits for the scan");
        r.scan();
        assert_eq!(r.w().sets[0].1, [104, 105, 101]);
        r.wm().refuse_above = 0;
        r.reporter = 103;
        (0..4).for_each(|_| r.scan());
        assert_eq!(
            (r.w().sets.len(), r.w().closed.len()),
            (2, 0),
            "a refused one keeps the session, and is not retried"
        );
    }

    #[test]
    fn thread_names_have_their_rank() {
        use ThreadKind::{Frame, Host, Library, Vgpu, Window};
        for (comm, kind) in [
            ("reims-vgpu.wind", Window),
            ("m2v-submit-0", Frame),
            ("m2v-complete", Frame),
            ("gpu-service", Frame),
            ("scanout-link", Frame),
            ("display-link-rx", Frame),
            ("rvg-control", Vgpu(VgpuRole::Control)),
            ("rgfx-ctrl", Vgpu(VgpuRole::Control)),
            ("rvg-refresh", Vgpu(VgpuRole::Control)),
            ("rgfx-vbl", Vgpu(VgpuRole::Control)),
            ("rgfx-ring0", Vgpu(VgpuRole::Control)),
            ("rvg-ring0-2", Vgpu(VgpuRole::Control)),
            ("reims-vgpu.rt-h", Vgpu(VgpuRole::Control)),
            ("rvg-lane-0x1000", Vgpu(VgpuRole::Lane)),
            ("rgfx-lane-ui", Vgpu(VgpuRole::Lane)),
            ("rgfx-lane-app", Vgpu(VgpuRole::Lane)),
            ("rgfx-q-ui", Vgpu(VgpuRole::Lane)),
            ("rvg-queue-0", Vgpu(VgpuRole::Queue)),
            ("rvg-queue", Vgpu(VgpuRole::Queue)),
            ("rgfx-q-app", Vgpu(VgpuRole::Queue)),
            ("rvg-helper", Vgpu(VgpuRole::Other)),
            ("rvg-surfaces-0", Vgpu(VgpuRole::Other)),
            ("rvg-views-0", Vgpu(VgpuRole::Other)),
            ("rvg-views-12", Vgpu(VgpuRole::Other)),
            ("rvg-into-pages-", Vgpu(VgpuRole::Other)),
            ("reims-vgpu.page", Vgpu(VgpuRole::Other)),
            ("ImageReader-117", Vgpu(VgpuRole::Other)),
            ("mali-event-hand", Vgpu(VgpuRole::Other)),
            ("rvg-views-age", Library),
            ("rvg-views-let-g", Library),
            ("rvg-views-", Library),
            ("rvg-views-0a", Library),
            ("rgfx-q-bg", Library),
            ("rgfx-lane-bg", Library),
            ("rvg-compile-0", Library),
            ("rvg-queues", Library),
            ("reims-vgpu.grap", Library),
            (K_THREAD_NAME, Library),
            ("ikernel-gpuhost", Host),
        ] {
            assert_eq!(classify(comm), kind, "{comm}");
        }
    }

    #[test]
    fn no_import_workers_and_fresh_other_outrank_sleeping_queues_under_31_cap() {
        let mut r = Rig::new(
            &[
                (10, "display-link-rx"),
                (11, "reims-vgpu.wind"),
                (12, "m2v-submit"),
                (13, "m2v-complete"),
                (14, "gpu-service"),
                (15, "display-link"),
                (16, "rvg-control"),
                (110, "ImageReader-117"),
                (115, "mali-event-hand"),
            ],
            10,
        );
        (200..230).for_each(|t| r.wm().set(t, &format!("rvg-queue-{}", t - 200), 10));
        r.frame(0, 5_000_000);
        let first = r.w().made[0].clone();
        assert_eq!(first.len(), 31);
        assert!(first.contains(&221) && !first.contains(&222));

        // Lazily spawned 0-tick no-import workers and replacement ImageReader outrank sleeping queues.
        for (tid, comm, ticks) in [
            (5001, "reims-vgpu.rt-h", 0),
            (5002, "rvg-into-pages-", 0),
            (5003, "reims-vgpu.page", 0),
            (5004, "reims-vgpu.page", 0),
            (5005, "rvg-views-0", 0),
            (5006, "ImageReader-118", 0),
            (5007, "rvg-views-age", 50),
            (5008, "rvg-views-let-g", 50),
        ] {
            r.wm().set(tid, comm, ticks);
        }
        r.scan();
        let after_spawn = r.last_set();
        assert_eq!((r.w().sets.len(), after_spawn.len()), (1, 31));
        assert!([16, 110, 115, 5001, 5002, 5003, 5004, 5005, 5006].iter().all(|t| after_spawn.contains(t)));
        assert!(!after_spawn.contains(&5007) && !after_spawn.contains(&5008) && !after_spawn.contains(&221));

        // Idle stability: 0-tick and 1-tick noise on evicted queues cause zero setThreads churn.
        r.scan();
        (215..230).for_each(|t| r.wm().run(t, 1));
        r.scan();
        assert_eq!(r.w().sets.len(), 1);

        // Fresh foreground lanes evict remaining sleeping queues before held Control/Other workers.
        r.wm().set(5101, "rvg-lane-0x1000", 0);
        r.wm().set(5102, "rvg-lane-0x2000", 0);
        r.scan();
        let after_lanes = r.last_set();
        assert_eq!(r.w().sets.len(), 2);
        assert!([5001, 5002, 5003, 5005, 5006, 5101, 5102].iter().all(|t| after_lanes.contains(t)));

        // Same-TID recycled 0-tick Other respawn promotes over sleeping queues without needing >= 2 ticks.
        r.wm().set(229, "ImageReader-119", 0);
        r.scan();
        let after_recycle = r.last_set();
        assert_eq!(r.w().sets.len(), 3);
        assert!([229, 5001, 5002].iter().all(|t| after_recycle.contains(t)));

        // When no sleeping queue remains under a tight cap, a fresh 0-tick Other does not displace held Other.
        let mut tight = Rig::new(
            &[
                (10, "display-link-rx"),
                (11, "reims-vgpu.wind"),
                (12, "m2v-submit"),
                (13, "m2v-complete"),
                (14, "gpu-service"),
                (15, "display-link"),
                (16, "rvg-control"),
                (110, "ImageReader-117"),
            ],
            10,
        );
        tight.wm().limit(8, 8);
        tight.frame(0, 5_000_000);
        assert_eq!(tight.w().made[0].len(), 8);
        tight.wm().set(5003, "reims-vgpu.page", 0);
        tight.scan();
        assert_eq!(tight.hint.tids.len(), 8);
        assert!(tight.hint.tids.contains(&16) && tight.hint.tids.contains(&110) && !tight.hint.tids.contains(&5003));
        let sets_after = tight.w().sets.len();
        tight.scan();
        assert_eq!(tight.w().sets.len(), sets_after, "unadmitted Other must not churn at idle");
    }

    #[test]
    fn background_threads_are_in_no_session() {
        let mut r = Rig::new(&[(1, "host"), (2, "rvg-compile-0"), (3, "rgfx-q-bg"), (4, "m2v-submit")], 1);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made, [vec![1, 4]]);
        r.wm().set(5, "rgfx-lane-bg", 0);
        r.scan();
        assert!(r.w().sets.is_empty());
    }

    #[test]
    fn a_capped_session_takes_the_frames_threads_first() {
        let mut r = Rig::new(
            &[
                (1, "host"),
                (2, "host"),
                (3, "m2v-submit"),
                (4, "rgfx-ctrl"),
                (5, "gpu-service"),
                (6, "scanout-link"),
                (7, "gpu-service"),
                (8, "m2v-complete"),
                (9, "reims-vgpu.wind"),
            ],
            7,
        );
        r.wm().limit(7, 7);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made[1], [7, 9, 3, 5, 6, 8, 4]);
    }

    #[test]
    fn active_threads_take_the_places_of_sleeping_queues() {
        let mut r = Rig::new(
            &[
                (10, "display-link-rx"),
                (11, "reims-vgpu.wind"),
                (12, "m2v-submit"),
                (13, "m2v-complete"),
                (14, "gpu-service"),
                (15, "display-link"),
                (16, "rvg-control"),
            ],
            10,
        );
        (90..94).for_each(|t| r.wm().set(t, &format!("rvg-compile-{}", t - 90), 50));
        (100..130).for_each(|t| r.wm().set(t, &format!("rvg-queue-{}", t - 100), t as u64));
        r.frame(0, 5_000_000);
        let first = r.w().made[0].clone();
        assert_eq!(first.len(), 31);
        assert!(first.contains(&16) && first.contains(&123) && !first.contains(&124) && !first.contains(&90));
        for _ in 0..2 {
            (125..130).for_each(|t| r.wm().run(t, 1));
            r.scan();
        }
        assert!(r.w().sets.is_empty(), "a tick's rounding is no activity");
        r.wm().run(128, 12);
        for (tid, comm, ticks) in [
            (4201, "rvg-lane-0x1000", 18),
            (4202, "rvg-lane-0x2000", 20),
            (4203, "rvg-ring0-1", 7),
            (4204, "rvg-lane-3", 0),
        ] {
            r.wm().set(tid, comm, ticks);
        }
        r.scan();
        let active = r.last_set();
        assert_eq!((r.w().sets.len(), active.len()), (1, 31));
        assert!((10..=16).chain([128, 4201, 4202, 4203, 4204]).all(|t| active.contains(&t)), "{active:?}");
        assert!(!active.contains(&124));
        // The frames end.
        r.scan();
        (120..=124).for_each(|t| r.wm().run(t, 1));
        r.scan();
        assert_eq!(r.w().sets.len(), 1, "a pause moves nothing");
    }

    #[test]
    fn the_last_place_goes_to_whoever_runs() {
        let mut r = Rig::new(
            &[
                (10, "gpu-service"),
                (11, "reims-vgpu.wind"),
                (12, "m2v-submit"),
                (13, "m2v-complete"),
                (14, "scanout-link"),
                (150, "rvg-control"),
                (200, "rvg-queue-0"),
                (3500, "rvg-queue-1"),
                (3600, "rvg-helper"),
                (3700, "rvg-lane-1"),
            ],
            10,
        );
        for (tid, comm, ticks) in [(150, "rvg-control", 50), (200, "rvg-queue-0", 50), (3500, "rvg-queue-1", 50)] {
            r.wm().set(tid, comm, ticks);
        }
        r.wm().limit(6, 6);
        let core = |last: i32| vec![10, 11, 12, 13, 14, last];
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made[1], core(150));
        r.wm().run(3700, 10);
        r.scan();
        assert_eq!(r.last_set(), core(3700));
        r.scan();
        assert_eq!(r.w().sets.len(), 1, "an idle control thread does not take it back");
        r.wm().run(3600, 15);
        r.scan();
        assert_eq!(r.last_set(), core(3600));
        // Ids given to new threads: their own ticks count, and one is too few.
        r.wm().set(200, "rvg-queue-0", 1);
        r.scan();
        assert_eq!(r.w().sets.len(), 2);
        r.wm().set(3500, "rvg-queue-1", 3);
        r.scan();
        assert_eq!(r.last_set(), core(3500));
        // A sample that was missed is no activity when it is back.
        let n = r.w().threads.iter().position(|t| t.tid == 200).unwrap();
        r.wm().threads[n].ticks = None;
        r.scan();
        r.wm().threads[n].ticks = Some(1);
        r.scan();
        assert_eq!(r.w().sets.len(), 3);
        assert_eq!(r.w().made.len(), 2);
    }

    #[test]
    fn a_refused_rotation_keeps_the_sessions_size() {
        let mut r = Rig::new(&[(10, "gpu-service"), (11, "reims-vgpu.wind"), (12, "rvg-control")], 10);
        (100..=130).for_each(|t| r.wm().set(t, "rvg-queue-1", 10));
        r.frame(0, 5_000_000);
        assert_eq!(r.w().asked(), [31]);
        r.wm().refuse_above = 16;
        r.wm().run(129, 12);
        r.wm().run(130, 12);
        r.scan();
        assert_eq!((r.w().sets.len(), r.w().sets[0].1.len(), r.w().closed.len()), (1, 31, 0));
        assert_eq!(logged("was refused"), 1);
        r.wm().refuse_above = usize::MAX;
        r.wm().run(130, 12);
        r.scan();
        assert!(r.last_set().contains(&130) && r.last_set().len() == 31);
    }

    #[test]
    fn a_thread_made_realtime_is_put_back_and_ends_the_hints() {
        let mut r = Rig::hosts(1..=3, 1);
        r.frame(0, 5_000_000);
        r.wm().raised = vec![2];
        r.scan();
        r.scan();
        assert_eq!((r.w().put_back.clone(), r.w().closed.clone()), (vec![2], vec![1]));
        assert!(r.hint.off && logged("made 1 of our threads realtime") == 1);

        // iOS's own realtime thread is not the session's doing, one that turns realtime in it is.
        let mut r = Rig::hosts(1..=1, 1);
        r.wm().raised = vec![500];
        r.guest(500, "WindowServer", true);
        r.guest(501, "app", false);
        r.scan();
        r.scan();
        assert!(!r.hint.off);
        r.wm().raised.push(501);
        r.scan();
        assert_eq!(r.w().put_back, [501]);
        assert!(r.hint.off);
    }

    #[test]
    fn ios_threads_have_a_session_of_their_own() {
        let mut r = Rig::hosts(101..=102, 101);
        r.guest(500, "WindowServer", true);
        r.guest(501, "SpringBoard", false);
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made, [vec![101, 102], vec![500, 501]]);
        assert_eq!((r.w().reports.clone(), r.w().targets.clone()), (vec![5_000_000; 2], vec![6_000_000; 2]));
        let reads = r.w().guest_reads;
        (0..5).for_each(|_| r.frame(8_000_000, 5_000_000));
        assert_eq!(r.w().guest_reads, reads, "not read at each frame");
        // Another thread has the id now.
        r.wm().guests[0].1 = "other";
        r.scan();
        assert_eq!(r.w().sets, [(2, vec![501])]);
        r.wm().guests.clear();
        r.scan();
        assert_eq!(r.w().closed, [2], "with none left their session closes");
        assert_eq!(r.hint.session, Some(1));
    }

    #[test]
    fn guest_exits_during_create_and_set_retry_all_survivors_before_the_size_limit() {
        let mut r = Rig::hosts(101..=101, 101);
        r.guest(400, "backboardd", true);
        r.guest(500, "SpringBoard", false);
        (501..=508).for_each(|tid| r.guest(tid, "app", false));
        r.wm().limit(5, 9);
        r.wm().on_refusal = Some(|w| w.guests.retain(|g| g.0 != 508));
        r.scan();
        assert_eq!(r.w().asked(), [1, 10, 9]);
        assert_eq!(r.hint.guest_tids, [400, 500, 501, 502, 503, 504, 505, 506, 507]);
        assert_eq!(r.w().targets, [6_000_000; 3]);

        r.guest(508, "DyingApp", false);
        r.guest(509, "LiveApp", false);
        r.wm().limit(5, 10);
        r.wm().on_refusal = Some(|w| w.guests.retain(|g| g.0 != 508));
        r.frame(REFRESH, 5_000_000);
        assert_eq!(r.w().sets.len(), 2);
        assert_eq!(r.last_set(), [400, 500, 501, 502, 503, 504, 505, 506, 507, 509]);
        r.guest(510, "BriefApp", false);
        r.wm().on_refusal = Some(|w| w.guests.retain(|g| g.0 != 510));
        r.frame(REFRESH, 5_000_000);
        r.scan();
        assert_eq!(r.w().sets.len(), 3, "survivors already hold the session");
        assert_eq!(logged("refused"), 0);
    }

    #[test]
    fn replacing_a_guest_session_rechecks_names_and_keeps_the_old_one_until_success() {
        let mut r = Rig::hosts(101..=101, 101);
        r.wm().set_threads = false;
        r.guest(400, "backboardd", true);
        r.guest(500, "SpringBoard", false);
        r.guest(501, "First", false);
        r.guest(502, "Second", false);
        r.scan();

        r.guest(503, "LiveApp", false);
        r.guest(504, "Exiting", false);
        r.wm().limit(2, 5);
        r.wm().on_refusal = Some(|w| {
            assert!(w.closed.is_empty());
            w.guests.iter_mut().find(|g| g.0 == 504).unwrap().1 = "Reused";
        });
        r.frame(REFRESH, 5_000_000);
        assert_eq!(r.w().asked(), [1, 4, 6, 5]);
        assert_eq!(r.hint.guest_tids, [400, 500, 501, 502, 503]);
        assert_eq!(r.w().closed, [2]);
        assert!(r.w().sets.is_empty());
        r.hint.close();
        assert_eq!(r.w().closed, [2, 1, 4]);
    }

    #[test]
    fn only_a_change_inside_the_31_requested_guest_ids_retries_at_full_size() {
        for (exited, expected) in [(500, vec![1, 31, 5]), (539, vec![1, 31, 31, 5])] {
            let mut r = Rig::hosts(101..=101, 101);
            (500..=539).for_each(|tid| r.guest(tid, "app", false));
            r.wm().limit(5, 5);
            r.wm().on_refusal = Some(if exited == 500 {
                |w| w.guests.retain(|g| g.0 != 500)
            } else {
                |w| w.guests.retain(|g| g.0 != 539)
            });
            r.scan();
            assert_eq!(r.w().guest_reads, 40 * 3, "one add and two checks per guest");
            r.scan();
            assert_eq!(r.w().asked(), expected);
            assert!(!r.hint.guest_asked.contains(&exited));
            assert!(!r.hint.guest_tids.contains(&exited));
        }
    }

    #[test]
    fn losing_the_last_guest_on_a_refusal_closes_only_its_session() {
        let mut r = Rig::hosts(1..=1, 1);
        r.scan();
        r.wm().refuse_above = 0;
        r.guest(600, "SoleApp", false);
        r.wm().on_refusal = Some(|w| w.guests.clear());
        r.scan();
        assert!(r.hint.guest_session.is_none() && r.w().closed.is_empty());
        r.wm().refuse_above = 1;
        r.guest(601, "Reopened", false);
        r.scan();
        let old = r.hint.guest_session.unwrap();
        r.wm().set_threads = false;
        r.guest(602, "NewApp", false);
        r.wm().on_refusal = Some(|w| w.guests.clear());
        r.scan();
        assert_eq!(r.w().closed, [old]);
        assert!(r.hint.guest_tids.is_empty() && r.hint.guest_asked.is_empty());
        assert_eq!(r.hint.session, Some(1));
        assert_eq!(logged("refused"), 0);
    }

    #[test]
    fn the_retry_scan_also_stops_a_session_that_raised_a_guest_to_realtime() {
        let mut r = Rig::hosts(1..=1, 1);
        r.guest(500, "app", false);
        r.scan();
        r.guest(501, "new", false);
        r.wm().refuse_above = 1;
        r.wm().on_refusal = Some(|w| w.raised.push(500));
        r.scan();
        assert!(r.hint.off);
        assert_eq!(r.w().put_back, [500]);
        assert_eq!(r.w().closed, [1, 2]);
        assert_eq!(r.w().sets.len(), 1);
    }

    #[test]
    fn a_small_session_of_ios_threads_follows_their_rank() {
        let mut r = Rig::hosts(101..=101, 101);
        r.wm().refuse_above = 1;
        for (tid, comm) in [(500, "app"), (501, "SpringBoard"), (502, "app")] {
            r.guest(tid, comm, false);
        }
        r.frame(0, 5_000_000);
        assert_eq!(r.w().made, [vec![101], vec![500, 501, 502], vec![501, 502], vec![501]]);
        assert_eq!(logged("a session of 1 of iOS's 3 threads"), 1);
        r.guest(502, "app", true);
        r.frame(8_000_000, 5_000_000);
        assert_eq!(r.last_set(), [502], "the compositor's goes first once it is known");
        r.hint.add_guest(502, false);
        assert!(!r.hint.guests_changed, "and stays the compositor's");

        let mut none = Rig::hosts(101..=101, 101);
        none.guest(500, "app", false);
        none.frame(0, 5_000_000);
        none.wm().refuse_above = 0;
        none.guest(501, "app", false);
        (0..3).for_each(|_| none.scan());
        assert_eq!(none.w().sets.len(), 2, "refused down to one, not asked for again");
        assert_eq!((none.hint.guest_tids.clone(), logged("iOS's 2 threads were refused (error)")), (vec![500], 1));
    }

    #[test]
    fn the_newest_springboard_stays_among_many_apps() {
        let mut r = Rig::hosts(101..=101, 101);
        r.guest(499, "WindowServer", true);
        r.guest(500, "SpringBoard", false);
        r.guest(501, "SpringBoard", false);
        (502..540).for_each(|t| r.guest(t, "app", false));
        r.frame(0, 5_000_000);
        let chosen = r.w().made[1].clone();
        assert_eq!(chosen.len(), 31);
        assert!([499, 501, 511, 539].iter().all(|t| chosen.contains(t)));
        assert!(!chosen.contains(&500) && !chosen.contains(&510));
        (540..660).for_each(|t| r.guest(t, "app", false));
        assert_eq!(r.hint.guests.len(), K_MAX_GUESTS);
        r.frame(8_000_000, 5_000_000);
        assert!([499, 501, 659].iter().all(|t| r.last_set().contains(t)));
    }

    #[test]
    fn stat_lines() {
        let line = |comm: &str, times: &str| format!("42 ({comm}) S 1 1 1 0 -1 0 0 0 0 0 {times} 0 0 20 0 60 0\n");
        assert_eq!(parse_stat(&line("rvg-lane-0x1000", "18 7")), Some(("rvg-lane-0x1000", 25, false)));
        assert_eq!(parse_stat(&line("rvg (lane) )x(", "40 2")), Some(("rvg (lane) )x(", 42, false)));
        assert_eq!(parse_stat(&line("x", "18446744073709551612 10")), Some(("x", u64::MAX, false)));
        for bad in ["10 no-parens S 1", "10 )x( S 1 1 1 0 -1 0 0 0 0 0 1 2", "10 (short) S 1 1 1 0 -1 0 0 0 0 0 1\n2"] {
            assert_eq!(parse_stat(bad), None, "{bad}");
        }
        assert_eq!(parse_stat(&line("neg", "-1 2")), None);
        assert_eq!(parse_stat("10 (nospace)S 1 1 1 0 -1 0 0 0 0 0 1 2"), None);
        // The policy, field 41.
        let policy = |p: &str| format!("1 (x) S {}{p} 0 0", "1 ".repeat(37));
        assert_eq!(parse_stat(&policy("0")).unwrap().2, false);
        assert_eq!(parse_stat(&policy("1")).unwrap().2, true);
        let me = Proc.threads();
        // SAFETY: gettid has no precondition.
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        assert!(me.iter().any(|t| t.tid == tid && t.ticks.is_some() && !t.realtime));
        assert!(Proc.host_alive(tid));
        assert!(!Proc.host_alive(0));
        // Outside the Linux PID range. Exercise the missing task paths without racing thread teardown.
        assert!(!Proc.host_alive(i32::MAX));
        assert!(read_thread("/proc/self/task", i32::MAX).is_none());
        assert_eq!(Proc.thread(tid).map(|t| t.tid), Some(tid));
        assert!(Proc.thread(-1).is_none());
    }

    #[test]
    fn reports_go_as_often_as_the_hal_asked() {
        let mut p = Pace::default();
        let every = 16_000_000;
        let mut sent = Vec::new();
        for i in 1..=8 {
            sent.push(p.add(i * 8_000_000, 5_000_000, 6_000_000, every).map_or(0, |f| f.len()));
        }
        assert_eq!(sent.iter().sum::<usize>() + p.waiting.len(), 8, "none is lost");
        assert!(sent.contains(&0) && sent.iter().any(|&n| n > 1), "{sent:?}");
        // Over the target: at once, with those waiting.
        let waiting = p.waiting.len();
        assert_eq!(p.add(72_000_000, 9_000_000, 6_000_000, every).unwrap().len(), waiting + 1);
        // A HAL that asks for every frame gets every frame.
        let mut each = Pace::default();
        assert!((1..9).all(|i| each.add(i * 8_000_000, 5_000_000, 6_000_000, 0).is_some()));
    }

    // ---- the worker ----

    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn say_shared(text: &str) {
        SAID.lock().unwrap().push(text.to_owned());
    }
    static EVENTS: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());

    /// A service whose calls take as long as the test holds `gate`.
    struct Slow {
        gate: Arc<Mutex<()>>,
        called: std::sync::mpsc::Sender<()>,
    }
    impl Service for Slow {
        fn describe(&self) -> String {
            "slow".into()
        }
        fn create(&mut self, _: &[i32], _: i64) -> Result<Session, String> {
            let _ = self.called.send(());
            let _g = self.gate.lock().unwrap();
            EVENTS.lock().unwrap().push("create");
            Ok(1)
        }
        fn update_target(&mut self, _: Session, _: i64) -> bool {
            true
        }
        fn report(&mut self, _: Session, _: i64, _: i64) {}
        fn close(&mut self, _: Session) {
            EVENTS.lock().unwrap().push("close");
        }
        fn has_set_threads(&self) -> bool {
            true
        }
        fn set_threads(&mut self, _: Session, _: &[i32]) -> Result<(), String> {
            Ok(())
        }
    }

    #[test]
    fn a_frame_never_waits_and_close_ends_the_sessions() {
        let gate = Arc::new(Mutex::new(()));
        let (called, calls) = std::sync::mpsc::channel();
        let slow = Slow { gate: Arc::clone(&gate), called };
        let hint = FrameHint::with(say_shared, Box::new(move || Ok(Box::new(slow))));
        let held = gate.lock().unwrap();
        hint.report(5_000_000, REFRESH, true);
        calls.recv().unwrap();
        // The service hangs: more frames than the queue holds still return.
        (0..4 * K_QUEUE).for_each(|_| hint.report(5_000_000, REFRESH, true));
        drop(held);
        hint.close();
        assert_eq!(*EVENTS.lock().unwrap(), ["create", "close"]);
        hint.report(5_000_000, REFRESH, true);
        hint.close();
        assert_eq!(EVENTS.lock().unwrap().len(), 2, "closed for good");

        // No service: one line, and a close that does not wait.
        let none = FrameHint::with(say_shared, Box::new(|| Err("nobody".into())));
        none.close();
        let none = FrameHint::with(say_shared, Box::new(|| Err("nobody".into())));
        (0..3).for_each(|_| none.report(5_000_000, REFRESH, true));
        none.close();
        let said = SAID.lock().unwrap();
        assert_eq!(said.iter().filter(|l| l.contains("none: nobody")).count(), 1);
    }
}
