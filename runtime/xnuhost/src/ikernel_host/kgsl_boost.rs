// SPDX-License-Identifier: MIT
//! Event-driven KGSL interactive GPU floor boost for `xnuhost --mode ikernel`.
//!
//! Mirrors hosted `gpu3d_kgsl`'s `gpu-level=hold` contract on Qualcomm Adreno GPUs:
//! - Saves One UI's original `/sys/class/kgsl/kgsl-3d0/min_pwrlevel` at session start and always restores it when
//!   idle, on display off (`IDPW(0)`), and at session exit (`Bridge::stop()` / `Drop`).
//! - Applies the thermally bounded interactive floor before scanning UI threads. Only active-display contacts,
//!   delivered power gestures and panel wakes request `touch_wake`. AOD retains live scanout and animation boosts.
//!   The hold lasts `hold_ms` (`gpu-anim-hold-ms`, default 2500 ms when 0). Fast flips and slower flips near
//!   touch/wake extend the hold directly. After two seconds of unattended fast flips, or for slower scenes, the
//!   watchdog checks GPU utilization off the scanout path. A late flip does not restart the burst. GPU load alone
//!   can extend the GPU floor but cannot keep the CPU thread minima raised.
//! - Zero polling: one `Condvar` watchdog thread sleeps indefinitely when idle and wakes once at `hold_until`.
//! - The CPU side of the same bursts ([`UiClamp`]): the ikernel tree has no `CAP_SYS_NICE` (realtime.rs), so its own
//!   `uclamp.min` requests fail (Boot #17: `sched_setattr(uclamp.min=0) failed ... errno 1`, Cortex-X4 at 6 %/995 MHz).
//!   xnuhost keeps the capability and mirrors each descendant thread's tier from its nice (ikernel sets nice -8 for
//!   backboardd/SpringBoard and its display threads, -4 for apps, within `RLIMIT_NICE`): `uclamp.min` 768 / 512 while
//!   active, original minima on demotion, critical heat, idle, display off and stop. SCHED_OTHER only, KEEP_POLICY.
//!   `IKERNEL_UI_UCLAMP=0` in xnuhost's environment turns it off.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use xh_core::logi;

use super::control_link::ControlReporter;
use super::panel::PowerMode;
use crate::config::GpuLevel;
use crate::gpu3d_kgsl::policy::parse_frequencies;

const FREQS_PATH: &str = "/sys/class/kgsl/kgsl-3d0/gpu_available_frequencies";
const MIN_PWRLEVEL_PATH: &str = "/sys/class/kgsl/kgsl-3d0/min_pwrlevel";
const THERMAL_PWRLEVEL_PATH: &str = "/sys/class/kgsl/kgsl-3d0/thermal_pwrlevel";
const TOUCH_WAKE_PATH: &str = "/sys/class/kgsl/kgsl-3d0/touch_wake";
const CASE_TEMP_PATHS: [&str; 2] =
    ["/sys/class/power_supply/battery/lrp", "/sys/class/sec/sec-ap-thermistor/temperature"];
const BATT_TEMP_PATH: &str = "/sys/class/power_supply/battery/temp";

/// Minimum spacing between redundant `touch_wake` writes during continuous finger motion.
const TOUCH_WAKE_COOLDOWN_NS: u64 = 50_000_000;
/// Minimum spacing between idle-state `gpu_busy_percentage` probes triggered by isolated/slow frames.
const BUSY_PROBE_COOLDOWN_NS: u64 = 250_000_000;
/// Longest pause within one animation, including slow flips after touch or panel wake.
const ANIMATION_GAP_NS: u64 = 250_000_000;
const INPUT_RECENT_NS: u64 = 500_000_000;
/// Default hold duration when `gpu-level=hold|deadline` is active and `gpu-anim-hold-ms` was left at 0.
const DEFAULT_HOLD_MS: u64 = 2500;
/// At hold expiry (or an idle probe), real load must justify boosting a slow unattended scene. Boot #21 held the
/// floor through low-load 20 Hz ticks from `CA_DISABLE_APT=1`. A slow saturated poster still raises the floor.
const BUSY_KEEP_PCT: u32 = 10;
const STEADY_BUSY_KEEP_PCT: u32 = 20;
/// Minimum interval between KGSL/PMIC thermal sysfs reads inside `KgslBoost`.
const THERMAL_CACHE_NS: u64 = 1_000_000_000;
/// Sentinel for an unset pushed temperature in tenths of a degree C.
const THERMAL_UNKNOWN_DECI_C: i32 = i32::MIN;
/// Fast flips (40 Hz or more) qualify even without touch, including a scroll settling after the finger lifts.
const SMOOTH_FRAME_GAP_NS: u64 = 25_000_000;
const BUSY_PATH: &str = "/sys/class/kgsl/kgsl-3d0/gpu_busy_percentage";
/// Thread list refresh while active (new app threads): at most this often, on an event, never on a timer. Boot #21:
/// 1 s refreshes walked ~650 thread comms a second (4-6% of xnuhost's CPU while boosted).
const UI_REFRESH_NS: u64 = 5_000_000_000;
/// Target interactive floor for Adreno 750 Liquid Glass / Control Center animations: pin to peak `idx 0`
/// (~1000 MHz on S24 Ultra) while cool/nominal (`ThermalTier::Full`, always bounded by KGSL `thermal_pwrlevel`).
/// Smooth thermal step-down targets (% of top GPU frequency) under real case/battery or sustained SoC pressure:
/// 84% (~834 MHz on Adreno 750) keeps Liquid Glass animations near 120 FPS; 68% (~680 MHz) holds smooth motion.
const WARM_TARGET_PCT: u64 = 84;
const HOT_TARGET_PCT: u64 = 68;
/// Thermal step-down thresholds (tenths of a degree C). Enclosure (case/battery) steps immediately with 2.0 C
/// cool-down hysteresis; SoC-only steps require [`SOC_TIER_DWELL_NS`] (5 s sustained) with 6.0 C hysteresis so
/// brief app-launch CPU junction bursts never drop the GPU floor or oscillate UiClamp.
const CASE_WARM_DECI_C: i32 = 430;
const CASE_HOT_DECI_C: i32 = 460;
const CASE_CRIT_DECI_C: i32 = 490;
const BATT_WARM_DECI_C: i32 = 460;
const BATT_HOT_DECI_C: i32 = 490;
const BATT_CRIT_DECI_C: i32 = 520;
const SOC_WARM_DECI_C: i32 = 860;
const SOC_HOT_DECI_C: i32 = 920;
const SOC_CRIT_DECI_C: i32 = 970;
const THERMAL_HYSTERESIS_DECI_C: i32 = 20;
const SOC_HYSTERESIS_DECI_C: i32 = 60;
const SOC_TIER_DWELL_NS: u64 = 5_000_000_000;

/// Hardware-derived high interactive KGSL clock from descending `gpu_available_frequencies` (`0` = fastest).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InteractiveLevel {
    pwrlevel_idx: usize,
    freq_hz: u64,
}

/// Read-only thermal snapshot sampled off the hot path (never writes any thermal node or `/sys/power`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ThermalSample {
    /// Kernel-driven `/sys/class/kgsl/kgsl-3d0/thermal_pwrlevel` (0 = uncapped; higher = lower clock).
    kgsl_thermal_pwrlevel: Option<usize>,
    /// SoC junction temperature (fed from `ThermalAlsLink`) in tenths of a degree C.
    soc_deci_c: Option<i32>,
    /// Case thermistor (`battery/lrp` or `sec-ap-thermistor/temperature`) in tenths of a degree C.
    case_deci_c: Option<i32>,
    /// Battery cell temperature (`battery/temp`) in tenths of a degree C.
    batt_deci_c: Option<i32>,
}

/// Smooth thermal step-down state for the KGSL floor boost (with 2 C enclosure / 5 C SoC recovery hysteresis).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum ThermalTier {
    #[default]
    Full,
    Warm,
    Hot,
    Critical,
}

impl ThermalTier {
    fn raw_enclosure(sample: ThermalSample, env_margin: i32) -> Self {
        let case = sample.case_deci_c.unwrap_or(i32::MIN / 2);
        let batt = sample.batt_deci_c.unwrap_or(i32::MIN / 2);
        if case >= CASE_CRIT_DECI_C - env_margin || batt >= BATT_CRIT_DECI_C - env_margin {
            Self::Critical
        } else if case >= CASE_HOT_DECI_C - env_margin || batt >= BATT_HOT_DECI_C - env_margin {
            Self::Hot
        } else if case >= CASE_WARM_DECI_C - env_margin || batt >= BATT_WARM_DECI_C - env_margin {
            Self::Warm
        } else {
            Self::Full
        }
    }

    fn raw_soc(soc_deci_c: Option<i32>, soc_margin: i32) -> Self {
        let soc = soc_deci_c.unwrap_or(i32::MIN / 2);
        if soc >= SOC_CRIT_DECI_C - soc_margin {
            Self::Critical
        } else if soc >= SOC_HOT_DECI_C - soc_margin {
            Self::Hot
        } else if soc >= SOC_WARM_DECI_C - soc_margin {
            Self::Warm
        } else {
            Self::Full
        }
    }

    fn step_enclosure(self, sample: ThermalSample) -> Self {
        let up = Self::raw_enclosure(sample, 0);
        if up > self {
            return up;
        }
        if up < self {
            let cool = Self::raw_enclosure(sample, THERMAL_HYSTERESIS_DECI_C);
            if cool < self {
                return cool;
            }
        }
        self
    }

    fn step_soc(self, soc_deci_c: Option<i32>) -> Self {
        let up = Self::raw_soc(soc_deci_c, 0);
        if up > self {
            return up;
        }
        if up < self {
            let cool = Self::raw_soc(soc_deci_c, SOC_HYSTERESIS_DECI_C);
            if cool < self {
                return cool;
            }
        }
        self
    }

    #[cfg(test)]
    fn step(self, sample: ThermalSample) -> Self {
        self.step_enclosure(sample).max(self.step_soc(sample.soc_deci_c))
    }
}

/// Combines immediate enclosure (case/battery) thermal steps with a 5 s sustained-dwell filter for SoC-only steps
/// so brief 1-2 s app-launch CPU junction bursts never bounce the GPU floor or UiClamp.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ThermalTierFilter {
    enclosure: ThermalTier,
    soc: ThermalTier,
    soc_pending: Option<(ThermalTier, u64)>,
}

impl ThermalTierFilter {
    fn effective(self) -> ThermalTier {
        self.enclosure.max(self.soc)
    }

    fn step(&mut self, sample: ThermalSample, now_ns: u64) -> ThermalTier {
        self.enclosure = self.enclosure.step_enclosure(sample);
        let want_soc = self.soc.step_soc(sample.soc_deci_c);
        if want_soc == self.soc {
            self.soc_pending = None;
        } else {
            match self.soc_pending {
                Some((pending, since_ns)) if (pending > self.soc) == (want_soc > self.soc) => {
                    if now_ns.saturating_sub(since_ns) >= SOC_TIER_DWELL_NS {
                        self.soc = want_soc;
                        self.soc_pending = None;
                    }
                }
                _ => {
                    self.soc_pending = Some((want_soc, now_ns));
                }
            }
        }
        self.effective()
    }
}

/// KGSL `min_pwrlevel` indices for each thermal tier (`0` = fastest clock, `orig_idx` = One UI idle floor).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FloorProfile {
    orig_idx: usize,
    boost_idx: usize,
    warm_idx: usize,
    hot_idx: usize,
}

impl FloorProfile {
    fn from_freqs(freqs_hz: &[u64], orig_idx: usize, boost_idx: usize) -> Self {
        let Some(&top_hz) = freqs_hz.first() else {
            return Self::simple(orig_idx, boost_idx);
        };
        if top_hz == 0 || orig_idx <= boost_idx {
            return Self::simple(orig_idx, boost_idx);
        }
        let closest = |pct: u64, lo_idx: usize| -> usize {
            let target = top_hz * pct / 100;
            let hi_idx = orig_idx.min(freqs_hz.len().saturating_sub(1));
            let mut best = (lo_idx, freqs_hz[lo_idx].abs_diff(target));
            for (idx, &hz) in freqs_hz.iter().enumerate().take(hi_idx + 1).skip(lo_idx) {
                let diff = hz.abs_diff(target);
                if diff < best.1 {
                    best = (idx, diff);
                }
            }
            best.0
        };
        let warm_idx = closest(WARM_TARGET_PCT, boost_idx);
        let hot_idx = closest(HOT_TARGET_PCT, warm_idx);
        Self { orig_idx, boost_idx, warm_idx, hot_idx }
    }

    fn simple(orig_idx: usize, boost_idx: usize) -> Self {
        let span = orig_idx.saturating_sub(boost_idx);
        let warm_idx = (boost_idx + span / 3).min(orig_idx);
        let hot_idx = (boost_idx + (span * 2) / 3).min(orig_idx);
        Self { orig_idx, boost_idx, warm_idx, hot_idx }
    }

    /// Effective `min_pwrlevel` index for `tier`, never fighting KGSL's kernel-driven `thermal_pwrlevel`.
    fn index_for(self, tier: ThermalTier, kgsl_thermal_pwrlevel: Option<usize>) -> usize {
        let base = match tier {
            ThermalTier::Full => self.boost_idx,
            ThermalTier::Warm => self.warm_idx,
            ThermalTier::Hot => self.hot_idx,
            ThermalTier::Critical => self.orig_idx,
        };
        base.max(kgsl_thermal_pwrlevel.unwrap_or(0)).min(self.orig_idx)
    }
}

/// Picks the interactive `min_pwrlevel` for 120 Hz Liquid Glass / Control Center animations from KGSL's descending
/// `gpu_available_frequencies` (`freqs_hz[0]` = fastest).
///
/// Uses peak `idx 0` (e.g. ~1000 MHz on S24 Ultra's Adreno 750) while cool/nominal (`ThermalTier::Full`), always
/// respecting KGSL's kernel `thermal_pwrlevel` ceiling and stepping down smoothly at `Warm`/`Hot`/`Critical`
/// temperatures and restoring One UI's original floor on idle, display-off, and exit.
fn pick_interactive_level(freqs_hz: &[u64]) -> Option<InteractiveLevel> {
    let &top_hz = freqs_hz.first()?;
    if top_hz == 0 {
        return None;
    }
    if freqs_hz.len() == 1 {
        return Some(InteractiveLevel { pwrlevel_idx: 0, freq_hz: top_hz });
    }
    let bottom_hz = *freqs_hz.last()?;
    if top_hz <= bottom_hz {
        return None;
    }
    Some(InteractiveLevel { pwrlevel_idx: 0, freq_hz: top_hz })
}

/// Favors `xh-ik-kgsl` under normal CFS (`SCHED_OTHER`, `uclamp.min = 512`, 1 ns timer slack, never realtime) so
/// off-thread `touch_wake` and `min_pwrlevel` writes execute immediately on touch-down without stalling on idle E-cores.
fn boost_kgsl_thread() {
    // SAFETY: prctl with integer arguments (1 ns timer slack for crisp hold expiry).
    unsafe { libc::prctl(libc::PR_SET_TIMERSLACK, 1 as libc::c_ulong, 0, 0, 0) };
    // SCHED_FLAG_KEEP_POLICY (0x08) | SCHED_FLAG_KEEP_PARAMS (0x10) | SCHED_FLAG_UTIL_CLAMP_MIN (0x20)
    const FLAGS: u64 = 0x08 | 0x10 | 0x20;
    const KGSL_UCLAMP_MIN: u32 = 512;
    while crate::task::sched_setattr_uclamp(0, FLAGS, KGSL_UCLAMP_MIN, 0) != 0 && xh_core::sys::errno() == libc::EINTR {
    }
}

trait Sysfs: Send + Sync {
    fn write_min_pwrlevel(&self, idx: usize) -> bool;
    fn poke_touch_wake(&self);
    /// Whether `poke_touch_wake()` actually writes a hardware sysfs node (false on `NullSysfs`).
    fn has_touch_wake(&self) -> bool {
        true
    }
    /// KGSL's busy percentage, read once at a hold's end or slow-frame probe (None: not readable).
    fn gpu_busy_pct(&self) -> Option<u32> {
        None
    }
    /// Kernel-driven KGSL `thermal_pwrlevel` alone (used when `ThermalAlsLink` supplies SoC/case/battery temps).
    fn kgsl_thermal_pwrlevel(&self) -> Option<usize> {
        None
    }
    /// Read-only thermal snapshot sampled when applying/refreshing the floor (never writes any thermal node).
    fn thermal_sample(&self) -> ThermalSample {
        ThermalSample::default()
    }
}

/// No KGSL floor (no KGSL, `gpu-level=governor`, or nothing to raise): the bursts still drive [`UiClamp`].
struct NullSysfs;

impl Sysfs for NullSysfs {
    fn write_min_pwrlevel(&self, _idx: usize) -> bool {
        true
    }

    fn poke_touch_wake(&self) {}

    fn has_touch_wake(&self) -> bool {
        false
    }

    fn thermal_sample(&self) -> ThermalSample {
        // gpu-level=governor leaves the CPU side enabled. The same case and battery limits still apply.
        enclosure_sample()
    }
}

/// `gpu_busy_percentage` as KGSL prints it (`"37 %"` or `"37"`).
fn parse_busy_pct(s: &str) -> Option<u32> {
    s.trim().trim_end_matches('%').trim().parse::<u32>().ok().filter(|&p| p <= 100)
}

