// SPDX-License-Identifier: GPL-3.0-or-later

//! The Apple ID chain as the kernel sees it: cheap lines that stay on, so that `xnuhost.log` (and the
//! tracker's log bundle) says where an Apple ID sign-in or verification stopped, without a pulled iOS log
//! (issue #373: "no logs in the iKernel runtime when the Apple ID login fails").
//!
//! iOS's own error codes (AuthKit, Anisette, ADI, AMS) are only in iOS's unified log: `oneios-tool ioslog
//! appleid` reads them from `phone pull-log`'s text and from this log together (docs/userland.md 4d). What the
//! kernel adds is what iOS does not log: an IOKit service that an account daemon asked for and that this
//! kernel does not have (adid and fairplayd ask for `FairPlayIOKit`, which native iKernel has no driver for),
//! and every exit of an account daemon with its status (fairplayd.H2's exit(0) loop, akd and adid crashes).
//!
//! Lines, all `ikernel: appleid: `:
//! - `NAME[PID] IOKit lookup failed: no service: MATCHING` once per process and matching dictionary;
//! - `NAME[PID] exit(STATUS)` at every exit of an account daemon.

use core::ffi::{c_char, c_int};
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::global::cbuf;
use crate::proc;

/// The programs of the Apple ID chain, by p_comm (the first 16 bytes of the executable's name): the account
/// daemons, Anisette (akd, adid), FairPlay, activation, the keychain token and account-recovery daemons, and
/// the sign-in screens.
const ACCOUNT_PROGRAMS: [&[u8]; 18] = [
    b"akd",
    b"adid",
    b"accountsd",
    b"appleaccountd",
    b"appleidsetupd",
    b"amsaccountsd",
    b"fairplayd.H2",
    b"fairplaydeviceid", // fairplaydeviceidentityd
    b"mobileactivation", // mobileactivationd
    b"ctkd",
    b"cdpd",
    b"followupd",
    b"itunesstored",
    b"appstored",
    b"AuthKitUIService",
    b"AppleIDSetupUISe", // AppleIDSetupUIService
    b"Preferences",
    b"Setup",
];

/// True for a program of the Apple ID chain, by its p_comm (without the NUL).
pub fn is_account_program(comm: &[u8]) -> bool {
    ACCOUNT_PROGRAMS.contains(&comm)
}

fn self_account_comm() -> Option<[u8; 17]> {
    let comm = proc::self_comm();
    let len = comm.iter().position(|&b| b == 0).unwrap_or(comm.len() - 1);
    is_account_program(&comm[..len]).then_some(comm)
}

/// FNV-1a: a matching dictionary's short key for the once-per-process set.
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h | 1 // 0 marks an empty slot
}

/// The matchings this process has already reported (a guest process is its own host process: this set is
/// per guest process). Full: later new matchings are not reported.
const SEEN: usize = 32;
static g_seen: [AtomicU64; SEEN] = [const { AtomicU64::new(0) }; SEEN];
static g_seen_len: AtomicUsize = AtomicUsize::new(0);

/// True the first time this process reports `key`.
fn first_time(key: u64) -> bool {
    let len = g_seen_len.load(Ordering::Relaxed).min(SEEN);
    if g_seen[..len].iter().any(|s| s.load(Ordering::Relaxed) == key) {
        return false;
    }
    let slot = g_seen_len.fetch_add(1, Ordering::Relaxed);
    if slot >= SEEN {
        return false;
    }
    g_seen[slot].store(key, Ordering::Relaxed);
    true
}

/// An IOKit matching (`get_matching_service(s)`) that found nothing. `desc` is the matching dictionary as
/// iokit's `describe` writes it (at most 300 bytes and "..."), made only for an account daemon.
pub fn note_iokit_miss(describe: impl FnOnce() -> Vec<u8>) {
    let Some(comm) = self_account_comm() else {
        return;
    };
    let desc = describe();
    if !first_time(fnv1a(&desc)) {
        return;
    }
    let mut text = [0u8; 320];
    let n = desc.len().min(text.len() - 1);
    text[..n].copy_from_slice(&desc[..n]);
    for b in &mut text[..n] {
        if !(0x20..=0x7e).contains(b) {
            *b = b'.';
        }
    }
    logf!(
        "ikernel: appleid: %s[%d] IOKit lookup failed: no service: %s",
        cbuf(&comm).as_ptr(),
        proc::self_pid(),
        text.as_ptr().cast::<c_char>()
    );
}

/// The guest's exit(2) of an account daemon.
pub fn note_exit(status: c_int) {
    let Some(comm) = self_account_comm() else {
        return;
    };
    logf!("ikernel: appleid: %s[%d] exit(%d)", cbuf(&comm).as_ptr(), proc::self_pid(), status);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_programs_are_matched_by_their_cut_name() {
        for name in [b"akd".as_slice(), b"adid", b"fairplayd.H2", b"fairplaydeviceid", b"mobileactivation"] {
            assert!(is_account_program(name), "{}", String::from_utf8_lossy(name));
        }
        for name in [b"ak".as_slice(), b"akdx", b"SpringBoard", b"", b"fairplaydeviceidentityd"] {
            assert!(!is_account_program(name), "{}", String::from_utf8_lossy(name));
        }
        // p_comm is cut at 16 bytes: every entry must fit.
        assert!(ACCOUNT_PROGRAMS.iter().all(|p| !p.is_empty() && p.len() <= 16));
    }

    #[test]
    fn a_matching_is_reported_once_per_process() {
        let a = fnv1a(b"<dict><key>IOProviderClass</key><string>FairPlayIOKit</string></dict>");
        let b = fnv1a(b"<dict><key>IOProviderClass</key><string>AppleSEPManager</string></dict>");
        assert_ne!(a, b);
        assert_ne!(a, 0);
        assert!(first_time(a));
        assert!(!first_time(a));
        assert!(first_time(b));
        assert!(!first_time(b));
    }
}
