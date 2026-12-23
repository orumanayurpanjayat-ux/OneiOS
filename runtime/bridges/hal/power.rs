// SPDX-License-Identifier: MIT
//! The vendor's power HAL, for performance hint sessions only: `android.hardware.power.IPower/default` and the
//! `IPowerHintSession` it makes (version 2 and later). Android's `performance_hint` service is a thin layer over it in
//! system_server, which an iOS session stops; what that layer checks is checked here.
//!
//! The method codes and parcels are those of the frozen AIDL of each version (AOSP hardware/interfaces,
//! power/aidl/aidl_api/android.hardware.power/1 to 5): version 2 brought the sessions, 4 `setThreads`, 5 three more
//! fields of a `WorkDuration`. `setMode` and `setBoost` are never called.
//!
//! No list of threads leaves here that is empty, longer than [`MAX_THREADS`], names a thread twice, or names one that is
//! not alive and this session's: one vendor's HAL copies the ids into a field of 128 bytes without looking at their
//! count, and 45 of them brought the kernel down (iDroid #983).

use super::{aidl, error_text, parcel, Hal, Parcel};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub const POWER: &str = "android.hardware.power.IPower";
pub const POWER_INSTANCE: &str = "android.hardware.power.IPower/default";
pub const HINT_SESSION: &str = "android.hardware.power.IPowerHintSession";

// IPower
pub const CREATE_HINT_SESSION: u32 = 5; // createHintSession(int tgid, int uid, int[] threadIds, long ns): version 2
pub const PREFERRED_RATE: u32 = 6; // getHintSessionPreferredRate(): long: version 2
                                   // IPowerHintSession
pub const UPDATE_TARGET: u32 = 1; // oneway updateTargetWorkDuration(long)
pub const REPORT_ACTUAL: u32 = 2; // oneway reportActualWorkDuration(WorkDuration[])
pub const CLOSE: u32 = 5; // oneway close()
pub const SET_THREADS: u32 = 7; // setThreads(int[]): version 4

/// One 32-bit count and up to 31 thread IDs fit in 128 bytes.
pub const MAX_THREADS: usize = 31;
/// The most frames one report carries.
pub const MAX_REPORTS: usize = 32;

/// The line of /proc/PID/cgroup that names the cgroup v2 path: the session's processes share one.
fn cgroup(pid: &str) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    text.lines().find(|l| l.starts_with("0::")).map(str::to_owned)
}

/// Whether `tid` is a live thread of this process or of another one of the session.
fn ours(tid: i32) -> bool {
    if tid <= 0 {
        return false;
    }
    if std::path::Path::new(&format!("/proc/self/task/{tid}")).exists() {
        return true;
    }
    cgroup(&tid.to_string()).is_some_and(|c| cgroup("self") == Some(c))
}

/// The one gate every list of threads goes through. Err: a negative errno.
fn checked(tids: &[i32], ours: impl Fn(i32) -> bool) -> Result<&[i32], i32> {
    if tids.is_empty() || (1..tids.len()).any(|i| tids[..i].contains(&tids[i])) {
        return Err(-libc::EINVAL);
    }
    if tids.len() > MAX_THREADS {
        return Err(-libc::E2BIG);
    }
    if !tids.iter().all(|&t| ours(t)) {
        return Err(-libc::ESRCH);
    }
    Ok(tids)
}

fn put_tids(p: &mut Parcel, tids: &[i32]) {
    p.put_i32(tids.len() as i32);
    tids.iter().for_each(|&t| p.put_i32(t));
}

/// The HAL, found and able to make sessions.
pub struct PowerHal {
    hal: Hal,
    dead: Arc<AtomicBool>,
    preferred_rate_ns: i64,
}

/// One hint session. Nothing closes it but [`PowerHal::close`]; when this process ends, the driver drops its
/// reference, and with it the HAL's object.
#[derive(Debug, PartialEq, Eq)]
pub struct HintSession(u32);

impl PowerHal {
    /// Looks it up without waiting. Err: why there are no hint sessions, for the log.
    pub fn open(device: Option<&str>) -> Result<PowerHal, String> {
        let dead = Arc::new(AtomicBool::new(false));
        let mark = Arc::clone(&dead);
        let death = Box::new(move |_| mark.store(true, Ordering::Release));
        let hal = Hal::open_with(device, POWER_INSTANCE, POWER, Some(death))?;
        if hal.version() < 2 {
            return Err(format!("{POWER_INSTANCE} is version {}, and hint sessions are version 2's", hal.version()));
        }
        let rate = hal.call(PREFERRED_RATE, &parcel(POWER), |r| Ok(r.i64()));
        let preferred_rate_ns = match rate {
            Ok(ns) if ns >= 0 => ns,
            Ok(ns) => return Err(format!("{POWER_INSTANCE} has no hint sessions (preferred rate {ns})")),
            Err(rc) => return Err(format!("{POWER_INSTANCE} has no hint sessions ({})", error_text(rc))),
        };
        // Already dead: the calls fail, and say so.
        let _ = hal.conn.watch(hal.handle, 1);
        Ok(PowerHal { hal, dead, preferred_rate_ns })
    }

