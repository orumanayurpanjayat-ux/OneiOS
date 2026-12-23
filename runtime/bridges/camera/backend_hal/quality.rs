// SPDX-License-Identifier: MIT
//! Camera3 post-processing for dedicated photos. This runs once per stream
//! configuration. Keep preview, manual sensor settings and vendor tags intact.
use super::{patch_camera_metadata, MetaOverride};
use crate::meta::{find, CameraModes, CAM_META_BYTE};

pub const ABERRATION: u32 = 0x0000_0003;
pub const EDGE: u32 = 0x0003_0000;
pub const HOT_PIXEL: u32 = 0x0006_0000;
pub const NOISE: u32 = 0x000a_0000;
pub const SHADING: u32 = 0x0010_0000;
pub const TONEMAP: u32 = 0x0013_0003;
pub const DISTORTION: u32 = 0x001b_0000;
pub const HIGH_QUALITY: u8 = 2;

/// Read the actual request or partial result, leaving omitted keys unknown.
pub fn reported(metadata: &[u8]) -> [Option<u8>; 7] {
    [ABERRATION, EDGE, HOT_PIXEL, NOISE, SHADING, TONEMAP, DISTORTION]
        .map(|key| find(metadata, key).ok().filter(|v| v.ty == CAM_META_BYTE && v.count == 1).map(|v| v.data[0]))
}

/// Camera3 accepts these controls only when both the key and mode are advertised.
pub fn supported(modes: &CameraModes) -> Vec<u32> {
    [
        (ABERRATION, &modes.aberration),
        (EDGE, &modes.edge),
        (HOT_PIXEL, &modes.hot_pixel),
        (NOISE, &modes.noise_reduction),
        (SHADING, &modes.shading),
        (TONEMAP, &modes.tonemap),
        (DISTORTION, &modes.distortion),
    ]
    .into_iter()
    .filter_map(|(key, values)| {
        (values.contains(&HIGH_QUALITY) && modes.request_keys.contains(&(key as i32))).then_some(key)
    })
    .collect()
}

/// Preserve a custom curve and the coordinate system of an uncorrected lens.
/// In particular, changing geometric distortion from OFF to ON on the shutter
/// alone would move the metering region relative to the viewfinder.
pub fn upgrade(template: &[u8], keys: &[u32]) -> Option<Vec<u8>> {
    let mut overrides = Vec::new();
    for &key in keys {
        let current = find(template, key).ok().filter(|v| v.ty == CAM_META_BYTE && v.count == 1).map(|v| v.data[0]);
        if current == Some(HIGH_QUALITY) || (matches!(key, TONEMAP | DISTORTION) && current != Some(1)) {
            continue;
        }
        overrides.push(MetaOverride::byte(key, HIGH_QUALITY));
    }
    if overrides.is_empty() {
        return None;
    }
    patch_camera_metadata(template, &overrides)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend_hal::{still_and_restore, ControlCaps, TAG_SENSOR_SENSITIVITY};
    use crate::meta::tests::Builder;

    #[test]
    fn only_upgrade_supported_still_keys_and_restore_preview() {
        let modes = CameraModes {
            request_keys: vec![EDGE as i32, NOISE as i32, SHADING as i32, TONEMAP as i32, DISTORTION as i32],
            edge: vec![0, 1, 2],
            noise_reduction: vec![1, 2, 4],
            hot_pixel: vec![2],
            shading: vec![1],
            tonemap: vec![0, 1, 2],
            distortion: vec![0, 1, 2],
            ..Default::default()
        };
        let keys = supported(&modes);
        assert_eq!(keys, [EDGE, NOISE, TONEMAP, DISTORTION]);
        let preview = Builder::new().bytes(EDGE, &[1]).bytes(NOISE, &[1]).finish();
        let still = Builder::new()
            .bytes(EDGE, &[1])
            .bytes(TONEMAP, &[0])
            .bytes(DISTORTION, &[0])
            .i32s(TAG_SENSOR_SENSITIVITY, &[400])
            .finish();
        let upgraded = upgrade(&still, &keys).unwrap();
        assert_eq!(reported(&upgraded), [None, Some(2), None, Some(2), None, Some(0), Some(0)]);
        assert!(upgrade(&upgraded, &keys).is_none());
        let (photo, restore) =
            still_and_restore(&preview, &upgraded, Default::default(), 0, &ControlCaps::default(), 0).unwrap();
        for key in [EDGE, NOISE] {
            assert_eq!(find(&photo, key).unwrap().data[0], HIGH_QUALITY);
            assert_eq!(find(&restore, key).unwrap().data[0], 1);
        }
        for key in [TONEMAP, DISTORTION] {
            assert_eq!(find(&photo, key).unwrap().data[0], 0);
        }
        assert_eq!(find(&photo, TAG_SENSOR_SENSITIVITY).unwrap().i32_at(0), 400);
        assert!(find(&photo, HOT_PIXEL).is_err());
        assert!(find(&photo, SHADING).is_err());
        assert!(upgrade(&still, &[]).is_none());
        assert!(upgrade(&[0; 8], &keys).is_none());
    }
}
