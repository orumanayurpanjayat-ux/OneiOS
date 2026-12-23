// SPDX-License-Identifier: GPL-3.0-or-later

//! What a thread of iOS asked the scheduler for (iDroid #3177, `qos_nice.h`): the QoS of its pthread priority, and the
//! Mach policies set on it. Pure decoding of XNU's words (bsd/pthread/{bsdthread,priority}_private.h,
//! osfmk/mach/thread_policy.h); `threads.rs` turns the state into a nice value of the program's tier.

pub const kQosDefault: u32 = 4;
pub const kQosUserInteractive: u32 = 6;
const kQosLast: u32 = 7;

const kPrioSchedPriFlag: u32 = 0x2000_0000;
const kPrioEventManagerFlag: u32 = 0x0200_0000;
const kPrioOverrideQosFlag: u32 = 0x0080_0000;
const kPthreadStartSetSched: u32 = 0x0200_0000;
const kPthreadStartQosClass: u32 = 0x0800_0000;
const kPthreadStartQosMask: u32 = 0x00ff_ffff;
const kPthreadStartImportanceMask: u32 = 0xffff;
const kMinRelpri: i32 = -15;

// XNU osfmk/kern/sched.h user-thread priority bands (BASEPRI_DEFAULT = 31, MAXPRI_USER = 63).
pub const kBasePriDefault: i32 = 31;
pub const kMaxPriUser: i32 = 63;
const kMinPri: i32 = 0;
const kMaxPri: i32 = 127;

// Legacy Mach thread_policy / thread_set_policy constants (osfmk/mach/policy.h).
pub const kPolicyBaseMax: usize = 5;
pub const kPolicyLimitMax: usize = 1;
const kPolicyTimeshare: i32 = 1;
const kPolicyRr: i32 = 2;
const kPolicyFifo: i32 = 4;
const kKernInvalidArgument: i32 = 4;
const kKernInvalidPolicy: i32 = 28;

// The state word: QoS class in bits 0..3, realtime/background flags in bits 4..5,
// signed clamped XNU importance relative to BASEPRI_DEFAULT (31) in bits 8..16.
const kQosMask: u32 = 7;
const kRealtime: u32 = 0x10;
const kBackground: u32 = 0x20;
const kImportanceShift: u32 = 8;
const kImportanceMask: u32 = 0xff00;
/// The thread changed its state itself (or another did): a worker's next request applies its nice again.
pub const kTouched: u32 = 0x8000_0000;

/// The initial QoS class `bsdthread_register` reports to libpthread (iDroid #4230).
pub const fn main_class(app: bool) -> u32 {
    if app {
        kQosUserInteractive
    } else {
        kQosDefault
    }
}

/// The `pthread_priority_t` word `bsdthread_register` reports for the main thread.
pub const fn main_priority(app: bool) -> u32 {
    (1u32 << (8 + main_class(app) - 1)) | 0xff
}

/// Clamps XNU importance relative to `BASEPRI_DEFAULT` (31) to user priority band `[0..=63]` (`[-31..=32]`).
pub const fn clamp_importance(imp: i32) -> i32 {
    let min_imp = kMinPri - kBasePriDefault;
    let max_imp = kMaxPriUser - kBasePriDefault;
    if imp < min_imp {
        min_imp
    } else if imp > max_imp {
        max_imp
    } else {
        imp
    }
}

pub const fn pack_state(qos: u32, rt: bool, bg: bool, importance: i32) -> u32 {
    let q = if qos < kQosLast { qos } else { 0 };
    let imp = (clamp_importance(importance) as i8) as u8 as u32;
    q | (if rt { kRealtime } else { 0 }) | (if bg { kBackground } else { 0 }) | (imp << kImportanceShift)
}

fn with_importance(state: u32, importance: i32) -> u32 {
    let imp = (clamp_importance(importance) as i8) as u8 as u32;
    (state & !kImportanceMask) | (imp << kImportanceShift)
}

pub fn state_of(qos: u32) -> u32 {
    if qos < kQosLast {
        qos
    } else {
        0
    }
}
pub fn qos(state: u32) -> u32 {
    state & kQosMask
}
pub fn realtime(state: u32) -> bool {
    state & kRealtime != 0
}
pub fn background(state: u32) -> bool {
    state & kBackground != 0
}
pub fn importance(state: u32) -> i32 {
    (((state & kImportanceMask) >> kImportanceShift) as u8 as i8) as i32
}

