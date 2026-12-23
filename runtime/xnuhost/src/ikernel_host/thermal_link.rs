// SPDX-License-Identifier: MIT
//! Host thermal monitoring and backlight/ALS sync for `ikernel`.
//!
//! - **Thermal monitoring**: reuses [`onebridges::thermal::Thermal`] (Samsung `lrp`/`sec-ap-thermistor` + thermal
//!   zones, with automatic Treble `IThermal` HAL / `/sys/class/thermal` fallback). Emits the standard `thermal:` log
//!   lines parsed by `oneios-tool log summary` and `oneios-tool log thermal` (`thermal: on: ...`, level transitions,
//!   `30 s: host CPU ...`, `30 s clocks: ...`). Never caps GPU or CPU clocks (`cap_off = true` in `ikernel` mode)
//!   and never writes `/sys/power` or kernel thermal trips, preserving all kernel hardware thermal safeguards.
//! - **Guest thermal pressure mirror & selective background-only backoff**: atomically publishes Apple's
//!   `OSThermalNotification` pressure level (`0..50`) both to `<scratch>/thermal.level` and (when configured) to the
//!   guest-visible `<ikernel-root>/private/var/oneios/run/thermal.level`. On SM-S928, trapping requires
//!   case or battery pressure while both readings are available. Under sustained host pressure
//!   (`MODERATE`/`HEAVY`/`TRAPPING+`, `case >= 42 C` or `SoC >= 95 C`) applies a `uclamp.max` ceiling strictly to
//!   unboosted background `SCHED_OTHER` daemon threads (`nice >= 0`, `util_min == 0`, outside protected UI/GPU/audio
//!   processes) so foreground `SpringBoard`/`backboardd`/GPU remain uncapped (`ONEIOS_THERMAL_BG_CAP=0` disables).
//! - **Backlight & ALS sync**: binds a listener onto [`onebridges::brightness::Bright`] (fed either by the front SSC
//!   ambient light sensor via `Bright::als_feed` or by `als_rear` evdev) and forwards ambient light updates into
//!   `ikernel`'s panel link as `IDTM` + `IDSN` (`sensor = SENSOR_ALS = 6`, CIE 1931 `[X, Y, Z]` with `Y` in lux),
//!   honoring `IDSR(Sensor::AmbientLight)` rate control and optional auto-brightness synchronization while iOS's
//!   display is on. Cleanly restores backlight and touch/pen IC state on [`ThermalAlsLink::stop`].

use std::collections::HashMap;
use std::io::ErrorKind;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use onebridges::brightness::{self, AlsSample, Bright, FULL as BRIGHT_FULL};
use onebridges::thermal::{
    level_name, Options as ThermalOptions, State as ThermalState, Thermal, BY_BATTERY, BY_SKIN, BY_SOC, NOMINAL,
    UNKNOWN,
};
use xh_core::{loge, logi};

use super::color_transform;
use super::control_link::ControlReporter;
use super::kgsl_boost::KgslBoost;
use super::panel::Panel;
use super::realtime::{
    boot_init_uclamp_max, is_proactive_soc_bg_eligible_thread, is_thermal_bg_backoff_eligible_thread,
    thermal_bg_uclamp_max, BG_BACKOFF_TRAPPING_UCLAMP_MAX, UCLAMP_MAX_UNBOUNDED,
};
use super::wire;

/// Environmental `IDSN` IDs following the motion IDs 1 through 5.
pub const SENSOR_ALS: u32 = 6;
pub const SENSOR_PROXIMITY: u32 = 7;
pub const SENSOR_PRESSURE: u32 = 8;

/// Minimum interval between ambient light wire samples when iOS sets a non-zero `ReportInterval`
/// (50 ms, matching iDroid's AmbientLight).
const ALS_MIN_INTERVAL_US: u32 = 50_000;

#[derive(Clone, Copy, Debug)]
pub enum EnvironmentalSample {
    /// Ambient light reading: illuminance in millilux and correlated colour temperature in Kelvin
    /// (`color_transform::DAYLIGHT_K` when no calibrated colour sensor is present). Encoded as
    /// CIE 1931 `[X, Y, Z]` with `Y` in lux on `IDSN` sensor 6.
    Light {
        millilux: u32,
        kelvin: f32,
    },
    Proximity {
        near: bool,
        raw: u32,
    },
    Pressure(u32), // pascals
}

impl EnvironmentalSample {
    /// Ambient light reading with standard D65 daylight chromaticity (`6504 K`).
    pub fn light_daylight(millilux: u32) -> Self {
        Self::Light { millilux, kelvin: color_transform::DAYLIGHT_K }
    }

    fn sensor(self) -> u32 {
        match self {
            Self::Light { .. } => SENSOR_ALS,
            Self::Proximity { .. } => SENSOR_PROXIMITY,
            Self::Pressure(_) => SENSOR_PRESSURE,
        }
    }

    fn encode(self) -> [u8; 20] {
        let values = match self {
            Self::Light { millilux, kelvin } => {
                color_transform::lux_kelvin_to_xyz(als_millilux_to_lux(millilux), kelvin)
            }
            Self::Proximity { near, raw } => [f32::from(u8::from(near)), raw as f32, 0.0],
            Self::Pressure(pascals) => [pascals as f32, 0.0, 0.0],
        };
        let [x, y, z] = values.map(f32::to_bits);
        let mut record = [0u8; 20];
        for (out, word) in record.as_chunks_mut::<4>().0.iter_mut().zip([wire::IDSN, self.sensor(), x, y, z]) {
            *out = word.to_le_bytes();
        }
        record
    }
}

struct EnvironmentState {
    latest: [Option<EnvironmentalSample>; 3],
    /// Last `IDSR(Sensor::AmbientLight, us)` from iOS: `None` before iOS asks (boot replay allowed),
    /// `Some(0)` while paused (still caches `latest[0]`), `Some(us)` while subscribed (`>= ALS_MIN_INTERVAL_US`).
    als_rate_us: Option<u32>,
    last_als_sent_ns: u64,
}

/// Light and proximity report on change, so retain their first sample even before the panel connects.
pub struct Environment {
    panel: Arc<Panel>,
    state: Mutex<EnvironmentState>,
}

impl Environment {
    pub fn new(panel: Arc<Panel>) -> Self {
        Self {
            panel,
            state: Mutex::new(EnvironmentState { latest: [None; 3], als_rate_us: None, last_als_sent_ns: 0 }),
        }
    }

    pub fn publish(&self, sample: EnvironmentalSample) {
        self.publish_at(sample, xh_core::time::monotonic_ns());
    }

    fn publish_at(&self, sample: EnvironmentalSample, now_ns: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.latest[(sample.sensor() - SENSOR_ALS) as usize] = Some(sample);
        if matches!(sample, EnvironmentalSample::Light { .. }) {
            match state.als_rate_us {
                Some(0) => return,
                Some(us) => {
                    let iv_ns = u64::from(us.max(ALS_MIN_INTERVAL_US)) * 1_000;
                    if state.last_als_sent_ns != 0 && now_ns < state.last_als_sent_ns.saturating_add(iv_ns) {
                        return;
                    }
                    state.last_als_sent_ns = now_ns;
                }
                None => {}
            }
        }
        self.send_at(sample, now_ns);
    }

    /// Handles `IDSR(Sensor::AmbientLight, interval_us)` from iOS: pauses wire sends on `0`,
    /// clamps active intervals to `>= 50 ms`, and replays the cached ambient light sample immediately
    /// when iOS subscribes so CoreBrightness / True Tone sees the current room light right away.
    pub fn on_als_rate(&self, interval_us: u32) {
        self.on_als_rate_at(interval_us, xh_core::time::monotonic_ns());
    }

    fn on_als_rate_at(&self, interval_us: u32, now_ns: u64) {
        let effective = if interval_us == 0 { 0 } else { interval_us.max(ALS_MIN_INTERVAL_US) };
        logi!(
            "ikernel: sensors: iOS asks AmbientLight every {} us{}",
            interval_us,
            if interval_us == 0 { " (off)" } else { "" }
        );
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.als_rate_us = Some(effective);
        state.last_als_sent_ns = 0;
        if effective > 0 {
            if let Some(sample) = state.latest[0] {
                if self.send_at(sample, now_ns) {
                    state.last_als_sent_ns = now_ns;
                }
            }
        }
    }

    pub fn replay(&self) {
        let now_ns = xh_core::time::monotonic_ns();
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        // Fresh panel connection: reset any prior connection's ALS rate until the new guest sends IDSR.
        state.als_rate_us = None;
        state.last_als_sent_ns = 0;
        for &sample in state.latest.iter().flatten() {
            self.send_at(sample, now_ns);
        }
    }

    fn send_at(&self, sample: EnvironmentalSample, now_ns: u64) -> bool {
        let mut frame = [0u8; 40];
        frame[..20].copy_from_slice(&wire::time(now_ns));
        frame[20..].copy_from_slice(&sample.encode());
        self.panel.send(&frame)
    }
}

/// Upper bound for reported ambient light in lux (direct sunlight ~100,000 lux).
pub const MAX_ALS_LUX: f32 = 100_000.0;

/// Minimum auto-brightness level on `0..=65535` (10%, never turns panel off).
const AUTO_BRIGHT_MIN: u32 = 6_553;
/// Smooth fade duration (ms) when host-side auto-brightness adjusts the panel.
const AUTO_BRIGHT_FADE_MS: u32 = 400;

/// Formats a temperature in tenths of a degree Celsius (e.g. `384 -> "38.4 C"`, `UNKNOWN -> "-"`).
pub fn format_deci(tenths_c: i32) -> String {
    if tenths_c == UNKNOWN {
        return "-".to_owned();
    }
    let sign = if tenths_c < 0 { "-" } else { "" };
    let abs = tenths_c.unsigned_abs();
    format!("{sign}{}.{} C", abs / 10, abs % 10)
}

/// Maps a thermal bridge [`ThermalState`] to Apple's `OSThermalNotification.h` pressure level
/// (`0` nominal, `10` light, `20` moderate, `30` heavy, `40` trapping, `50` sleeping).
fn pressure_level(state: &ThermalState, case_first: bool) -> u32 {
    if case_first {
        state.enclosure_level()
    } else {
        state.level
    }
}

/// Formats one concise `thermal:` status snapshot matching `oneios-tool log summary` / `log thermal` conventions.
pub fn format_snapshot(state: &ThermalState) -> String {
    let mut reasons = Vec::new();
    if state.reason & BY_SKIN != 0 {
        reasons.push("case");
    }
    if state.reason & BY_SOC != 0 {
        reasons.push("SoC");
    }
    if state.reason & BY_BATTERY != 0 {
        reasons.push("battery");
    }
    let by = if reasons.is_empty() { String::new() } else { format!(" (by {})", reasons.join(" ")) };
    let zone = if state.raw.soc_zone.is_empty() { "-" } else { &state.raw.soc_zone };
    format!(
        "thermal: {}{}: case {}, SoC {} ({}), battery {}",
        level_name(state.level),
        by,
        format_deci(state.raw.skin),
        format_deci(state.raw.soc),
        zone,
        format_deci(state.raw.battery)
    )
}

