// SPDX-License-Identifier: MIT
//! The haptic router: iOS's haptic feel onto what the Android actuator can do (docs/hardware.md 5, "The haptic
//! router").
//!
//! iOS describes every haptic by two numbers, Core Haptics' intensity and sharpness (0..1); UIKit's feedback generators
//! (selection, impact light/medium/heavy/soft/rigid, notification success/warning/error) are fixed patterns of the same
//! events. A sharp event is short and high (a crisp tick), a soft one longer and lower (a dull thump). Before the
//! router every tap left as the same 18 ms sine at the LRA's guessed resonance and only its level changed, so a
//! selection tick, a keyboard click and a heavy impact felt alike, and a continuous pattern restarted its effect at
//! every intensity change. The router keeps both numbers:
//!
//! - a transient on a vibrator HAL defaults to the verified `on(ms) + setAmplitude()` path (shaped by sharpness and
//!   perceptual intensity, above the actuator floor); with explicit `ONEIOS_HAPTIC_COMPOSE=1` opt-in on a HAL that
//!   composes (`IVibrator CAP_COMPOSE_EFFECTS`), it plays the vendor's calibrated primitive (`LIGHT_TICK` / `CLICK`
//!   for sharp, `LOW_TICK` / `THUD` for soft);
//! - otherwise (the evdev sine of Samsung's sec_vibrator_inputff, a HAL without composition) a transient is a sine
//!   whose length and frequency come from the sharpness (9 ms at about 200 Hz up to 24 ms at 125 Hz) and whose level
//!   follows a perceptual curve (intensity^0.65 above the floor, so a light tap is felt and a heavy one stays apart);
//! - a continuous event starts once and is then only re-levelled (evdev FF_GAIN, HAL setAmplitude) without restarting
//!   the motor.
//!
//! `ONEIOS_HAPTIC_ROUTER=legacy` restores the earlier mapping (18 ms taps, 1.2 s sustains, a restart per change).

use super::haptic::{LEVEL_FLOOR, LEVEL_MAX, PERIOD_MAX_MS, PERIOD_MIN_MS};
use std::sync::atomic::{AtomicI8, Ordering};
use std::sync::OnceLock;

/// Minimum primitive scale when `ONEIOS_HAPTIC_COMPOSE=1` is opted in: keeps light iOS taps above an LRA's motion
/// threshold instead of sending sub-0.1 scales.
const PRIMITIVE_SCALE_FLOOR: f32 = 0.20;

// HAL composition primitives (docs/hardware.md 5): -1, ONEIOS_HAPTIC_COMPOSE decides (default off: on SM-S948B
// IVibrator v3 capabilities 0x3c, compose() returned Ok with 20 ms durations and no felt vibration while on()+
// setAmplitude() works); 0 or 1, set_compose override for tests/callers.
static COMPOSE_WANTED: AtomicI8 = AtomicI8::new(-1);

/// Whether a Treble vibrator HAL opened after this may use `IVibrator::compose()` for transients: Some(true/false),
/// or None (the default): `ONEIOS_HAPTIC_COMPOSE=1` opts in, otherwise off.
pub fn set_compose(on: Option<bool>) {
    COMPOSE_WANTED.store(on.map_or(-1, i8::from), Ordering::Release);
}

pub(crate) fn compose_wanted() -> bool {
    match COMPOSE_WANTED.load(Ordering::Acquire) {
        -1 => std::env::var("ONEIOS_HAPTIC_COMPOSE").is_ok_and(|v| v == "1"),
        set => set == 1,
    }
}

/// android.hardware.vibrator.CompositePrimitive values.
pub const PRIM_CLICK: i32 = 1;
pub const PRIM_THUD: i32 = 2;
pub const PRIM_LIGHT_TICK: i32 = 7;
pub const PRIM_LOW_TICK: i32 = 8;

/// The waveform pitch that reads as sharpness 0 and 1. The Taptic Engine's events span roughly this band; a
/// waveform's measured pitch outside it is clamped. [I]: no Apple figure, from the actuator waveforms' range.
pub const SOFT_HZ: f32 = 80.0;
pub const SHARP_HZ: f32 = 230.0;

/// Transient lengths: the sharpest and the softest, before the intensity's share.
const SHARP_MS: f32 = 9.0;
const SOFT_MS: f32 = 24.0;

/// What the sine path plays: a length (ms), a period (ms) and a level (0..255).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub length_ms: u32,
    pub period_ms: u32,
    pub magnitude: u32,
}

/// The router, or the earlier mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Router,
    Legacy,
}

pub(crate) fn parse_mode(value: Option<&str>) -> Mode {
    match value.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("legacy") || v == "0" => Mode::Legacy,
        _ => Mode::Router,
    }
}