/// A pthread_priority_t.
#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
struct Priority {
    qos: u32,
    override_qos: u32,
    relpri_valid: bool,
    has_override: bool,
}

fn decode_priority(pp: u32) -> Priority {
    let mut out = Priority::default();
    if pp & (kPrioSchedPriFlag | kPrioEventManagerFlag) != 0 {
        return out;
    }
    let class = (pp >> 8) & 0x3f;
    if class != 0 {
        out.qos = class.trailing_zeros() + 1;
        let relpri = (pp as u8 as i8) as i32 + 1;
        out.relpri_valid = (kMinRelpri..=0).contains(&relpri);
    }
    let over = (pp >> 14) & 0xff;
    if pp & kPrioOverrideQosFlag != 0 && over != 0 {
        out.has_override = true;
        out.override_qos = state_of(over.trailing_zeros() + 1);
    }
    out
}

/// The QoS a workqueue request is scheduled at: its class, raised by the override it carries.
pub fn request_qos(pp: u32) -> u32 {
    let d = decode_priority(pp);
    let base = if d.qos != 0 { d.qos } else { kQosDefault };
    base.max(d.override_qos)
}

/// A change of a thread's state.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Change {
    /// THREAD_TIME_CONSTRAINT_POLICY.
    Realtime,
    /// Timeshare again: no longer realtime.
    Timeshare,
    /// Fixed priority: neither realtime nor of a QoS.
    Fixed,
    Qos(u32),
    Background(bool),
    /// THREAD_PRECEDENCE_POLICY: signed importance relative to BASEPRI_DEFAULT (31).
    Precedence(i32),
    /// Legacy MIG thread_policy / thread_set_policy (ignored while realtime).
    LegacyPolicy(i32),
    /// pthread_set_qos_class_self_np and the scheduling calls beside it, in one step.
    SetSelf {
        qos: Option<u32>,
        leave_realtime: bool,
        leave_qos: bool,
    },
}

pub fn apply(state: u32, change: Change) -> u32 {
    let next = match change {
        Change::Realtime => state | kRealtime,
        Change::Timeshare => state & !kRealtime,
        Change::Fixed => state & !(kRealtime | kQosMask),
        Change::Qos(q) => (state & !kQosMask) | state_of(q),
        Change::Background(true) => state | kBackground,
        Change::Background(false) => state & !kBackground,
        Change::Precedence(imp) => with_importance(state & !kQosMask, imp),
        Change::LegacyPolicy(imp) => {
            if realtime(state) {
                state
            } else {
                with_importance(state & !kQosMask, imp)
            }
        }
        Change::SetSelf { qos, leave_realtime, leave_qos } => {
            let mut s = qos.map_or(state, |q| (state & !kQosMask) | state_of(q));
            if leave_realtime {
                s &= !kRealtime;
            }
            if leave_qos {
                s &= !kQosMask;
            }
            s
        }
    };
    next | kTouched
}

/// Decodes `bsdthread_create` flags (`PTHREAD_START_SETSCHED` or `PTHREAD_START_QOSCLASS`) into packed policy state.
pub fn decode_bsdthread_create_state(flags: u32) -> u32 {
    if (flags & kPthreadStartSetSched) != 0 {
        let pri = (flags & kPthreadStartImportanceMask) as i32;
        return pack_state(0, false, false, pri - kBasePriDefault);
    }
    if (flags & kPthreadStartQosClass) != 0 {
        let q = decode_priority(flags & kPthreadStartQosMask).qos;
        return pack_state(q, false, false, 0);
    }
    0
}

const fn legacy_policy_base_count(policy: i32) -> usize {
    match policy {
        kPolicyTimeshare | kPolicyFifo => 1,
        kPolicyRr => 2,
        _ => 0,
    }
}

/// Decodes legacy `MIG_thread_policy` (3616, used by `pthread_setschedparam`).
pub fn decode_thread_policy(policy: i32, base: &[i32]) -> Result<Change, i32> {
    let need = legacy_policy_base_count(policy);
    if need == 0 {
        return Err(kKernInvalidPolicy);
    }
    if base.len() != need {
        return Err(kKernInvalidArgument);
    }
    let pri = base[0];
    if !(kMinPri..=kMaxPri).contains(&pri) {
        return Err(kKernInvalidArgument);
    }
    let clamped = pri.min(kMaxPriUser);
    Ok(Change::LegacyPolicy(clamped - kBasePriDefault))
}