/// Converts millilux (as produced by [`onebridges::brightness`] / [`onebridges::sensors`]) to clamped lux.
pub fn als_millilux_to_lux(millilux: u32) -> f32 {
    (millilux as f32 / 1000.0).clamp(0.0, MAX_ALS_LUX)
}

/// Maps ambient illuminance in lux (`0..=100_000`) to a perceptual backlight slider level (`0..=65535`).
/// Uses a smooth logarithmic curve (`ln(1 + lux) / ln(1 + 20_000)`) clamped to `[AUTO_BRIGHT_MIN, BRIGHT_FULL]`.
pub fn als_lux_to_backlight_level(lux: f32) -> u32 {
    if !lux.is_finite() || lux <= 0.0 {
        return AUTO_BRIGHT_MIN;
    }
    let clamped = lux.min(MAX_ALS_LUX);
    let norm = ((1.0 + clamped).ln() / (1.0f32 + 20_000.0).ln()).clamp(0.0, 1.0);
    let span = (BRIGHT_FULL - AUTO_BRIGHT_MIN) as f32;
    (AUTO_BRIGHT_MIN as f32 + span * norm).round().clamp(AUTO_BRIGHT_MIN as f32, BRIGHT_FULL as f32) as u32
}

/// Encodes one ambient light reading as a 20-byte `IDSN` panel-link record (`sensor = SENSOR_ALS = 6`)
/// carrying CIE 1931 `[X, Y, Z]` with `Y` in lux for `kelvin` K.
pub fn encode_als_sensor(millilux: u32, kelvin: f32) -> [u8; 20] {
    EnvironmentalSample::Light { millilux, kelvin }.encode()
}

fn write_atomic(path: &str, text: &str, world_readable: bool) -> std::io::Result<()> {
    let tmp = format!("{path}.tmp.{}", std::process::id());
    std::fs::write(&tmp, text)?;
    if world_readable {
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn write_pressure_file(path: &str, level: u32) {
    if let Err(e) = write_atomic(path, &format!("{level}\n"), false) {
        loge!("ikernel: thermal: cannot write {}: {}", path, e);
    }
}

/// Atomically mirrors Apple's thermal pressure level (`0..50`) into a guest-visible path inside `<ikernel-root>`
/// (e.g. `private/var/oneios/run/thermal.level`). Refuses to follow symlinks on the parent directory or target file.
fn write_guest_pressure_file(path: &str, level: u32) {
    let p = Path::new(path);
    let Some(parent) = p.parent() else { return };
    let parent_ok = std::fs::symlink_metadata(parent).is_ok_and(|m| m.is_dir());
    if !parent_ok {
        return;
    }
    let target_ok = match std::fs::symlink_metadata(p) {
        Ok(m) => m.is_file(),
        Err(e) if e.kind() == ErrorKind::NotFound => true,
        Err(_) => false,
    };
    if !target_ok {
        return;
    }
    if let Err(e) = write_atomic(path, &format!("{level}\n"), true) {
        loge!("ikernel: thermal: cannot mirror {}: {}", path, e);
    }
}

fn remove_non_symlink(path: &str) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
        let _ = std::fs::remove_file(path);
    }
}

// ---- selective background-only thermal backoff (zero polling, foreground/UI/GPU always uncapped) --------------------

/// `SCHED_FLAG_KEEP_POLICY (0x08) | SCHED_FLAG_KEEP_PARAMS (0x10) | SCHED_FLAG_UTIL_CLAMP_MAX (0x40)`.
/// Touches only `util_max`, leaving `policy`, `nice`, and `util_min` untouched.
const UCLAMP_MAX_ONLY: u64 = 0x08 | 0x10 | 0x40;
/// Minimum spacing between descendant refreshes while sustained thermal pressure stays at the same level.
const BG_BACKOFF_REFRESH_NS: u64 = 30_000_000_000;
// A native SM-S938 trace went from 60.2 to 103.8 C in one five-second
// interval. The next interval added over 300 background threads. Read the
// existing sensors sooner, but keep expensive descendant scans spaced out.
const S25_SOC_SAMPLE_MS: u32 = 1_000;
const S25_SOC_REFRESH_NS: u64 = 5_000_000_000;
/// Initial boot daemon storm window (28 s): keeps `ikernel` (`launchd`) and `ikernel-gpuhost` at the inherited
/// `BOOT_INIT_UCLAMP_MAX` (480) from spawn and proactively paces non-UI background daemons + `rvg-compile-*`
/// further if SoC rises, then lifts all protected UI/GPU/app threads back to `1024` (unbounded) once boot settles.
const BOOT_BG_PACE_WINDOW_NS: u64 = 28_000_000_000;
const BOOT_BG_REFRESH_NS: u64 = 2_000_000_000;
/// Post-boot proactive SoC background pacing cadence and dwell: never react to 1 s app-launch spikes and never
/// walk /proc every second during rapid app switching.
const PROACTIVE_SOC_REFRESH_NS: u64 = 10_000_000_000;
const PROACTIVE_SOC_RISE_DWELL_NS: u64 = 4_000_000_000;
const PROACTIVE_SOC_FALL_DWELL_NS: u64 = 6_000_000_000;
const BOOT_SOC_BG_HYST_DECI_C: i32 = 40;
const POST_BOOT_SOC_BG_HYST_DECI_C: i32 = 60;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
enum ProactiveBgTier {
    #[default]
    Off,
    Light,
    Medium,
    Strong,
}

impl ProactiveBgTier {
    fn ceiling(self, in_boot: bool) -> u32 {
        match (self, in_boot) {
            (Self::Off, _) => UCLAMP_MAX_UNBOUNDED,
            (Self::Light, true) => 384,
            (Self::Medium, true) => 256,
            (Self::Strong, true) => BG_BACKOFF_TRAPPING_UCLAMP_MAX,
            (Self::Light, false) => 448,
            (Self::Medium, false) => 320,
            (Self::Strong, false) => BG_BACKOFF_TRAPPING_UCLAMP_MAX,
        }
    }

    fn raw_for(soc_deci_c: i32, in_boot: bool, margin: i32) -> Self {
        let (light, med, strong) = if in_boot { (480, 580, 680) } else { (750, 830, 900) };
        if soc_deci_c >= strong - margin {
            Self::Strong
        } else if soc_deci_c >= med - margin {
            Self::Medium
        } else if soc_deci_c >= light - margin {
            Self::Light
        } else {
            Self::Off
        }
    }

    fn step(self, soc_deci_c: i32, in_boot: bool) -> Self {
        if soc_deci_c == UNKNOWN {
            return Self::Off;
        }
        let hyst = if in_boot { BOOT_SOC_BG_HYST_DECI_C } else { POST_BOOT_SOC_BG_HYST_DECI_C };
        let up = Self::raw_for(soc_deci_c, in_boot, 0);
        if up > self {
            return up;
        }
        if up < self {
            let cool = Self::raw_for(soc_deci_c, in_boot, hyst);
            if cool < self {
                return cool;
            }
        }
        self
    }
}

#[derive(Default)]
struct ProactiveSocBackoff {
    start_ns: Option<u64>,
    tier: ProactiveBgTier,
    was_in_boot: bool,
    pending_tier: Option<(ProactiveBgTier, u64)>,
}

impl ProactiveSocBackoff {
    fn update(&mut self, soc_deci_c: i32, now_ns: u64) -> (u32, bool) {
        let start = *self.start_ns.get_or_insert(now_ns);
        let in_boot = now_ns.saturating_sub(start) < BOOT_BG_PACE_WINDOW_NS;
        if in_boot {
            self.was_in_boot = true;
            self.pending_tier = None;
            self.tier = self.tier.step(soc_deci_c, true);
            return (self.tier.ceiling(true), true);
        }
        // Leaving boot window: immediately re-evaluate against post-boot thresholds without holding boot tiers.
        if self.was_in_boot {
            self.was_in_boot = false;
            self.pending_tier = None;
            self.tier = ProactiveBgTier::raw_for(soc_deci_c, false, 0);
            return (self.tier.ceiling(false), false);
        }
        let want = self.tier.step(soc_deci_c, false);
        if want == self.tier {
            self.pending_tier = None;
        } else {
            let dwell = if want > self.tier { PROACTIVE_SOC_RISE_DWELL_NS } else { PROACTIVE_SOC_FALL_DWELL_NS };
            match self.pending_tier {
                Some((pending, since_ns)) if (pending > self.tier) == (want > self.tier) => {
                    if now_ns.saturating_sub(since_ns) >= dwell {
                        self.tier = want;
                        self.pending_tier = None;
                    }
                }
                _ => {
                    self.pending_tier = Some((want, now_ns));
                }
            }
        }
        (self.tier.ceiling(false), false)
    }
}

// Report #60 repeatedly crossed the heavy threshold for a single 1 s sample.
// Filter only the additional S25 SoC background clamp. Guest pressure, return,
// the case and battery rules and real trapping readings remain immediate.
#[derive(Default)]
struct S25SocBackoff {
    active: bool,
    transition_ns: Option<u64>,
}