fn read_i32_sysfs(path: &str) -> Option<i32> {
    let raw = xh_core::fs::read_bytes(path, 31).ok()?;
    String::from_utf8_lossy(&raw).trim().parse::<i32>().ok()
}

fn enclosure_sample() -> ThermalSample {
    ThermalSample {
        case_deci_c: CASE_TEMP_PATHS.iter().find_map(|p| read_i32_sysfs(p)),
        batt_deci_c: read_i32_sysfs(BATT_TEMP_PATH),
        ..ThermalSample::default()
    }
}

struct RealSysfs {
    touch_wake_ok: bool,
}

impl Sysfs for RealSysfs {
    fn write_min_pwrlevel(&self, idx: usize) -> bool {
        std::fs::write(MIN_PWRLEVEL_PATH, format!("{idx}\n")).is_ok()
    }

    fn poke_touch_wake(&self) {
        if self.touch_wake_ok {
            let _ = std::fs::write(TOUCH_WAKE_PATH, "1\n");
        }
    }

    fn has_touch_wake(&self) -> bool {
        self.touch_wake_ok
    }

    fn gpu_busy_pct(&self) -> Option<u32> {
        parse_busy_pct(&String::from_utf8_lossy(&xh_core::fs::read_bytes(BUSY_PATH, 31).ok()?))
    }

    fn kgsl_thermal_pwrlevel(&self) -> Option<usize> {
        read_i32_sysfs(THERMAL_PWRLEVEL_PATH).and_then(|v| usize::try_from(v).ok())
    }

    fn thermal_sample(&self) -> ThermalSample {
        ThermalSample { kgsl_thermal_pwrlevel: self.kgsl_thermal_pwrlevel(), ..enclosure_sample() }
    }
}

enum Input {
    Contact,
    PowerKey,
    PanelWake,
}

struct State {
    active: bool,
    applied_idx: Option<usize>,
    /// True whenever a non-orig `min_pwrlevel` has been written and not yet confirmed restored.
    needs_restore: bool,
    thermal_tier: ThermalTier,
    thermal_filter: ThermalTierFilter,
    want_active: bool,
    /// An expired burst can still warrant a GPU floor, without another UI thread boost.
    gpu_only: bool,
    pending_touch_wake: bool,
    /// Off-hot-path check of `gpu_busy_percentage` on a slow/first frame while idle.
    pending_busy_probe: bool,
    /// GPU utilization is device-wide. Each renewal must consume new guest interaction or scanout work.
    busy_demand: bool,
    power: PowerMode,
    stop: bool,
    hold_until_ns: u64,
    /// True once iOS has presented at least one scanout frame (suppresses pre-first-frame boot PanelWake boosts).
    seen_first_frame: bool,
    last_frame_ns: u64,
    /// Beginning of a sustained fast stream. A compositor can flip at 120 Hz even at rest.
    fast_since_ns: u64,
    /// Slow flips cannot keep a fast stream alive indefinitely.
    last_fast_ns: u64,
    /// The last touch (or panel wake), for telling an interactive burst from untouched idle ticks.
    last_input_ns: u64,
    /// Recheck the thermal floor and refresh UiClamp if its thread list is due.
    refresh_pending: bool,
    /// Holds extended at their end because the GPU was still busy.
    busy_extensions: u64,
}

type DisplayPowerHook = Box<dyn Fn(bool) + Send + Sync>;

struct Inner {
    floors: FloorProfile,
    hold_ns: u64,
    async_sysfs: bool,
    sysfs: Box<dyn Sysfs>,
    /// The CPU side of the bursts (None: off).
    ui: Option<UiClamp>,
    /// Serializes actual sysfs writes off the `state` lock so `on_touch()`/`on_frame()` never block on kernel I/O.
    sysfs_lock: Mutex<()>,
    /// Optional display-power listener (wired by `ScanoutReceiver::start_drm` so `IDPW` lock/unlock blanks and resumes
    /// KMS scanout cleanly without stale pre-lock frame flashes).
    display_power_hook: Mutex<Option<DisplayPowerHook>>,
    /// Optional control-link telemetry reporter for thermal-tier and write-error events.
    control: Mutex<Option<ControlReporter>>,
    /// Atomic thermal snapshot pushed from `ThermalAlsLink` (zero redundant PMIC sysfs reads when active).
    pushed_enclosure: AtomicBool,
    pushed_soc_deci_c: AtomicI32,
    pushed_case_deci_c: AtomicI32,
    pushed_batt_deci_c: AtomicI32,
    /// Rate-limits sysfs thermal reads to at most once per [`THERMAL_CACHE_NS`].
    thermal_cache: Mutex<(u64, ThermalSample)>,
    last_touch_wake_ns: AtomicU64,
    last_busy_probe_ns: AtomicU64,
    stopped: AtomicBool,
    /// A `min_pwrlevel` write failed (said once).
    write_failed: AtomicBool,
    state: Mutex<State>,
    wake: Condvar,
}

impl State {
    fn showing(&self) -> bool {
        self.power != PowerMode::Off
    }

    fn steady(&self, now_ns: u64) -> bool {
        self.fast_since_ns != 0
            && now_ns.saturating_sub(self.fast_since_ns) >= 2_000_000_000
            && now_ns.saturating_sub(self.last_fast_ns) <= ANIMATION_GAP_NS
    }

    /// Returns true when the CPU side needs to be restored even though the GPU is already active.
    fn arm_burst(&mut self, now_ns: u64, duration_ns: u64) -> bool {
        self.hold_until_ns = self.hold_until_ns.max(now_ns.saturating_add(duration_ns));
        self.want_active = true;
        self.pending_busy_probe = false;
        std::mem::take(&mut self.gpu_only)
    }

    fn arm_from_probe(&mut self, now_ns: u64, duration_ns: u64) -> bool {
        // Input, display power or stop may have changed while the sysfs read was in flight.
        if self.stop || !self.showing() || !self.busy_demand || self.want_active {
            return false;
        }
        self.gpu_only = self.steady(now_ns);
        self.hold_until_ns = now_ns.saturating_add(duration_ns);
        self.want_active = true;
        !self.active
    }
}

impl Inner {
    fn sample_thermal(&self, now_ns: u64) -> ThermalSample {
        let pushed_enclosure = self.pushed_enclosure.load(Ordering::Acquire);
        let mut sample = {
            let mut cache = self.thermal_cache.lock().unwrap_or_else(|e| e.into_inner());
            let stale = cache.0 == 0 || now_ns.saturating_sub(cache.0) >= THERMAL_CACHE_NS;
            if stale {
                cache.1 = if pushed_enclosure {
                    ThermalSample {
                        kgsl_thermal_pwrlevel: self.sysfs.kgsl_thermal_pwrlevel(),
                        ..ThermalSample::default()
                    }
                } else {
                    self.sysfs.thermal_sample()
                };
                cache.0 = now_ns.max(1);
            }
            cache.1
        };
        let decode = |a: &AtomicI32| {
            let v = a.load(Ordering::Relaxed);
            (v != THERMAL_UNKNOWN_DECI_C).then_some(v)
        };
        if pushed_enclosure {
            sample.soc_deci_c = decode(&self.pushed_soc_deci_c);
            sample.case_deci_c = decode(&self.pushed_case_deci_c);
            sample.batt_deci_c = decode(&self.pushed_batt_deci_c);
        } else if let Some(soc) = decode(&self.pushed_soc_deci_c) {
            sample.soc_deci_c = Some(soc);
        }
        sample
    }

    fn apply_floor_now(&self, on: bool, force_restore: bool, now_ns: u64) {
        let _io = self.sysfs_lock.lock().unwrap_or_else(|e| e.into_inner());
        let boost_ui = if on {
            let sample = self.sample_thermal(now_ns);
            let (prev_applied, needs_restore, prev_tier, new_tier, target_idx) = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let new_tier = st.thermal_filter.step(sample, now_ns);
                let target_idx = self.floors.index_for(new_tier, sample.kgsl_thermal_pwrlevel);
                (st.applied_idx, st.needs_restore, st.thermal_tier, new_tier, target_idx)
            };
            if new_tier != prev_tier {
                let line = format!(
                    "ikernel: gpu boost: thermal step {:?} -> {:?} (min_pwrlevel idx {}, soc {:?}, case {:?}, batt {:?}, kgsl_thermal {:?})",
                    prev_tier,
                    new_tier,
                    target_idx,
                    sample.soc_deci_c,
                    sample.case_deci_c,
                    sample.batt_deci_c,
                    sample.kgsl_thermal_pwrlevel
                );
                logi!("{}", line);
                if let Some(control) = self.control.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    control.record_line(&line);
                    control.report(|_| {});
                }
            }
            let need_write = match prev_applied {
                Some(cur) => cur != target_idx,
                None => target_idx != self.floors.orig_idx || needs_restore,
            };
            let written = !need_write || self.sysfs.write_min_pwrlevel(target_idx);
            if !written && !self.write_failed.swap(true, Ordering::Relaxed) {
                let line = format!(
                    "ikernel: gpu boost: min_pwrlevel {} not written (said once); the state follows anyway",
                    target_idx
                );
                logi!("{}", line);
                if let Some(control) = self.control.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    control.record_line(&line);
                    control.report(|_| {});
                }
            }
            // The state follows even when the write fails: otherwise the watchdog saw "want != active" forever and
            // spun through write after write without sleeping. stop() still restores orig_idx.
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active = true;
            st.thermal_tier = new_tier;
            // Keep the previous confirmed floor across errors, especially a failed critical release.
            if written {
                st.needs_restore = target_idx != self.floors.orig_idx;
                st.applied_idx = st.needs_restore.then_some(target_idx);
            }
            if st.gpu_only {
                UiBoostLevel::Off
            } else {
                UiBoostLevel::for_tier(new_tier)
            }
        } else {
            let (was_active, had_applied, needs_restore) = {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                (st.active, st.applied_idx.is_some(), st.needs_restore)
            };
            let need_write = had_applied || (force_restore && needs_restore);
            if !was_active && !need_write {
                return;
            }
            let mut restored_ok = true;
            if need_write {
                restored_ok = self.sysfs.write_min_pwrlevel(self.floors.orig_idx);
                if !restored_ok && !self.write_failed.swap(true, Ordering::Relaxed) {
                    let line = format!(
                        "ikernel: gpu boost: min_pwrlevel {} not written (said once); the state follows anyway",
                        self.floors.orig_idx
                    );
                    logi!("{}", line);
                    if let Some(control) = self.control.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        control.record_line(&line);
                        control.report(|_| {});
                    }
                }
            }
            if was_active && restored_ok {
                logi!("ikernel: gpu boost: hold released (One UI min_pwrlevel idx {})", self.floors.orig_idx);
            }
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.active = false;
            st.applied_idx = None;
            if restored_ok || force_restore {
                st.needs_restore = false;
            }
            UiBoostLevel::Off
        };
        // Release KGSL sysfs lock before the /proc walk so touch_wake never waits on UiClamp scans.
        drop(_io);
        // The /proc walk and hundreds of scheduler updates can take several frame periods.
        // Apply the thermally checked floor (or restore it) first, even if the CPU scan is slow.
        if let Some(ui) = &self.ui {
            ui.set_level(boost_ui, xh_core::time::monotonic_ns());
        }
    }

    fn should_poke_touch_wake(&self, now_ns: u64, force_fresh: bool) -> bool {
        let prev = self.last_touch_wake_ns.load(Ordering::Relaxed);
        let ready = force_fresh || now_ns.saturating_sub(prev) >= TOUCH_WAKE_COOLDOWN_NS;
        ready && self.last_touch_wake_ns.compare_exchange(prev, now_ns, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    }

    fn should_probe_busy(&self, now_ns: u64) -> bool {
        let prev = self.last_busy_probe_ns.load(Ordering::Relaxed);
        let ready = prev == 0 || now_ns.saturating_sub(prev) >= BUSY_PROBE_COOLDOWN_NS;
        ready && self.last_busy_probe_ns.compare_exchange(prev, now_ns, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    }

    fn touch_at(&self, now_ns: u64, brightness_inactive: bool) {
        // brightness.sock can announce AOD or Off before IDPW. In the opposite order the
        // panel mode below already suppresses contact boosts. Input still reaches iOS.
        if !brightness_inactive {
            self.arm_for(now_ns, Input::Contact, self.hold_ns);
        }
    }

    fn power_key_at(&self, now_ns: u64, display_on: bool) {
        // Lock has two bursts. Boot 33's dim frame started 2.03 s after the key, well after
        // the last fast flip's 1.2 s hold. Budget one more hold, capped at the normal 2.5 s
        // fallback overall. Never shorten a longer configured hold or double a wake gesture.
        let lock_ns = self.hold_ns.saturating_mul(2).min(DEFAULT_HOLD_MS * 1_000_000);
        let duration = if display_on { self.hold_ns.max(lock_ns) } else { self.hold_ns };
        self.arm_for(now_ns, Input::PowerKey, duration);
    }

    fn arm_for(&self, now_ns: u64, input: Input, duration_ns: u64) {
        let (do_wake_sync, do_floor_sync) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.stop || !st.showing() || (st.power == PowerMode::Aod && matches!(input, Input::Contact)) {
                return;
            }
            let fresh = !st.want_active && !st.active;
            // Wake Adreno GMU out of IFPC immediately on fresh taps/gestures (rate-limited to 50 ms) while
            // skipping redundant pokes mid-stream at 120 Hz. Watchdog handles pure touch_wake pokes without
            // re-running apply_floor_now or PMIC thermal reads.
            let check = self.sysfs.has_touch_wake()
                && (!matches!(input, Input::PanelWake) || !st.want_active)
                && self.should_poke_touch_wake(now_ns, fresh);
            let streaming = matches!(input, Input::Contact)
                && st.active
                && st.want_active
                && st.applied_idx.is_some()
                && st.last_frame_ns != 0
                && st.last_input_ns != 0
                && now_ns.saturating_sub(st.last_frame_ns) <= SMOOTH_FRAME_GAP_NS
                && now_ns.saturating_sub(st.last_input_ns) <= SMOOTH_FRAME_GAP_NS;
            let poke = check && !streaming;
            st.last_input_ns = now_ns;
            st.fast_since_ns = 0;
            st.busy_demand = st.power == PowerMode::On;
            let restore_ui = st.arm_burst(now_ns, duration_ns);
            if self.async_sysfs {
                st.pending_touch_wake |= poke;
                st.refresh_pending |= restore_ui;
                let refresh = self.ui_refresh_due(&mut st, now_ns);
                if !st.active || poke || restore_ui || refresh {
                    self.wake.notify_one();
                }
                return;
            }
            (poke, !st.active || restore_ui)
        };
        if do_wake_sync {
            let _io = self.sysfs_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.sysfs.poke_touch_wake();
        }
        if do_floor_sync {
            self.apply_floor_now(true, false, now_ns);
            self.wake.notify_one();
        }
    }

    fn on_frame_at(&self, now_ns: u64) {
        let (probe_sync, do_floor_sync) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.stop || !st.showing() {
                return;
            }
            let prev = st.last_frame_ns;
            st.seen_first_frame = true;
            st.last_frame_ns = now_ns;
            let gap = if prev != 0 { now_ns.saturating_sub(prev) } else { u64::MAX };
            // A single 1 Hz AOD tick or minute update is not an animation. Preserve the existing lock
            // hold and let subsequent animation frames, a key or IDPW On supply interactive demand.
            if st.power == PowerMode::Aod && gap > ANIMATION_GAP_NS {
                st.fast_since_ns = 0;
                st.last_fast_ns = 0;
                st.busy_demand = false;
                return;
            }
            st.busy_demand = true;
            let recent_input = st.last_input_ns != 0 && now_ns.saturating_sub(st.last_input_ns) <= INPUT_RECENT_NS;
            // #467: a single 29-40 ms gap every four seconds repeatedly restarted a
            // two-second burst plus the full hold on an otherwise continuous 120 Hz stream.
            if recent_input || now_ns.saturating_sub(st.last_fast_ns) > ANIMATION_GAP_NS {
                st.fast_since_ns = 0;
            }
            if !recent_input && gap <= SMOOTH_FRAME_GAP_NS {
                if st.fast_since_ns == 0 {
                    st.fast_since_ns = now_ns;
                }
                st.last_fast_ns = now_ns;
            }
            let animated =
                (gap <= SMOOTH_FRAME_GAP_NS && !st.steady(now_ns)) || (recent_input && gap <= ANIMATION_GAP_NS);
            if !animated {
                // An isolated or slow unattended flip may come from a saturated GPU or a quiet compositor tick.
                // Check GPU use on the watchdog, including at active hold expiry.
                if st.want_active || st.active {
                    if self.async_sysfs && self.ui_refresh_due(&mut st, now_ns) {
                        self.wake.notify_one();
                    }
                    return;
                }
                if self.async_sysfs {
                    if !st.pending_busy_probe && self.should_probe_busy(now_ns) {
                        st.pending_busy_probe = true;
                        self.wake.notify_one();
                    }
                    return;
                }
                (true, false)
            } else {
                let restore_ui = st.arm_burst(now_ns, self.hold_ns);
                if self.async_sysfs {
                    st.refresh_pending |= restore_ui;
                    let refresh = self.ui_refresh_due(&mut st, now_ns);
                    if !st.active || restore_ui || refresh {
                        self.wake.notify_one();
                    }
                    return;
                }
                (false, !st.active || restore_ui)
            }
        };
        if probe_sync {
            if self.busy_enough(now_ns, false) {
                let arm_now = {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.arm_from_probe(now_ns, self.hold_ns)
                };
                if arm_now {
                    self.apply_floor_now(true, false, now_ns);
                    self.wake.notify_one();
                }
            }
            return;
        }
        if do_floor_sync {
            self.apply_floor_now(true, false, now_ns);
            self.wake.notify_one();
        }
    }

    fn display_power_at(&self, now_ns: u64, mode: PowerMode) {
        let (wake, drop_sync) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::mem::replace(&mut st.power, mode);
            if previous != mode {
                st.pending_busy_probe = false;
                st.busy_demand = false;
            }
            if mode == PowerMode::Off {
                st.want_active = false;
                st.pending_touch_wake = false;
                st.pending_busy_probe = false;
                st.hold_until_ns = 0;
                st.last_frame_ns = 0;
                st.fast_since_ns = 0;
                st.last_fast_ns = 0;
                st.gpu_only = false;
                st.last_input_ns = 0;
                if self.async_sysfs {
                    self.wake.notify_one();
                    (false, false)
                } else {
                    (false, st.active)
                }
            } else {
                // AOD keeps scanout live and any existing lock animation hold intact.
                // A guest-accepted tap may wake without a KEY_WAKEUP or side key.
                // Suppress pre-first-frame boot IDPW(On) toggles: there is nothing on screen to animate yet.
                (mode == PowerMode::On && previous != PowerMode::On && st.seen_first_frame, false)
            }
        };
        if drop_sync {
            self.apply_floor_now(false, false, now_ns);
            self.wake.notify_one();
        } else if wake {
            self.arm_for(now_ns, Input::PanelWake, self.hold_ns);
        }
        if let Some(hook) = self.display_power_hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            hook(mode != PowerMode::Off);
        }
    }

    /// While active, asks the watchdog for a thread-list refresh at most once every five seconds (new app threads).
    fn ui_refresh_due(&self, st: &mut State, now_ns: u64) -> bool {
        let due = st.active
            && !st.gpu_only
            && st.thermal_tier != ThermalTier::Critical
            && !st.refresh_pending
            && self.ui.as_ref().is_some_and(|u| u.refresh_due(now_ns));
        st.refresh_pending |= due;
        due
    }

    fn busy_enough(&self, now_ns: u64, active: bool) -> bool {
        let steady = self.state.lock().unwrap_or_else(|e| e.into_inner()).steady(now_ns);
        // Boot 31 kept a peak floor at just 14% busy indefinitely. On a continuous
        // stream let the governor choose the clock, with hysteresis for the higher
        // busy percentage at lower clocks. Touch and wake always bypass this.
        let threshold = match (steady, active) {
            (true, true) => STEADY_BUSY_KEEP_PCT,
            (true, false) => 70,
            _ => BUSY_KEEP_PCT,
        };
        self.sysfs.gpu_busy_pct().is_some_and(|p| p >= threshold)
    }

    fn watchdog_step(&self, now_ns: u64) -> Option<Option<Duration>> {
        // Off-hot-path busy probe queued by a slow/first frame while idle: lifts a saturated GPU off 231 MHz
        // without ever blocking `xh-ik-scanout` on sysfs I/O.
        let do_busy_probe = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let probe = std::mem::take(&mut st.pending_busy_probe);
            probe && !st.stop && st.showing() && !st.want_active && st.busy_demand
        };
        if do_busy_probe && self.busy_enough(now_ns, false) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.arm_from_probe(now_ns, self.hold_ns);
        }
        // Qualifying flips already update the deadline. Low-load compositor ticks may continue even
        // at idle, so only measured GPU use can extend an expiring hold without those events.
        let expiring = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            !st.stop && st.want_active && st.showing() && st.active && st.busy_demand && now_ns >= st.hold_until_ns
        };
        if expiring && self.busy_enough(now_ns, true) {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if !st.stop && st.showing() && st.want_active && st.busy_demand && now_ns >= st.hold_until_ns {
                st.busy_demand = false;
                st.gpu_only = true;
                st.hold_until_ns = now_ns.saturating_add(self.hold_ns);
                st.busy_extensions += 1;
            }
        }
        let (stop, do_touch_wake, target_on, need_floor, wait) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.stop {
                st.want_active = false;
                st.pending_touch_wake = false;
                st.pending_busy_probe = false;
                (true, false, false, true, None)
            } else {
                if st.want_active && (!st.showing() || now_ns >= st.hold_until_ns) {
                    st.want_active = false;
                    st.gpu_only = false;
                    st.hold_until_ns = 0;
                }
                let refresh = std::mem::take(&mut st.refresh_pending);
                let do_wake = st.showing() && std::mem::take(&mut st.pending_touch_wake);
                let target = st.want_active && st.showing();
                let pure_touch_wake = do_wake && target == st.active && !refresh && !expiring;
                // Recheck the thermal tier at the original hold interval even across the two lock bursts,
                // skipping apply_floor_now only when waking solely for a mid-burst touch_wake poke.
                let wait =
                    target.then(|| Duration::from_nanos(st.hold_until_ns.saturating_sub(now_ns).min(self.hold_ns)));
                (false, do_wake, target, !pure_touch_wake, wait)
            }
        };
        if do_touch_wake {
            let _io = self.sysfs_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.sysfs.poke_touch_wake();
        }
        if need_floor {
            self.apply_floor_now(target_on, false, now_ns);
        }
        if stop {
            None
        } else {
            Some(wait)
        }
    }
}

