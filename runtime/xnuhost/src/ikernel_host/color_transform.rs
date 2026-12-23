// SPDX-License-Identifier: MIT
//! Display colour-transform math and CIE XYZ ambient-light conversion for Night Shift and True Tone.
//!
//! CoreBrightness ramps Night Shift and True Tone as a 3x3 row-major matrix acting on linear RGB
//! (`IOMobileFramebufferSetMatrix`, forwarded over the panel link as `'IDCX'`). Ambient light samples
//! (`'IDSN'` sensor 6) carry CIE 1931 XYZ with `Y` in lux; without a calibrated front colour-temperature
//! sensor, the host reports standard D65 daylight ([`DAYLIGHT_K`] = 6504 K) so True Tone stays neutral
//! while still reacting to illuminance changes.

use std::sync::OnceLock;

/// Standard CIE D65 daylight correlated colour temperature (Kelvin).
pub const DAYLIGHT_K: f32 = 6504.0;

/// 3x3 row-major identity matrix.
pub const IDENTITY: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];

/// Per-element deviation threshold below which a matrix is treated as neutral identity.
/// iOS's built-in panel calibration sends ~0.998 on the diagonal when Night Shift and True Tone are off.
pub const NEUTRAL_EPS: f32 = 0.01;

/// Returns CIE 1931 `(x, y)` chromaticity for a correlated colour temperature in Kelvin.
///
/// Uses Kim et al.'s cubic fit to the Planckian locus below 4000 K and the CIE daylight locus
/// at or above 4000 K (clamped to `1667..=25000` K; non-finite input falls back to [`DAYLIGHT_K`]).
pub fn chromaticity(kelvin: f32) -> [f32; 2] {
    let k = if kelvin.is_finite() { kelvin } else { DAYLIGHT_K };
    let t = f64::from(k).clamp(1667.0, 25_000.0);
    let t2 = t * t;
    let t3 = t2 * t;
    let (x, y) = if t < 4000.0 {
        let x = -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910;
        let x2 = x * x;
        let x3 = x2 * x;
        let y = if t <= 2222.0 {
            -1.106_381_4 * x3 - 1.348_110_20 * x2 + 2.185_558_32 * x - 0.202_196_83
        } else {
            -0.954_947_6 * x3 - 1.374_185_93 * x2 + 2.091_370_15 * x - 0.167_488_67
        };
        (x, y)
    } else {
        let x = if t <= 7000.0 {
            -4.607_0e9 / t3 + 2.967_8e6 / t2 + 0.099_11e3 / t + 0.244_063
        } else {
            -2.006_4e9 / t3 + 1.901_8e6 / t2 + 0.247_48e3 / t + 0.237_040
        };
        let y = -3.000 * x * x + 2.870 * x - 0.275;
        (x, y)
    };
    [x as f32, y as f32]
}

/// Converts illuminance (`lux`, clamped to `>= 0`) and correlated colour temperature (`kelvin`)
/// to CIE 1931 `[X, Y, Z]` with `Y == lux`.
pub fn lux_kelvin_to_xyz(lux: f32, kelvin: f32) -> [f32; 3] {
    if !lux.is_finite() || lux <= 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let [cx, cy] = chromaticity(kelvin);
    if !cx.is_finite() || !cy.is_finite() || cy <= 0.0 {
        return [0.0, lux, 0.0];
    }
    [lux * (cx / cy), lux, lux * ((1.0 - cx - cy) / cy)]
}

/// True when `m` is close enough to [`IDENTITY`] (within [`NEUTRAL_EPS`] per entry) to skip pixel transforms,
/// or contains non-finite values.
pub fn is_neutral(m: &[f32; 9]) -> bool {
    if m.iter().any(|v| !v.is_finite()) {
        return true;
    }
    m.iter().zip(IDENTITY.iter()).all(|(a, b)| (a - b).abs() < NEUTRAL_EPS)
}

/// Returns `Some(*m)` when `m` is finite and non-neutral, or `None` when identity should be used.
pub fn sanitize_matrix(m: &[f32; 9]) -> Option<[f32; 9]> {
    (!is_neutral(m)).then_some(*m)
}

/// Precomputed IEC 61966-2-1 sRGB <-> linear-RGB lookup tables (5 KiB, L1-resident) used by
/// parallel strip pixel conversion so no per-pixel `powf` runs on the display hot path.
pub struct ColorLuts {
    srgb_to_lin: [f32; 256],
    lin_to_srgb: [u8; 4096],
}