/// ONEIOS_HAPTIC_ROUTER, read once: the router unless it says `legacy` (or 0).
pub fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let m = parse_mode(std::env::var("ONEIOS_HAPTIC_ROUTER").ok().as_deref());
        if m == Mode::Legacy {
            crate::br_info!("haptics: router off (ONEIOS_HAPTIC_ROUTER=legacy): 18 ms taps, 1.2 s sustains");
        }
        m
    })
}

fn unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// Sharpness (0..1) from a waveform's pitch: logarithmic between [`SOFT_HZ`] and [`SHARP_HZ`]. No pitch (0, not a
/// number): the middle.
pub fn sharpness_from_hz(hz: f32) -> f32 {
    if !(hz.is_finite() && hz > 0.0) {
        return 0.5;
    }
    unit((hz / SOFT_HZ).ln() / (SHARP_HZ / SOFT_HZ).ln())
}

/// The level (0..255) for an intensity (0..1): 0 stays 0; above it the floor up to full scale on intensity^0.65 (a
/// vibration's felt strength grows slower than its amplitude, so a linear map crowded light taps at the floor).
pub fn level(intensity: f32) -> u32 {
    let i = unit(intensity);
    if i <= 0.0 {
        return 0;
    }
    let span = (LEVEL_MAX - LEVEL_FLOOR) as f32;
    (LEVEL_FLOOR as f32 + span * i.powf(0.65)).round().min(LEVEL_MAX as f32) as u32
}

/// The sine's period (ms) for a sharpness: 8 ms (125 Hz) soft to 5 ms (200 Hz) sharp, within the chip's 4..10 ms.
pub fn period_ms(sharpness: f32) -> u32 {
    let s = unit(sharpness);
    ((8.4 - 3.8 * s).round() as u32).clamp(PERIOD_MIN_MS, PERIOD_MAX_MS)
}

/// A transient on the sine path: sharp is short, soft is long, and a stronger tap lasts a little longer (an LRA needs a
/// few cycles to reach a high level).
pub fn transient(intensity: f32, sharpness: f32) -> Shape {
    let (i, s) = (unit(intensity), unit(sharpness));
    let base = SOFT_MS + (SHARP_MS - SOFT_MS) * s;
    let length = (base * (0.8 + 0.4 * i)).round().clamp(6.0, 40.0) as u32;
    Shape { length_ms: length, period_ms: period_ms(s), magnitude: level(i) }
}

/// The composition primitive for a transient among those `mask` has (bit n: primitive n), and its scale. None: no
/// primitive fits (the sine path plays it).
pub fn primitive(intensity: f32, sharpness: f32, mask: u32) -> Option<(i32, f32)> {
    let (i, s) = (unit(intensity), unit(sharpness));
    if i <= 0.0 {
        return None;
    }
    let order: &[i32] = if s >= 0.65 {
        if i < 0.45 {
            &[PRIM_LIGHT_TICK, PRIM_CLICK]
        } else {
            &[PRIM_CLICK, PRIM_LIGHT_TICK]
        }
    } else if s >= 0.35 {
        if i < 0.35 {
            &[PRIM_LIGHT_TICK, PRIM_LOW_TICK, PRIM_CLICK]
        } else {
            &[PRIM_CLICK, PRIM_THUD, PRIM_LOW_TICK]
        }
    } else if i >= 0.55 {
        &[PRIM_THUD, PRIM_LOW_TICK, PRIM_CLICK]
    } else {
        &[PRIM_LOW_TICK, PRIM_LIGHT_TICK, PRIM_THUD, PRIM_CLICK]
    };
    let p = order.iter().copied().find(|&p| (0..32).contains(&p) && mask & (1 << p) != 0)?;
    Some((p, i.powf(0.8).clamp(PRIMITIVE_SCALE_FLOOR, 1.0)))
}