/// Interactive KGSL floor boost handle shared by `touch.rs`, `scanout_link.rs`, `panel.rs`, and `bridge.rs`.
pub struct KgslBoost {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for KgslBoost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KgslBoost(..)")
    }
}

impl KgslBoost {
    /// Probes KGSL sysfs and starts the zero-polling watchdog. The GPU floor needs `level` to request a hold (`Hold` or
    /// `Deadline`) and a writable `min_pwrlevel`; the CPU side ([`UiClamp`]) needs only `CAP_SYS_NICE` (xnuhost keeps
    /// it) and is off with `IKERNEL_UI_UCLAMP=0`. Returns `None` when neither applies.
    pub fn start(level: GpuLevel, anim_hold_ms: u32) -> Option<Arc<Self>> {
        let hold_ms = if anim_hold_ms > 0 { u64::from(anim_hold_ms) } else { DEFAULT_HOLD_MS };
        let ui = UiClamp::start();
        let kgsl = if matches!(level, GpuLevel::Governor) {
            logi!("ikernel: gpu boost: KGSL floor off (gpu-level=governor)");
            None
        } else {
            probe_kgsl()
        };
        match kgsl {
            Some((floors, floor, touch_wake_ok)) => {
                logi!(
                    "ikernel: gpu boost: KGSL min_pwrlevel floor {} MHz (idx {}, warm idx {}, hot idx {}, orig {}, hold {} ms, bursts <= {} ms apart, busy >= {}% or steady {}/70%, touch_wake={}, ui uclamp {})",
                    floor.freq_hz / 1_000_000,
                    floors.boost_idx,
                    floors.warm_idx,
                    floors.hot_idx,
                    floors.orig_idx,
                    hold_ms,
                    SMOOTH_FRAME_GAP_NS / 1_000_000,
                    BUSY_KEEP_PCT,
                    STEADY_BUSY_KEEP_PCT,
                    if touch_wake_ok { "on" } else { "off" },
                    if ui.is_some() { "on" } else { "off" }
                );
                Some(Self::with_floors(floors, hold_ms, Box::new(RealSysfs { touch_wake_ok }), true, ui))
            }
            None => {
                let ui = ui?;
                logi!("ikernel: gpu boost: no KGSL floor; ui uclamp on (hold {} ms)", hold_ms);
                Some(Self::with_floors(FloorProfile::simple(0, 0), hold_ms, Box::new(NullSysfs), true, Some(ui)))
            }
        }
    }

    #[cfg(test)]
    fn with_sysfs(
        orig_idx: usize,
        boost_idx: usize,
        hold_ms: u64,
        sysfs: Box<dyn Sysfs>,
        spawn_watchdog: bool,
        ui: Option<UiClamp>,
    ) -> Arc<Self> {
        Self::with_floors(FloorProfile::simple(orig_idx, boost_idx), hold_ms, sysfs, spawn_watchdog, ui)
    }

    fn with_floors(
        floors: FloorProfile,
        hold_ms: u64,
        sysfs: Box<dyn Sysfs>,
        spawn_watchdog: bool,
        ui: Option<UiClamp>,
    ) -> Arc<Self> {
        let inner = Arc::new(Inner {
            floors,
            hold_ns: hold_ms.saturating_mul(1_000_000),
            async_sysfs: spawn_watchdog,
            sysfs,
            ui,
            sysfs_lock: Mutex::new(()),
            display_power_hook: Mutex::new(None),
            control: Mutex::new(None),
            pushed_enclosure: AtomicBool::new(false),
            pushed_soc_deci_c: AtomicI32::new(THERMAL_UNKNOWN_DECI_C),
            pushed_case_deci_c: AtomicI32::new(THERMAL_UNKNOWN_DECI_C),
            pushed_batt_deci_c: AtomicI32::new(THERMAL_UNKNOWN_DECI_C),
            thermal_cache: Mutex::new((0, ThermalSample::default())),
            last_touch_wake_ns: AtomicU64::new(0),
            last_busy_probe_ns: AtomicU64::new(0),
            stopped: AtomicBool::new(false),
            write_failed: AtomicBool::new(false),
            state: Mutex::new(State {
                active: false,
                applied_idx: None,
                needs_restore: false,
                thermal_tier: ThermalTier::Full,
                thermal_filter: ThermalTierFilter::default(),
                want_active: false,
                gpu_only: false,
                pending_touch_wake: false,
                pending_busy_probe: false,
                busy_demand: false,
                power: PowerMode::On,
                stop: false,
                hold_until_ns: 0,
                seen_first_frame: false,
                last_frame_ns: 0,
                fast_since_ns: 0,
                last_fast_ns: 0,
                last_input_ns: 0,
                refresh_pending: false,
                busy_extensions: 0,
            }),
            wake: Condvar::new(),
        });
        let thread = if spawn_watchdog {
            let w = inner.clone();
            std::thread::Builder::new()
                .name("xh-ik-kgsl".into())
                .spawn(move || {
                    boost_kgsl_thread();
                    loop {
                        let started = xh_core::time::monotonic_ns();
                        let wait = match w.watchdog_step(started) {
                            None => break,
                            Some(d) => d,
                        };
                        let st = w.state.lock().unwrap_or_else(|e| e.into_inner());
                        if st.stop
                            || st.pending_touch_wake
                            || st.pending_busy_probe
                            || st.refresh_pending
                            || (st.want_active && st.showing()) != st.active
                        {
                            drop(st);
                            continue;
                        }
                        match wait {
                            None => {
                                drop(w.wake.wait(st).unwrap_or_else(|e| e.into_inner()));
                            }
                            Some(dur) => {
                                // The CPU task scan can consume a substantial part of this hold under pressure.
                                let elapsed =
                                    Duration::from_nanos(xh_core::time::monotonic_ns().saturating_sub(started));
                                if let Some(remaining) = dur.checked_sub(elapsed) {
                                    drop(w.wake.wait_timeout(st, remaining).unwrap_or_else(|e| e.into_inner()));
                                }
                            }
                        }
                    }
                })
                .ok()
        } else {
            None
        };
        Arc::new(Self { inner, thread: Mutex::new(thread) })
    }

    /// Finger and pen activity only request an interactive hold on the active display.
    pub fn on_touch(&self) {
        self.inner.touch_at(
            xh_core::time::monotonic_ns(),
            onebridges::brightness::display_power() != onebridges::brightness::DisplayPower::On,
        );
    }

    /// Physical power-down or accepted wake gesture. Full off waits for IDPW, while
    /// AOD keeps scanout enabled and needs the input edge to restore interactive clocks.
    pub fn on_power_key(&self, display_on: bool) {
        self.inner.power_key_at(xh_core::time::monotonic_ns(), display_on);
    }

    /// Scanout frame flip: holds the interactive GPU floor during active animations (not isolated idle ticks).
    pub fn on_frame(&self) {
        self.inner.on_frame_at(xh_core::time::monotonic_ns());
    }

    /// Display power change (`IDPW`): immediately drops the floor when the panel turns off and notifies any
    /// registered scanout listener.
    pub fn on_display_power(&self, mode: PowerMode) {
        self.inner.display_power_at(xh_core::time::monotonic_ns(), mode);
    }

    /// Registers a listener invoked on `IDPW` display power changes (`false` = lock/off, `true` = unlock/on).
    pub fn set_display_power_hook(&self, hook: DisplayPowerHook) {
        *self.inner.display_power_hook.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
    }

    /// Clears the display power listener (called when `ScanoutReceiver` stops).
    pub fn clear_display_power_hook(&self) {
        *self.inner.display_power_hook.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Attaches a control-link telemetry reporter for KGSL thermal-tier and write-error events.
    pub fn set_control_reporter(&self, control: ControlReporter) {
        *self.inner.control.lock().unwrap_or_else(|e| e.into_inner()) = Some(control);
    }

    /// Pushes cached SoC/case/battery readings (tenths of a degree C) from `ThermalAlsLink` so `KgslBoost`
    /// evaluates thermal step-downs with zero redundant PMIC sysfs reads, waking `xh-ik-kgsl` only when the
    /// dwell-filtered thermal tier actually changes.
    pub fn update_thermal(&self, soc_deci_c: Option<i32>, case_deci_c: Option<i32>, batt_deci_c: Option<i32>) {
        self.update_thermal_at(soc_deci_c, case_deci_c, batt_deci_c, xh_core::time::monotonic_ns());
    }

    fn update_thermal_at(
        &self,
        soc_deci_c: Option<i32>,
        case_deci_c: Option<i32>,
        batt_deci_c: Option<i32>,
        now_ns: u64,
    ) {
        self.inner.pushed_soc_deci_c.store(soc_deci_c.unwrap_or(THERMAL_UNKNOWN_DECI_C), Ordering::Relaxed);
        self.inner.pushed_case_deci_c.store(case_deci_c.unwrap_or(THERMAL_UNKNOWN_DECI_C), Ordering::Relaxed);
        self.inner.pushed_batt_deci_c.store(batt_deci_c.unwrap_or(THERMAL_UNKNOWN_DECI_C), Ordering::Relaxed);
        self.inner.pushed_enclosure.store(true, Ordering::Release);
        let sample = ThermalSample { kgsl_thermal_pwrlevel: None, soc_deci_c, case_deci_c, batt_deci_c };
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        let next_tier = st.thermal_filter.step(sample, now_ns);
        if st.active && next_tier != st.thermal_tier {
            st.refresh_pending = true;
            self.inner.wake.notify_one();
        }
    }

    /// Pushes only the SoC junction reading (tenths of a degree C) without overriding enclosure sysfs reads.
    pub fn update_soc_temp(&self, soc_deci_c: Option<i32>) {
        self.inner.pushed_soc_deci_c.store(soc_deci_c.unwrap_or(THERMAL_UNKNOWN_DECI_C), Ordering::Relaxed);
    }

    /// Restores One UI's original `min_pwrlevel` and stops the watchdog thread. Idempotent.
    pub fn stop(&self) {
        if self.inner.stopped.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
            st.stop = true;
            st.want_active = false;
            st.pending_touch_wake = false;
            st.pending_busy_probe = false;
            st.hold_until_ns = 0;
            self.inner.wake.notify_all();
        }
        if let Some(t) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = t.join();
        }
        // Guarantee restore even when no watchdog thread ran (or exited before observing active=true).
        self.inner.apply_floor_now(false, true, xh_core::time::monotonic_ns());
    }
}

impl Drop for KgslBoost {
    fn drop(&mut self) {
        self.stop();
    }
}

/// KGSL's floor, when it can be raised: (floor profile with thermal step-downs, interactive level, `touch_wake` writable).
fn probe_kgsl() -> Option<(FloorProfile, InteractiveLevel, bool)> {
    let freqs_raw = xh_core::fs::read_bytes(FREQS_PATH, 4096).ok()?;
    let freqs = parse_frequencies(&String::from_utf8_lossy(&freqs_raw));
    let floor = pick_interactive_level(&freqs)?;
    let raw = xh_core::fs::read_bytes(MIN_PWRLEVEL_PATH, 31).ok()?;
    let orig_idx = String::from_utf8_lossy(&raw).trim().parse::<usize>().ok()?;
    if orig_idx <= floor.pwrlevel_idx {
        return None;
    }
    // Verify write permission with a no-op write of the original value.
    std::fs::write(MIN_PWRLEVEL_PATH, format!("{orig_idx}\n")).ok()?;
    let touch_wake_ok = std::fs::OpenOptions::new().write(true).open(TOUCH_WAKE_PATH).is_ok();
    let profile = FloorProfile::from_freqs(&freqs, orig_idx, floor.pwrlevel_idx);
    Some((profile, floor, touch_wake_ok))
}

// ---- the CPU side: uclamp.min for iOS's UI threads, set from xnuhost ------------------------------------------------

