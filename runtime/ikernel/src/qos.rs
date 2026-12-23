// SPDX-License-Identifier: GPL-3.0-or-later

//! What a thread of iOS asked the scheduler for (iDroid #3177, `qos_nice.h`): the QoS of its pthread priority, and the
//! Mach policies set on it. Pure decoding of XNU's words (bsd/pthread/{bsdthread,priority}_private.h,
//! osfmk/mach/thread_policy.h); `threads.rs` turns the state into a nice value of the program's tier.

pub const kQosDefault: u32 = 4;
const kQosLast: u32 = 7;

const kPrioSchedPriFlag: u32 = 0x2000_0000;
const kPrioEventManagerFlag: u32 = 0x0200_0000;
const kPrioOverrideQosFlag: u32 = 0x0080_0000;
const kMinRelpri: i32 = -15;

// The state word: the QoS class in the low bits, then the policies.
const kQosMask: u32 = 7;
const kRealtime: u32 = 0x10;
const kBackground: u32 = 0x20;
/// The thread changed its state itself (or another did): a worker's next request applies its nice again.
pub const kTouched: u32 = 0x8000_0000;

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
        // PRECEDENCE, AFFINITY, LATENCY_QOS, THROUGHPUT_QOS
        3 | 4 | 7 | 8 => {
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