impl S25SocBackoff {
    fn update(&mut self, state: &ThermalState, now_ns: u64) -> u32 {
        use onebridges::thermal::{HEAVY, TRAPPING};
        let hot = state.soc_level >= HEAVY;
        if state.soc_level >= TRAPPING {
            self.active = true;
            self.transition_ns = None;
        } else if hot == self.active || state.raw.soc == UNKNOWN {
            self.transition_ns = None;
        } else {
            // Require a second hot reading one full sample later. Keep the
            // clamp through short cool gaps, including the 1–3 s gaps in #60.
            let dwell = if hot { u64::from(S25_SOC_SAMPLE_MS) * 1_000_000 } else { S25_SOC_REFRESH_NS };
            if now_ns.saturating_sub(*self.transition_ns.get_or_insert(now_ns)) >= dwell {
                self.active = hot;
                self.transition_ns = None;
            }
        }
        if self.active {
            BG_BACKOFF_TRAPPING_UCLAMP_MAX
        } else {
            thermal_bg_uclamp_max(state.skin_level.max(state.battery_level))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BgThreadSched {
    tid: i32,
    policy: u32,
    nice: i32,
    util_min: u32,
    util_max: u32,
    proc_comm: String,
    thread_comm: String,
}

trait BgSchedOps: Send + Sync {
    fn threads(&self) -> Vec<BgThreadSched>;
    fn read(&self, tid: i32) -> Option<BgThreadSched>;
    fn set_uclamp_max(&self, tid: i32, util_max: u32) -> Result<(), i32>;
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

// Consume each parent once, even if the /proc snapshot races reparenting.
// Indexing the edges also avoids repeated full scans and comm lookups.
fn descendants(root: i32, mut children: HashMap<i32, Vec<(i32, String)>>) -> Vec<(i32, String)> {
    let mut out = Vec::new();
    let mut frontier = vec![root];
    while let Some(parent) = frontier.pop() {
        if let Some(tasks) = children.remove(&parent) {
            for (pid, comm) in tasks {
                if pid != root {
                    frontier.push(pid);
                    out.push((pid, comm));
                }
            }
        }
    }
    out
}

struct KernelBgSched {
    root: i32,
}

impl KernelBgSched {
    fn read_sched_attr(&self, tid: i32) -> Option<(u32, i32, u32, u32)> {
        let mut a = SchedAttr::default();
        let size = std::mem::size_of::<SchedAttr>() as u32;
        // SAFETY: sched_getattr fills at most `size` bytes of `a`.
        let r = unsafe { libc::syscall(libc::SYS_sched_getattr, tid, &mut a as *mut SchedAttr, size, 0u32) };
        (r == 0).then_some((a.policy, a.nice, a.util_min, a.util_max))
    }

    fn descendant_procs(&self) -> Vec<(i32, String)> {
        let mut children = HashMap::new();
        if let Ok(dir) = std::fs::read_dir("/proc") {
            for e in dir.flatten() {
                let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
                if let Ok(stat) = xh_core::fs::read_bytes(format!("/proc/{pid}/stat"), 512) {
                    if let Some((comm, ppid)) = parse_stat_comm_ppid(&String::from_utf8_lossy(&stat)) {
                        children.entry(ppid).or_insert_with(Vec::new).push((pid, comm));
                    }
                }
            }
        }
        descendants(self.root, children)
    }
}

impl BgSchedOps for KernelBgSched {
    fn threads(&self) -> Vec<BgThreadSched> {
        let mut out = Vec::new();
        for (pid, proc_comm) in self.descendant_procs() {
            let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { continue };
            let read_comm = proc_comm == "ikernel-gpuhost";
            for t in tasks.flatten() {
                let Some(tid) = t.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
                let Some((policy, nice, util_min, util_max)) = self.read_sched_attr(tid) else { continue };
                let thread_comm = if read_comm {
                    xh_core::fs::read_bytes(format!("/proc/{pid}/task/{tid}/comm"), 64)
                        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                out.push(BgThreadSched {
                    tid,
                    policy,
                    nice,
                    util_min,
                    util_max,
                    proc_comm: proc_comm.clone(),
                    thread_comm,
                });
            }
        }
        out
    }

    fn read(&self, tid: i32) -> Option<BgThreadSched> {
        let (policy, nice, util_min, util_max) = self.read_sched_attr(tid)?;
        Some(BgThreadSched {
            tid,
            policy,
            nice,
            util_min,
            util_max,
            proc_comm: String::new(),
            thread_comm: String::new(),
        })
    }

    fn set_uclamp_max(&self, tid: i32, util_max: u32) -> Result<(), i32> {
        loop {
            if crate::task::sched_setattr_uclamp(tid, UCLAMP_MAX_ONLY, 0, util_max) == 0 {
                return Ok(());
            }
            let e = xh_core::sys::errno();
            if e != libc::EINTR {
                return Err(e);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct BgCeiling {
    before: u32,
    applied: u32,
}

struct BgBackoffState {
    // Hundreds to thousands of TIDs. Each refresh checks every guest thread.
    applied: HashMap<i32, BgCeiling>,
    active_ceiling: u32,
    active_bg_only: bool,
    last_scan_ns: u64,
    disabled: bool,
    /// Inherited boot-window `uclamp.max` set on `ikernel` / `ikernel-gpuhost` at spawn (`Some(480)` until lifted).
    boot_init_cap: Option<u32>,
    /// True once the initial boot window has ended and all descendants at `boot_init_cap` have been lifted to `1024`.
    boot_cap_lifted: bool,
    /// Follow-up lift scan timestamp to catch any thread forked mid-lift before `launchd` was restored.
    boot_lift_recheck_ns: u64,
}

impl Default for BgBackoffState {
    fn default() -> Self {
        Self {
            applied: HashMap::new(),
            active_ceiling: UCLAMP_MAX_UNBOUNDED,
            active_bg_only: false,
            last_scan_ns: 0,
            disabled: false,
            boot_init_cap: None,
            boot_cap_lifted: false,
            boot_lift_recheck_ns: 0,
        }
    }
}

/// Applies a selective `uclamp.max` ceiling to background iOS daemon threads (`nice >= 0`, `util_min == 0`,
/// non-protected `proc_comm`) under `MODERATE`/`HEAVY`/`TRAPPING+` thermal pressure, with zero polling at
/// `NOMINAL`/`LIGHT` and complete restoration on cooldown or session exit.
struct BgThermalBackoff {
    ops: Box<dyn BgSchedOps>,
    st: Mutex<BgBackoffState>,
}

impl BgThermalBackoff {
    fn new_live() -> Option<Self> {
        if std::env::var_os("ONEIOS_THERMAL_BG_CAP").is_some_and(|v| v == "0") {
            logi!("ikernel: thermal: bg backoff: off (ONEIOS_THERMAL_BG_CAP=0)");
            return None;
        }
        // SAFETY: getpid has no preconditions.
        let root = unsafe { libc::getpid() };
        let boot_cap = boot_init_uclamp_max();
        if let Some(cap) = boot_cap {
            logi!(
                "ikernel: thermal: boot pace uclamp.max {} on ikernel tree for first {} s (lifts to 1024 after boot)",
                cap,
                BOOT_BG_PACE_WINDOW_NS / 1_000_000_000
            );
        }
        Some(Self::with_ops_and_boot_cap(Box::new(KernelBgSched { root }), boot_cap))
    }

    #[cfg(test)]
    fn with_ops(ops: Box<dyn BgSchedOps>) -> Self {
        Self::with_ops_and_boot_cap(ops, None)
    }

    fn with_ops_and_boot_cap(ops: Box<dyn BgSchedOps>, boot_init_cap: Option<u32>) -> Self {
        Self { ops, st: Mutex::new(BgBackoffState { boot_init_cap, ..BgBackoffState::default() }) }
    }

    fn lift_boot_cap_locked(&self, st: &mut BgBackoffState) -> usize {
        let Some(boot_cap) = st.boot_init_cap else { return 0 };
        let mut lifted = 0usize;
        for t in self.ops.threads() {
            // Restore any thread still carrying the inherited spawn ceiling back to 1024 (unbounded).
            if t.policy == super::realtime::SCHED_OTHER
                && t.util_max == boot_cap
                && self.ops.set_uclamp_max(t.tid, UCLAMP_MAX_UNBOUNDED).is_ok()
            {
                lifted += 1;
            }
        }
        for cap in st.applied.values_mut() {
            if cap.before == boot_cap {
                cap.before = UCLAMP_MAX_UNBOUNDED;
            }
        }
        lifted
    }

    fn restore_locked(&self, st: &mut BgBackoffState) -> usize {
        let was_active = st.active_ceiling < UCLAMP_MAX_UNBOUNDED || !st.applied.is_empty();
        let boot_cap = st.boot_init_cap;
        let mut restored = 0usize;
        for (tid, cap) in std::mem::take(&mut st.applied) {
            let target = if boot_cap.is_some_and(|b| cap.before == b) { UCLAMP_MAX_UNBOUNDED } else { cap.before };
            // Only restore threads whose uclamp.max is still the ceiling we applied.
            if self.ops.read(tid).is_some_and(|t| t.util_max == cap.applied)
                && self.ops.set_uclamp_max(tid, target).is_ok()
            {
                restored += 1;
            }
        }
        st.active_ceiling = UCLAMP_MAX_UNBOUNDED;
        st.last_scan_ns = 0;
        if was_active {
            logi!("ikernel: thermal: bg backoff off (restored {} thread(s) to previous uclamp.max)", restored);
        }
        if !st.boot_cap_lifted && boot_cap.is_some() {
            let lifted = self.lift_boot_cap_locked(st);
            st.boot_cap_lifted = true;
            if lifted > 0 {
                logi!("ikernel: thermal: boot pace lifted (restored {} thread(s) to uclamp.max 1024)", lifted);
            }
        }
        restored
    }

    #[cfg(test)]
    fn update(&self, level: u32, now_ns: u64) {
        self.apply(level, thermal_bg_uclamp_max(level), now_ns, BG_BACKOFF_REFRESH_NS, false, false);
    }

    fn apply(&self, level: u32, ceiling: u32, now_ns: u64, refresh_ns: u64, in_boot: bool, proactive_bg_only: bool) {
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        if st.disabled {
            return;
        }
        // Once the initial boot window ends, lift the inherited boot uclamp.max (480 -> 1024) on all descendants
        // so foreground/UI/GPU/apps run 100% unbounded, plus one follow-up sweep 2 s later for any mid-lift forks.
        if !in_boot && st.boot_init_cap.is_some() {
            if !st.boot_cap_lifted {
                let lifted = self.lift_boot_cap_locked(&mut st);
                st.boot_cap_lifted = true;
                st.boot_lift_recheck_ns = now_ns.saturating_add(BOOT_BG_REFRESH_NS);
                logi!("ikernel: thermal: boot pace lifted (restored {} thread(s) to uclamp.max 1024)", lifted);
            } else if st.boot_lift_recheck_ns != 0 && now_ns >= st.boot_lift_recheck_ns {
                let lifted = self.lift_boot_cap_locked(&mut st);
                st.boot_lift_recheck_ns = 0;
                if lifted > 0 {
                    logi!(
                        "ikernel: thermal: boot pace follow-up lifted {} late-forked thread(s) to uclamp.max 1024",
                        lifted
                    );
                }
            }
        }
        if ceiling >= UCLAMP_MAX_UNBOUNDED {
            if st.active_ceiling < UCLAMP_MAX_UNBOUNDED || !st.applied.is_empty() {
                let was_active = st.active_ceiling < UCLAMP_MAX_UNBOUNDED || !st.applied.is_empty();
                let boot_cap = st.boot_init_cap;
                let mut restored = 0usize;
                for (tid, cap) in std::mem::take(&mut st.applied) {
                    let target = if !in_boot && boot_cap.is_some_and(|b| cap.before == b) {
                        UCLAMP_MAX_UNBOUNDED
                    } else {
                        cap.before
                    };
                    if self.ops.read(tid).is_some_and(|t| t.util_max == cap.applied)
                        && self.ops.set_uclamp_max(tid, target).is_ok()
                    {
                        restored += 1;
                    }
                }
                st.active_ceiling = UCLAMP_MAX_UNBOUNDED;
                st.active_bg_only = false;
                st.last_scan_ns = 0;
                if was_active {
                    logi!("ikernel: thermal: bg backoff off (restored {} thread(s) to previous uclamp.max)", restored);
                }
            }
            return;
        }
        let mode_changed = st.active_ceiling != ceiling || st.active_bg_only != proactive_bg_only;
        if !mode_changed && st.last_scan_ns != 0 && now_ns.saturating_sub(st.last_scan_ns) < refresh_ns {
            return;
        }
        let prev_count = st.applied.len();
        let prev_applied = std::mem::take(&mut st.applied);
        let threads = self.ops.threads();
        let mut next_applied = HashMap::with_capacity(prev_applied.len().max(16));
        let boot_cap = st.boot_init_cap;

        for t in threads {
            // A change by another scheduler replaces the baseline. Keep a
            // stricter ceiling through cooldown and foreground promotion.
            let ours = prev_applied.get(&t.tid).copied().filter(|c| c.applied == t.util_max);
            let mut before = ours.map_or(t.util_max, |c| c.before);
            if !in_boot && boot_cap.is_some_and(|b| before == b) {
                before = UCLAMP_MAX_UNBOUNDED;
            }
            let eligible = if proactive_bg_only {
                is_proactive_soc_bg_eligible_thread(t.policy, t.nice, t.util_min, &t.proc_comm, &t.thread_comm)
            } else {
                is_thermal_bg_backoff_eligible_thread(
                    t.policy,
                    t.nice,
                    t.util_min,
                    &t.proc_comm,
                    &t.thread_comm,
                    in_boot,
                )
            };
            let target = if eligible { ceiling.min(before) } else { before };
            if t.util_max != target {
                match self.ops.set_uclamp_max(t.tid, target) {
                    Ok(()) => {}
                    Err(e @ (libc::EPERM | libc::E2BIG | libc::EOPNOTSUPP | libc::EINVAL)) => {
                        loge!("ikernel: thermal: bg backoff disabled (sched_setattr uclamp.max errno {})", e);
                        st.applied = next_applied;
                        for (tid, cap) in prev_applied {
                            st.applied.entry(tid).or_insert(cap);
                        }
                        self.restore_locked(&mut st);
                        st.disabled = true;
                        return;
                    }
                    Err(_) => {
                        if let Some(cap) = ours {
                            next_applied.insert(t.tid, cap);
                        }
                        continue;
                    }
                }
            }
            if target < before {
                next_applied.insert(t.tid, BgCeiling { before, applied: target });
            }
        }

        st.applied = next_applied;
        st.active_ceiling = ceiling;
        st.active_bg_only = proactive_bg_only;
        st.last_scan_ns = now_ns.max(1);
        if mode_changed || (prev_count == 0 && !st.applied.is_empty()) {
            let tag = if level == NOMINAL { "soc-pace" } else { level_name(level) };
            logi!(
                "ikernel: thermal: bg backoff {} (uclamp.max {} on {} background thread(s); foreground/UI/GPU uncapped)",
                tag,
                ceiling,
                st.applied.len()
            );
        }
    }

    fn restore(&self) -> usize {
        let mut st = self.st.lock().unwrap_or_else(|e| e.into_inner());
        self.restore_locked(&mut st)
    }
}

// Keep /proc scans off the thermal worker. Keep only the latest decision if
// a scan overlaps another sample. Compute dwell before coalescing so even a
// short intervening cool reading cancels a pending rise.
struct BgRequest {
    level: u32,
    ceiling: u32,
    now_ns: u64,
    refresh_ns: u64,
    in_boot: bool,
    proactive_bg_only: bool,
}

impl BgRequest {
    fn run(self, bg: &BgThermalBackoff) {
        bg.apply(self.level, self.ceiling, self.now_ns, self.refresh_ns, self.in_boot, self.proactive_bg_only);
    }
}

#[derive(Default)]
struct BgPending {
    soc: S25SocBackoff,
    proactive: ProactiveSocBackoff,
    request: Option<BgRequest>,
}

impl BgPending {
    #[cfg(test)]
    fn sample(&mut self, state: &ThermalState, fast_soc: bool, now_ns: u64) {
        let ceiling = if fast_soc { self.soc.update(state, now_ns) } else { thermal_bg_uclamp_max(state.level) };
        let refresh_ns = if fast_soc && self.soc.active && state.soc_level >= onebridges::thermal::HEAVY {
            S25_SOC_REFRESH_NS
        } else {
            BG_BACKOFF_REFRESH_NS
        };
        self.request = Some(BgRequest {
            level: state.level,
            ceiling,
            now_ns,
            refresh_ns,
            in_boot: false,
            proactive_bg_only: false,
        });
    }

    fn sample_live(&mut self, state: &ThermalState, s25_ultra: bool, proactive: bool, now_ns: u64) {
        let base = if s25_ultra { self.soc.update(state, now_ns) } else { thermal_bg_uclamp_max(state.level) };
        let (pro_ceiling, in_boot) =
            if proactive { self.proactive.update(state.raw.soc, now_ns) } else { (UCLAMP_MAX_UNBOUNDED, false) };
        let ceiling = base.min(pro_ceiling);
        let proactive_bg_only = !in_boot && base >= UCLAMP_MAX_UNBOUNDED && pro_ceiling < UCLAMP_MAX_UNBOUNDED;
        let refresh_ns = if ceiling < UCLAMP_MAX_UNBOUNDED {
            if in_boot {
                BOOT_BG_REFRESH_NS
            } else if proactive_bg_only {
                PROACTIVE_SOC_REFRESH_NS
            } else {
                S25_SOC_REFRESH_NS
            }
        } else {
            BG_BACKOFF_REFRESH_NS
        };
        self.request = Some(BgRequest { level: state.level, ceiling, now_ns, refresh_ns, in_boot, proactive_bg_only });
    }
}

enum BgTask {
    Worker(std::thread::JoinHandle<()>),
    Inline(Arc<BgThermalBackoff>),
}

impl BgTask {
    fn stop(self) {
        match self {
            Self::Worker(thread) => {
                let _ = thread.join();
            }
            Self::Inline(bg) => {
                bg.restore();
            }
        }
    }
}

fn bg_worker(bg: BgThermalBackoff, s25_ultra: bool, proactive: bool) -> (onebridges::thermal::Listener, BgTask) {
    let bg = Arc::new(bg);
    let scanner = bg.clone();
    let pending = Arc::new(Mutex::new(BgPending::default()));
    let inbox = pending.clone();
    let (wake, ready) = std::sync::mpsc::sync_channel(1);
    let worker = std::thread::Builder::new().name("thermal-bg".into()).spawn(move || {
        while ready.recv().is_ok() {
            let request = inbox.lock().unwrap_or_else(|e| e.into_inner()).request.take();
            if let Some(request) = request {
                request.run(&scanner);
            }
        }
        scanner.restore();
    });
    let task = match worker {
        Ok(thread) => BgTask::Worker(thread),
        Err(e) => {
            // Under resource pressure keep the paced policy even if we
            // cannot allocate another thread. The receiver was dropped.
            loge!("ikernel: thermal: using inline bg backoff ({e})");
            BgTask::Inline(bg.clone())
        }
    };
    let sample = Arc::new(move |state: &ThermalState| {
        pending.lock().unwrap_or_else(|e| e.into_inner()).sample_live(
            state,
            s25_ultra,
            proactive,
            xh_core::time::monotonic_ns(),
        );
        // A full channel already guarantees a wake for this decision.
        if let Err(std::sync::mpsc::TrySendError::Disconnected(())) = wake.try_send(()) {
            let request = pending.lock().unwrap_or_else(|e| e.into_inner()).request.take();
            if let Some(request) = request {
                request.run(&bg);
            }
        }
    });
    (sample, task)
}

/// Configuration for [`ThermalAlsLink`].
#[derive(Clone, Debug)]
pub struct ThermalConfig {
    /// Use the surface and cell sensors for the guest enclosure alert on SM-S928.
    pub case_first: bool,
    /// Model or board identifies a Galaxy S25 Ultra.
    pub s25_ultra: bool,
    /// Optional status file (e.g. `<scratch>/thermal.level`) updated with Apple's thermal pressure level (`0..50`).
    pub pressure_file: Option<String>,
    /// Optional guest-visible mirror inside `<ikernel-root>` (e.g. `private/var/oneios/run/thermal.level`).
    pub guest_pressure_file: Option<String>,
    /// Forward ambient light sensor updates to `ikernel` via `IDTM` + `IDSN(SENSOR_ALS)`.
    pub emit_als_wire: bool,
    /// When true, also drive panel backlight smoothly from ambient light while iOS's display is on.
    /// Defaults to `false` so manual backlight levels are preserved unless explicitly opted in.
    pub auto_brightness: bool,
    /// Optional thermal cap dwell override (ms); ignored while `cap_off` is true.
    pub cap_dwell_ms: u32,
    /// Enable selective background-only `uclamp.max` backoff at `MODERATE`/`HEAVY`/`TRAPPING+`
    /// (`ONEIOS_THERMAL_BG_CAP=0` overrides to off).
    pub bg_backoff: bool,
    /// Optional control-link telemetry reporter for `OneiOS.app` (`telemetry.json` + `recent.log`).
    pub control: Option<ControlReporter>,
    /// Optional KGSL floor boost handle fed atomically from each thermal reading (zero extra PMIC reads).
    pub kgsl: Option<Arc<KgslBoost>>,
}

impl Default for ThermalConfig {
    fn default() -> Self {
        Self {
            case_first: false,
            s25_ultra: false,
            pressure_file: None,
            guest_pressure_file: None,
            emit_als_wire: true,
            auto_brightness: false,
            cap_dwell_ms: 0,
            bg_backoff: true,
            control: None,
            kgsl: None,
        }
    }
}

impl ThermalConfig {
    /// Poll SoC every 1 s and proactively pace background daemons / shader compilers on all raw-die `ikernel`
    /// sessions unless explicit `ONEIOS_THERMAL_SOC*` overrides or `ONEIOS_THERMAL_BG_CAP=0` are set.
    fn fast_soc(&self) -> bool {
        self.bg_backoff
            && std::env::var_os("ONEIOS_THERMAL_BG_CAP").is_none_or(|v| v != "0")
            && ["ONEIOS_THERMAL_SOC", "ONEIOS_THERMAL_SOC_SAMPLES", "ONEIOS_THERMAL_SOC_TRIPS"]
                .iter()
                .all(|key| std::env::var_os(key).is_none())
    }
}

fn push_kgsl_thermal(kgsl: &KgslBoost, state: &ThermalState) {
    let temp = |value: i32| (value != UNKNOWN).then_some(value);
    kgsl.update_thermal(temp(state.raw.soc), temp(state.raw.skin), temp(state.raw.battery));
}

fn publish_control(control: &ControlReporter, state: &ThermalState, pressure: u32) {
    use super::control_link::Thermal as ControlThermal;
    let temp = |value| (value != UNKNOWN).then(|| f64::from(value) / 10.0);
    control.record_line(&format_snapshot(state));
    control.report(|report| {
        report.thermal = ControlThermal {
            state: Some(level_name(pressure)),
            soc_c: temp(state.raw.soc),
            case_c: temp(state.raw.skin),
            battery_c: temp(state.raw.battery),
            ..report.thermal
        };
    });
}

fn update_control_thermal_quiet(control: &ControlReporter, state: &ThermalState, pressure: u32) {
    use super::control_link::Thermal as ControlThermal;
    let temp = |value| (value != UNKNOWN).then(|| f64::from(value) / 10.0);
    control.update_quiet(|report| {
        report.thermal = ControlThermal {
            state: Some(level_name(pressure)),
            soc_c: temp(state.raw.soc),
            case_c: temp(state.raw.skin),
            battery_c: temp(state.raw.battery),
            ..report.thermal
        };
    });
}

/// Receives ambient light in millilux and the raw clear and infrared channels.
pub type AlsCallback = Arc<dyn Fn(u32, u32, u32) + Send + Sync>;

/// Active thermal monitor and ALS/backlight synchronizer for `ikernel` mode.
pub struct ThermalAlsLink {
    thermal: Mutex<Option<Thermal>>,
    bright: Mutex<Option<Arc<Bright>>>,
    owns_bright: bool,
    pressure_file: Option<String>,
    guest_pressure_file: Option<String>,
    bg_backoff: Option<BgTask>,
    level: Arc<AtomicU32>,
    last_millilux: Arc<AtomicU32>,
}

impl ThermalAlsLink {
    /// Opens [`onebridges::thermal::Thermal`] (with `cap_off = true`: never caps CPU or GPU) and attaches an ALS
    /// listener to `bright` (if present). `owns_bright` controls whether [`Self::stop`] also calls `bright.shutdown()`.
    pub fn start(
        environment: Arc<Environment>,
        bright: Option<Arc<Bright>>,
        owns_bright: bool,
        cfg: ThermalConfig,
    ) -> Self {
        Self::start_with_als_cb(environment, bright, owns_bright, cfg, None)
    }

    /// Starts thermal + ALS sync with an optional extra ALS callback (used by `BrightnessServer`).
    pub fn start_with_als_cb(
        environment: Arc<Environment>,
        bright: Option<Arc<Bright>>,
        owns_bright: bool,
        cfg: ThermalConfig,
        on_als: Option<AlsCallback>,
    ) -> Self {
        let mut topts = ThermalOptions::from_env();
        // ikernel mode gives iOS every CPU and never caps GPU/CPU clocks (options.rs).
        // Kernel junction trips and LMh remain completely untouched.
        topts.cap_off = true;
        if cfg.fast_soc() {
            topts.poll_ms = S25_SOC_SAMPLE_MS;
        }
        if cfg.cap_dwell_ms != 0 {
            topts.cap_dwell_ms = cfg.cap_dwell_ms;
        }
        let thermal = Thermal::open(&topts);
        Self::start_with_thermal_and_cb(environment, thermal, bright, owns_bright, cfg, on_als)
    }

    /// Testable constructor taking an already-opened [`Thermal`] and [`Bright`].
    pub fn start_with_thermal(
        environment: Arc<Environment>,
        thermal: Option<Thermal>,
        bright: Option<Arc<Bright>>,
        owns_bright: bool,
        cfg: ThermalConfig,
    ) -> Self {
        Self::start_with_thermal_and_cb(environment, thermal, bright, owns_bright, cfg, None)
    }

    fn start_with_thermal_and_cb(
        environment: Arc<Environment>,
        thermal: Option<Thermal>,
        bright: Option<Arc<Bright>>,
        owns_bright: bool,
        cfg: ThermalConfig,
        on_als: Option<AlsCallback>,
    ) -> Self {
        let level = Arc::new(AtomicU32::new(NOMINAL));
        let last_millilux = Arc::new(AtomicU32::new(0));
        let mut bg_backoff = None;

        if let Some(t) = &thermal {
            let init = t.get();
            let case_first = cfg.case_first;
            let init_lvl = pressure_level(&init, case_first);
            level.store(init_lvl, Ordering::Relaxed);
            if let Some(p) = &cfg.pressure_file {
                write_pressure_file(p, init_lvl);
            }
            if let Some(gp) = &cfg.guest_pressure_file {
                write_guest_pressure_file(gp, init_lvl);
            }
            let mut bg_cb = None;
            let mut fast_bg_cb = None;
            if let Some(bg) = cfg.bg_backoff.then(BgThermalBackoff::new_live).flatten() {
                let fast = cfg.fast_soc();
                let (sample, task) = bg_worker(bg, cfg.s25_ultra, fast);
                bg_backoff = Some(task);
                sample(&init);
                if fast {
                    fast_bg_cb = Some(sample);
                } else {
                    bg_cb = Some(sample);
                }
            }
            logi!("ikernel: {}", format_snapshot(&init));
            if let Some(kgsl) = &cfg.kgsl {
                push_kgsl_thermal(kgsl, &init);
            }
            if let Some(control) = &cfg.control {
                publish_control(control, &init, init_lvl);
            }

            if fast_bg_cb.is_some() || cfg.kgsl.is_some() || cfg.control.is_some() {
                let kgsl_sample = cfg.kgsl.clone();
                let control_sample = cfg.control.clone();
                t.on_sample(Some(Arc::new(move |st: &ThermalState| {
                    if let Some(bg) = &fast_bg_cb {
                        bg(st);
                    }
                    if let Some(kgsl) = &kgsl_sample {
                        push_kgsl_thermal(kgsl, st);
                    }
                    if let Some(control) = &control_sample {
                        update_control_thermal_quiet(control, st, pressure_level(st, case_first));
                    }
                })));
            }

            let level_cb = level.clone();
            let file_cb = cfg.pressure_file.clone();
            let guest_file_cb = cfg.guest_pressure_file.clone();
            let control_cb = cfg.control.clone();
            t.on_report(Some(Arc::new(move |st: &ThermalState| {
                let lvl = pressure_level(st, case_first);
                let prev = level_cb.swap(lvl, Ordering::Relaxed);
                if lvl != prev {
                    if let Some(p) = &file_cb {
                        write_pressure_file(p, lvl);
                    }
                    if let Some(gp) = &guest_file_cb {
                        write_guest_pressure_file(gp, lvl);
                    }
                    logi!(
                        "ikernel: thermal: pressure {} -> {} (case {}, SoC {})",
                        level_name(prev),
                        level_name(lvl),
                        format_deci(st.raw.skin),
                        format_deci(st.raw.soc)
                    );
                }
                if let Some(bg) = &bg_cb {
                    bg(st);
                }
                if let Some(control) = &control_cb {
                    publish_control(control, st, lvl);
                }
            })));
        } else {
            logi!("ikernel: thermal: off (no readable thermal sensors)");
        }

        if let Some(br) = &bright {
            let mlx_cb = last_millilux.clone();
            let emit_wire = cfg.emit_als_wire;
            let auto_bl = cfg.auto_brightness;
            let br_weak = Arc::downgrade(br);
            br.listen(Some(Arc::new(move |sample: &AlsSample| {
                mlx_cb.store(sample.millilux, Ordering::Relaxed);
                if let Some(cb) = &on_als {
                    cb(sample.millilux, sample.clear, sample.ir);
                }
                if emit_wire {
                    environment.publish(EnvironmentalSample::light_daylight(sample.millilux));
                }
                if auto_bl && brightness::display_on() {
                    if let Some(b) = br_weak.upgrade() {
                        let lux = als_millilux_to_lux(sample.millilux);
                        b.set(als_lux_to_backlight_level(lux), false, AUTO_BRIGHT_FADE_MS);
                    }
                }
            })));
            logi!(
                "ikernel: brightness/als: attached (als={}, wire={}, auto-brightness={})",
                br.info().als,
                cfg.emit_als_wire,
                cfg.auto_brightness
            );
        }

        Self {
            thermal: Mutex::new(thermal),
            bright: Mutex::new(bright),
            owns_bright,
            pressure_file: cfg.pressure_file,
            guest_pressure_file: cfg.guest_pressure_file,
            bg_backoff,
            level,
            last_millilux,
        }
    }

    /// Feeds a front SSC ambient light reading (millilux) into the attached [`Bright`] bridge.
    pub fn als_feed(&self, millilux: u32) {
        if let Some(br) = self.bright.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            br.als_feed(millilux);
        }
    }

    /// Latest iOS thermal pressure level (`0, 10, 20, 30, 40, 50`).
    pub fn current_level(&self) -> u32 {
        self.level.load(Ordering::Relaxed)
    }

    /// Latest observed ambient light reading in millilux.
    pub fn last_millilux(&self) -> u32 {
        self.last_millilux.load(Ordering::Relaxed)
    }

    /// Latest full thermal state snapshot if the thermal bridge is active.
    pub fn snapshot(&self) -> Option<ThermalState> {
        self.thermal.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(Thermal::get)
    }

    /// Stops the thermal monitor thread, detaches the ALS listener, removes any pressure file,
    /// and (when `owns_bright` is true) shuts down `Bright` to restore One UI's panel backlight and touch/pen ICs.
    pub fn stop(&mut self) {
        if let Some(t) = self.thermal.lock().unwrap_or_else(|e| e.into_inner()).take() {
            t.on_report(None);
            t.on_sample(None);
            t.close();
        }
        // Closing thermal drops the last sender. Finish any scan and restore
        // before teardown can recycle the guest's thread IDs.
        if let Some(worker) = self.bg_backoff.take() {
            worker.stop();
        }
        if let Some(br) = self.bright.lock().unwrap_or_else(|e| e.into_inner()).take() {
            br.listen(None);
            if self.owns_bright {
                br.shutdown();
            }
        }
        if let Some(path) = &self.pressure_file {
            remove_non_symlink(path);
        }
        if let Some(path) = &self.guest_pressure_file {
            remove_non_symlink(path);
        }
    }
}

impl Drop for ThermalAlsLink {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onebridges::thermal::{Raw, HEAVY, SLEEPING};
    use std::io::Read;
    use std::net::TcpListener;

    #[test]
    fn thermal_snapshot_formatting_and_pressure_levels() {
        assert_eq!(format_deci(UNKNOWN), "-");
        assert_eq!(format_deci(384), "38.4 C");
        assert_eq!(format_deci(-15), "-1.5 C");
        assert_eq!(format_deci(0), "0.0 C");

        let mut st = ThermalState {
            level: HEAVY,
            reason: BY_SOC,
            raw: Raw { skin: 412, soc: 963, soc_zone: "cpu-1-2-0".into(), battery: 365, ..Raw::default() },
            ..ThermalState::default()
        };
        assert_eq!(pressure_level(&st, true), 30);
        let spike = ThermalState { level: onebridges::thermal::TRAPPING, ..st.clone() };
        assert_eq!(pressure_level(&spike, false), 40);
        assert_eq!(pressure_level(&spike, true), 30);
        assert_eq!(
            format_snapshot(&st),
            "thermal: heavy (by SoC): case 41.2 C, SoC 96.3 C (cpu-1-2-0), battery 36.5 C"
        );

        st.level = SLEEPING;
        st.reason = BY_SKIN | BY_BATTERY;
        st.raw.soc = UNKNOWN;
        st.raw.soc_zone.clear();
        assert_eq!(pressure_level(&st, true), 50);
        assert_eq!(format_snapshot(&st), "thermal: sleeping (by case battery): case 41.2 C, SoC - (-), battery 36.5 C");
    }

    #[test]
    fn als_lux_mapping_and_idsn_wire_encoding() {
        assert_eq!(als_millilux_to_lux(0), 0.0);
        assert!((als_millilux_to_lux(250_500) - 250.5).abs() < 0.01);
        assert_eq!(als_millilux_to_lux(u32::MAX), MAX_ALS_LUX);

        // Auto-brightness curve is monotonic and bounded.
        let l_dark = als_lux_to_backlight_level(0.0);
        let l_room = als_lux_to_backlight_level(300.0);
        let l_out = als_lux_to_backlight_level(10_000.0);
        let l_sun = als_lux_to_backlight_level(50_000.0);
        assert_eq!(l_dark, AUTO_BRIGHT_MIN);
        assert!(l_dark < l_room && l_room < l_out && l_out <= l_sun);
        assert_eq!(l_sun, BRIGHT_FULL);
        assert_eq!(als_lux_to_backlight_level(f32::NAN), AUTO_BRIGHT_MIN);
        assert_eq!(als_lux_to_backlight_level(-5.0), AUTO_BRIGHT_MIN);

        // IDSN encoding matches ikernel's 20-byte panel link CIE XYZ layout (Y = lux).
        let pkt = encode_als_sensor(123_500, color_transform::DAYLIGHT_K);
        let (msg, len) = wire::ClientMsg::decode(&pkt).unwrap().unwrap();
        assert_eq!(len, 20);
        let expected_xyz = color_transform::lux_kelvin_to_xyz(123.5, color_transform::DAYLIGHT_K);
        assert_eq!(msg, wire::ClientMsg::Sensor { sensor: SENSOR_ALS, xyz: expected_xyz });
        assert_eq!(expected_xyz[1], 123.5);
    }

    #[test]
    fn thermal_als_link_forwards_als_to_panel_and_restores_backlight() {
        let dir = std::env::temp_dir().join(format!("oneios-ik-thermal-als-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bl_dir = dir.join("backlight/panel");
        std::fs::create_dir_all(&bl_dir).unwrap();
        std::fs::write(bl_dir.join("max_brightness"), "1000\n").unwrap();
        std::fs::write(bl_dir.join("brightness"), "400\n").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        panel.connect(addr);
        let (mut server, _) = listener.accept().unwrap();
        server.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut opt_in = [0u8; 20];
        server.read_exact(&mut opt_in).unwrap();
        assert_eq!(wire::ClientMsg::decode(&opt_in), Ok(Some((wire::ClientMsg::ColorOptIn(true), 20))));

        let bo = brightness::Options {
            backlight_dir: Some(dir.join("backlight")),
            touch_dir: Some(dir.join("no-sec")),
            als_external: Some("test-ssc-als".into()),
            ..brightness::Options::default()
        };
        let bright = Arc::new(Bright::open(&bo).expect("fake panel opens"));
        let pressure_file = dir.join("thermal.level").display().to_string();

        let mut link = ThermalAlsLink::start_with_thermal(
            Arc::new(Environment::new(panel.clone())),
            None,
            Some(bright),
            true,
            ThermalConfig {
                case_first: true,
                s25_ultra: false,
                pressure_file: Some(pressure_file.clone()),
                guest_pressure_file: None,
                emit_als_wire: true,
                auto_brightness: false,
                cap_dwell_ms: 0,
                bg_backoff: false,
                control: None,
                kgsl: None,
            },
        );

        link.als_feed(350_000); // 350.0 lux
        assert_eq!(link.last_millilux(), 350_000);

        let mut got = [0u8; 40];
        server.read_exact(&mut got).unwrap();
        let (m0, n0) = wire::ClientMsg::decode(&got).unwrap().unwrap();
        assert_eq!(n0, 20);
        assert!(matches!(m0, wire::ClientMsg::Time(_)));
        let (m1, n1) = wire::ClientMsg::decode(&got[20..]).unwrap().unwrap();
        assert_eq!(n1, 20);
        let expected = color_transform::lux_kelvin_to_xyz(350.0, color_transform::DAYLIGHT_K);
        assert_eq!(m1, wire::ClientMsg::Sensor { sensor: SENSOR_ALS, xyz: expected });

        link.stop();
        panel.close();
        // Saved One UI backlight value (400) was restored on shutdown.
        assert_eq!(std::fs::read_to_string(bl_dir.join("brightness")).unwrap().trim(), "400");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn environmental_samples_received_before_connect_replay_with_latest_values() {
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let environment = Environment::new(panel.clone());
        environment.publish(EnvironmentalSample::Proximity { near: true, raw: 310 });
        environment.publish(EnvironmentalSample::Proximity { near: false, raw: 42 });
        environment.publish(EnvironmentalSample::Pressure(101_325));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        panel.connect(listener.local_addr().unwrap());
        let (mut server, _) = listener.accept().unwrap();
        server.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut opt_in = [0u8; 20];
        server.read_exact(&mut opt_in).unwrap();
        assert_eq!(wire::ClientMsg::decode(&opt_in), Ok(Some((wire::ClientMsg::ColorOptIn(true), 20))));
        environment.replay();

        for (sensor, xyz) in [(SENSOR_PROXIMITY, [0.0, 42.0, 0.0]), (SENSOR_PRESSURE, [101_325.0, 0.0, 0.0])] {
            let mut frame = [0; 40];
            server.read_exact(&mut frame).unwrap();
            assert!(matches!(wire::ClientMsg::decode(&frame).unwrap(), Some((wire::ClientMsg::Time(_), 20))));
            assert_eq!(
                wire::ClientMsg::decode(&frame[20..]).unwrap(),
                Some((wire::ClientMsg::Sensor { sensor, xyz }, 20))
            );
        }
        panel.close();
    }

    #[test]
    fn environment_als_rate_replays_cached_xyz_rate_limits_and_pauses_cleanly() {
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let environment = Environment::new(panel.clone());
        // Sample cached before panel connects.
        environment.publish_at(EnvironmentalSample::Light { millilux: 200_000, kelvin: 3000.0 }, 1_000_000_000);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        panel.connect(listener.local_addr().unwrap());
        let (mut server, _) = listener.accept().unwrap();
        server.set_read_timeout(Some(std::time::Duration::from_secs(3))).unwrap();
        let mut opt_in = [0u8; 20];
        server.read_exact(&mut opt_in).unwrap();
        assert_eq!(wire::ClientMsg::decode(&opt_in), Ok(Some((wire::ClientMsg::ColorOptIn(true), 20))));

        // Subscribing at 100 ms immediately replays the cached warm XYZ reading.
        environment.on_als_rate_at(100_000, 2_000_000_000);
        let mut frame = [0u8; 40];
        server.read_exact(&mut frame).unwrap();
        assert_eq!(
            wire::ClientMsg::decode(&frame[20..]).unwrap(),
            Some((
                wire::ClientMsg::Sensor { sensor: SENSOR_ALS, xyz: color_transform::lux_kelvin_to_xyz(200.0, 3000.0) },
                20
            ))
        );

        // 40 ms later (< 100 ms interval): dropped from wire, still updates cache.
        environment.publish_at(EnvironmentalSample::light_daylight(400_000), 2_040_000_000);
        // 110 ms after the previous send: delivered immediately.
        environment.publish_at(EnvironmentalSample::light_daylight(500_000), 2_110_000_000);
        server.read_exact(&mut frame).unwrap();
        assert_eq!(
            wire::ClientMsg::decode(&frame[20..]).unwrap(),
            Some((
                wire::ClientMsg::Sensor {
                    sensor: SENSOR_ALS,
                    xyz: color_transform::lux_kelvin_to_xyz(500.0, color_transform::DAYLIGHT_K),
                },
                20
            ))
        );

        // Pausing ALS (rate = 0) suppresses wire sends while still retaining latest value in cache.
        environment.on_als_rate_at(0, 2_200_000_000);
        environment.publish_at(EnvironmentalSample::light_daylight(750_000), 2_500_000_000);

        // Re-enabling replays the 750 lux reading cached while paused (interval < 50 ms clamped to 50 ms).
        environment.on_als_rate_at(1_000, 2_600_000_000);
        server.read_exact(&mut frame).unwrap();
        assert_eq!(
            wire::ClientMsg::decode(&frame[20..]).unwrap(),
            Some((
                wire::ClientMsg::Sensor {
                    sensor: SENSOR_ALS,
                    xyz: color_transform::lux_kelvin_to_xyz(750.0, color_transform::DAYLIGHT_K),
                },
                20
            ))
        );
        panel.close();
    }

    #[test]
    fn guest_pressure_mirror_writes_atomically_and_refuses_symlinks() {
        let dir = std::env::temp_dir().join(format!("oneios-ik-thermal-mirror-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run_dir = dir.join("private/var/oneios/run");
        std::fs::create_dir_all(&run_dir).unwrap();
        let mirror = run_dir.join("thermal.level");

        write_guest_pressure_file(mirror.to_str().unwrap(), 30);
        assert_eq!(std::fs::read_to_string(&mirror).unwrap(), "30\n");

        remove_non_symlink(mirror.to_str().unwrap());
        assert!(!mirror.exists());

        // A symlink target must never be overwritten or removed.
        let victim = dir.join("victim");
        std::fs::write(&victim, "keep\n").unwrap();
        std::os::unix::fs::symlink(&victim, &mirror).unwrap();
        write_guest_pressure_file(mirror.to_str().unwrap(), 40);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep\n");
        remove_non_symlink(mirror.to_str().unwrap());
        assert!(victim.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    struct FakeBgOps {
        threads: Mutex<Vec<BgThreadSched>>,
        set_calls: Mutex<Vec<(i32, u32)>>,
        fail_errno: Option<i32>,
    }

    impl FakeBgOps {
        fn new(threads: Vec<BgThreadSched>, fail_eperm: bool) -> Arc<Self> {
            Self::with_err(threads, fail_eperm.then_some(libc::EPERM))
        }

        fn with_err(threads: Vec<BgThreadSched>, fail_errno: Option<i32>) -> Arc<Self> {
            Arc::new(Self { threads: Mutex::new(threads), set_calls: Mutex::new(Vec::new()), fail_errno })
        }

        fn util_max_of(&self, tid: i32) -> u32 {
            self.threads.lock().unwrap().iter().find(|t| t.tid == tid).unwrap().util_max
        }
    }

    struct SharedBgOps(Arc<FakeBgOps>);

    impl BgSchedOps for SharedBgOps {
        fn threads(&self) -> Vec<BgThreadSched> {
            self.0.threads.lock().unwrap().clone()
        }

        fn read(&self, tid: i32) -> Option<BgThreadSched> {
            self.0.threads.lock().unwrap().iter().find(|t| t.tid == tid).cloned()
        }

        fn set_uclamp_max(&self, tid: i32, util_max: u32) -> Result<(), i32> {
            if let Some(err) = self.0.fail_errno {
                return Err(err);
            }
            self.0.set_calls.lock().unwrap().push((tid, util_max));
            let mut guard = self.0.threads.lock().unwrap();
            let t = guard.iter_mut().find(|t| t.tid == tid).ok_or(libc::ESRCH)?;
            t.util_max = util_max;
            Ok(())
        }
    }

    #[test]
    fn bg_thermal_backoff_caps_only_background_daemons_and_restores_cleanly() {
        let sched = |tid, policy, nice, util_min, proc_comm: &str| BgThreadSched {
            tid,
            policy,
            nice,
            util_min,
            util_max: 1024,
            proc_comm: proc_comm.into(),
            thread_comm: String::new(),
        };
        let ops = FakeBgOps::new(
            vec![
                sched(101, 0, -8, 768, "backboardd"),
                sched(102, 0, 0, 0, "SpringBoard"),
                sched(103, 0, 0, 0, "ikernel-gpuhost"),
                sched(104, 1, 0, 0, "searchd"),
                sched(105, 0, -4, 0, "MobileSafari"),
                sched(106, 0, 0, 512, "searchd"),
                sched(107, 0, 0, 0, "searchd"),
                sched(108, 0, 4, 0, "photoanalysisd"),
            ],
            false,
        );
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));

        // Nominal and light perform zero uclamp changes.
        backoff.update(0, 1_000_000_000);
        backoff.update(10, 2_000_000_000);
        assert!(ops.set_calls.lock().unwrap().is_empty());

        // A positive-nice helper in these processes can still be on the critical path.
        for (i, comm) in [
            "MediaRemoteUI",
            "mediaremoted",
            "chronod",
            "MobileSafari",
            "com.apple.WebKit.GPU",
            "cameracaptured",
            "Camera",
            "coreaudiod",
            "avconferenced",
        ]
        .iter()
        .enumerate()
        {
            ops.threads.lock().unwrap().push(BgThreadSched {
                tid: 109 + i as i32,
                policy: 0,
                nice: 4,
                util_min: 0,
                util_max: 1024,
                proc_comm: comm[..comm.len().min(15)].to_owned(),
                thread_comm: String::new(),
            });
        }

        // Moderate (20) caps ONLY tids 107 & 108 to 512.
        backoff.update(20, 3_000_000_000);
        for protected in [101, 102, 103, 104, 105, 106] {
            assert_eq!(ops.util_max_of(protected), 1024, "tid {protected} must stay uncapped");
        }
        assert_eq!(ops.util_max_of(107), 512);
        assert_eq!(ops.util_max_of(108), 512);

        // Heavy (30) tightens to 320, trapping (40) tightens to 192.
        backoff.update(30, 4_000_000_000);
        assert_eq!(ops.util_max_of(107), 320);
        assert_eq!(ops.util_max_of(108), 320);

        backoff.update(40, 5_000_000_000);
        assert_eq!(ops.util_max_of(107), 192);
        assert_eq!(ops.util_max_of(108), 192);
        for tid in 109..118 {
            assert_eq!(ops.util_max_of(tid), 1024);
        }

        // Cooldown back to light (10) restores both background threads to 1024.
        backoff.update(10, 6_000_000_000);
        assert_eq!(ops.util_max_of(107), 1024);
        assert_eq!(ops.util_max_of(108), 1024);

        // Re-cap at heavy and verify explicit stop restore() puts them back to 1024.
        backoff.update(30, 40_000_000_000);
        assert_eq!(ops.util_max_of(107), 320);
        assert_eq!(backoff.restore(), 2);
        assert_eq!(ops.util_max_of(107), 1024);
        assert_eq!(ops.util_max_of(108), 1024);
    }

    #[test]
    fn s25_filters_isolated_spikes_without_delaying_enclosure_or_trapping() {
        use onebridges::thermal::{decide, Limits};
        let mut policy = S25SocBackoff::default();
        let mut sample = |ms: u64, soc, skin, battery| {
            let state = decide(&Limits::default(), &Raw { soc, skin, battery, ..Raw::default() }, None);
            policy.update(&state, ms * 1_000_000u64)
        };
        // Report #60, 16923.370 through 16927.431.
        assert_eq!(sample(0, 989, 320, 250), 1024);
        assert_eq!(sample(1030, 629, 320, 250), 1024);
        assert_eq!(sample(3037, 985, 320, 250), 1024);
        assert_eq!(sample(4061, 668, 320, 250), 1024);
        assert_eq!(sample(5000, 950, 443, 250), 320);
        assert_eq!(sample(5001, 950, 320, 550), 192);
        assert_eq!(sample(5999, 950, 320, 250), 1024);
        assert_eq!(sample(6000, 950, 320, 250), 192);
        assert_eq!(sample(7000, 691, 320, 250), 192);
        assert_eq!(sample(10000, 996, 320, 250), 192);
        assert_eq!(sample(11000, 706, 320, 250), 192);
        assert_eq!(sample(15999, 706, 320, 250), 192);
        assert_eq!(sample(16000, 706, 320, 250), 1024);
        assert_eq!(sample(17000, 1054, 320, 250), 192);
    }

    #[test]
    fn bg_worker_coalesces_while_proc_is_blocked_and_restores_on_close() {
        use std::sync::mpsc;
        use std::time::Duration;
        struct BlockingOps {
            inner: SharedBgOps,
            started: mpsc::Sender<()>,
            resume: Mutex<mpsc::Receiver<()>>,
        }
        impl BgSchedOps for BlockingOps {
            fn threads(&self) -> Vec<BgThreadSched> {
                self.started.send(()).unwrap();
                self.resume.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
                self.inner.threads()
            }
            fn read(&self, tid: i32) -> Option<BgThreadSched> {
                self.inner.read(tid)
            }
            fn set_uclamp_max(&self, tid: i32, max: u32) -> Result<(), i32> {
                self.inner.set_uclamp_max(tid, max)
            }
        }
        let ops = FakeBgOps::new(
            vec![BgThreadSched {
                tid: 101,
                policy: 0,
                nice: 0,
                util_min: 0,
                util_max: 800,
                proc_comm: "lsd".into(),
                thread_comm: String::new(),
            }],
            false,
        );
        let (started, scan) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let bg = BgThermalBackoff::with_ops(Box::new(BlockingOps {
            inner: SharedBgOps(ops.clone()),
            started,
            resume: Mutex::new(wait),
        }));
        let (sample, BgTask::Worker(worker)) = bg_worker(bg, false, false) else { panic!("worker spawn failed") };
        let hot = ThermalState { level: HEAVY, ..Default::default() };
        sample(&hot);
        scan.recv_timeout(Duration::from_secs(5)).unwrap();
        sample(&ThermalState::default());
        sample(&hot);
        drop(sample);
        resume.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(*ops.set_calls.lock().unwrap(), [(101, 320), (101, 800)]);
    }

    #[test]
    fn bg_descendants_stay_in_the_guest_tree() {
        let children = HashMap::from([
            (1, vec![(2, "unrelated".into())]),
            (3, vec![(4, "launchd".into())]),
            (4, vec![(5, "child".into()), (3, "root".into())]),
        ]);
        assert_eq!(descendants(3, children), [(4, "launchd".into()), (5, "child".into())]);
    }

    #[test]
    fn s25_soc_burst_protects_new_background_threads_before_trapping_and_recovers() {
        use onebridges::thermal::{decide, Limits, TRAPPING};
        let daemon = |tid| BgThreadSched {
            tid,
            policy: 0,
            nice: 0,
            util_min: 0,
            util_max: 1024,
            proc_comm: "lsd".into(),
            thread_comm: String::new(),
        };
        let gpu = BgThreadSched { proc_comm: "ikernel-gpuhost".into(), ..daemon(102) };
        let ops = FakeBgOps::new(vec![daemon(101), gpu], false);
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
        let sample =
            |soc, prev| decide(&Limits::default(), &Raw { skin: 333, battery: 254, soc, ..Raw::default() }, prev);
        let cool = sample(602, None);
        let hot = sample(1038, Some(&cool));
        let peak = sample(1054, Some(&hot));
        let held = sample(1031, Some(&peak));
        let recovered = sample(892, Some(&held));
        assert_eq!((hot.level, peak.level, held.level, recovered.level), (HEAVY, TRAPPING, TRAPPING, NOMINAL));
        let mut pending = BgPending::default();
        let mut observe = |state: &ThermalState, now_ns| {
            pending.sample(state, true, now_ns);
            pending.request.take().unwrap().run(&backoff);
        };
        observe(&cool, 1);
        observe(&hot, 4_000_000_000);
        assert_eq!(ops.util_max_of(101), 1024);
        observe(&hot, 5_000_000_000);
        assert_eq!(ops.util_max_of(101), 192);
        assert_eq!(ops.util_max_of(102), 1024);
        ops.threads.lock().unwrap().push(daemon(103));
        observe(&hot, 9_000_000_000);
        assert_eq!(ops.util_max_of(103), 1024);
        observe(&peak, 10_000_000_000);
        assert_eq!(ops.util_max_of(103), 192);
        observe(&held, 15_000_000_000);
        assert_eq!(*ops.set_calls.lock().unwrap(), [(101, 192), (103, 192)]);
        observe(&recovered, 16_000_000_000);
        observe(&recovered, 20_000_000_000);
        assert_eq!(ops.util_max_of(101), 192);
        observe(&recovered, 21_000_000_000);
        assert_eq!(ops.util_max_of(101), 1024);
        assert_eq!(ops.util_max_of(103), 1024);

        // The same aggregate pressure from the case alone uses the usual ceiling.
        let case = decide(&Limits::default(), &Raw { skin: 443, soc: 600, ..Raw::default() }, None);
        observe(&case, 25_000_000_000);
        assert_eq!(ops.util_max_of(101), 320);
    }

    #[test]
    fn bg_refresh_matches_by_tid_across_reordering_and_respects_external_caps() {
        let ops = FakeBgOps::new(
            (100..104)
                .map(|tid| BgThreadSched {
                    tid,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "searchd".into(),
                    thread_comm: String::new(),
                })
                .collect(),
            false,
        );
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
        backoff.update(30, 1);
        {
            let mut tasks = ops.threads.lock().unwrap();
            tasks[0].nice = -8;
            tasks[1].util_max = 128;
            tasks.pop();
            tasks.reverse();
        }
        ops.set_calls.lock().unwrap().clear();
        backoff.update(30, 1 + BG_BACKOFF_REFRESH_NS);
        assert_eq!(*ops.set_calls.lock().unwrap(), [(100, 1024)]);
        assert_eq!(backoff.restore(), 1);
        assert_eq!(ops.util_max_of(101), 128);
        assert_eq!(ops.util_max_of(102), 1024);
    }

    #[test]
    fn bg_backoff_retains_external_ceilings_through_pressure_changes() {
        let ops = FakeBgOps::new(
            [256, 640, 1024, 384]
                .into_iter()
                .enumerate()
                .map(|(i, util_max)| BgThreadSched {
                    tid: 100 + i as i32,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max,
                    proc_comm: "lsd".into(),
                    thread_comm: String::new(),
                })
                .collect(),
            false,
        );
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
        let ceilings = || [100, 101, 102, 103].map(|tid| ops.util_max_of(tid));
        backoff.update(HEAVY, 1);
        assert_eq!(ceilings(), [256, 320, 320, 320]);
        {
            let mut threads = ops.threads.lock().unwrap();
            threads[2].util_max = 224;
            threads[3].nice = -4;
        }
        backoff.update(onebridges::thermal::TRAPPING, 2);
        assert_eq!(ceilings(), [192, 192, 192, 384]);
        backoff.update(onebridges::thermal::MODERATE, 3);
        assert_eq!(ceilings(), [256, 512, 224, 384]);
        backoff.update(NOMINAL, 4);
        assert_eq!(ceilings(), [256, 640, 224, 384]);
    }

    #[test]
    fn bg_thermal_backoff_disables_gracefully_on_eperm_and_unsupported_errnos() {
        for err in [libc::EPERM, libc::E2BIG, libc::EOPNOTSUPP, libc::EINVAL] {
            let ops = FakeBgOps::with_err(
                vec![BgThreadSched {
                    tid: 201,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "searchd".into(),
                    thread_comm: String::new(),
                }],
                Some(err),
            );
            let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
            backoff.update(30, 1_000_000_000);
            assert!(backoff.st.lock().unwrap().disabled, "must disable on errno {err}");
            assert_eq!(ops.util_max_of(201), 1024);
        }
    }

    #[test]
    fn proactive_boot_soc_backoff_paces_daemons_and_shader_compilers_while_protecting_ui_render() {
        use onebridges::thermal::{decide, Limits};
        let ops = FakeBgOps::new(
            vec![
                BgThreadSched {
                    tid: 301,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "cloudd".into(),
                    thread_comm: "cloudd".into(),
                },
                BgThreadSched {
                    tid: 302,
                    policy: 0,
                    nice: 4,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "ikernel-gpuhost".into(),
                    thread_comm: "rvg-compile-0".into(),
                },
                BgThreadSched {
                    tid: 303,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "ikernel-gpuhost".into(),
                    thread_comm: "m2v-submit-0".into(),
                },
                BgThreadSched {
                    tid: 304,
                    policy: 0,
                    nice: -8,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "SpringBoard".into(),
                    thread_comm: "SpringBoard".into(),
                },
            ],
            false,
        );
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
        let mut pending = BgPending::default();
        let mut observe = |soc: i32, sec: u64| {
            let state = decide(&Limits::default(), &Raw { skin: 280, battery: 240, soc, ..Raw::default() }, None);
            pending.sample_live(&state, false, true, sec * 1_000_000_000);
            pending.request.take().unwrap().run(&backoff);
        };

        // Cool start (35 C): everything uncapped.
        observe(350, 1);
        assert_eq!(ops.util_max_of(301), 1024);
        assert_eq!(ops.util_max_of(302), 1024);

        // Boot ramp hits 50 C at +4 s: background daemon + rvg-compile-0 paced to 384; m2v-submit + SpringBoard uncapped.
        observe(500, 4);
        assert_eq!(ops.util_max_of(301), 384);
        assert_eq!(ops.util_max_of(302), 384);
        assert_eq!(ops.util_max_of(303), 1024);
        assert_eq!(ops.util_max_of(304), 1024);

        // Boot ramp hits 60 C at +10 s -> 256; 70 C at +15 s -> 192.
        observe(600, 10);
        assert_eq!(ops.util_max_of(301), 256);
        assert_eq!(ops.util_max_of(302), 256);
        observe(700, 15);
        assert_eq!(ops.util_max_of(301), 192);
        assert_eq!(ops.util_max_of(302), 192);
        assert_eq!(ops.util_max_of(303), 1024);

        // Post-boot cool at +45 s (42 C): restores cleanly to 1024.
        observe(420, 45);
        assert_eq!(ops.util_max_of(301), 1024);
        assert_eq!(ops.util_max_of(302), 1024);
    }

    #[test]
    fn boot_inherited_uclamp_max_lifts_cleanly_to_1024_after_boot_window() {
        use onebridges::thermal::{decide, Limits};
        let ops = FakeBgOps::new(
            vec![
                BgThreadSched {
                    tid: 401,
                    policy: 0,
                    nice: -8,
                    util_min: 0,
                    util_max: 480,
                    proc_comm: "SpringBoard".into(),
                    thread_comm: "SpringBoard".into(),
                },
                BgThreadSched {
                    tid: 402,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 480,
                    proc_comm: "cloudd".into(),
                    thread_comm: "cloudd".into(),
                },
            ],
            false,
        );
        let backoff = BgThermalBackoff::with_ops_and_boot_cap(Box::new(SharedBgOps(ops.clone())), Some(480));
        let mut pending = BgPending::default();
        let mut observe = |soc: i32, sec: u64| {
            let state = decide(&Limits::default(), &Raw { skin: 290, battery: 250, soc, ..Raw::default() }, None);
            pending.sample_live(&state, false, true, sec * 1_000_000_000);
            pending.request.take().unwrap().run(&backoff);
        };

        // At +5 s (in boot, SoC 60 C): SpringBoard stays at inherited 480; cloudd tightens to 256.
        observe(400, 1);
        observe(600, 5);
        assert_eq!(ops.util_max_of(401), 480);
        assert_eq!(ops.util_max_of(402), 256);

        // At +30 s (boot window ended, SoC 45 C): BOTH lift cleanly to 1024!
        observe(450, 30);
        assert_eq!(ops.util_max_of(401), 1024);
        assert_eq!(ops.util_max_of(402), 1024);
    }

    #[test]
    fn post_boot_proactive_soc_backoff_never_starves_foreground_apps_or_shader_compiles() {
        use onebridges::thermal::{decide, Limits};
        let ops = FakeBgOps::new(
            vec![
                BgThreadSched {
                    tid: 501,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "Preferences".into(),
                    thread_comm: "Preferences".into(),
                },
                BgThreadSched {
                    tid: 502,
                    policy: 0,
                    nice: 4,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "MercuryPosterEx".into(),
                    thread_comm: "MercuryPosterEx".into(),
                },
                BgThreadSched {
                    tid: 503,
                    policy: 0,
                    nice: 4,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "ikernel-gpuhost".into(),
                    thread_comm: "rvg-compile-0".into(),
                },
                BgThreadSched {
                    tid: 504,
                    policy: 0,
                    nice: 10,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "photoanalysisd".into(),
                    thread_comm: "photoanalysisd".into(),
                },
                BgThreadSched {
                    tid: 505,
                    policy: 0,
                    nice: 0,
                    util_min: 0,
                    util_max: 1024,
                    proc_comm: "ikernel-gpuhost".into(),
                    thread_comm: "disk_cache:0".into(),
                },
            ],
            false,
        );
        let backoff = BgThermalBackoff::with_ops(Box::new(SharedBgOps(ops.clone())));
        let mut pending = BgPending::default();
        let mut observe = |soc: i32, sec: u64| {
            let state = decide(&Limits::default(), &Raw { skin: 360, battery: 300, soc, ..Raw::default() }, None);
            pending.sample_live(&state, false, true, sec * 1_000_000_000);
            pending.request.take().unwrap().run(&backoff);
        };

        // Start in boot (cool), then enter post-boot interactive use at +30 s.
        observe(400, 1);
        observe(450, 30);

        // Brief 2 s app-launch SoC spike (85 C at +32 s..+34 s, then cools at +35 s): ZERO clamping!
        observe(850, 32);
        observe(850, 34);
        assert_eq!(ops.util_max_of(504), 1024);
        assert_eq!(ops.util_max_of(501), 1024);
        observe(550, 35);

        // Sustained 85 C for 4 s (+40 s -> +44 s): clamps ONLY background daemon (nice 10) + disk_cache housekeeping!
        // Foreground app Preferences (nice 0), MercuryPosterEx (nice 4), and rvg-compile-0 stay 100% uncapped (1024).
        observe(850, 40);
        observe(850, 44);
        assert_eq!(ops.util_max_of(501), 1024, "foreground app nice 0 must stay uncapped");
        assert_eq!(ops.util_max_of(502), 1024, "MercuryPosterEx nice 4 must stay uncapped");
        assert_eq!(ops.util_max_of(503), 1024, "rvg-compile-0 must stay uncapped post-boot");
        assert_eq!(ops.util_max_of(504), 320, "background nice 10 daemon must be paced");
        assert_eq!(ops.util_max_of(505), 320, "gpuhost disk_cache housekeeping must be paced");

        // Sustained cool (< 69 C for 6 s): restores cleanly to 1024.
        observe(550, 46);
        observe(550, 52);
        assert_eq!(ops.util_max_of(504), 1024);
        assert_eq!(ops.util_max_of(505), 1024);
    }
}