/// Linux SCHED_OTHER (SCHED_NORMAL).
const SCHED_OTHER: u32 = 0;
/// KEEP_POLICY | KEEP_PARAMS | UTIL_CLAMP_MIN: only uclamp.min changes; the policy and nice stay what they are.
const UCLAMP_MIN_ONLY: u64 = 0x08 | 0x10 | 0x20;
/// The tiers ikernel's proc.rs gives by nice (UiSchedTier): compositor/shell and its display threads, apps.
const UI_NICE: i32 = -8;
const APP_NICE: i32 = -4;
const UI_UCLAMP: u32 = 768;
const APP_UCLAMP: u32 = 512;
/// How long the list of xnuhost's descendant processes is trusted before /proc is read again.
const PROC_CACHE_NS: u64 = 2_000_000_000;
/// The summary line: at most this often (on a burst's start).
const UI_LOG_NS: u64 = 60_000_000_000;

/// A thread's scheduling as `sched_getattr` reads it, plus its process and thread `comm` (15-byte Linux task name).
#[derive(Clone, Debug, PartialEq, Eq)]
struct ThreadSched {
    tid: i32,
    policy: u32,
    nice: i32,
    util_min: u32,
    util_max: u32,
    proc_comm: String,
    thread_comm: String,
}

impl Default for ThreadSched {
    fn default() -> Self {
        Self {
            tid: 0,
            policy: 0,
            nice: 0,
            util_min: 0,
            util_max: 1024,
            proc_comm: String::new(),
            thread_comm: String::new(),
        }
    }
}

/// The uclamp.min a thread gets during a burst from its nice alone: SCHED_OTHER only, so a thread of iOS's realtime
/// band (SCHED_FIFO, realtime.rs) is never touched, and nothing here ever makes one.
fn ui_uclamp_for(policy: u32, nice: i32) -> Option<u32> {
    if policy != SCHED_OTHER {
        None
    } else if nice <= UI_NICE {
        Some(UI_UCLAMP)
    } else if nice <= APP_NICE {
        Some(APP_UCLAMP)
    } else {
        None
    }
}

/// True when an `ikernel-gpuhost` thread is a background/compiler/housekeeping thread that must stay unboosted
/// so it never steals prime/big cores from per-frame `backboardd` / `m2v-submit` / `scanout-link` work.
fn is_background_gpuhost_thread(thread_comm: &str) -> bool {
    thread_comm.starts_with("reims-vgpu.grap")
        || thread_comm.starts_with("rvg-compile-")
        || thread_comm.starts_with("rvg-views-age")
        || thread_comm.starts_with("rvg-views-let-g")
        || thread_comm.starts_with("rvg-private-tak")
        || thread_comm.starts_with("rvg-pool-")
        || thread_comm.starts_with("reims-vgpu.prec")
        || thread_comm.starts_with("reims-vgpu.heap")
        || thread_comm.starts_with("frame-hint")
        || thread_comm.starts_with("gpu-reclaim")
        || thread_comm.starts_with("gpu-return")
        || thread_comm.starts_with("peer-watch")
        || thread_comm.starts_with("disk_cache")
        || thread_comm.starts_with("rgfx-q-bg")
        || thread_comm.starts_with("rgfx-lane-bg")
        || thread_comm == "sigterm-wait"
        || thread_comm == "signal-dump"
}

/// Active `ikernel-gpuhost` render/runtime threads eligible for [`APP_UCLAMP`] (explicit allowlist so unknown
/// housekeeping/compiler threads never get default-boosted).
fn is_active_gpuhost_thread(thread_comm: &str) -> bool {
    thread_comm == "ikernel-gpuhost"
        || thread_comm.starts_with("reims-vgpu.rt-h")
        || thread_comm.starts_with("rvg-into-pages-")
        || thread_comm.starts_with("reims-vgpu.page")
        || thread_comm
            .strip_prefix("rvg-views-")
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        || thread_comm.starts_with("rgfx-q-")
        || thread_comm.starts_with("rgfx-lane-")
        || thread_comm.starts_with("rgfx-ring")
        || thread_comm.starts_with("m2v-")
        || thread_comm.starts_with("Metal")
        || thread_comm.starts_with("CAMetal")
        || thread_comm.starts_with("CA::")
        || thread_comm.starts_with("gpulink")
        || thread_comm.starts_with("vulkan")
        || thread_comm.starts_with("vk-")
        || thread_comm.starts_with("turnip")
        || thread_comm.starts_with("tu_")
}

fn is_poster(proc_comm: &str) -> bool {
    proc_comm == "PosterBoard" || proc_comm.contains("PosterEx")
}

// The scanner still returns demoted threads so UiClamp can undo previous boosts.
// Skip the /proc task-name read when the classifier cannot use it. Keep the
// existing nice-only fast path for ordinary foreground apps.
fn needs_thread_comm(policy: u32, nice: i32, proc_comm: &str) -> bool {
    policy == SCHED_OTHER
        && nice > UI_NICE
        && (proc_comm == "ikernel-gpuhost"
            || (ui_uclamp_for(policy, nice).is_none() && (nice <= 0 || (nice == 4 && is_poster(proc_comm)))))
}

/// Full `UiClamp` tier classification combining nice tiers (`ikernel/src/proc.rs`) and process/thread `comm` names.
/// Strictly `SCHED_OTHER` only (never touches `SCHED_FIFO`/`SCHED_RR`/`SCHED_IDLE`):
/// - [`UI_UCLAMP`] (768): `backboardd`, `SpringBoard`, `WindowServer`, hot `ikernel-gpuhost` per-frame threads
///   (`reims-vgpu.wind*`, `m2v-submit*`, `m2v-complete*`, `gpu-service*`, `scanout-link*`, `display-link*`,
///   `rgfx-ctrl*`, `rgfx-vbl*`, `rgfx-ring0*`, `rgfx-q-ui*`, `rgfx-lane-ui*`, `CARenderServer`, `RenderServer`), or
///   any `SCHED_OTHER` thread with `nice <= -8`.
/// - [`APP_UCLAMP`] (512): foreground apps (`nice <= -4`), `MercuryPosterEx` / `*PosterEx*` / `PosterBoard` (Lock
///   Screen Liquid Glass poster renderers — kept at lower CFS weight `nice +4` so `backboardd` wins tie-breaks,
///   while placed on big/prime cores during bursts), `ikernel-gpuhost` main/Vulkan/Turnip/Metal threads (excluding
///   background shader-compile pool `reims-vgpu.grap` and poster/background queue workers `rgfx-q-bg` / `rgfx-lane-bg`),
///   `CommCenter`, `mediaserverd`, `runningboardd`, `UIKitSystem`, and `Metal` / `CAMetal` / `CA::` / `gpulink` /
///   `vulkan` / `turnip` threads.
fn ui_uclamp_for_thread(policy: u32, nice: i32, proc_comm: &str, thread_comm: &str) -> Option<u32> {
    if policy != SCHED_OTHER {
        return None;
    }
    // Native threads.rs maps utility/background/maintenance work to noninteractive nice values.
    // The poster is special: even its interactive workers start at +4. Do not promote its +8/+12/+16
    // workers, or let e.g. a Metal thread name override a real guest background QoS assignment.
    let poster = is_poster(proc_comm);
    if proc_comm != "ikernel-gpuhost" && nice > 0 && !(poster && nice == 4) {
        return None;
    }
    if nice <= UI_NICE
        || (matches!(proc_comm, "backboardd" | "SpringBoard" | "WindowServer") && nice < 0)
        || thread_comm.starts_with("reims-vgpu.wind")
        || thread_comm.starts_with("m2v-submit")
        || thread_comm.starts_with("m2v-complete")
        || thread_comm.starts_with("gpu-service")
        || thread_comm.starts_with("scanout-link")
        || thread_comm.starts_with("display-link")
        || thread_comm.starts_with("rgfx-ctrl")
        || thread_comm.starts_with("rgfx-vbl")
        || thread_comm.starts_with("rgfx-ring0")
        || thread_comm.starts_with("rgfx-q-ui")
        || thread_comm.starts_with("rgfx-lane-ui")
        || thread_comm.starts_with("CARenderServer")
        || thread_comm.starts_with("RenderServer")
    {
        return Some(UI_UCLAMP);
    }
    if proc_comm == "ikernel-gpuhost" {
        if is_background_gpuhost_thread(thread_comm) {
            return None;
        }
        return (nice <= APP_NICE || is_active_gpuhost_thread(thread_comm)).then_some(APP_UCLAMP);
    }
    if nice <= APP_NICE
        || poster
        || matches!(proc_comm, "CommCenter" | "mediaserverd" | "runningboardd" | "UIKitSystem")
        || thread_comm.starts_with("Metal")
        || thread_comm.starts_with("CAMetal")
        || thread_comm.starts_with("CA::")
        || thread_comm.starts_with("gpulink")
        || thread_comm.starts_with("vulkan")
        || thread_comm.starts_with("vk-")
        || thread_comm.starts_with("turnip")
        || thread_comm.starts_with("tu_")
    {
        return Some(APP_UCLAMP);
    }
    None
}

/// `(comm, ppid)` of a `/proc/<pid>/stat` line (the name in parentheses may hold spaces and parentheses).
fn parse_stat_comm_ppid(stat: &str) -> Option<(String, i32)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = stat[open + 1..close].to_owned();
    let rest = &stat[close + 1..];
    let ppid = rest.split_ascii_whitespace().nth(1)?.parse().ok()?;
    Some((comm, ppid))
}

/// `ppid` of a `/proc/<pid>/stat` line (the name in parentheses may hold spaces and parentheses).
#[cfg(test)]
fn parse_stat_ppid(stat: &str) -> Option<i32> {
    parse_stat_comm_ppid(stat).map(|(_, ppid)| ppid)
}

/// Visit each child once, even if /proc races a reparent. Avoid rescanning every
/// Android process for each guest PID during a burst.
fn descendants(root: i32, mut children: HashMap<i32, Vec<(i32, String)>>) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    let mut frontier = vec![root];
    let mut seen = HashSet::from([root]);
    while let Some(parent) = frontier.pop() {
        let Some(tasks) = children.remove(&parent) else { continue };
        for (pid, comm) in tasks {
            if seen.insert(pid) {
                out.push((pid, comm));
                frontier.push(pid);
            }
        }
    }
    out
}

/// Where UiClamp reads and sets threads (the kernel, or a test's).
trait SchedOps: Send + Sync {
    /// The threads of xnuhost's descendant processes (ikernel's tree, the GPU host), not xnuhost's own.
    /// Apply the clamp as each thread is found. Stop the walk if the kernel refuses the operation.
    fn visit_threads(&self, now_ns: u64, visit: &mut dyn FnMut(&ThreadSched) -> ControlFlow<()>) -> ControlFlow<()>;
    fn read(&self, tid: i32) -> Option<ThreadSched>;
    /// Err: the errno.
    fn set_uclamp_min(&self, tid: i32, util_min: u32) -> Result<(), i32>;
}

#[repr(C)]
#[derive(Default)]
struct SchedAttr {
    size: u32,
    policy: u32,
    flags: u64,
    nice: i32,
    priority: u32,
    runtime: u64,
    deadline: u64,
    period: u64,
    util_min: u32,
    util_max: u32,
}

struct KernelSched {
    root: i32,
    cache: Mutex<ProcCache>,
}

#[derive(Default)]
struct ProcCache {
    at_ns: u64,
    procs: Vec<(i32, String)>,
}

fn display_process(comm: &str) -> bool {
    matches!(comm, "ikernel-gpuhost" | "backboardd" | "SpringBoard" | "WindowServer")
}

/// A cached display PID is only a hint. Recheck its name and current parent chain before using it.
/// Anything missing, reparented or unusually deep falls back to ordinary descendant discovery.
fn current_display_child(root: i32, pid: i32, comm: &str, mut stat: impl FnMut(i32) -> Option<(String, i32)>) -> bool {
    let Some((name, mut parent)) = stat(pid) else { return false };
    if name != comm || pid == root {
        return false;
    }
    for _ in 0..8 {
        if parent == root {
            return true;
        }
        if parent <= 0 || parent == pid {
            return false;
        }
        let Some((_, ppid)) = stat(parent) else { return false };
        parent = ppid;
    }
    false
}

impl ProcCache {
    fn visit(
        &mut self,
        now_ns: u64,
        mut still_ours: impl FnMut(i32, &str) -> bool,
        discover: impl FnOnce() -> Vec<(i32, String)>,
        mut visit: impl FnMut(i32, &str) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        // S23 Ultra #470: 55–61 ms from key-down to scan completion. Start known display
        // workers before walking all of /proc, even after a long AOD interval. Always run the
        // normal refresh too, picking up restarts, new apps and changed QoS in the same burst.
        let mut early = Vec::new();
        let mut refresh = self.at_ns == 0 || now_ns.saturating_sub(self.at_ns) >= PROC_CACHE_NS;
        for (pid, comm) in &self.procs {
            if !display_process(comm) && !is_poster(comm) {
                continue;
            }
            if !still_ours(*pid, comm) {
                refresh = true; // A restart during a quick lock/wake invalidates even a warm cache.
                continue;
            }
            visit(*pid, comm)?;
            early.push((*pid, comm.clone()));
        }
        if refresh {
            self.procs = discover();
            // The Lock Screen poster starts work before IDPW On. Keep its existing,
            // lower tier and scan it just after the compositor and GPU host.
            self.procs.sort_by_key(|(_, comm)| (!display_process(comm), !is_poster(comm)));
            self.at_ns = now_ns.max(1);
        }
        for proc in &self.procs {
            if !early.contains(proc) {
                visit(proc.0, &proc.1)?;
            }
        }
        ControlFlow::Continue(())
    }
}

impl KernelSched {
    fn proc_stat(pid: i32) -> Option<(String, i32)> {
        let stat = xh_core::fs::read_bytes(format!("/proc/{pid}/stat"), 512).ok()?;
        parse_stat_comm_ppid(&String::from_utf8_lossy(&stat))
    }

    fn descendant_procs(&self) -> Vec<(i32, String)> {
        let mut children = HashMap::<i32, Vec<(i32, String)>>::new();
        if let Ok(dir) = std::fs::read_dir("/proc") {
            for e in dir.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
                if let Some((comm, ppid)) = Self::proc_stat(pid) {
                    children.entry(ppid).or_default().push((pid, comm));
                }
            }
        }
        descendants(self.root, children)
    }

    fn read_sched_attr(&self, tid: i32) -> Option<(u32, i32, u32, u32)> {
        let mut a = SchedAttr::default();
        let size = std::mem::size_of::<SchedAttr>() as u32;
        // SAFETY: sched_getattr fills at most `size` bytes of `a`.
        let r = unsafe { libc::syscall(libc::SYS_sched_getattr, tid, &mut a as *mut SchedAttr, size, 0u32) };
        (r == 0).then_some((a.policy, a.nice, a.util_min, a.util_max))
    }
}

impl SchedOps for KernelSched {
    fn visit_threads(&self, now_ns: u64, visit: &mut dyn FnMut(&ThreadSched) -> ControlFlow<()>) -> ControlFlow<()> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner()).visit(
            now_ns,
            |pid, comm| current_display_child(self.root, pid, comm, Self::proc_stat),
            || self.descendant_procs(),
            |pid, proc_comm| {
                let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
                    return ControlFlow::Continue(());
                };
                let mut t = ThreadSched { proc_comm: proc_comm.to_owned(), ..Default::default() };
                for task in tasks.flatten() {
                    let Some(tid) = task.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
                    let Some((policy, nice, util_min, util_max)) = self.read_sched_attr(tid) else { continue };
                    (t.tid, t.policy, t.nice, t.util_min, t.util_max) = (tid, policy, nice, util_min, util_max);
                    t.thread_comm.clear();
                    if needs_thread_comm(policy, nice, proc_comm) {
                        if let Ok(name) = xh_core::fs::read_bytes(format!("/proc/{pid}/task/{tid}/comm"), 64) {
                            t.thread_comm.push_str(String::from_utf8_lossy(&name).trim());
                        }
                    }
                    visit(&t)?;
                }
                ControlFlow::Continue(())
            },
        )
    }

    fn read(&self, tid: i32) -> Option<ThreadSched> {
        let (policy, nice, util_min, util_max) = self.read_sched_attr(tid)?;
        Some(ThreadSched {
            tid,
            policy,
            nice,
            util_min,
            util_max,
            proc_comm: String::new(),
            thread_comm: String::new(),
        })
    }

    fn set_uclamp_min(&self, tid: i32, util_min: u32) -> Result<(), i32> {
        loop {
            if crate::task::sched_setattr_uclamp(tid, UCLAMP_MIN_ONLY, util_min, 0) == 0 {
                return Ok(());
            }
            let e = xh_core::sys::errno();
            if e != libc::EINTR {
                return Err(e);
            }
        }
    }
}

/// Smooth thermal scaling for [`UiClamp`] `uclamp.min` ceilings (`Full -> Warm -> Hot -> Off`).
/// Keeps `backboardd`/`SpringBoard` prioritized on Big cores while eliminating unnecessary 3.15–3.40 GHz OPP
/// boosts as SoC warms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UiBoostLevel {
    #[default]
    Off,
    Hot,
    Warm,
    Full,
}

impl UiBoostLevel {
    fn for_tier(tier: ThermalTier) -> Self {
        match tier {
            ThermalTier::Full => Self::Full,
            ThermalTier::Warm => Self::Warm,
            ThermalTier::Hot => Self::Hot,
            ThermalTier::Critical => Self::Off,
        }
    }