impl ColorLuts {
    pub fn global() -> &'static Self {
        static LUTS: OnceLock<ColorLuts> = OnceLock::new();
        LUTS.get_or_init(|| {
            let mut srgb_to_lin = [0.0f32; 256];
            for (i, slot) in srgb_to_lin.iter_mut().enumerate() {
                let c = i as f64 / 255.0;
                *slot = (if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }) as f32;
            }
            let mut lin_to_srgb = [0u8; 4096];
            for (i, slot) in lin_to_srgb.iter_mut().enumerate() {
                let c = i as f64 / 4095.0;
                let s = if c <= 0.003_130_8 { 12.92 * c } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
                *slot = (s.clamp(0.0, 1.0) * 255.0).round() as u8;
            }
            ColorLuts { srgb_to_lin, lin_to_srgb }
        })
    }

    #[inline(always)]
    fn encode_linear(&self, v: f32) -> u8 {
        if v.is_nan() || v <= 0.0 {
            return 0;
        }
        let idx = ((v.min(1.0) * 4095.0) + 0.5) as usize;
        self.lin_to_srgb[idx.min(4095)]
    }
}

/// Applies row-major 3x3 linear-RGB matrix `m` to one RGBA8 pixel and outputs BGRX8 (`[B, G, R, 0xff]`).
#[inline(always)]
pub fn transform_rgba_to_bgrx(rgba: [u8; 4], m: &[f32; 9], luts: &ColorLuts) -> [u8; 4] {
    let r = luts.srgb_to_lin[rgba[0] as usize];
    let g = luts.srgb_to_lin[rgba[1] as usize];
    let b = luts.srgb_to_lin[rgba[2] as usize];
    let out_r = m[0] * r + m[1] * g + m[2] * b;
    let out_g = m[3] * r + m[4] * g + m[5] * b;
    let out_b = m[6] * r + m[7] * g + m[8] * b;
    [luts.encode_linear(out_b), luts.encode_linear(out_g), luts.encode_linear(out_r), 0xff]
}