/// Decodes legacy `MIG_thread_set_policy` (3624).
pub fn decode_thread_set_policy(policy: i32, base: &[i32], limit: &[i32]) -> Result<Change, i32> {
    let need = legacy_policy_base_count(policy);
    if need == 0 || base.len() != need || limit.len() != kPolicyLimitMax {
        return Err(kKernInvalidArgument);
    }
    let pri = base[0];
    let max_pri = limit[0];
    if !(kMinPri..=kMaxPri).contains(&pri) || !(kMinPri..=kMaxPri).contains(&max_pri) {
        return Err(kKernInvalidArgument);
    }
    let clamped = pri.min(kMaxPriUser);
    Ok(Change::LegacyPolicy(clamped - kBasePriDefault))
}

/// BSDTHREAD_CTL_SET_SELF (priority, voucher, flags): the change, None for flags that ask for none, or Err for EINVAL.
pub fn decode_set_self(priority: u64, flags: u64) -> Result<Option<Change>, ()> {
    const QOS: u64 = 0x01;
    const FIXED: u64 = 0x04;
    const TIMESHARE: u64 = 0x08;
    const OVERRIDE: u64 = 0x40;
    let mut qos = None;
    if flags & (QOS | OVERRIDE) != 0 {
        let d = decode_priority(priority as u32);
        let with_override = flags & OVERRIDE != 0;
        if flags & QOS == 0 || d.qos == 0 || !d.relpri_valid {
            return Err(());
        }
        if with_override && d.override_qos == 0 || !with_override && d.has_override {
            return Err(());
        }
        qos = Some(d.qos.max(d.override_qos));
    }
    let fixed = flags & FIXED != 0;
    let leave_realtime = fixed || flags & TIMESHARE != 0;
    Ok((qos.is_some() || leave_realtime).then_some(Change::SetSelf { qos, leave_realtime, leave_qos: fixed }))
}