    fn scale(self, base: u32) -> u32 {
        match self {
            Self::Off => 0,
            Self::Full => base,
            Self::Warm => {
                if base >= UI_UCLAMP {
                    640
                } else {
                    448
                }
            }
            Self::Hot => {
                if base >= UI_UCLAMP {
                    512
                } else {
                    320
                }
            }
        }
    }

    fn ui_cap(self) -> u32 {
        self.scale(UI_UCLAMP)
    }

    fn app_cap(self) -> u32 {
        self.scale(APP_UCLAMP)
    }
}

#[derive(Default)]
struct UiState {
    level: UiBoostLevel,
    /// tid -> (Android's original minimum, our last write). Only restore clamps we still own.
    applied: HashMap<i32, (u32, u32)>,
    last_scan_ns: u64,
    last_log_ns: u64,
    disabled: bool,
    bursts: u64,
}

/// What one scan did, for the log and the tests.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UiScan {
    ui: u32,
    app: u32,
    readback_ok: u32,
    failed: u32,
}

/// The CPU half of a touch or animation burst: iOS's UI threads get `uclamp.min` from xnuhost (which has
/// `CAP_SYS_NICE`; the ikernel tree does not, so its own request fails), and lose it at idle, display off and stop.
pub struct UiClamp {
    ops: Box<dyn SchedOps>,
    last_scan_ns: AtomicU64,
    st: Mutex<UiState>,
}

impl UiClamp {
    /// None with `IKERNEL_UI_UCLAMP=0`.
    fn start() -> Option<UiClamp> {
        if std::env::var_os("IKERNEL_UI_UCLAMP").is_some_and(|v| v == "0") {
            logi!("ikernel: ui uclamp: off (IKERNEL_UI_UCLAMP=0)");
            return None;
        }
        // SAFETY: getpid has no preconditions.
        let root = unsafe { libc::getpid() };
        Some(Self::with_ops(Box::new(KernelSched { root, cache: Mutex::default() })))
    }

    fn with_ops(ops: Box<dyn SchedOps>) -> UiClamp {
        UiClamp { ops, last_scan_ns: AtomicU64::new(0), st: Mutex::new(UiState::default()) }
    }

