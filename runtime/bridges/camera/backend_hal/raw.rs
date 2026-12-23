// SPDX-License-Identifier: MIT
//! Camera3 RAW_SENSOR calibration for the guest's RAW1 Bayer processor.
//! Android NDK NdkCameraMetadataTags.h (SENSOR, SENSOR_INFO, COLOR_CORRECTION).
use super::{patch_camera_metadata, quality, MetaOverride};
use crate::meta::{find, CamInfo, Entry, CAM_META_BYTE, CAM_META_FLOAT, CAM_META_INT32, CAM_META_RATIONAL};
use crate::proto::OC_RAW_HEADER_BYTES;

pub(super) const RAW16: i32 = 0x20;
const CAPABILITY_RAW: u8 = 3;
const CFA: u32 = 0xf0002;
const WHITE: u32 = 0xf0007;
const BLACK: u32 = 0xe000c;
const FORWARD: u32 = 0xe0009;
const NEUTRAL: u32 = 0xe0012;
const DYNAMIC_BLACK: u32 = 0xe001c;
const DYNAMIC_WHITE: u32 = 0xe001d;
const GAINS: u32 = 2;
const TRANSFORM: u32 = 1;
const IDENTITY: [f32; 9] = [1., 0., 0., 0., 1., 0., 0., 0., 1.];

fn field(meta: &[u8], key: u32, ty: u8, count: u32) -> Option<Entry<'_>> {
    find(meta, key).ok().filter(|e| e.ty == ty && e.count == count)
}

fn rational<const N: usize>(meta: &[u8], key: u32) -> Option<[f32; N]> {
    let e = field(meta, key, CAM_META_RATIONAL, N as u32)?;
    let values = std::array::from_fn(|i| {
        let (n, d) = e.rational_at(i);
        n as f32 / d as f32
    });
    (values.iter().all(|v| v.abs() <= 32.) && values.iter().any(|&v| v != 0.)).then_some(values)
}

fn d65(forward: [f32; 9]) -> [f32; 9] {
    // Android forward matrices target D50 XYZ. Adapt to the guest's D65
    // white point using Bradford chromatic adaptation.
    let adapt = [0.9554734, -0.0230985, 0.0632593, -0.0283697, 1.0099955, 0.0210414, 0.0123140, -0.0205077, 1.3303659];
    std::array::from_fn(|i| (0..3).map(|k| adapt[i / 3 * 3 + k] * forward[3 * k + i % 3]).sum())
}

#[derive(Clone, Copy)]
pub(super) struct Calibration {
    cfa: u8,
    white: u32,
    black: [u32; 4],
    xyz: Option<[f32; 9]>,
}

impl Calibration {
    pub(super) fn parse(meta: &[u8]) -> Option<Self> {
        let cfa = field(meta, CFA, CAM_META_BYTE, 1)?.data[0];
        let white = field(meta, WHITE, CAM_META_INT32, 1)?.i32_at(0) as u32;
        let pattern = field(meta, BLACK, CAM_META_INT32, 4)?;
        let black = std::array::from_fn(|i| pattern.i32_at(i) as u32);
        if cfa > 3 || white > 65535 || black.iter().any(|&b| b >= white) {
            return None;
        }
        Some(Self { cfa, white, black, xyz: rational(meta, FORWARD).map(d65) })
    }
}

pub(super) fn eligible(camera: &CamInfo, size: (i32, i32)) -> bool {
    size == (camera.pixel_w, camera.pixel_h)
        && camera.modes.capabilities.contains(&CAPABILITY_RAW)
        && camera.modes.outputs.contains(&(RAW16, size.0, size.1))
}

/// RAW_SENSOR bypasses the processed-output pipeline. Disable optional ISP
/// passes only when the device advertises OFF. Tonemap mode zero is a custom
/// curve, not an OFF switch. Never replace the provider's 3A settings.
pub(super) fn unprocessed(base: &[u8], camera: &CamInfo, parent: Option<&CamInfo>) -> Option<Vec<u8>> {
    let allowed = |c: &CamInfo, key| {
        let m = &c.modes;
        let modes = match key {
            quality::ABERRATION => &m.aberration,
            quality::NOISE => &m.noise_reduction,
            quality::EDGE => &m.edge,
            quality::HOT_PIXEL => &m.hot_pixel,
            quality::SHADING => &m.shading,
            _ => return false,
        };
        modes.contains(&0) && m.has_request_key(key) == Some(true)
    };
    let changes: Vec<_> = [quality::ABERRATION, quality::NOISE, quality::EDGE, quality::HOT_PIXEL, quality::SHADING]
        .into_iter()
        .filter(|&key| allowed(camera, key) && parent.is_none_or(|p| allowed(p, key)))
        .map(|key| MetaOverride::byte(key, 0))
        .collect();
    patch_camera_metadata(base, &changes)
}