/// thread_policy_set: the change, None for a policy that has no effect here, or Err for KERN_INVALID_ARGUMENT.
pub fn decode_policy(flavor: u32, words: &[i32]) -> Result<Option<Change>, ()> {
    let need = |n: usize| if words.len() < n { Err(()) } else { Ok(()) };
    Ok(match flavor {
        // THREAD_STANDARD_POLICY is empty; THREAD_EXTENDED_POLICY says whether the thread is timeshare.
        0 | 1 => Some(if words.first() == Some(&0) { Change::Fixed } else { Change::Timeshare }),
        2 | 10 => {
            // (period, computation, constraint, preemptible[, priority])
            need(if flavor == 2 { 4 } else { 5 })?;
            if (words[2] as u32) < words[1] as u32 {
                return Err(());
            }
            Some(Change::Realtime)
        }
        3 => {
            // THREAD_PRECEDENCE_POLICY: importance relative to BASEPRI_DEFAULT (iDroid #4428).
            need(1)?;
            Some(Change::Precedence(clamp_importance(words[0])))
        }
        5 => {
            need(1)?;
            Some(Change::Background(words[0] == 0x1000 /*PRIO_DARWIN_BG*/))
        }
        9 => {
            // (tier, relative priority)
            need(2)?;
            let (tier, relpri) = (words[0], words[1]);
            if !(0..kQosLast as i32).contains(&tier) || !(kMinRelpri..=0).contains(&relpri) || tier == 0 && relpri != 0
            {
                return Err(());
            }
            Some(Change::Qos(tier as u32))
        }
        // AFFINITY, LATENCY_QOS, THROUGHPUT_QOS
        4 | 7 | 8 => {
            need(1)?;
            None
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // _pthread_priority_make_from_thread_qos(qos, relpri, flags)
    fn priority(qos: u32, relpri: i32) -> u32 {
        (1 << (qos - 1)) << 8 | (relpri - 1) as u8 as u32
    }

    #[test]
    fn a_thread_sets_its_own_qos() {
        let set = |pp: u32, flags| decode_set_self(pp as u64, flags);
        let only = |q| Ok(Some(Change::SetSelf { qos: Some(q), leave_realtime: false, leave_qos: false }));
        for q in 1..=6 {
            assert_eq!(set(priority(q, 0), 1), only(q));
            assert_eq!(set(priority(q, -15), 3), only(q), "with a voucher");
        }
        assert_eq!(set(priority(4, 0), 2), Ok(None), "a voucher alone leaves the QoS");
        assert_eq!(set(0, 1), Err(()), "no class");
        assert_eq!(set(priority(4, 1), 1), Err(()), "a relative priority above 0");
        let raised = priority(2, 0) | kPrioOverrideQosFlag | (1 << 4) << 14;
        assert_eq!(set(raised, 0x41), only(5));
        assert_eq!(set(raised, 1), Err(()));
        assert_eq!(set(raised, 0x40), Err(()));
        assert_eq!(set(priority(2, 0), 0x41), Err(()));
        assert_eq!(
            set(0, 4),
            Ok(Some(Change::SetSelf { qos: None, leave_realtime: true, leave_qos: true })),
            "fixed priority opts out of QoS"
        );
    }

    #[test]
    fn a_request_runs_at_its_override() {
        assert_eq!(request_qos(0), 4);
        assert_eq!(request_qos(priority(2, 0)), 2);
        assert_eq!(request_qos(priority(2, 0) | kPrioOverrideQosFlag | (1 << 5) << 14), 6);
        assert_eq!(request_qos(priority(5, 0) | kPrioOverrideQosFlag | (1 << 1) << 14), 5, "never lowered");
        assert_eq!(request_qos(kPrioEventManagerFlag), 4);
    }

    #[test]
    fn policies_keep_to_their_own_part_of_the_state() {
        let set = |s, flavor, words: &[i32]| apply(s, decode_policy(flavor, words).unwrap().unwrap()) & !kTouched;
        let s = set(0, 9, &[5, 0]);
        assert_eq!(s, 5);
        let s = set(s, 2, &[0, 100, 200, 1]);
        assert!(realtime(s) && qos(s) == 5);
        let s = set(s, 5, &[0x1000]);
        assert!(background(s) && realtime(s));
        let s = set(s, 5, &[0]);
        let s = set(s, 1, &[1]);
        assert_eq!(s, 5, "timeshare again, its QoS as it was");
        assert_eq!(set(s | kRealtime, 1, &[0]), 0, "fixed priority");
        assert_eq!(set(s | kRealtime, 0, &[]), 5);
    }

    #[test]
    fn precedence_and_legacy_policies_pack_importance() {
        // THREAD_PRECEDENCE_POLICY clears QoS and stores clamped importance.
        let s = apply(pack_state(5, false, false, 0), decode_policy(3, &[17]).unwrap().unwrap()) & !kTouched;
        assert_eq!(qos(s), 0);
        assert_eq!(importance(s), 17);
        // Legacy MIG_thread_policy (POLICY_FIFO pri=55 -> importance +24).
        let ch = decode_thread_policy(kPolicyFifo, &[55]).unwrap();
        let s2 = apply(pack_state(4, false, false, 0), ch) & !kTouched;
        assert_eq!(qos(s2), 0);
        assert_eq!(importance(s2), 24);
        // Legacy policy does not override an active realtime thread.
        let rt = pack_state(0, true, false, 0);
        assert_eq!(apply(rt, ch) & !kTouched, rt);
        assert_eq!(decode_thread_policy(99, &[31]), Err(kKernInvalidPolicy));
        assert_eq!(decode_thread_set_policy(kPolicyRr, &[48, 10], &[63]).unwrap(), Change::LegacyPolicy(17));
        assert_eq!(main_class(true), kQosUserInteractive);
        assert_eq!(main_class(false), kQosDefault);
    }

    #[test]
    fn malformed_policies_are_refused() {
        for (flavor, words) in [
            (2, &[0, 200, 100, 1][..]),
            (2, &[0, 1, 2]),
            (10, &[0, 1, 2, 1]),
            (5, &[]),
            (9, &[7, 0]),
            (9, &[4, 1]),
            (9, &[0, -1]),
            (3, &[]),
        ] {
            assert_eq!(decode_policy(flavor, words), Err(()), "{flavor} {words:?}");
        }
        assert_eq!(decode_policy(7, &[1]), Ok(None));
        assert_eq!(decode_policy(99, &[]), Ok(None));
    }
}