    pub fn version(&self) -> i32 {
        self.hal.version()
    }
    /// How often it wants reports.
    pub fn preferred_rate_ns(&self) -> i64 {
        self.preferred_rate_ns
    }
    /// Its process died: no call is worth making.
    pub fn is_dead(&self) -> bool {
        self.dead.load(Ordering::Acquire)
    }
    pub fn has_set_threads(&self) -> bool {
        self.version() >= 4
    }

    /// A session of `tids`, whose work is to take `target_ns`. -EPROTO: none was made.
    pub fn create_session(&self, tids: &[i32], target_ns: i64) -> Result<HintSession, i32> {
        self.create_for(tids, target_ns, ours)
    }

    fn create_for(&self, tids: &[i32], target_ns: i64, ours: impl Fn(i32) -> bool) -> Result<HintSession, i32> {
        let tids = checked(tids, ours)?;
        let mut p = parcel(POWER);
        p.put_i32(std::process::id() as i32);
        // SAFETY: getuid has no precondition.
        p.put_i32(unsafe { libc::getuid() } as i32);
        put_tids(&mut p, tids);
        p.put_i64(target_ns);
        self.hal.call(CREATE_HINT_SESSION, &p, |r| aidl::take_handle(&self.hal.conn, r)).map(HintSession)
    }

    fn oneway(&self, s: &HintSession, code: u32, p: &Parcel) -> Result<(), i32> {
        if self.is_dead() {
            return Err(-libc::EPIPE);
        }
        self.hal.conn.oneway(s.0, code, p)
    }

    pub fn update_target(&self, s: &HintSession, target_ns: i64) -> Result<(), i32> {
        let mut p = parcel(HINT_SESSION);
        p.put_i64(target_ns);
        self.oneway(s, UPDATE_TARGET, &p)
    }

    /// Frames' times, oldest first: when each ended (CLOCK_MONOTONIC) and how long it took. Like Android's own call for
    /// a time without parts, it counts as the CPU's. More than [`MAX_REPORTS`]: the newest.
    pub fn report(&self, s: &HintSession, frames: &[(i64, i64)]) -> Result<(), i32> {
        let frames = &frames[frames.len().saturating_sub(MAX_REPORTS)..];
        let mut p = parcel(HINT_SESSION);
        p.put_i32(frames.len() as i32);
        for &(at_ns, actual_ns) in frames {
            p.put_parcelable(|p| {
                p.put_i64(at_ns);
                p.put_i64(actual_ns);
                if self.version() >= 5 {
                    p.put_i64(0); // workPeriodStartTimestampNanos: not known
                    p.put_i64(actual_ns); // cpuDurationNanos
                    p.put_i64(0); // gpuDurationNanos
                }
            });
        }
        self.oneway(s, REPORT_ACTUAL, &p)
    }

    /// Other threads for a session. -ENOSYS before version 4: close it and make another.
    pub fn set_threads(&self, s: &HintSession, tids: &[i32]) -> Result<(), i32> {
        if !self.has_set_threads() {
            return Err(-libc::ENOSYS);
        }
        let mut p = parcel(HINT_SESSION);
        put_tids(&mut p, checked(tids, ours)?);
        self.hal.conn.call_void(s.0, SET_THREADS, &p).map_err(|e| e.rc)
    }

    /// Ends a session and gives back the reference to it.
    pub fn close(&self, s: HintSession) {
        let _ = self.oneway(&s, CLOSE, &parcel(HINT_SESSION));
        self.hal.conn.release(s.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_of_threads_is_short_unique_and_ours() {
        let all = |_| true;
        let many: Vec<i32> = (1..=32).collect();
        assert_eq!(checked(&many, all), Err(-libc::E2BIG));
        assert_eq!(checked(&many[..31], all).map(<[i32]>::len), Ok(31));
        assert_eq!(checked(&[], all), Err(-libc::EINVAL));
        assert_eq!(checked(&[7, 8, 7], all), Err(-libc::EINVAL));
        assert_eq!(checked(&[7, 8], |t| t == 7), Err(-libc::ESRCH));
    }

    #[test]
    fn a_thread_is_ours_while_it_lives() {
        // SAFETY: gettid has no precondition.
        let me = unsafe { libc::syscall(libc::SYS_gettid) } as i32;
        assert!(ours(me) && !ours(0) && !ours(-1));
        // A process of the same session, then gone.
        let mut child = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        assert!(ours(child.id() as i32));
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(!ours(child.id() as i32));
        assert!(!ours(i32::MAX));
    }
}