    /// While on, a refresh is due every five seconds (cheap check from the event paths).
    fn refresh_due(&self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.last_scan_ns.load(Ordering::Relaxed)) >= UI_REFRESH_NS
    }

    fn restore(&self, st: &mut UiState) {
        st.level = UiBoostLevel::Off;
        for (tid, (original, written)) in st.applied.drain() {
            if self.ops.read(tid).is_some_and(|t| t.policy == SCHED_OTHER && t.util_min == written) {
                let _ = self.ops.set_uclamp_min(tid, original);
            }
        }
    }

    #[cfg(test)]
    fn set(&self, on: bool, now_ns: u64) -> Option<UiScan> {
        self.set_level(if on { UiBoostLevel::Full } else { UiBoostLevel::Off }, now_ns)
    }

    /// Applies `level` (`Full`/`Warm`/`Hot`), rescanning immediately on a level transition or every `UI_REFRESH_NS`.
    /// `UiBoostLevel::Off` restores previous minima.
    fn set_level(&self, level: UiBoostLevel, now_ns: u64) -> Option<UiScan> {
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if st.disabled {
            return None;
        }
        if level == UiBoostLevel::Off {
            self.restore(&mut st);
            return None;
        }
        let level_changed = st.level != level;
        if !level_changed && now_ns.saturating_sub(st.last_scan_ns) < UI_REFRESH_NS {
            return None;
        }
        let first = st.level == UiBoostLevel::Off;
        st.level = level;
        st.last_scan_ns = now_ns;
        self.last_scan_ns.store(now_ns, Ordering::Relaxed);
        if first {
            st.bursts += 1;
        }
        let report = first && (st.last_log_ns == 0 || now_ns.saturating_sub(st.last_log_ns) >= UI_LOG_NS);
        let mut first_display_us = None;
        let mut scan = UiScan::default();
        let ui_target = level.ui_cap();
        let app_target = level.app_cap();
        let result = self.ops.visit_threads(now_ns, &mut |t| {
            if t.policy != SCHED_OTHER {
                return ControlFlow::Continue(());
            }
            let original = match st.applied.get(&t.tid) {
                Some(&(_, written)) if written != t.util_min => return ControlFlow::Continue(()), // another owner changed it
                Some(&(original, _)) => original,
                None => t.util_min,
            };
            // QoS may decrease within a single long interaction. Reconcile both directions on the same
            // event-driven refresh rather than leaving a demoted thread boosted until display-off.
            // Never request uclamp.min > uclamp.max (Linux returns EINVAL when boot pace or bg backoff caps uclamp.max).
            let hint = ui_uclamp_for_thread(t.policy, t.nice, &t.proc_comm, &t.thread_comm).map(|b| level.scale(b));
            let want = original.max(hint.unwrap_or(0)).min(t.util_max);
            if t.util_min == want {
                return ControlFlow::Continue(());
            }
            match self.ops.set_uclamp_min(t.tid, want) {
                Ok(()) => {
                    if want == original {
                        st.applied.remove(&t.tid);
                        return ControlFlow::Continue(());
                    }
                    st.applied.insert(t.tid, (original, want));
                    if ui_target > 0 && hint == Some(ui_target) {
                        scan.ui += 1;
                    } else {
                        scan.app += 1;
                    }
                    // Readback only on logged bursts to avoid redundant sched_getattr syscalls on every burst/refresh.
                    if report && self.ops.read(t.tid).is_some_and(|r| r.util_min == want && r.policy == t.policy) {
                        scan.readback_ok += 1;
                        if first_display_us.is_none()
                            && ui_target > 0
                            && hint == Some(ui_target)
                            && display_process(&t.proc_comm)
                        {
                            first_display_us = Some(xh_core::time::monotonic_ns().saturating_sub(now_ns) / 1000);
                        }
                    }
                }
                Err(e @ (libc::EPERM | libc::E2BIG | libc::EOPNOTSUPP)) => {
                    st.disabled = true;
                    self.last_scan_ns.store(u64::MAX, Ordering::Relaxed);
                    logi!(
                        "ikernel: ui uclamp: refused (errno {}: unsupported or no CAP_SYS_NICE): off for this session",
                        e
                    );
                    return ControlFlow::Break(());
                }
                Err(_) => scan.failed += 1, // ESRCH or EINVAL race with concurrent uclamp.max tightening
            }
            ControlFlow::Continue(())
        });
        if result.is_break() {
            self.restore(&mut st);
            return Some(scan);
        }
        if report {
            st.last_log_ns = now_ns;
            let scan_us = xh_core::time::monotonic_ns().saturating_sub(now_ns) / 1000;
            let display = first_display_us.map_or_else(|| "none".to_owned(), |us| us.to_string());
            logi!(
                "ikernel: ui uclamp: burst {}: uclamp.min {} on {} thread(s), {} on {} (readback {}/{}, {} gone; SCHED_OTHER only, from xnuhost; restore at idle) first-display-us={} scan-us={}",
                st.bursts,
                ui_target,
                scan.ui,
                app_target,
                scan.app,
                scan.readback_ok,
                scan.ui + scan.app,
                scan.failed,
                display,
                scan_us
            );
        }
        Some(scan)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockSysfs {
        writes: Arc<Mutex<Vec<usize>>>,
        wakes: Arc<AtomicU64>,
    }

    impl Sysfs for MockSysfs {
        fn write_min_pwrlevel(&self, idx: usize) -> bool {
            self.writes.lock().unwrap().push(idx);
            true
        }

        fn poke_touch_wake(&self) {
            self.wakes.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn continuous_drag_does_not_spam_kgsl_wakes_or_pmic_thermal_reads() {
        struct CountingSysfs {
            writes: Arc<Mutex<Vec<usize>>>,
            wakes: Arc<AtomicU64>,
            thermal_reads: Arc<AtomicU64>,
        }
        impl Sysfs for CountingSysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                self.writes.lock().unwrap().push(idx);
                true
            }
            fn poke_touch_wake(&self) {
                self.wakes.fetch_add(1, Ordering::Relaxed);
            }
            fn thermal_sample(&self) -> ThermalSample {
                self.thermal_reads.fetch_add(1, Ordering::Relaxed);
                ThermalSample { case_deci_c: Some(360), batt_deci_c: Some(320), ..ThermalSample::default() }
            }
        }

        let wakes = Arc::new(AtomicU64::new(0));
        let thermal_reads = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            7,
            1200,
            Box::new(CountingSysfs {
                writes: Arc::new(Mutex::new(Vec::new())),
                wakes: wakes.clone(),
                thermal_reads: thermal_reads.clone(),
            }),
            false,
            None,
        );
        let k = &boost.inner;
        let start = 1_000_000_000;
        k.touch_at(start, false);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 1);
        for frame in 1..=120 {
            let now = start + frame * 8_333_333;
            k.on_frame_at(now);
            k.touch_at(now, false);
        }
        // Active burst already holds the floor: zero redundant touch_wake or 20 Hz thermal reads during drag.
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 1);
        // When scanout pauses (> 25 ms) during touches, touch_wake pokes once per 50 ms to keep Adreno GMU out
        // of IFPC without triggering any redundant PMIC thermal reads.
        for frame in 1..=8 {
            k.touch_at(start + 1_000_000_000 + frame * 8_333_333, false);
        }
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 1);
        // After the hold expires, a fresh touch pokes touch_wake once again.
        assert_eq!(k.watchdog_step(start + 3_000_000_000), Some(None));
        k.touch_at(start + 3_100_000_000, false);
        assert_eq!(wakes.load(Ordering::Relaxed), 3);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn null_sysfs_never_pokes_touch_wake_and_pushed_thermal_skips_pmic_reads() {
        assert!(!NullSysfs.has_touch_wake());

        struct SpySysfs {
            writes: Arc<Mutex<Vec<usize>>>,
            thermal_reads: Arc<AtomicU64>,
            kgsl_reads: Arc<AtomicU64>,
        }
        impl Sysfs for SpySysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                self.writes.lock().unwrap().push(idx);
                true
            }
            fn poke_touch_wake(&self) {}
            fn has_touch_wake(&self) -> bool {
                false
            }
            fn kgsl_thermal_pwrlevel(&self) -> Option<usize> {
                self.kgsl_reads.fetch_add(1, Ordering::Relaxed);
                Some(0)
            }
            fn thermal_sample(&self) -> ThermalSample {
                self.thermal_reads.fetch_add(1, Ordering::Relaxed);
                ThermalSample::default()
            }
        }
        let writes = Arc::new(Mutex::new(Vec::new()));
        let thermal_reads = Arc::new(AtomicU64::new(0));
        let kgsl_reads = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            0,
            1000,
            Box::new(SpySysfs {
                writes: writes.clone(),
                thermal_reads: thermal_reads.clone(),
                kgsl_reads: kgsl_reads.clone(),
            }),
            false,
            None,
        );
        // Push temperatures from ThermalAlsLink: zero PMIC thermal_sample() reads, and KGSL reads cached >= 1 s.
        boost.update_thermal(Some(550), Some(350), Some(320));
        boost.inner.touch_at(1_000_000_000, false);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 0);
        assert_eq!(kgsl_reads.load(Ordering::Relaxed), 1);
        boost.inner.watchdog_step(1_500_000_000);
        assert_eq!(kgsl_reads.load(Ordering::Relaxed), 1, "cached within 1000 ms");
        boost.inner.watchdog_step(2_000_000_000);
        assert_eq!(thermal_reads.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn touch_and_animation_boost_then_restore_on_idle_and_display_off() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            7,
            1200,
            Box::new(MockSysfs { writes: writes.clone(), wakes: wakes.clone() }),
            false,
            None,
        );

        // Isolated clock-tick frames (60 s apart) do not raise the GPU floor.
        boost.inner.on_frame_at(1_000_000_000);
        boost.inner.on_frame_at(61_000_000_000);
        assert!(writes.lock().unwrap().is_empty());

        // Consecutive animation frames (8.3 ms apart) raise the floor to idx 7 (629 MHz).
        boost.inner.on_frame_at(61_008_333_333);
        assert_eq!(*writes.lock().unwrap(), vec![7]);

        // Before hold expiry, watchdog reports remaining wait; after expiry, restores orig idx 13.
        let rem = boost.inner.watchdog_step(61_500_000_000).unwrap();
        assert!(rem.is_some());
        assert_eq!(*writes.lock().unwrap(), vec![7]);
        let idle = boost.inner.watchdog_step(62_300_000_000).unwrap();
        assert!(idle.is_none());
        assert_eq!(*writes.lock().unwrap(), vec![7, 13]);

        // Touch pokes touch_wake (cooldown-gated) and re-arms floor; display off drops immediately.
        boost.inner.touch_at(70_000_000_000, false);
        boost.inner.touch_at(70_010_000_000, false);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(*writes.lock().unwrap(), vec![7, 13, 7]);
        boost.on_display_power(PowerMode::Off);
        assert_eq!(*writes.lock().unwrap(), vec![7, 13, 7, 13]);

        // Touch while display is off does nothing.
        boost.inner.touch_at(71_000_000_000, false);
        assert_eq!(*writes.lock().unwrap(), vec![7, 13, 7, 13]);

        // Re-enable display, boost, and verify stop() restores orig idx 13.
        boost.on_display_power(PowerMode::On);
        boost.inner.touch_at(72_000_000_000, false);
        assert_eq!(*writes.lock().unwrap(), vec![7, 13, 7, 13, 7]);
        boost.stop();
        assert_eq!(*writes.lock().unwrap(), vec![7, 13, 7, 13, 7, 13]);
    }

    #[test]
    fn power_key_covers_boot33_dim_frame_then_releases_without_idle_flips() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            0,
            1200,
            Box::new(MockSysfs { writes: writes.clone(), wakes: wakes.clone() }),
            false,
            None,
        );
        let key = 318_480_949_000_000;
        boost.inner.power_key_at(key, true);
        assert_eq!(boost.inner.watchdog_step(key), Some(Some(Duration::from_millis(1200))));
        // The last animation flip would ordinarily expire at 318482.499.
        boost.inner.on_frame_at(key + 340_000_000);
        boost.inner.on_frame_at(key + 350_000_000);
        assert_eq!(boost.inner.watchdog_step(key + 1_550_000_000), Some(Some(Duration::from_millis(850))));
        assert_eq!(boost.inner.watchdog_step(key + 2_125_000_000), Some(Some(Duration::from_millis(275))));
        assert_eq!(*writes.lock().unwrap(), [0]);
        assert_eq!(boost.inner.watchdog_step(key + 2_400_000_000), Some(None));
        assert_eq!(*writes.lock().unwrap(), [0, 13]);

        // AOD is still showing, so a wake needs one normal hold. Off cancels even a lock hold.
        boost.inner.power_key_at(key + 5_000_000_000, false);
        assert_eq!(boost.inner.watchdog_step(key + 6_200_000_000), Some(None));
        boost.inner.power_key_at(key + 7_000_000_000, true);
        boost.on_display_power(PowerMode::Off);
        boost.inner.power_key_at(key + 8_000_000_000, false);
        assert_eq!(*writes.lock().unwrap(), [0, 13, 0, 13, 0, 13]);
        assert_eq!(wakes.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn aod_ignores_contacts_in_both_power_orders_and_preserves_the_side_key_hold() {
        use super::super::touch::{handle_key_event, WakeGesture, KEY_WAKEUP};
        use xh_core::evdev::{
            codes::{EV_KEY, KEY_POWER},
            InputEvent,
        };

        // The phone tool sends a PMIC KEY_POWER down/up pair. IDPW may be handled
        // before the sending thread returns from panel.send, or well afterwards.
        let wake = WakeGesture::new(true);
        let event = |code, value| InputEvent { sec: 1, usec: 0, kind: EV_KEY, code, value };
        let down = handle_key_event(&event(KEY_POWER, 1), &wake, true, 0);
        assert!(down.is_power_key && down.wake_tsp && !down.wire.is_empty());
        assert!(!handle_key_event(&event(KEY_POWER, 0), &wake, true, 1).wake_tsp);
        let tap = handle_key_event(&event(KEY_WAKEUP, 1), &wake, false, 2);
        assert!(tap.is_dt2w && tap.wake_tsp && !tap.wire.is_empty());

        for panel_first in [true, false] {
            let writes = Arc::new(Mutex::new(Vec::new()));
            let wakes = Arc::new(AtomicU64::new(0));
            let (ui, _, sets) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
            let sys = MockSysfs { writes: writes.clone(), wakes: wakes.clone() };
            let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(sys), false, Some(ui));
            let k = &boost.inner;
            if panel_first {
                k.display_power_at(900_000_000, PowerMode::Aod);
            }
            // Either IDPW or the brightness socket has reported AOD, but not both yet.
            k.touch_at(950_000_000, !panel_first);
            assert!(writes.lock().unwrap().is_empty());
            assert!(sets.lock().unwrap().is_empty());
            k.power_key_at(1_000_000_000, true); // display was On before sending the lock key
            if !panel_first {
                k.display_power_at(1_010_000_000, PowerMode::Aod);
            }
            k.touch_at(3_200_000_000, true);
            assert_eq!(k.watchdog_step(3_300_000_000), Some(Some(Duration::from_millis(100))));
            assert_eq!(k.watchdog_step(3_400_000_000), Some(None));
            // Even a stale brightness On cannot re-arm the floor during AOD.
            k.touch_at(5_000_000_000, false);
            k.on_frame_at(61_000_000_000);
            assert_eq!(*writes.lock().unwrap(), [0, 13]);
            assert_eq!(*sets.lock().unwrap(), [(100, UI_UCLAMP), (100, 0)]);
            assert_eq!(wakes.load(Ordering::Relaxed), 1);

            // An accepted key or double tap on AOD still gets the normal wake hold.
            k.power_key_at(62_000_000_000, false);
            k.display_power_at(62_099_000_000, PowerMode::On);
            assert_eq!(k.watchdog_step(63_200_000_000), Some(Some(Duration::from_millis(99))));
            assert_eq!(k.watchdog_step(63_299_000_000), Some(None));
            assert_eq!(*writes.lock().unwrap(), [0, 13, 0, 13]);
            assert_eq!(wakes.load(Ordering::Relaxed), 2);
        }
    }

    #[test]
    fn aod_keeps_scanout_animation_and_guest_accepted_wake() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let sys = MockSysfs { writes: writes.clone(), wakes: wakes.clone() };
        let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(sys), false, None);
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        boost.set_display_power_hook(Box::new(move |on| ev.lock().unwrap().push(on)));
        let k = &boost.inner;
        k.display_power_at(1_000_000_000, PowerMode::Aod);
        k.on_frame_at(2_000_000_000);
        k.on_frame_at(2_008_333_333);
        assert_eq!(*writes.lock().unwrap(), [0]);
        assert_eq!(k.watchdog_step(3_300_000_000), Some(None));
        k.touch_at(4_000_000_000, true);
        assert_eq!(*writes.lock().unwrap(), [0, 13]);
        k.display_power_at(4_100_000_000, PowerMode::On);
        k.display_power_at(5_100_000_000, PowerMode::On);
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        assert_eq!(k.watchdog_step(5_300_000_000), Some(None));
        assert_eq!(*writes.lock().unwrap(), [0, 13, 0, 13]);
        assert_eq!(*events.lock().unwrap(), [true, true, true]);
    }

    #[test]
    fn async_watchdog_boosts_off_hot_path_and_restores_on_stop() {
        struct NotifyingSysfs {
            writes: Arc<(Mutex<Vec<usize>>, Condvar)>,
            wakes: Arc<AtomicU64>,
        }
        impl Sysfs for NotifyingSysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                let mut w = self.writes.0.lock().unwrap();
                w.push(idx);
                self.writes.1.notify_all();
                true
            }
            fn poke_touch_wake(&self) {
                self.wakes.fetch_add(1, Ordering::Relaxed);
            }
        }

        let writes = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            7,
            1200,
            Box::new(NotifyingSysfs { writes: writes.clone(), wakes: wakes.clone() }),
            true,
            None,
        );

        // Touch down queues wake + floor boost asynchronously on `xh-ik-kgsl`.
        boost.on_touch();
        {
            let mut w = writes.0.lock().unwrap();
            let (guard, _) = writes.1.wait_timeout_while(w, Duration::from_secs(2), |v| v.is_empty()).unwrap();
            w = guard;
            assert_eq!(*w, vec![7]);
        }
        assert!(wakes.load(Ordering::Relaxed) >= 1);

        // Sustained animation frames while already boosted must not duplicate sysfs writes.
        boost.on_frame();
        boost.on_frame();
        assert_eq!(*writes.0.lock().unwrap(), vec![7]);

        // Stop joins watchdog and always restores One UI's original min_pwrlevel (13).
        boost.stop();
        assert_eq!(*writes.0.lock().unwrap(), vec![7, 13]);
    }

    #[test]
    fn interactive_level_picks_peak_idx0_on_s24_ultra_and_validates_table() {
        // S24 Ultra Adreno 750 descending KGSL table (idx 0 = 1000 MHz, ..., idx 13 = 231 MHz).
        let s24_freqs = [
            1_000_000_000,
            950_000_000,
            903_000_000,
            850_000_000,
            770_000_000,
            710_000_000,
            680_000_000,
            650_000_000,
            629_000_000,
            550_000_000,
            490_000_000,
            420_000_000,
            342_000_000,
            231_000_000,
        ];
        assert_eq!(
            pick_interactive_level(&s24_freqs),
            Some(InteractiveLevel { pwrlevel_idx: 0, freq_hz: 1_000_000_000 })
        );

        let mid_gpu = [700_000_000, 630_000_000, 520_000_000, 200_000_000];
        assert_eq!(pick_interactive_level(&mid_gpu), Some(InteractiveLevel { pwrlevel_idx: 0, freq_hz: 700_000_000 }));

        // Single-entry table picks idx 0; empty, zero, or non-descending returns None.
        assert_eq!(
            pick_interactive_level(&[900_000_000]),
            Some(InteractiveLevel { pwrlevel_idx: 0, freq_hz: 900_000_000 })
        );
        assert_eq!(pick_interactive_level(&[]), None);
        assert_eq!(pick_interactive_level(&[0, 0]), None);
        assert_eq!(pick_interactive_level(&[231_000_000, 903_000_000]), None);
    }

    #[test]
    fn display_power_hook_fires_on_lock_and_unlock_and_restores_kgsl() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let boost =
            KgslBoost::with_sysfs(13, 1, 1500, Box::new(MockSysfs { writes: writes.clone(), wakes }), false, None);
        let events = Arc::new(Mutex::new(Vec::new()));
        let ev = events.clone();
        boost.set_display_power_hook(Box::new(move |on| ev.lock().unwrap().push(on)));

        boost.inner.touch_at(10_000_000_000, false);
        assert_eq!(*writes.lock().unwrap(), vec![1]);

        boost.on_display_power(PowerMode::Off);
        assert_eq!(*writes.lock().unwrap(), vec![1, 13]);
        assert_eq!(*events.lock().unwrap(), vec![false]);

        boost.on_display_power(PowerMode::On);
        assert_eq!(*events.lock().unwrap(), vec![false, true]);

        boost.clear_display_power_hook();
        boost.on_display_power(PowerMode::Off);
        assert_eq!(*events.lock().unwrap(), vec![false, true]);
    }

    type MockThreads = Arc<Mutex<Vec<ThreadSched>>>;
    type ClampWrites = Arc<Mutex<Vec<(i32, u32)>>>;

    /// A kernel of threads for UiClamp: (tid, policy, nice, uclamp.min), plus an errno to answer every set with.
    struct MockSched {
        threads: MockThreads,
        sets: ClampWrites,
        refuse: Option<i32>,
    }

    impl SchedOps for MockSched {
        fn visit_threads(
            &self,
            _now_ns: u64,
            visit: &mut dyn FnMut(&ThreadSched) -> ControlFlow<()>,
        ) -> ControlFlow<()> {
            let snapshot = self.threads.lock().unwrap().clone();
            snapshot.iter().try_for_each(visit)
        }

        fn read(&self, tid: i32) -> Option<ThreadSched> {
            self.threads.lock().unwrap().iter().find(|t| t.tid == tid).cloned()
        }

        fn set_uclamp_min(&self, tid: i32, util_min: u32) -> Result<(), i32> {
            if let Some(e) = self.refuse {
                return Err(e);
            }
            let mut ts = self.threads.lock().unwrap();
            let t = ts.iter_mut().find(|t| t.tid == tid).ok_or(libc::ESRCH)?;
            t.util_min = util_min;
            self.sets.lock().unwrap().push((tid, util_min));
            Ok(())
        }
    }

    fn t(tid: i32, policy: u32, nice: i32, util_min: u32) -> ThreadSched {
        ThreadSched {
            tid,
            policy,
            nice,
            util_min,
            util_max: 1024,
            proc_comm: String::new(),
            thread_comm: String::new(),
        }
    }

    fn tn(tid: i32, policy: u32, nice: i32, util_min: u32, proc_comm: &str, thread_comm: &str) -> ThreadSched {
        ThreadSched {
            tid,
            policy,
            nice,
            util_min,
            util_max: 1024,
            proc_comm: proc_comm.to_owned(),
            thread_comm: thread_comm.to_owned(),
        }
    }

    fn mock_ui(threads: Vec<ThreadSched>, refuse: Option<i32>) -> (UiClamp, MockThreads, ClampWrites) {
        let threads = Arc::new(Mutex::new(threads));
        let sets = Arc::new(Mutex::new(Vec::new()));
        let ui = UiClamp::with_ops(Box::new(MockSched { threads: threads.clone(), sets: sets.clone(), refuse }));
        (ui, threads, sets)
    }

    #[test]
    fn ui_uclamp_follows_ikernels_nice_tiers_and_never_touches_realtime() {
        assert_eq!(ui_uclamp_for(SCHED_OTHER, -8), Some(768), "backboardd, SpringBoard, display threads");
        assert_eq!(ui_uclamp_for(SCHED_OTHER, -4), Some(512), "apps");
        assert_eq!(ui_uclamp_for(SCHED_OTHER, -6), Some(512));
        assert_eq!(ui_uclamp_for(SCHED_OTHER, 0), None, "daemons");
        assert_eq!(ui_uclamp_for(SCHED_OTHER, 4), None, "posters");
        assert_eq!(ui_uclamp_for(libc::SCHED_FIFO as u32, -8), None, "iOS's realtime band is left alone");
        assert_eq!(ui_uclamp_for(libc::SCHED_RR as u32, 0), None);
        assert_eq!(ui_uclamp_for(libc::SCHED_IDLE as u32, -8), None);
        // ikernel can reach both tiers itself (RLIMIT_NICE, no CAP_SYS_NICE).
        let p = super::super::realtime::Policy::decide(false, None);
        assert!(super::super::realtime::uclamp_mirror_nice_reachable(&p, UI_NICE));
        assert!(super::super::realtime::uclamp_mirror_nice_reachable(&p, APP_NICE));
    }

    #[test]
    fn ui_clamp_bursts_set_then_restore_only_its_own_values() {
        let (ui, threads, sets) = mock_ui(
            vec![
                t(100, SCHED_OTHER, -8, 0),             // backboardd
                t(101, SCHED_OTHER, -8, 0),             // SpringBoard
                t(102, SCHED_OTHER, -4, 0),             // an app
                t(103, SCHED_OTHER, 0, 0),              // a daemon
                t(104, libc::SCHED_FIFO as u32, -8, 0), // a realtime render thread
                t(105, SCHED_OTHER, -8, 1024),          // already higher: kept
            ],
            None,
        );
        let s = ui.set(true, 10_000_000_000).unwrap();
        assert_eq!(s, UiScan { ui: 2, app: 1, readback_ok: 3, failed: 0 });
        assert_eq!(*sets.lock().unwrap(), vec![(100, 768), (101, 768), (102, 512)]);
        // Events inside the refresh interval do not rescan; a later event picks up new threads.
        assert!(ui.set(true, 10_500_000_000).is_none());
        assert!(!ui.refresh_due(10_500_000_000));
        threads.lock().unwrap().push(t(106, SCHED_OTHER, -8, 0));
        assert!(ui.refresh_due(10_000_000_000 + UI_REFRESH_NS));
        let r = ui.set(true, 10_000_000_000 + UI_REFRESH_NS).unwrap();
        assert_eq!((r.ui, r.app), (1, 0), "only the new thread");
        // Someone else changes 101 meanwhile: the release leaves it.
        threads.lock().unwrap().iter_mut().find(|t| t.tid == 101).unwrap().util_min = 900;
        ui.set(false, 16_000_000_000);
        let ts = threads.lock().unwrap().clone();
        let u = |tid| ts.iter().find(|t| t.tid == tid).unwrap().util_min;
        assert_eq!((u(100), u(101), u(102), u(103), u(104), u(105), u(106)), (0, 900, 0, 0, 0, 1024, 0));
        // Idempotent off.
        let n = sets.lock().unwrap().len();
        ui.set(false, 17_000_000_000);
        assert_eq!(sets.lock().unwrap().len(), n);
    }

    #[test]
    fn keeps_android_clamps_and_tracks_ios_qos_demotion_within_a_burst() {
        let (ui, threads, _) = mock_ui(
            vec![
                t(100, SCHED_OTHER, -8, 128),
                tn(101, SCHED_OTHER, -4, 0, "mediaserverd", "Metal-Worker"),
                t(102, SCHED_OTHER, -8, 0),
                t(103, SCHED_OTHER, -8, 256),
            ],
            None,
        );
        ui.set(true, 1);
        {
            let mut ts = threads.lock().unwrap();
            ts[0].nice = -4; // Interactive app after a display task.
            ts[1].nice = 10; // iOS switched this workqueue worker to background QoS.
            ts[2].util_min = 64; // Set since our write. Do not undo another policy.
        }
        ui.set(true, 1 + UI_REFRESH_NS);
        let levels = || threads.lock().unwrap().iter().map(|t| t.util_min).collect::<Vec<_>>();
        assert_eq!(levels(), [APP_UCLAMP, 0, 64, UI_UCLAMP]);
        ui.set(false, 2 + UI_REFRESH_NS);
        assert_eq!(levels(), [128, 0, 64, 256]);
    }

    #[test]
    fn critical_case_releases_both_floors_and_retries_a_failed_gpu_restore() {
        struct CaseTemp {
            hot: Arc<AtomicBool>,
            writes: Arc<Mutex<Vec<usize>>>,
        }
        impl Sysfs for CaseTemp {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                let mut writes = self.writes.lock().unwrap();
                writes.push(idx);
                writes.len() != 2
            }
            fn poke_touch_wake(&self) {}
            fn thermal_sample(&self) -> ThermalSample {
                let case = if self.hot.load(Ordering::Relaxed) { 495 } else { 395 };
                ThermalSample { case_deci_c: Some(case), ..ThermalSample::default() }
            }
        }
        let writes = Arc::new(Mutex::new(Vec::new()));
        let hot = Arc::new(AtomicBool::new(false));
        let sys = CaseTemp { hot: hot.clone(), writes: writes.clone() };
        let (ui, threads, _) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(14, 0, 2500, Box::new(sys), false, Some(ui));
        let level = || threads.lock().unwrap()[0].util_min;
        let k = &boost.inner;
        k.touch_at(1, false);
        assert_eq!(level(), UI_UCLAMP);
        hot.store(true, Ordering::Relaxed);
        k.watchdog_step(1_000_000_001);
        assert_eq!(level(), 0);
        assert!(k.state.lock().unwrap().needs_restore);
        k.watchdog_step(1_000_000_002);
        assert_eq!(writes.lock().unwrap().clone(), [0, 14, 14]);
        assert!(!k.state.lock().unwrap().needs_restore);
        // A fresh burst while already critical must not re-arm CPU floors either.
        k.watchdog_step(2_500_000_001);
        k.touch_at(3_000_000_000, false);
        assert_eq!(level(), 0);
        hot.store(false, Ordering::Relaxed);
        k.watchdog_step(4_100_000_000);
        assert_eq!(level(), UI_UCLAMP);
        boost.stop();
        assert_eq!(*writes.lock().unwrap(), [0, 14, 14, 0, 14]);
        assert_eq!(level(), 0);
    }

    #[test]
    fn global_gpu_activity_cannot_hold_idle_ios_or_rearm_on_aod_clock_ticks() {
        struct Busy;
        impl Sysfs for Busy {
            fn write_min_pwrlevel(&self, _idx: usize) -> bool {
                true
            }
            fn poke_touch_wake(&self) {}
            fn gpu_busy_pct(&self) -> Option<u32> {
                Some(99)
            }
        }
        let (ui, _, clamps) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(Busy), false, Some(ui));
        let k = &boost.inner;
        k.on_frame_at(1);
        // Let a saturated poster finish. Another extension requires new guest activity.
        assert!(k.watchdog_step(1_200_000_001).unwrap().is_some());
        assert_eq!(k.watchdog_step(2_400_000_001), Some(None));
        k.display_power_at(3_000_000_000, PowerMode::Aod);
        k.on_frame_at(4_000_000_000);
        k.on_frame_at(5_000_000_000);
        assert_eq!(k.watchdog_step(5_010_000_000), Some(None));
        assert_eq!(*clamps.lock().unwrap(), [(100, UI_UCLAMP), (100, 0)]);
        // IDPW On is an immediate wake. Switching back to AOD keeps only its animation hold.
        k.display_power_at(6_000_000_000, PowerMode::On);
        k.display_power_at(6_100_000_000, PowerMode::Aod);
        assert_eq!(k.watchdog_step(7_200_000_000), Some(None));
        assert_eq!(clamps.lock().unwrap().len(), 4);
    }

    #[test]
    fn ui_clamp_turns_itself_off_on_eperm_and_unsupported_uclamp_errnos() {
        for err in [libc::EPERM, libc::E2BIG, libc::EOPNOTSUPP] {
            let (ui, threads, _) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], Some(err));
            ui.set(true, 1);
            assert!(ui.set(true, 5_000_000_000).is_none(), "disabled for the session on errno {err}");
            assert_eq!(threads.lock().unwrap()[0].util_min, 0);
        }
        // EINVAL (e.g. concurrent uclamp.max tightening) must NOT disable UiClamp permanently.
        let (ui, _, _) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], Some(libc::EINVAL));
        assert_eq!(ui.set(true, 1).unwrap().failed, 1);
        assert!(ui.set(true, 6_000_000_000).is_some(), "EINVAL race must not disable UiClamp");

        // Threads with util_max < want clamp cleanly to util_max without requesting util_min > util_max.
        let mut capped = tn(101, SCHED_OTHER, -8, 0, "backboardd", "backboardd");
        capped.util_max = 480;
        let (ui, _, sets) = mock_ui(vec![capped], None);
        ui.set(true, 10_000_000_000);
        assert_eq!(*sets.lock().unwrap(), vec![(101, 480)]);
    }

    #[test]
    fn ui_clamp_skips_readback_when_report_is_false() {
        let (ui, threads, _) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        // First burst logs and performs readback.
        let s1 = ui.set(true, 10_000_000_000).unwrap();
        assert_eq!(s1, UiScan { ui: 1, app: 0, readback_ok: 1, failed: 0 });
        ui.set(false, 12_000_000_000);
        // Second burst within 60 s skips logging and skips sched_getattr readback.
        let s2 = ui.set(true, 15_000_000_000).unwrap();
        assert_eq!(s2, UiScan { ui: 1, app: 0, readback_ok: 0, failed: 0 });
        assert_eq!(threads.lock().unwrap()[0].util_min, UI_UCLAMP);
    }

    #[test]
    fn cold_wake_boosts_live_display_threads_before_discovering_the_rest_of_the_tree() {
        struct WakeWalk(MockSched);
        impl SchedOps for WakeWalk {
            fn visit_threads(
                &self,
                now_ns: u64,
                visit: &mut dyn FnMut(&ThreadSched) -> ControlFlow<()>,
            ) -> ControlFlow<()> {
                let mut cache = ProcCache {
                    at_ns: 1,
                    procs: vec![
                        (101, "backboardd".into()),
                        (102, "SpringBoard".into()),
                        (103, "ikernel-gpuhost".into()),
                        (104, "app".into()),
                    ],
                };
                let stat = |pid| match pid {
                    101 => Some(("backboardd".to_owned(), 20)),
                    20 => Some(("ikernel".to_owned(), 10)),
                    102 => Some(("SpringBoard".to_owned(), 1)), // PID outside our tree
                    103 => Some(("unrelated".to_owned(), 10)),  // name changed
                    104 => panic!("ordinary apps must wait for the refresh"),
                    _ => None,
                };
                cache.visit(
                    now_ns,
                    |pid, comm| current_display_child(10, pid, comm, stat),
                    || {
                        assert_eq!(*self.0.sets.lock().unwrap(), [(101, UI_UCLAMP)]);
                        // A new SpringBoard instance appears after the lock.
                        vec![(104, "app".into()), (105, "SpringBoard".into()), (101, "backboardd".into())]
                    },
                    |pid, _| visit(&self.read(pid).unwrap()),
                )
            }

            fn read(&self, tid: i32) -> Option<ThreadSched> {
                self.0.read(tid)
            }

            fn set_uclamp_min(&self, tid: i32, util_min: u32) -> Result<(), i32> {
                self.0.set_uclamp_min(tid, util_min)
            }
        }
        let sets = ClampWrites::default();
        let threads = Arc::new(Mutex::new(vec![
            tn(101, SCHED_OTHER, -8, 64, "backboardd", "backboardd"),
            tn(102, SCHED_OTHER, -8, 0, "SpringBoard", "SpringBoard"),
            tn(103, SCHED_OTHER, -8, 0, "unrelated", "worker"),
            tn(104, SCHED_OTHER, -4, 0, "app", "app"),
            tn(105, SCHED_OTHER, -8, 0, "SpringBoard", "SpringBoard"),
        ]));
        let ui = UiClamp::with_ops(Box::new(WakeWalk(MockSched {
            threads: threads.clone(),
            sets: sets.clone(),
            refuse: None,
        })));
        let boost = KgslBoost::with_sysfs(
            8,
            0,
            1200,
            Box::new(MockSysfs { writes: Default::default(), wakes: Default::default() }),
            false,
            Some(ui),
        );
        let k = &boost.inner;
        k.display_power_at(8_219_940_000_000, PowerMode::Aod);
        k.power_key_at(8_685_407_000_000, false);
        k.display_power_at(8_685_734_000_000, PowerMode::On);
        assert_eq!(*sets.lock().unwrap(), [(101, UI_UCLAMP), (105, UI_UCLAMP), (104, APP_UCLAMP)]);
        k.display_power_at(8_687_800_000_000, PowerMode::Off);
        assert_eq!(threads.lock().unwrap().iter().map(|t| t.util_min).collect::<Vec<_>>(), [64, 0, 0, 0, 0]);
    }

    #[test]
    fn display_walk_covers_each_process_once_and_stops_on_refusal() {
        let mut cache = ProcCache::default();
        let list = || {
            vec![
                (7, "app".into()),
                (6, "MercuryPosterEx".into()),
                (9, "ikernel-gpuhost".into()),
                (5, "WindowServer".into()),
            ]
        };
        for now in [1, PROC_CACHE_NS, PROC_CACHE_NS + 1] {
            let mut seen = Vec::new();
            let walk = cache.visit(
                now,
                |pid, _| {
                    assert_ne!(pid, 7);
                    true
                },
                || {
                    assert_ne!(now, PROC_CACHE_NS, "a warm cache avoids discovery");
                    list()
                },
                |pid, _| {
                    seen.push(pid);
                    ControlFlow::Continue(())
                },
            );
            assert!(walk.is_continue());
            assert_eq!(seen, [9, 5, 6, 7]);
        }
        let walk = cache.visit(
            20 * PROC_CACHE_NS,
            |_, _| true,
            || panic!("stop on EPERM"),
            |pid, _| {
                assert_eq!(pid, 9);
                ControlFlow::Break(())
            },
        );
        assert!(walk.is_break());
        assert!(!current_display_child(10, 9, "WindowServer", |_| Some(("WindowServer".into(), 9))));
    }

    #[test]
    fn a_restarted_poster_invalidates_a_warm_display_cache_without_visiting_the_reused_pid() {
        let mut cache =
            ProcCache { at_ns: 1_000_000_000, procs: vec![(5, "backboardd".into()), (7, "MercuryPosterEx".into())] };
        let mut seen = Vec::new();
        let walk = cache.visit(
            1_200_000_000,
            |pid, _| pid != 7,
            || vec![(5, "backboardd".into()), (8, "MercuryPosterEx".into())],
            |pid, _| {
                seen.push(pid);
                ControlFlow::Continue(())
            },
        );
        assert!(walk.is_continue());
        assert_eq!(seen, [5, 8]);
        assert_eq!(cache.procs[1].0, 8);
        assert_eq!(ui_uclamp_for_thread(SCHED_OTHER, 4, "MercuryPosterEx", "poster"), Some(APP_UCLAMP));
        assert_eq!(ui_uclamp_for_thread(SCHED_OTHER, 8, "MercuryPosterEx", "poster"), None);
    }

    #[test]
    fn floor_changes_do_not_wait_for_the_thread_walk_or_unclamp() {
        struct OrderedSysfs(MockThreads);
        impl Sysfs for OrderedSysfs {
            fn poke_touch_wake(&self) {}
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                let clamp = self.0.lock().unwrap()[0].util_min;
                assert_eq!((idx, clamp), if idx == 0 { (0, 0) } else { (13, UI_UCLAMP) });
                true
            }
        }
        let (ui, threads, sets) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(OrderedSysfs(threads)), false, Some(ui));
        boost.inner.power_key_at(1_000_000_000, false);
        assert_eq!(boost.inner.watchdog_step(2_200_000_000), Some(None));
        assert_eq!(*sets.lock().unwrap(), [(100, UI_UCLAMP), (100, 0)]);
    }

    #[test]
    fn ui_clamp_follows_the_gpu_floor_display_power_and_stop() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let (ui, threads, _) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0), t(102, SCHED_OTHER, -4, 0)], None);
        let boost =
            KgslBoost::with_sysfs(13, 1, 2500, Box::new(MockSysfs { writes: writes.clone(), wakes }), false, Some(ui));
        let u = |tid: i32| threads.lock().unwrap().iter().find(|t| t.tid == tid).unwrap().util_min;
        boost.inner.touch_at(10_000_000_000, false);
        assert_eq!((u(100), u(102)), (768, 512));
        boost.on_display_power(PowerMode::Off);
        assert_eq!((u(100), u(102)), (0, 0), "display off: back to 0");
        boost.on_display_power(PowerMode::On);
        boost.inner.touch_at(20_000_000_000, false);
        assert_eq!(u(100), 768);
        boost.stop();
        assert_eq!(u(100), 0, "stop: back to 0");
        assert_eq!(*writes.lock().unwrap(), vec![1, 13, 1, 13]);
    }

    #[test]
    fn slow_saturated_animation_keeps_the_floor_and_busy_gpu_extends_the_hold() {
        struct BusySysfs {
            writes: Arc<Mutex<Vec<usize>>>,
            busy: Arc<AtomicU64>,
        }
        impl Sysfs for BusySysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                self.writes.lock().unwrap().push(idx);
                true
            }
            fn poke_touch_wake(&self) {}
            fn gpu_busy_pct(&self) -> Option<u32> {
                Some(self.busy.load(Ordering::Relaxed) as u32)
            }
        }
        let writes = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(AtomicU64::new(0));
        let boost = KgslBoost::with_sysfs(
            13,
            1,
            2500,
            Box::new(BusySysfs { writes: writes.clone(), busy: busy.clone() }),
            false,
            None,
        );
        // Slow flips keep the hold for a recent touch even before the GPU reports busy.
        boost.inner.touch_at(950_000_000, false);
        boost.inner.on_frame_at(1_000_000_000);
        boost.inner.on_frame_at(1_150_000_000);
        assert_eq!(*writes.lock().unwrap(), vec![1]);
        // At the hold's end the GPU is still 40 % busy (at 903 MHz): the floor stays another hold.
        busy.store(40, Ordering::Relaxed);
        let w = boost.inner.watchdog_step(3_700_000_000).unwrap();
        assert!(w.is_some(), "extended");
        assert_eq!(*writes.lock().unwrap(), vec![1]);
        assert_eq!(boost.inner.state.lock().unwrap().busy_extensions, 1);
        // Idle GPU at the next end: back to One UI's level.
        busy.store(3, Ordering::Relaxed);
        assert!(boost.inner.watchdog_step(6_300_000_000).unwrap().is_none());
        assert_eq!(*writes.lock().unwrap(), vec![1, 13]);
        // Frames 300 ms apart (a caret) stay idle.
        boost.inner.on_frame_at(10_000_000_000);
        boost.inner.on_frame_at(10_300_000_000);
        assert_eq!(*writes.lock().unwrap(), vec![1, 13]);
    }

    #[test]
    fn kgsl_failed_write_does_not_spin_the_watchdog() {
        struct FailSysfs;
        impl Sysfs for FailSysfs {
            fn write_min_pwrlevel(&self, _idx: usize) -> bool {
                false
            }
            fn poke_touch_wake(&self) {}
        }
        let boost = KgslBoost::with_sysfs(13, 1, 2500, Box::new(FailSysfs), false, None);
        boost.inner.touch_at(1_000_000_000, false);
        let st = boost.inner.state.lock().unwrap();
        assert_eq!((st.want_active && st.showing()), st.active, "the watchdog's wake condition settles");
    }

    #[test]
    fn proc_parsing_finds_only_xnuhosts_descendants_and_busy_percent() {
        assert_eq!(parse_stat_ppid("1234 (backboardd) S 1200 1234 1234 0 -1"), Some(1200));
        assert_eq!(parse_stat_ppid("77 (a (weird) name) R 5 77"), Some(5));
        assert_eq!(parse_stat_ppid("garbage"), None);
        // xnuhost 10 -> ikernel 11 -> backboardd 12, SpringBoard 13 -> app 14; gpuhost 15; One UI's 20 under 1.
        // Include a duplicate and a cycle from a racing process snapshot.
        let procs = [(10, 1), (11, 10), (12, 11), (13, 11), (14, 13), (15, 10), (20, 1), (1, 0), (14, 11), (10, 14)];
        let mut children = HashMap::<i32, Vec<(i32, String)>>::new();
        for (pid, ppid) in procs {
            children.entry(ppid).or_default().push((pid, String::new()));
        }
        let mut d: Vec<_> = descendants(10, children).into_iter().map(|(pid, _)| pid).collect();
        d.sort_unstable();
        assert_eq!(d, vec![11, 12, 13, 14, 15]);
        assert_eq!(parse_busy_pct("37 %\n"), Some(37));
        assert_eq!(parse_busy_pct("5"), Some(5));
        assert_eq!(parse_busy_pct("x"), None);
        assert_eq!(parse_busy_pct("140"), None);
        assert_eq!(
            parse_stat_comm_ppid("19458 (MercuryPosterEx) R 1200 19458"),
            Some(("MercuryPosterEx".to_owned(), 1200))
        );
    }

    #[test]
    fn burst_scan_skips_only_redundant_task_name_reads() {
        assert!(!needs_thread_comm(SCHED_OTHER, 8, "searchd"));
        assert!(!needs_thread_comm(SCHED_OTHER, UI_NICE, "ikernel-gpuhost"));
        assert!(needs_thread_comm(SCHED_OTHER, 4, "MercuryPosterEx"));
        assert!(needs_thread_comm(SCHED_OTHER, 0, "searchd"));
        assert!(needs_thread_comm(SCHED_OTHER, 4, "ikernel-gpuhost"));
        for policy in [SCHED_OTHER, libc::SCHED_FIFO as u32] {
            for nice in -20..=19 {
                for proc in ["SpringBoard", "ikernel-gpuhost", "MercuryPosterEx", "PosterBoard", "searchd"] {
                    let old_read =
                        policy == SCHED_OTHER && (proc == "ikernel-gpuhost" || ui_uclamp_for(policy, nice).is_none());
                    for thread in ["m2v-submit", "reims-vgpu.grap", "Metal-CommandQ", "worker"] {
                        let tier = |read| ui_uclamp_for_thread(policy, nice, proc, if read { thread } else { "" });
                        assert_eq!(tier(needs_thread_comm(policy, nice, proc)), tier(old_read));
                    }
                }
            }
        }
    }

    #[test]
    fn ui_uclamp_boosts_mercury_poster_gpuhost_metal_and_commcenter_strictly_sched_other() {
        let (ui, threads, sets) = mock_ui(
            vec![
                tn(200, SCHED_OTHER, -8, 0, "backboardd", "backboardd"),
                tn(201, SCHED_OTHER, -6, 0, "SpringBoard", "SpringBoard"),
                tn(217, SCHED_OTHER, 0, 0, "SpringBoard", "sb-bg-worker"),
                tn(202, SCHED_OTHER, 4, 0, "MercuryPosterEx", "MercuryPosterEx"),
                tn(203, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "ikernel-gpuhost"),
                tn(204, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "m2v-submit-0"),
                tn(205, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.wind"),
                tn(206, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.grap"),
                tn(207, SCHED_OTHER, 0, 0, "CommCenter", "CommCenter"),
                tn(208, SCHED_OTHER, 0, 0, "SomeDaemon", "Metal-CommandQ"),
                tn(209, SCHED_OTHER, 0, 0, "launchd", "launchd"),
                tn(210, libc::SCHED_FIFO as u32, -8, 0, "backboardd", "CARenderServer"),
                tn(211, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-q-ui"),
                tn(212, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-lane-ui"),
                tn(213, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-ctrl"),
                tn(214, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-vbl"),
                tn(215, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-q-bg"),
                tn(216, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rgfx-lane-bg"),
                tn(218, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-compile-0"),
                tn(219, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-views-age"),
                tn(220, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-views-let-g"),
                tn(221, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-private-tak"),
                tn(222, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-pool-0"),
                tn(223, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.prec"),
                tn(224, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.heap"),
                tn(225, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "frame-hint"),
                tn(226, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "gpu-reclaim"),
                tn(227, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "gpu-return"),
                tn(228, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "peer-watch"),
                tn(229, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "disk_cache:0"),
                tn(230, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "unknown-helper"),
                tn(231, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.rt-h"),
                tn(232, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-into-pages-0"),
                tn(233, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "reims-vgpu.page"),
                tn(234, SCHED_OTHER, 0, 0, "ikernel-gpuhost", "rvg-views-12"),
            ],
            None,
        );
        let scan = ui.set(true, 10_000_000_000).unwrap();
        assert_eq!(scan, UiScan { ui: 8, app: 8, readback_ok: 16, failed: 0 });
        assert_eq!(
            *sets.lock().unwrap(),
            vec![
                (200, UI_UCLAMP),
                (201, UI_UCLAMP),
                (202, APP_UCLAMP),
                (203, APP_UCLAMP),
                (204, UI_UCLAMP),
                (205, UI_UCLAMP),
                (207, APP_UCLAMP),
                (208, APP_UCLAMP),
                (211, UI_UCLAMP),
                (212, UI_UCLAMP),
                (213, UI_UCLAMP),
                (214, UI_UCLAMP),
                (231, APP_UCLAMP),
                (232, APP_UCLAMP),
                (233, APP_UCLAMP),
                (234, APP_UCLAMP),
            ]
        );
        // Compiler/housekeeping/unknown gpuhost threads, launchd, and SCHED_FIFO stay untouched.
        let u = |tid: i32| threads.lock().unwrap().iter().find(|t| t.tid == tid).unwrap().util_min;
        for untouched in [206, 209, 210, 215, 216, 218, 219, 220, 221, 222, 223, 224, 225, 226, 227, 228, 229, 230] {
            assert_eq!(u(untouched), 0, "tid {untouched} must stay unboosted");
        }
        // Release restores all boosted threads cleanly to 0.
        ui.set(false, 12_000_000_000);
        for tid in [200, 201, 202, 203, 204, 205, 207, 208, 211, 212, 213, 214, 231, 232, 233, 234] {
            assert_eq!(u(tid), 0, "tid {tid} restored to 0");
        }
    }

    #[derive(Clone)]
    struct BusySysfs {
        writes: Arc<Mutex<Vec<usize>>>,
        busy: Arc<AtomicU64>,
    }
    impl Sysfs for BusySysfs {
        fn write_min_pwrlevel(&self, idx: usize) -> bool {
            self.writes.lock().unwrap().push(idx);
            true
        }
        fn poke_touch_wake(&self) {}
        fn gpu_busy_pct(&self) -> Option<u32> {
            u32::try_from(self.busy.load(Ordering::Relaxed)).ok()
        }
    }

    #[test]
    fn slow_first_frame_with_busy_gpu_boosts_then_low_load_twenty_hz_releases_hold() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(AtomicU64::new(80));
        let (ui, _, clamps) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(
            13,
            1,
            1200,
            Box::new(BusySysfs { writes: writes.clone(), busy: busy.clone() }),
            false,
            Some(ui),
        );
        // Very first Lock Screen Liquid Glass frame while GPU is saturated at 231 MHz (80% busy) boosts immediately!
        boost.inner.on_frame_at(1_000_000_000);
        assert_eq!(*writes.lock().unwrap(), vec![1]);

        // A saturated scene can keep the hold even when fresh flips are slow.
        busy.store(u64::from(BUSY_KEEP_PCT), Ordering::Relaxed);
        assert!(boost.inner.watchdog_step(2_300_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![1]);
        assert_eq!(*clamps.lock().unwrap(), vec![(100, UI_UCLAMP), (100, 0)]);

        // Boot #21 produced a flip every 50 ms with very little actual GPU work.
        busy.store(3, Ordering::Relaxed);
        for tick in 0..24 {
            boost.inner.on_frame_at(2_320_000_000 + tick * 50_000_000);
        }
        assert!(boost.inner.watchdog_step(3_500_000_000).unwrap().is_none());
        assert_eq!(*writes.lock().unwrap(), vec![1, 13]);
        assert_eq!(*clamps.lock().unwrap(), vec![(100, UI_UCLAMP), (100, 0)]);
        boost.inner.on_frame_at(3_520_000_000);
        assert_eq!(*writes.lock().unwrap(), vec![1, 13]);

        // A return to fast flips boosts immediately even without touching the display.
        boost.inner.on_frame_at(3_528_000_000);
        assert_eq!(*writes.lock().unwrap(), vec![1, 13, 1]);

        busy.store(14, Ordering::Relaxed);
        for tick in 1..=420 {
            boost.inner.on_frame_at(3_528_000_000 + tick * 8_333_333);
        }
        assert!(boost.inner.watchdog_step(7_028_000_000).unwrap().is_none());
        assert_eq!(*writes.lock().unwrap(), vec![1, 13, 1, 13]);
        busy.store(45, Ordering::Relaxed);
        boost.inner.on_frame_at(7_036_000_000);
        assert_eq!(writes.lock().unwrap().len(), 4);
        boost.inner.touch_at(7_037_000_000, false);
        assert_eq!(*writes.lock().unwrap(), vec![1, 13, 1, 13, 1]);
    }

    #[test]
    fn late_flips_in_a_continuous_stream_do_not_restart_bursts() {
        let busy = Arc::new(AtomicU64::new(14));
        let writes = Arc::new(Mutex::new(Vec::new()));
        let sys = BusySysfs { busy: busy.clone(), writes: writes.clone() };
        let (ui, _, clamps) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(sys), false, Some(ui));
        let k = &boost.inner;
        let mut now = 1_000_000_000;
        k.touch_at(now, false);
        // #467: high-rate scanout with a late commit every four seconds. At the lower
        // clock even 45% busy does not warrant the steady stream's 70% re-entry.
        for late_us in [29_081, 40_109, 34_719, 30_990, 40_315, 35_370] {
            for _ in 0..475 {
                now += 8_333_333;
                k.on_frame_at(now);
            }
            assert_eq!(k.watchdog_step(now), Some(None));
            busy.store(45, Ordering::Relaxed);
            now += late_us * 1000;
            k.on_frame_at(now);
            now += 8_333_333;
            k.on_frame_at(now);
            assert_eq!(*writes.lock().unwrap(), [0, 13]);
        }
        // Saturation can still raise the GPU floor. It is not a new CPU interaction.
        busy.store(85, Ordering::Relaxed);
        now += 8_333_333;
        k.on_frame_at(now);
        assert_eq!(*writes.lock().unwrap(), [0, 13, 0]);
        assert_eq!(*clamps.lock().unwrap(), [(100, UI_UCLAMP), (100, 0)]);
        // A missing busy counter cannot renew a hold forever.
        busy.store(u64::MAX, Ordering::Relaxed);
        for _ in 0..150 {
            now += 8_333_333;
            k.on_frame_at(now);
        }
        assert_eq!(k.watchdog_step(now), Some(None));
        // Slow ticks through a real pause must not prevent the next animation from boosting.
        for _ in 0..6 {
            now += 50_000_000;
            k.on_frame_at(now);
        }
        assert_eq!(writes.lock().unwrap().len(), 4);
        k.on_frame_at(now + 8_333_333);
        assert_eq!(*writes.lock().unwrap(), [0, 13, 0, 13, 0]);
        assert_eq!(clamps.lock().unwrap().last(), Some(&(100, UI_UCLAMP)));
    }

    #[test]
    fn input_immediately_restores_ui_during_gpu_only_extension() {
        let sys = BusySysfs { busy: Arc::new(AtomicU64::new(92)), writes: Default::default() };
        let (ui, _, clamps) = mock_ui(vec![t(100, SCHED_OTHER, -8, 0)], None);
        let boost = KgslBoost::with_sysfs(13, 0, 1200, Box::new(sys.clone()), false, Some(ui));
        let k = &boost.inner;
        k.touch_at(1_000_000_000, false);
        assert!(k.watchdog_step(2_200_000_000).unwrap().is_some());
        assert_eq!(*clamps.lock().unwrap(), [(100, UI_UCLAMP), (100, 0)]);
        k.touch_at(2_210_000_000, false);
        assert_eq!(*clamps.lock().unwrap(), [(100, UI_UCLAMP), (100, 0), (100, UI_UCLAMP)]);
        assert_eq!(*sys.writes.lock().unwrap(), [0]);
        // A probe that was queued before the touch cannot replace its hold.
        let mut state = k.state.lock().unwrap();
        assert!(!state.arm_from_probe(2_220_000_000, k.hold_ns));
        assert_eq!(state.hold_until_ns, 3_410_000_000);
        assert!(!state.gpu_only);
    }

    #[test]
    fn thermal_step_down_and_kgsl_thermal_pwrlevel_are_respected_with_hysteresis() {
        struct ThermalMockSysfs {
            writes: Arc<Mutex<Vec<usize>>>,
            busy: Arc<AtomicU64>,
            thermal: Arc<Mutex<ThermalSample>>,
        }
        impl Sysfs for ThermalMockSysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                self.writes.lock().unwrap().push(idx);
                true
            }
            fn poke_touch_wake(&self) {}
            fn gpu_busy_pct(&self) -> Option<u32> {
                Some(self.busy.load(Ordering::Relaxed) as u32)
            }
            fn thermal_sample(&self) -> ThermalSample {
                *self.thermal.lock().unwrap()
            }
        }
        let s24_freqs = [
            1_000_000_000,
            903_000_000,
            850_000_000,
            770_000_000,
            710_000_000,
            680_000_000,
            650_000_000,
            629_000_000,
            550_000_000,
            490_000_000,
            420_000_000,
            342_000_000,
            290_000_000,
            231_000_000,
        ];
        let profile = FloorProfile::from_freqs(&s24_freqs, 13, 0);
        assert_eq!((profile.boost_idx, profile.warm_idx, profile.hot_idx, profile.orig_idx), (0, 2, 5, 13));

        let writes = Arc::new(Mutex::new(Vec::new()));
        let busy = Arc::new(AtomicU64::new(40));
        let thermal = Arc::new(Mutex::new(ThermalSample {
            kgsl_thermal_pwrlevel: Some(0),
            soc_deci_c: None,
            case_deci_c: Some(360),
            batt_deci_c: Some(320),
        }));
        let boost = KgslBoost::with_floors(
            profile,
            1000,
            Box::new(ThermalMockSysfs { writes: writes.clone(), busy: busy.clone(), thermal: thermal.clone() }),
            false,
            None,
        );

        // Cool: full peak floor idx 0 (1000 MHz).
        boost.inner.touch_at(1_000_000_000, false);
        assert_eq!(*writes.lock().unwrap(), vec![0]);

        // Case warms to 43.5 C: hold extends (busy 40%) and steps smoothly to warm idx 2 (850 MHz).
        thermal.lock().unwrap().case_deci_c = Some(435);
        assert!(boost.inner.watchdog_step(2_100_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![0, 2]);

        // Hysteresis: case dips to 42.0 C (only 1 C below 43.0 C): holds warm idx 2 without bouncing.
        boost.inner.on_frame_at(3_150_000_000);
        thermal.lock().unwrap().case_deci_c = Some(420);
        assert!(boost.inner.watchdog_step(3_200_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![0, 2]);

        // Kernel thermal_pwrlevel caps at idx 7: floor clamps down to idx 7 immediately.
        boost.inner.on_frame_at(4_250_000_000);
        thermal.lock().unwrap().kgsl_thermal_pwrlevel = Some(7);
        assert!(boost.inner.watchdog_step(4_300_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![0, 2, 7]);

        // Critical case 49.5 C: releases floor completely back to orig idx 13.
        boost.inner.on_frame_at(5_350_000_000);
        thermal.lock().unwrap().kgsl_thermal_pwrlevel = Some(0);
        thermal.lock().unwrap().case_deci_c = Some(495);
        assert!(boost.inner.watchdog_step(5_400_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![0, 2, 7, 13]);

        // Cools below 41.0 C: recovers smoothly to full idx 0, then stop() restores idx 13.
        boost.inner.on_frame_at(6_450_000_000);
        thermal.lock().unwrap().case_deci_c = Some(390);
        assert!(boost.inner.watchdog_step(6_500_000_000).unwrap().is_some());
        assert_eq!(*writes.lock().unwrap(), vec![0, 2, 7, 13, 0]);
        boost.stop();
        assert_eq!(*writes.lock().unwrap(), vec![0, 2, 7, 13, 0, 13]);

        // SoC-aware step-down (86 / 92 / 97 C) with 6.0 C recovery hysteresis while enclosure stays cool.
        let soc_sample = |soc: i32| ThermalSample {
            soc_deci_c: Some(soc),
            case_deci_c: Some(350),
            batt_deci_c: Some(320),
            kgsl_thermal_pwrlevel: Some(0),
        };
        let mut tier = ThermalTier::Full;
        tier = tier.step(soc_sample(859));
        assert_eq!(tier, ThermalTier::Full);
        tier = tier.step(soc_sample(860));
        assert_eq!(tier, ThermalTier::Warm);
        tier = tier.step(soc_sample(810)); // only 5.0 C below 86 C: holds Warm
        assert_eq!(tier, ThermalTier::Warm);
        tier = tier.step(soc_sample(799)); // > 6.0 C below 86 C: recovers to Full
        assert_eq!(tier, ThermalTier::Full);
        tier = tier.step(soc_sample(920));
        assert_eq!(tier, ThermalTier::Hot);
        tier = tier.step(soc_sample(870)); // holds Hot
        assert_eq!(tier, ThermalTier::Hot);
        tier = tier.step(soc_sample(970));
        assert_eq!(tier, ThermalTier::Critical);
        tier = tier.step(soc_sample(920)); // holds Critical
        assert_eq!(tier, ThermalTier::Critical);
        tier = tier.step(soc_sample(905)); // > 6.0 C below 97 C, >= 86 C: steps to Hot
        assert_eq!(tier, ThermalTier::Hot);
        tier = tier.step(soc_sample(790)); // below 80 C: back to Full
        assert_eq!(tier, ThermalTier::Full);
    }

    #[test]
    fn boot_display_power_before_first_frame_does_not_boost_and_ui_clamp_scales_by_soc_tier() {
        let writes = Arc::new(Mutex::new(Vec::new()));
        let wakes = Arc::new(AtomicU64::new(0));
        let (ui, _, sets) = mock_ui(
            vec![
                tn(100, SCHED_OTHER, -8, 0, "backboardd", "backboardd"),
                tn(101, SCHED_OTHER, -4, 0, "Safari", "main"),
            ],
            None,
        );
        let boost = KgslBoost::with_sysfs(
            13,
            0,
            1200,
            Box::new(MockSysfs { writes: writes.clone(), wakes: wakes.clone() }),
            false,
            Some(ui),
        );
        let k = &boost.inner;

        // Pre-first-frame boot IDPW(AOD -> On) must NOT trigger a KGSL 1000 MHz + UiClamp boot boost.
        k.display_power_at(7_390_000_000, PowerMode::Aod);
        k.display_power_at(7_391_000_000, PowerMode::On);
        assert!(writes.lock().unwrap().is_empty());
        assert!(sets.lock().unwrap().is_empty());
        assert_eq!(wakes.load(Ordering::Relaxed), 0);

        // Once the first frame arrives and a burst starts, brief 1-2 s SoC app-launch bursts (88 C) do NOT step down!
        k.on_frame_at(13_600_000_000);
        k.touch_at(13_700_000_000, false);
        assert_eq!(*sets.lock().unwrap(), vec![(100, 768), (101, 512)]);
        sets.lock().unwrap().clear();

        boost.update_thermal_at(Some(880), Some(370), Some(300), 14_000_000_000);
        k.apply_floor_now(true, false, 15_000_000_000);
        assert!(sets.lock().unwrap().is_empty(), "brief 1 s SoC burst must keep Full 768/512 UiClamp");

        // Sustained Warm SoC (88 C for 5 s): UiClamp steps smoothly to 640 / 448 (keeps foreground apps boosted!).
        boost.update_thermal_at(Some(880), Some(370), Some(300), 19_000_000_000);
        k.apply_floor_now(true, false, 19_000_000_000);
        assert_eq!(*sets.lock().unwrap(), vec![(100, 640), (101, 448)]);
        sets.lock().unwrap().clear();

        // Sustained Hot SoC (93 C for 5 s): UiClamp steps to 512 / 320 (still never drops apps to 0).
        boost.update_thermal_at(Some(930), Some(370), Some(300), 20_000_000_000);
        boost.update_thermal_at(Some(930), Some(370), Some(300), 25_000_000_000);
        k.apply_floor_now(true, false, 25_000_000_000);
        assert_eq!(*sets.lock().unwrap(), vec![(100, 512), (101, 320)]);
        sets.lock().unwrap().clear();

        // Sustained Critical SoC (98 C for 5 s): releases remaining clamps cleanly.
        boost.update_thermal_at(Some(980), Some(370), Some(300), 26_000_000_000);
        boost.update_thermal_at(Some(980), Some(370), Some(300), 31_000_000_000);
        k.apply_floor_now(true, false, 31_000_000_000);
        let mut released = sets.lock().unwrap().clone();
        released.sort_unstable();
        assert_eq!(released, vec![(100, 0), (101, 0)]);
    }

    #[test]
    fn async_watchdog_busy_probe_and_display_wake_restore_cleanly_on_drop() {
        struct ProbeSysfs {
            writes: Arc<(Mutex<Vec<usize>>, Condvar)>,
            busy: Arc<AtomicU64>,
        }
        impl Sysfs for ProbeSysfs {
            fn write_min_pwrlevel(&self, idx: usize) -> bool {
                let mut w = self.writes.0.lock().unwrap();
                w.push(idx);
                self.writes.1.notify_all();
                true
            }
            fn poke_touch_wake(&self) {}
            fn gpu_busy_pct(&self) -> Option<u32> {
                Some(self.busy.load(Ordering::Relaxed) as u32)
            }
        }
        let writes = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let busy = Arc::new(AtomicU64::new(65));
        {
            let boost = KgslBoost::with_sysfs(
                13,
                1,
                2500,
                Box::new(ProbeSysfs { writes: writes.clone(), busy: busy.clone() }),
                true,
                None,
            );
            // Single first frame on a busy GPU (65%): async watchdog probes off hot path and boosts to idx 1.
            boost.on_frame();
            {
                let w = writes.0.lock().unwrap();
                let (w, _) = writes.1.wait_timeout_while(w, Duration::from_secs(2), |v| v.is_empty()).unwrap();
                assert_eq!(*w, vec![1]);
            }
            // Display off restores idx 13; display wake (Off -> On) pre-boosts idx 1 immediately.
            boost.on_display_power(PowerMode::Off);
            {
                let w = writes.0.lock().unwrap();
                let (w, _) = writes.1.wait_timeout_while(w, Duration::from_secs(2), |v| v.len() < 2).unwrap();
                assert_eq!(*w, vec![1, 13]);
            }
            boost.on_display_power(PowerMode::On);
            {
                let w = writes.0.lock().unwrap();
                let (w, _) = writes.1.wait_timeout_while(w, Duration::from_secs(2), |v| v.len() < 3).unwrap();
                assert_eq!(*w, vec![1, 13, 1]);
            }
            // Drop must restore One UI's original min_pwrlevel (13) cleanly.
        }
        assert_eq!(*writes.0.lock().unwrap(), vec![1, 13, 1, 13]);
    }
}