#[derive(Default, Clone, Copy)]
struct Reading {
    gains: Option<[f32; 4]>,
    transform: Option<[f32; 9]>,
    white: Option<u32>,
    black: Option<[u32; 4]>,
}

impl Reading {
    fn update(&mut self, meta: &[u8]) {
        let gains = field(meta, GAINS, CAM_META_FLOAT, 4).map(|e| std::array::from_fn(|i| e.f32_at(i))).or_else(|| {
            let [r, g, b] = rational(meta, NEUTRAL)?;
            Some([g / r, 1., 1., g / b])
        });
        if let Some(values) = gains.filter(|a| a.iter().all(|&v| v > 0. && v <= 32.)) {
            self.gains = Some(values);
        }
        if let Some(matrix) = rational(meta, TRANSFORM) {
            self.transform = Some(matrix);
        }
        if let Some(e) = field(meta, DYNAMIC_BLACK, CAM_META_FLOAT, 4) {
            let values: [f32; 4] = std::array::from_fn(|i| e.f32_at(i));
            if values.iter().all(|v| (0.0..65535.).contains(v)) {
                self.black = Some(values.map(|v| v.round() as u32));
            }
        }
        if let Some(e) = field(meta, DYNAMIC_WHITE, CAM_META_INT32, 1) {
            let white = e.i32_at(0);
            if (1..=65535).contains(&white) {
                self.white = Some(white as u32);
            }
        }
    }
}

pub(super) struct Sensor {
    calibration: Calibration,
    // Keep recent per-frame values for delayed buffers and partial results.
    readings: [Option<(u32, Reading)>; 32],
}

impl Sensor {
    pub(super) fn new(calibration: Calibration) -> Self {
        Self { calibration, readings: [None; 32] }
    }

    pub(super) fn update(&mut self, frame: u32, meta: &[u8]) {
        let index = frame as usize % self.readings.len();
        let entry = &mut self.readings[index];
        if entry.is_some_and(|(n, _)| n > frame) {
            return;
        }
        if entry.is_none_or(|(n, _)| n != frame) {
            *entry = Some((frame, Reading::default()));
        }
        if let Some((_, reading)) = entry {
            reading.update(meta);
        }
    }

