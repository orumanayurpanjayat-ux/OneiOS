// SPDX-License-Identifier: MIT
//! Native IDAU keeps its connection open across pauses. Adapt the speaker's grace
//! period to recent gaps like iDroid #3621, using the writer's monotonic clock.

const MIN_HOLD_MS: u64 = 100;
const MAX_HOLD_MS: u64 = 400;
const QUICK_RESTART_MS: u64 = 2_000;
const STABLE_MS: u64 = 5_000;

enum Phase {
    Waiting,
    Playing(u64),
    Holding(u64),
    Paused(u64),
}

pub(super) struct NativeIdle {
    phase: Phase,
    hold_ms: u64,
}

impl Default for NativeIdle {
    fn default() -> Self {
        Self { phase: Phase::Waiting, hold_ms: MIN_HOLD_MS }
    }
}

impl NativeIdle {
    /// Only guest frames matter, including deliberate zeros. Count them until
    /// the endpoint has read them, even when the software ring is empty.
    pub(super) fn should_pause(&mut self, now_ms: u64, drained: bool) -> bool {
        match (&self.phase, drained) {
            (Phase::Waiting, false) => self.phase = Phase::Playing(now_ms),
            (Phase::Playing(start), false) if now_ms.saturating_sub(*start) >= STABLE_MS => {
                self.hold_ms = (self.hold_ms / 2).max(MIN_HOLD_MS);
                self.phase = Phase::Playing(now_ms);
            }
            (Phase::Playing(_), true) => self.phase = Phase::Holding(now_ms + self.hold_ms),
            (Phase::Holding(deadline), true) if now_ms >= *deadline => {
                self.phase = Phase::Paused(now_ms);
                return true;
            }
            (Phase::Paused(start), false) if now_ms.saturating_sub(*start) > QUICK_RESTART_MS => {
                self.hold_ms = MIN_HOLD_MS;
                self.phase = Phase::Playing(now_ms);
            }
            (Phase::Holding(_) | Phase::Paused(_), false) => {
                self.hold_ms = (self.hold_ms * 2).min(MAX_HOLD_MS);
                self.phase = Phase::Playing(now_ms);
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_drained_burst_arms_one_pause() {
        let mut idle = NativeIdle::default();
        assert!(!idle.should_pause(0, true));
        assert!(!idle.should_pause(70_000, true));
        assert!(!idle.should_pause(70_002, false));
        assert!(!idle.should_pause(72_000, false));
        assert!(!idle.should_pause(72_001, true));
        assert!(!idle.should_pause(72_100, true));
        assert!(idle.should_pause(72_101, true));
        assert!(!idle.should_pause(142_101, true));
        assert!(!idle.should_pause(142_102, false));
        assert_eq!(idle.hold_ms, 100);
    }

    #[test]
    fn short_gaps_and_quick_restarts_grow_the_hold_and_steady_playback_reduces_it() {
        let mut idle = NativeIdle::default();
        assert!(!idle.should_pause(0, false));
        assert!(!idle.should_pause(10, true));
        assert!(!idle.should_pause(90, false));
        assert_eq!(idle.hold_ms, 200);
        assert!(!idle.should_pause(100, true));
        assert!(!idle.should_pause(299, true));
        assert!(idle.should_pause(300, true));
        assert!(!idle.should_pause(2_300, false));
        assert_eq!(idle.hold_ms, 400);
        assert!(!idle.should_pause(2_301, true));
        assert!(!idle.should_pause(2_700, false));
        assert_eq!(idle.hold_ms, 400);
        assert!(!idle.should_pause(7_700, false));
        assert_eq!(idle.hold_ms, 200);
        assert!(!idle.should_pause(12_700, false));
        assert_eq!(idle.hold_ms, 100);
        assert!(!idle.should_pause(12_701, true));
        assert!(idle.should_pause(12_801, true));
        assert!(!idle.should_pause(14_802, false));
        assert_eq!(idle.hold_ms, 100);
    }
}
