// SPDX-License-Identifier: GPL-3.0-or-later

//! The switches of changes taken over from iDroid that alter how iOS runs (xnuhost.conf `ikernel-features=LIST`,
//! passed on in `IKERNEL_FEATURES`). Each is on unless the list says `-name`;
//! the last word on a name counts.

use core::sync::atomic::{AtomicU32, Ordering};

#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Feature {
    /// A Mach send to a port with 1024 messages waits for room or times out, as in XNU (iDroid #3310).
    PortLimit = 0,
    /// A program's own handler gets its faults (SIGSEGV, SIGBUS, SIGILL, SIGTRAP, SIGFPE) (iDroid #3662).
    FaultHandlers = 1,
    /// Memory that mach_vm_remap gives a second address goes into a file an entry can name, not a memory file
    /// (iDroid #2977).
    ExportRemap = 2,
    /// A swap's present goes to the GPU's queue with its render's event instead of waiting for it (iDroid #3422). The
    /// host's half is IKERNEL_QUEUE_DISPLAY, which xnuhost sets from the same switch.
    QueuedPresent = 3,
    /// A thread's nice follows the QoS it sets on itself, the override its work carries and the Mach policies set on
    /// it: background, realtime, fixed priority (iDroid #3177).
    QosPolicy = 4,
    /// The compass's device motion services, which an installed root's registry does not have (iDroid #3721).
    CompassMotion = 5,
    /// Where the phone's cores lack PACGA or disagree on it, the shared cache's is computed by stubs (iDroid #3441,
    /// #3768). Nothing changes on other phones.
    SoftPacga = 6,
    /// The faster cores for SpringBoard's main thread from a touch to the compositor's next frame (iDroid #3668).
    HomeCores = 7,
    /// The shared cache's reads of the thread pointer do not take it from x18, which some callers use (iDroid #3605).
    TsdReads = 8,
    /// Performance hint sessions for the GPU host's and iOS's frame threads against the refresh period (iDroid #3081,
    /// #3623). Without it xnuhost passes `--no-frame-hint` to `ikernel-gpuhost` and iKernel sends no `FRAME_THREAD`.
    FrameHint = 9,
}

const NAMES: &[(Feature, &str)] = &[
    (Feature::PortLimit, "port-limit"),
    (Feature::FaultHandlers, "fault-handlers"),
    (Feature::ExportRemap, "export-remap"),
    (Feature::QueuedPresent, "queued-present"),
    (Feature::QosPolicy, "qos-policy"),
    (Feature::CompassMotion, "compass-motion"),
    (Feature::SoftPacga, "soft-pacga"),
    (Feature::HomeCores, "home-cores"),
    (Feature::TsdReads, "tsd-reads"),
    (Feature::FrameHint, "frame-hint"),
];

const READ: u32 = 1 << 31;
static STATE: AtomicU32 = AtomicU32::new(0);

fn parse(list: &str) -> u32 {
    let mut on = NAMES.iter().fold(0, |m, (f, _)| m | 1 << *f as u32);
    for word in list.split(',').map(str::trim).filter(|w| !w.is_empty()) {
        let (name, set) = word.strip_prefix('-').map_or((word, true), |w| (w, false));
        match NAMES.iter().find(|(_, n)| *n == name) {
            Some((f, _)) if set => on |= 1 << *f as u32,
            Some((f, _)) => on &= !(1 << *f as u32),
            None => eprintln!("ikernel: IKERNEL_FEATURES: no feature {name}"),
        }
    }
    on
}

/// Reads the list. Called at the start of the first process; every other one is a fork of it.
pub fn init() {
    let list = std::env::var("IKERNEL_FEATURES").unwrap_or_default();
    STATE.store(parse(&list) | READ, Ordering::Relaxed);
}

pub fn on(feature: Feature) -> bool {
    let state = STATE.load(Ordering::Relaxed);
    // (not read: a host test)
    state & READ == 0 || state & (1 << feature as u32) != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_word_on_a_feature_counts() {
        let bit = 1 << Feature::PortLimit as u32;
        assert_eq!(parse("") & bit, bit);
        assert_eq!(parse("-port-limit") & bit, 0);
        assert_eq!(parse("-port-limit, port-limit,nothing") & bit, bit);
        let hint_bit = 1 << Feature::FrameHint as u32;
        assert_eq!(parse("") & hint_bit, hint_bit);
        assert_eq!(parse("-frame-hint") & hint_bit, 0);
        assert_eq!(parse("-frame-hint,frame-hint") & hint_bit, hint_bit);
        for (i, (f, _)) in NAMES.iter().enumerate() {
            assert_eq!(*f as usize, i);
        }
    }
}