/// A primitive's name for the log.
pub fn primitive_name(p: i32) -> &'static str {
    match p {
        PRIM_CLICK => "CLICK",
        PRIM_THUD => "THUD",
        PRIM_LIGHT_TICK => "LIGHT_TICK",
        PRIM_LOW_TICK => "LOW_TICK",
        _ => "primitive",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharpness_follows_pitch() {
        assert_eq!(sharpness_from_hz(0.0), 0.5);
        assert_eq!(sharpness_from_hz(f32::NAN), 0.5);
        assert_eq!(sharpness_from_hz(60.0), 0.0);
        assert!((sharpness_from_hz(SOFT_HZ) - 0.0).abs() < 1e-6);
        assert!((sharpness_from_hz(SHARP_HZ) - 1.0).abs() < 1e-6);
        assert_eq!(sharpness_from_hz(400.0), 1.0);
        let mid = sharpness_from_hz(135.0);
        assert!(mid > 0.4 && mid < 0.6, "{mid}");
    }

    #[test]
    fn level_is_perceptual_and_keeps_light_taps_apart() {
        assert_eq!(level(0.0), 0);
        assert_eq!(level(-1.0), 0);
        assert_eq!(level(1.0), LEVEL_MAX);
        assert_eq!(level(f32::NAN), 0);
        let (l1, l2, l3) = (level(0.1), level(0.2), level(0.3));
        assert!(l1 > LEVEL_FLOOR && l2 > l1 + 15 && l3 > l2 + 10, "{l1} {l2} {l3}");
        // Monotonic over the whole range.
        let mut last = 0;
        for n in 1..=100 {
            let l = level(n as f32 / 100.0);
            assert!(l >= last);
            last = l;
        }
    }

    #[test]
    fn transients_vary_with_sharpness_and_intensity() {
        let crisp = transient(0.5, 1.0);
        let dull = transient(0.5, 0.0);
        assert!(crisp.length_ms < dull.length_ms, "{crisp:?} {dull:?}");
        assert!(crisp.period_ms < dull.period_ms);
        assert_eq!((crisp.period_ms, dull.period_ms), (5, 8));
        assert_eq!(crisp.magnitude, dull.magnitude);
        let light = transient(0.2, 0.5);
        let heavy = transient(1.0, 0.5);
        assert!(heavy.length_ms > light.length_ms && heavy.magnitude > light.magnitude);
        for i in 0..=10 {
            for s in 0..=10 {
                let t = transient(i as f32 / 10.0, s as f32 / 10.0);
                assert!((6..=40).contains(&t.length_ms) && (PERIOD_MIN_MS..=PERIOD_MAX_MS).contains(&t.period_ms));
            }
        }
    }

    #[test]
    fn primitives_by_feel_with_fallbacks() {
        let all = 1 << PRIM_CLICK | 1 << PRIM_THUD | 1 << PRIM_LIGHT_TICK | 1 << PRIM_LOW_TICK;
        assert_eq!(primitive(0.3, 0.9, all).map(|p| p.0), Some(PRIM_LIGHT_TICK)); // a selection tick
        assert_eq!(primitive(0.8, 0.9, all).map(|p| p.0), Some(PRIM_CLICK)); // a rigid impact
        assert_eq!(primitive(0.9, 0.1, all).map(|p| p.0), Some(PRIM_THUD)); // a heavy, soft impact
        assert_eq!(primitive(0.3, 0.1, all).map(|p| p.0), Some(PRIM_LOW_TICK));
        // A HAL with CLICK and LIGHT_TICK only (the fake HAL's set): a soft heavy impact falls back to CLICK.
        let few = 1 << PRIM_CLICK | 1 << PRIM_LIGHT_TICK;
        assert_eq!(primitive(0.9, 0.1, few).map(|p| p.0), Some(PRIM_CLICK));
        assert_eq!(primitive(0.3, 0.1, few).map(|p| p.0), Some(PRIM_LIGHT_TICK));
        assert_eq!(primitive(0.5, 0.5, 0), None);
        assert_eq!(primitive(0.0, 0.5, all), None);
        let (_, quiet) = primitive(0.01, 0.9, all).unwrap();
        let (_, loud) = primitive(1.0, 0.9, all).unwrap();
        assert!(quiet >= PRIMITIVE_SCALE_FLOOR && (loud - 1.0).abs() < 1e-6);
    }

    #[test]
    fn compose_is_opt_in_by_default() {
        let _env = crate::hw::testdir::env_lock();
        std::env::remove_var("ONEIOS_HAPTIC_COMPOSE");
        set_compose(None);
        assert!(!compose_wanted());
        std::env::set_var("ONEIOS_HAPTIC_COMPOSE", "1");
        assert!(compose_wanted());
        set_compose(Some(false));
        assert!(!compose_wanted());
        std::env::remove_var("ONEIOS_HAPTIC_COMPOSE");
        set_compose(Some(true));
        assert!(compose_wanted());
        set_compose(None);
        assert!(!compose_wanted());
    }

    #[test]
    fn mode_switch() {
        assert_eq!(parse_mode(None), Mode::Router);
        assert_eq!(parse_mode(Some("")), Mode::Router);
        assert_eq!(parse_mode(Some("router")), Mode::Router);
        assert_eq!(parse_mode(Some("legacy")), Mode::Legacy);
        assert_eq!(parse_mode(Some(" LEGACY\n")), Mode::Legacy);
        assert_eq!(parse_mode(Some("0")), Mode::Legacy);
    }
}