    pub(super) fn header(&self, frame: u32, zoom: f32) -> [u8; OC_RAW_HEADER_BYTES] {
        let c = self.calibration;
        let mut r = Reading::default();
        for n in (frame.saturating_sub(self.readings.len() as u32 - 1)..=frame).rev() {
            if let Some((_, data)) = self.readings[n as usize % self.readings.len()].filter(|(f, _)| *f == n) {
                r.gains = r.gains.or(data.gains);
                r.transform = r.transform.or(data.transform);
                r.black = r.black.or(data.black);
                r.white = r.white.or(data.white);
            }
        }
        let mut white = r.white.unwrap_or(c.white);
        let mut black = r.black.unwrap_or(c.black);
        if black.iter().any(|&b| b >= white) {
            (white, black) = (c.white, c.black);
        }
        let flags =
            u32::from(r.transform.is_some()) | u32::from(c.xyz.is_some()) << 1 | u32::from(r.gains.is_some()) << 2;
        let mut out = [0; OC_RAW_HEADER_BYTES];
        out[..4].copy_from_slice(b"RAW1");
        out[4..8].copy_from_slice(&u32::from(c.cfa).to_le_bytes());
        out[8..12].copy_from_slice(&white.to_le_bytes());
        let vals = black
            .into_iter()
            .chain(r.gains.unwrap_or([1.; 4]).map(f32::to_bits))
            .chain(r.transform.unwrap_or(IDENTITY).map(f32::to_bits))
            .chain(c.xyz.unwrap_or([0.; 9]).map(f32::to_bits))
            .chain([flags, zoom.to_bits()]);
        for (dest, value) in out[12..124].as_chunks_mut::<4>().0.iter_mut().zip(vals) {
            dest.copy_from_slice(&value.to_le_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        get_begin, tests::Fake, write_configuration_with_still_format, Parcel, StreamConfigSpec, DATASPACE_JFIF,
        FORMAT_YCBCR_420_888,
    };
    use super::*;
    use crate::meta::tests::Builder;

    fn calibration(cfa: u8, white: i32) -> Vec<u8> {
        Builder::new()
            .bytes(CFA, &[cfa])
            .i32s(BLACK, &[63, 64, 65, 66])
            .i32s(WHITE, &[white])
            .rationals(FORWARD, &IDENTITY.map(|v| (v as i32, 1)))
            .finish()
    }

    fn word(header: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn raw_requires_full_sensor_output_and_valid_bayer_calibration() {
        let mut camera = CamInfo { pixel_w: 4080, pixel_h: 3060, ..Default::default() };
        camera.modes.outputs.push((RAW16, 4080, 3060));
        camera.modes.outputs.push((RAW16, 1920, 1080));
        assert!(!eligible(&camera, (4080, 3060)));
        camera.modes.capabilities.push(CAPABILITY_RAW);
        assert!(eligible(&camera, (4080, 3060)));
        assert!(!eligible(&camera, (1920, 1080)));
        assert!(Calibration::parse(&calibration(4, 1023)).is_none());
        assert!(Calibration::parse(&calibration(0, 66)).is_none());
        assert!(Calibration::parse(&[]).is_none());
        let mut sensor = Sensor::new(Calibration::parse(&calibration(3, 1023)).unwrap());
        let h = sensor.header(0, 1.);
        assert_eq!(&h[..4], b"RAW1");
        assert_eq!((word(&h, 4), word(&h, 8), word(&h, 12), word(&h, 24)), (3, 1023, 63, 66));
        assert_eq!(word(&h, 116), 2);
        sensor.update(20, &Builder::new().rationals(NEUTRAL, &[(1, 4), (1, 2), (1, 3)]).finish());
        sensor.update(21, &Builder::new().f32s(GAINS, &[1.8, 1., 1., 1.25]).finish());
        sensor.update(
            20,
            &Builder::new()
                .rationals(TRANSFORM, &IDENTITY.map(|v| (v as i32, 1)))
                .f32s(DYNAMIC_BLACK, &[31., 32., 33., 34.])
                .i32s(DYNAMIC_WHITE, &[4095])
                .finish(),
        );
        let h = sensor.header(20, 1.3);
        assert_eq!(word(&h, 116), 7);
        assert_eq!((word(&h, 8), word(&h, 12), word(&h, 24)), (4095, 31, 34));
        assert_eq!(f32::from_bits(word(&h, 28)), 2.);
        assert_eq!(f32::from_bits(word(&h, 40)), 1.5);
        assert_eq!(f32::from_bits(word(&h, 120)), 1.3);
        assert_eq!(f32::from_bits(word(&sensor.header(21, 1.), 28)), 1.8);
        assert_eq!(word(&sensor.header(54, 1.), 116), 2);
    }

    #[test]
    fn raw_stream_keeps_yuv_preview_and_selected_physical_lens() {
        let mut p = Fake::default();
        let spec = StreamConfigSpec {
            width: 1920,
            height: 1080,
            physical_camera_id: "7",
            dataspace: DATASPACE_JFIF,
            session_params: &[],
            stream_config_counter: 0,
            still: Some((4080, 3060)),
        };
        write_configuration_with_still_format(&mut p, &spec, RAW16);
        get_begin(p.rewind()).unwrap();
        assert_eq!(p.read_i32(), Some(2));
        for (id, w, h, format, ds) in [(0, 1920, 1080, FORMAT_YCBCR_420_888, DATASPACE_JFIF), (1, 4080, 3060, RAW16, 1)]
        {
            let end = get_begin(&mut p).unwrap();
            assert_eq!(
                (p.read_i32(), p.read_i32(), p.read_i32(), p.read_i32(), p.read_i32()),
                (Some(id), Some(0), Some(w), Some(h), Some(format))
            );
            p.read_i64().unwrap();
            assert_eq!(p.read_i32(), Some(ds));
            assert_eq!(p.read_i32(), Some(0));
            assert_eq!(p.read_string().as_deref(), Some("7"));
            assert!(p.set_position(end));
        }
    }

    #[test]
    fn raw_template_only_disables_modes_supported_by_both_lens_and_parent() {
        let mut c = CamInfo::default();
        c.modes.edge = vec![0, 1, 2];
        c.modes.noise_reduction = vec![0, 1, 2];
        c.modes.request_keys = vec![quality::EDGE as i32, quality::NOISE as i32];
        let mut parent = c.clone();
        parent.modes.noise_reduction = vec![1, 2];
        let template = Builder::new()
            .bytes(quality::EDGE, &[2])
            .bytes(quality::NOISE, &[2])
            .bytes(quality::TONEMAP, &[1])
            .finish();
        let patched = unprocessed(&template, &c, Some(&parent)).unwrap();
        assert_eq!(quality::reported(&patched), [None, Some(0), None, Some(2), None, Some(1), None]);
    }
}