/// Converts a row-major 3x3 linear-RGB matrix into Linux DRM `struct drm_color_ctm` S31.32
/// sign-magnitude representation (`bit 63 = sign`, `bits 0..63 = |v| * 2^32`).
///
/// Non-finite entries map to the corresponding [`IDENTITY`] coefficient so DRM never receives garbage.
pub fn to_drm_ctm(m: &[f32; 9]) -> [u64; 9] {
    const SIGN_BIT: u64 = 1u64 << 63;
    const SCALE: f64 = 4_294_967_296.0; // 2^32
    const MAX_MAG: f64 = (i32::MAX as f64) + 0.999_999_999;
    let mut out = [0u64; 9];
    for (i, (&coeff, &ident)) in m.iter().zip(IDENTITY.iter()).enumerate() {
        let v = if coeff.is_finite() { f64::from(coeff) } else { f64::from(ident) };
        let mag = (v.abs().min(MAX_MAG) * SCALE).round() as u64 & !SIGN_BIT;
        out[i] = if v < 0.0 && mag != 0 { mag | SIGN_BIT } else { mag };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chromaticity_matches_d65_warm_boundary_and_clamps() {
        let d65 = chromaticity(DAYLIGHT_K);
        assert!((d65[0] - 0.3127).abs() < 0.002, "D65 x={}", d65[0]);
        assert!((d65[1] - 0.3290).abs() < 0.002, "D65 y={}", d65[1]);

        // Warm incandescent (2700 K): high x (~0.46), y (~0.41).
        let warm = chromaticity(2700.0);
        assert!((warm[0] - 0.4599).abs() < 0.003, "2700 K x={}", warm[0]);
        assert!((warm[1] - 0.4106).abs() < 0.003, "2700 K y={}", warm[1]);

        // Very warm (< 2222 K branch) and cool (> 7000 K branch).
        let candle = chromaticity(1900.0);
        assert!(candle[0] > 0.50 && candle[1] > 0.40);
        let cool = chromaticity(10_000.0);
        assert!(cool[0] < 0.29 && cool[1] < 0.30);

        // Continuity across 4000 K transition (blackbody -> daylight locus) stays close.
        let below = chromaticity(3999.0);
        let above = chromaticity(4000.0);
        assert!((below[0] - above[0]).abs() < 0.01);
        assert!((below[1] - above[1]).abs() < 0.015);

        // Extreme clamping & NaN fallback.
        assert_eq!(chromaticity(100.0), chromaticity(1667.0));
        assert_eq!(chromaticity(99_000.0), chromaticity(25_000.0));
        assert_eq!(chromaticity(f32::NAN), chromaticity(DAYLIGHT_K));
    }

    #[test]
    fn lux_kelvin_to_xyz_preserves_illuminance_and_chromaticity() {
        let [x, y, z] = lux_kelvin_to_xyz(250.0, DAYLIGHT_K);
        assert_eq!(y, 250.0);
        let sum = x + y + z;
        let [cx, cy] = chromaticity(DAYLIGHT_K);
        assert!((x / sum - cx).abs() < 1e-5);
        assert!((y / sum - cy).abs() < 1e-5);

        // Warm 2700 K has far less Z (blue) relative to X (red) than 6504 K.
        let [wx, wy, wz] = lux_kelvin_to_xyz(250.0, 2700.0);
        assert_eq!(wy, 250.0);
        assert!(wz < z * 0.5 && wx > x);

        assert_eq!(lux_kelvin_to_xyz(0.0, DAYLIGHT_K), [0.0, 0.0, 0.0]);
        assert_eq!(lux_kelvin_to_xyz(-10.0, DAYLIGHT_K), [0.0, 0.0, 0.0]);
        assert_eq!(lux_kelvin_to_xyz(f32::NAN, DAYLIGHT_K), [0.0, 0.0, 0.0]);
    }

    #[test]
    fn neutrality_ignores_small_panel_calibration_and_nan() {
        assert!(is_neutral(&IDENTITY));
        assert!(sanitize_matrix(&IDENTITY).is_none());

        // Typical ~0.998 iOS display calibration when Night Shift is off.
        let cal = [0.998, 0.0, 0.0, 0.0, 0.999, 0.0, 0.0, 0.0, 0.997];
        assert!(is_neutral(&cal));
        assert!(sanitize_matrix(&cal).is_none());

        // Night Shift warm tint (blue attenuated to 0.65).
        let warm = [1.0, 0.0, 0.0, 0.0, 0.88, 0.0, 0.0, 0.0, 0.65];
        assert!(!is_neutral(&warm));
        assert_eq!(sanitize_matrix(&warm), Some(warm));

        // Corrupt NaN / Inf matrix degrades safely to neutral.
        let bad = [1.0, f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        assert!(is_neutral(&bad));
        assert!(sanitize_matrix(&bad).is_none());
    }

    #[test]
    fn linear_rgb_pixel_transform_round_trips_identity_and_applies_night_shift() {
        let luts = ColorLuts::global();
        // Exact round-trip on every 8-bit greyscale level under identity.
        for v in 0u8..=255 {
            let out = transform_rgba_to_bgrx([v, v, v, 0x77], &IDENTITY, luts);
            assert_eq!(out, [v, v, v, 0xff], "identity mismatch at {v}");
        }

        // Warm Night Shift matrix reduces green and blue in linear space, leaving pure red intact.
        let warm = [1.0, 0.0, 0.0, 0.0, 0.85, 0.0, 0.0, 0.0, 0.50];
        let white_warm = transform_rgba_to_bgrx([255, 255, 255, 255], &warm, luts);
        // Output is [B, G, R, 0xff]: R=255, G=sRGB(0.85)~237, B=sRGB(0.50)~188.
        assert_eq!(white_warm[2], 255);
        assert!((i32::from(white_warm[1]) - 237).abs() <= 1, "G={}", white_warm[1]);
        assert!((i32::from(white_warm[0]) - 188).abs() <= 1, "B={}", white_warm[0]);
        assert_eq!(white_warm[3], 0xff);

        // Channel swap matrix [0,0,1; 0,1,0; 1,0,0] swaps R and B cleanly.
        let swap = [0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0];
        let swapped = transform_rgba_to_bgrx([200, 100, 50, 255], &swap, luts);
        // out_r=50, out_g=100, out_b=200 -> BGRX = [200, 100, 50, 255].
        assert_eq!(swapped, [200, 100, 50, 0xff]);
    }

    #[test]
    fn drm_ctm_encodes_sign_magnitude_s31_32() {
        const ONE: u64 = 1u64 << 32;
        const SIGN: u64 = 1u64 << 63;
        assert_eq!(to_drm_ctm(&IDENTITY), [ONE, 0, 0, 0, ONE, 0, 0, 0, ONE]);

        let m = [1.0, -0.5, -0.0, 0.0, 0.75, 0.25, 0.0, 0.0, f32::NAN];
        let ctm = to_drm_ctm(&m);
        assert_eq!(ctm[0], ONE);
        assert_eq!(ctm[1], SIGN | (ONE / 2), "negative coefficient uses sign-magnitude bit 63");
        assert_eq!(ctm[2], 0, "-0.0 must not set sign bit");
        assert_eq!(ctm[4], (ONE * 3) / 4);
        assert_eq!(ctm[5], ONE / 4);
        assert_eq!(ctm[8], ONE, "NaN falls back to identity coefficient");
    }
}
