// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use plist::{Dictionary, Value as PlistValue};
use serde_json::Value as JsonValue;

use crate::plistx::{b, dict, int, marshal_binary, s, unmarshal};
use crate::registry::{
    camera_services, node_value, serialize_registry, v_str, Ids, Value as RegValue, REGISTRY_DIR, REGISTRY_FILE,
};
use crate::registry_migrate::{max_registry_id, read_registry};
use crate::util::{errorf, mkdir_all, quote, read_file, write_file_atomic, Result};

/// V54 has a single telephoto port. Keep the actual optical routes behind it.
#[derive(Clone, Debug, Default)]
pub enum TelephotoRoute {
    #[default]
    Standard,
    FiveOnly,
    Shared {
        five: Box<CameraLens>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoMode {
    pub width: i64,
    pub height: i64,
    pub min_frame_duration_ns: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FpsRange {
    pub min: u32,
    pub max: u32,
}

/// A successful, exact-output native camera probe. The measured rate is in
/// milli-fps; it supplements metadata that may understate real throughput.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeasuredVideoMode {
    pub width: i64,
    pub height: i64,
    pub fps: u32,
    pub frame_timestamps_ns: Vec<u64>,
    pub missed_frames: u32,
}

#[derive(Clone, Debug, Default)]
pub struct CameraLens {
    pub width: i64,
    pub height: i64,
    /// Native YUV video outputs and Camera2 minimum frame durations, when reported.
    pub video_modes: Vec<VideoMode>,
    /// Exact camera-level FPS ranges. Ranges are evidence, not a guarantee of every
    /// resolution's throughput; each selected rate is checked against the mode duration.
    pub fps_ranges: Vec<FpsRange>,
    /// Optional probe results tied to this inventory role by its producer. Unlike
    /// metadata, accepted probe entries establish only the exact measured output mode.
    pub measured_video_modes: Vec<MeasuredVideoMode>,
    /// Fig PixelSize in micrometres, as supplied by iDroid CameraLink.
    pub pixel_size: Option<f64>,
    /// Fig FocalLength in millimetres.
    pub focal_length: Option<f64>,
    /// EXIF FocalLengthIn35mmFilm, in whole millimetres, when the HAL reports it.
    pub equiv35_mm: Option<f64>,
    pub lens_f_number: Option<f64>,
    pub has_auto_focus: Option<bool>,
    pub minimum_focus_distance_mm: Option<i64>,
    pub telephoto: TelephotoRoute,
}

impl CameraLens {
    pub(crate) fn optics(&self) -> PlistValue {
        let mut props = Dictionary::new();
        for (key, value) in
            [("PixelSize", self.pixel_size), ("FocalLength", self.focal_length), ("LensFNumber", self.lens_f_number)]
        {
            if let Some(v) = value {
                props.insert(key.into(), PlistValue::Real(v));
            }
        }
        if let Some(v) = self.equiv35_mm {
            let mm = PlistValue::Integer((v.round() as i64).into());
            props.insert("FocalLengthIn35mmFilm".into(), mm.clone());
            props.insert("FocalLenIn35mmFilm".into(), mm);
        }
        PlistValue::Dictionary(props)
    }
}

const DEFAULT_CAMERA_PROFILE: &str = "System/Library/PrivateFrameworks/CMCapture.framework/D27/AVCaptureSession.plist";

const CMCAPTURE_REL: &str = "System/Library/PrivateFrameworks/CMCapture.framework";

/// ANE/Apple-ISP/Prewarm boolean capability flags disabled in both `AVCaptureDeviceCommonSettings` and per-device
/// entries (including nested sub-dictionaries) for 8-bit SDR NV12 passthrough. Some prewarming
/// still happens on 24B156 even with these flags cleared.
const DISABLED_BOOL_SETTINGS: &[&str] = &[
    "BackgroundBlurSupported",
    "BackgroundReplacementSupported",
    "ReactionEffectsSupported",
    "StudioLightingSupported",
    "smartCameraSupported",
    "softISPSupported",
    "SoftISPSupported",
    "SoftwareFlashRenderingSupported",
    "livePhotoVitalityScoringSupported",
    "objectDetectionSupported",
    "faceTrackingSupported",
    "visionDataDeliverySupported",
    "SmartStyleRenderingSupported",
    "SmartStyleReversibilitySupported",
    "SmartStyleLearningSupported",
    "StyleEngineSupported",
    "TextureStyleSupported",
    "PhotographicStylesSupported",
    "SemanticStylesSupported",
    "DeepFusionSupported",
    "DeepZoomSupported",
    "DemosaicSupported",
    "LearnedFusionSupported",
    "LearnedHRNRSupported",
    "NightModeSupported",
    "RawNightModeSupported",
    "DepthSupported",
    "DepthDataDeliverySupported",
    "DisparitySupported",
    "PortraitModeSupported",
    "PortraitLightingSupported",
    "SDOFSupported",
    "DigitalFlashSupported",
    "ResponsiveShutterSupported",
    "ZeroShutterLagSupported",
    "QuadraSupported",
    "QuadraHighResolutionStillImageCaptureEnabled",
    "ConstantColorSupported",
    "UltraHighResolutionZeroShutterLagSupported",
    "SpatialOverCaptureSupported",
    "StereoPhotoCaptureSupported",
    "StereoVideoCaptureSupported",
    "GeometricDistortionCorrectionSupported",
    "CinematicFramingSupported",
    "CinematicVideoSupported",
    "ActionModeSupported",
    "CenterStageSupported",
    "TimeOfFlightSupported",
    "LiDARSupported",
    "PortraitEffectsMatteDeliverySupported",
    "SemanticSegmentationMatteDeliverySupported",
    "DeferredProcessingSupported",
    "DeferredPhotoProcessingSupported",
    "AutoDeferredProcessingSupported",
    "BackgroundDeferredProcessingSupported",
    "PrewarmingSupported",
    "PrewarmingEnabled",
    "CameraLaunchPrewarmingSupported",
    "DeferredPhotoProcessorPrewarmingSupported",
    "ShaderPrewarmingEnabled",
    "ShaderPrecompilationEnabled",
    "ShaderPrecompilationSupported",
    "DemosaicSupported",
    "PrewarmShaders",
    "RAWCaptureSupported",
    "ProRAWSupported",
    "AppleProRAWSupported",
    "sensorRawStillImageOutputEnabled",
    "WideColorSupported",
    "HDR10BitVideoSupported",
    "AppleLogSupported",
    "DolbyVisionSupported",
];

/// ANE/Apple-ISP version integers zeroed when present in `AVCaptureDeviceCommonSettings` or per-device entries.
const ZEROED_VERSION_SETTINGS: &[&str] = &[
    "SemanticRenderingVersion",
    "SemanticDevelopmentVersion",
    "SmartStyleRenderingVersion",
    "TextureStyleRenderingVersion",
    "PhotographicStylesVersion",
    "DeepFusionVersion",
    "NRFVersion",
    "SoftISPVersion",
    "SoftwareFlashRenderingVersion",
    "DemosaicVersion",
    "PortraitRenderingVersion",
    "SDOFRenderingVersion",
    "DeferredProcessingVersion",
];

/// High-impact common settings explicitly written into `AVCaptureDeviceCommonSettings` even when absent from the
/// model's base plist (CMCapture defaults several of these to enabled when omitted).
const FORCED_COMMON_DISABLED_BOOLS: &[&str] = &[
    "SmartStyleRenderingSupported",
    "TextureStyleSupported",
    "PhotographicStylesSupported",
    "SoftISPSupported",
    "softISPSupported",
    "SoftwareFlashRenderingSupported",
    "DeepFusionSupported",
    "DeferredProcessingSupported",
    "DeferredPhotoProcessingSupported",
    "PrewarmingSupported",
    "CameraLaunchPrewarmingSupported",
    "DeferredPhotoProcessorPrewarmingSupported",
    "ShaderPrewarmingEnabled",
    "ShaderPrecompilationEnabled",
    "BackgroundBlurSupported",
    "BackgroundReplacementSupported",
    "StudioLightingSupported",
    "ReactionEffectsSupported",
    "HDR10BitVideoSupported",
    "DolbyVisionSupported",
    "AppleLogSupported",
    "CinematicVideoSupported",
    "ActionModeSupported",
    "SpatialOverCaptureSupported",
    "StereoVideoCaptureSupported",
    "CenterStageSupported",
    "CinematicFramingSupported",
    "SmartFramingSupported",
    "ProResSupported",
    "AppleLogSupportedForProRes",
    "AppleLog2SupportedForProRes",
    "DICOMCaptureSupported",
    "TeleAutoVideoFrameRateAllows24FPS",
];

const FORCED_COMMON_ZEROED_VERSIONS: &[&str] = &[
    "SemanticRenderingVersion",
    "SmartStyleRenderingVersion",
    "TextureStyleRenderingVersion",
    "DeepFusionVersion",
    "SoftISPVersion",
];

fn supported_lens_name(name: &str) -> bool {
    matches!(name, "Back Camera" | "Front Camera" | "Back Ultra Wide Camera" | "Back Telephoto Camera")
}
fn is_unsupported_s26_video_preset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("3840x2160")
        || lower.contains("2160")
        || lower.contains("4k")
        || lower.contains("uhd")
        || ["60", "120", "240"].iter().any(|rate| lower.contains(rate))
}
const VIDEO_TARGETS: &[(i64, i64)] = &[(1280, 720), (1920, 1080), (3840, 2160)];
const VIDEO_RATES: &[u32] = &[24, 30, 60];

impl MeasuredVideoMode {
    pub(crate) fn is_credible(&self) -> bool {
        if !VIDEO_TARGETS.contains(&(self.width, self.height))
            || !VIDEO_RATES.contains(&self.fps)
            || !(60..=120).contains(&self.frame_timestamps_ns.len())
            || self.missed_frames != 0
        {
            return false;
        }
        let mut previous = self.frame_timestamps_ns[0];
        let interval_limit = 1_000_000_000u64.div_ceil(u64::from(self.fps)) * 3 / 2;
        for &timestamp in &self.frame_timestamps_ns[1..] {
            let Some(interval) = timestamp.checked_sub(previous) else { return false };
            if interval == 0 || interval > interval_limit {
                return false;
            }
            previous = timestamp;
        }
        let elapsed = self.frame_timestamps_ns[self.frame_timestamps_ns.len() - 1] - self.frame_timestamps_ns[0];
        let intervals = (self.frame_timestamps_ns.len() - 1) as u64;
        elapsed > 0 && elapsed <= 5_000_000_000 && intervals * 1_000_000_000_000 >= elapsed * u64::from(self.fps) * 950
    }
}

type VideoConfiguration = (i64, i64, u32);

fn has_video_inventory(lens: &CameraLens) -> bool {
    !lens.video_modes.is_empty()
        || !lens.fps_ranges.is_empty()
        || lens.measured_video_modes.iter().any(MeasuredVideoMode::is_credible)
}

fn supported_video_rates(lens: &CameraLens, width: i64, height: i64) -> Vec<u32> {
    let Some(mode) = lens.video_modes.iter().find(|mode| mode.width == width && mode.height == height) else {
        return Vec::new();
    };
    VIDEO_RATES
        .iter()
        .copied()
        .filter(|&fps| {
            // A min frame duration bounds the maximum achievable rate. Round the
            // rational frame interval up to the next representable nanosecond.
            let divisor = u64::from(fps);
            let frame_duration = 1_000_000_000u64.div_ceil(divisor);
            mode.min_frame_duration_ns <= frame_duration
                && lens.fps_ranges.iter().any(|range| range.min == fps && range.max == fps)
        })
        .collect()
}

fn supported_video_modes(lens: &CameraLens) -> Vec<VideoConfiguration> {
    let mut modes: Vec<_> = VIDEO_TARGETS
        .iter()
        .flat_map(|&(width, height)| {
            supported_video_rates(lens, width, height).into_iter().map(move |fps| (width, height, fps))
        })
        .collect();
    modes.extend(
        lens.measured_video_modes
            .iter()
            .filter(|probe| probe.is_credible())
            .map(|probe| (probe.width, probe.height, probe.fps)),
    );
    modes.sort_unstable();
    modes.dedup();
    modes
}

fn intersect_video_modes(mode_sets: &[Vec<VideoConfiguration>]) -> Vec<VideoConfiguration> {
    let Some((first, rest)) = mode_sets.split_first() else {
        return Vec::new();
    };
    let mut common = first.to_vec();
    for modes in rest {
        common.retain(|mode| modes.contains(mode));
    }
    common
}

fn physical_camera_video_modes(name: &str, lens: &CameraLens) -> (bool, Vec<VideoConfiguration>) {
    if name == "Back Telephoto Camera" {
        if let TelephotoRoute::Shared { five } = &lens.telephoto {
            return (
                has_video_inventory(lens) || has_video_inventory(five),
                intersect_video_modes(&[supported_video_modes(lens), supported_video_modes(five)]),
            );
        }
    }
    (has_video_inventory(lens), supported_video_modes(lens))
}

fn virtual_camera_video_modes(
    required: &[&str],
    lenses: &HashMap<String, CameraLens>,
) -> (bool, Vec<VideoConfiguration>) {
    let mut observed = false;
    let mut mode_sets = Vec::with_capacity(required.len() + 1);
    for name in required {
        let lens = &lenses[*name];
        observed |= has_video_inventory(lens);
        mode_sets.push(supported_video_modes(lens));
        if let TelephotoRoute::Shared { five } = &lens.telephoto {
            observed |= has_video_inventory(five);
            mode_sets.push(supported_video_modes(five));
        }
    }
    (observed, intersect_video_modes(&mode_sets))
}

fn video_format_name(width: i64, height: i64, fps: u32) -> String {
    let resolution = match (width, height) {
        (1280, 720) => "720p",
        (1920, 1080) => "1080p",
        (3840, 2160) => "2160p",
        _ => return format!("{width}x{height}p{fps}"),
    };
    format!("{resolution}{fps}")
}

fn preset_format(preset: &str, available: &[(i64, i64, u32)]) -> Option<String> {
    let lower = preset.to_ascii_lowercase();
    let preferred: &[(i64, i64)] = if ["3840x2160", "2160", "4k", "uhd"].iter().any(|term| lower.contains(term)) {
        &[(3840, 2160)]
    } else if ["1920x1080", "1080"].iter().any(|term| lower.contains(term)) {
        &[(1920, 1080)]
    } else if ["1280x720", "720"].iter().any(|term| lower.contains(term)) {
        &[(1280, 720)]
    } else if ["medium", "low", "640", "352"].iter().any(|term| lower.contains(term)) {
        &[(1280, 720)]
    } else {
        &[(3840, 2160), (1920, 1080), (1280, 720)]
    };
    let exact_rate = VIDEO_RATES.iter().copied().find(|fps| lower.contains(&fps.to_string()));
    preferred.iter().copied().find_map(|(w, h)| {
        available
            .iter()
            .filter(|(width, height, fps)| {
                *width == w && *height == h && exact_rate.is_none_or(|wanted| *fps == wanted)
            })
            .max_by_key(|(_, _, fps)| fps)
            .map(|(width, height, fps)| video_format_name(*width, *height, *fps))
    })
}

/// Virtual multi-camera devices in Apple's `AVCaptureSession.plist` and the physical lenses required to enable each.
fn virtual_camera_requirements(name: &str) -> Option<&'static [&'static str]> {
    match name {
        "Back Dual Camera" => Some(&["Back Camera", "Back Telephoto Camera"]),
        "Back Dual Wide Camera" => Some(&["Back Camera", "Back Ultra Wide Camera"]),
        "Back Triple Camera" => Some(&["Back Camera", "Back Ultra Wide Camera", "Back Telephoto Camera"]),
        _ => None,
    }
}

fn lens_port_and_role(name: &str, five_only: bool) -> (&'static str, i64) {
    match name {
        "Front Camera" => ("PortTypeFront", 2),
        "Back Ultra Wide Camera" => ("PortTypeBackSuperWide", 3),
        "Back Telephoto Camera" => ("PortTypeBackTelephoto", if five_only { 5 } else { 4 }),
        _ => ("PortTypeBack", 1),
    }
}

/// SM-S928B oneios-camera-v1 inventory, 2026-12-16. V54 minimumFocusDistance is in
/// millimetres (1000 / min_fd). The 5x lens shares the telephoto port.
pub fn s24_ultra_default_lenses() -> HashMap<String, CameraLens> {
    let mut lenses = HashMap::with_capacity(4);
    lenses.insert(
        "Back Camera".to_string(),
        CameraLens {
            width: 4080,
            height: 3060,
            // About 9.8 mm across 4080 active columns in the binned wide mode.
            pixel_size: Some(2.4),
            focal_length: Some(6.3),
            lens_f_number: Some(1.7),
            has_auto_focus: Some(true),
            minimum_focus_distance_mm: Some(100),
            ..Default::default()
        },
    );
    lenses.insert(
        "Back Ultra Wide Camera".to_string(),
        CameraLens {
            width: 4000,
            height: 3000,
            pixel_size: Some(1.4),
            focal_length: Some(2.2),
            lens_f_number: Some(2.2),
            has_auto_focus: Some(true),
            minimum_focus_distance_mm: Some(50),
            ..Default::default()
        },
    );
    lenses.insert(
        "Back Telephoto Camera".to_string(),
        CameraLens {
            width: 4000,
            height: 3000,
            pixel_size: Some(1.12),
            focal_length: Some(7.9),
            lens_f_number: Some(2.4),
            has_auto_focus: Some(true),
            minimum_focus_distance_mm: Some(400),
            telephoto: TelephotoRoute::Shared {
                five: Box::new(CameraLens {
                    width: 4080,
                    height: 3060,
                    pixel_size: Some(1.4),
                    focal_length: Some(18.6),
                    lens_f_number: Some(3.4),
                    has_auto_focus: Some(true),
                    minimum_focus_distance_mm: Some(800),
                    ..Default::default()
                }),
            },
            ..Default::default()
        },
    );
    lenses.insert(
        "Front Camera".to_string(),
        CameraLens {
            width: 4000,
            height: 3000,
            pixel_size: Some(1.12),
            focal_length: Some(3.3),
            lens_f_number: Some(2.2),
            has_auto_focus: Some(true),
            minimum_focus_distance_mm: Some(200),
            ..Default::default()
        },
    );
    lenses
}

/// One UI's 12 MP stills on the SM-S948 (S26 Ultra) are 4000x3000 (3000x4000 in portrait) on every
/// lens. Align every V54 lens with that single 4:3 geometry instead of exposing the HAL's mixed
/// readout sizes (4000x3000 on wide, ultrawide and front, 4080x3060 on tele5, 3648x2736 on tele3).
/// The native camera link uniformly scales tele3 3648x2736 and tele5 4080x3060 to 4000x3000
/// without cropping them.
pub fn normalize_s26_ultra_stills(lenses: &mut HashMap<String, CameraLens>) {
    for (name, lens) in lenses.iter_mut() {
        lens.width = 4000;
        lens.height = 3000;
        if let TelephotoRoute::Shared { five } = &mut lens.telephoto {
            five.width = 4000;
            five.height = 3000;
        }
        // One UI S26 Ultra EXIF values, checked against four rear-lens captures on 2026-12-18.
        // The HAL's diagonal-only estimate gives 66/113 mm for the teles; One UI stores 69/115 mm.
        match name.as_str() {
            "Back Camera" => lens.equiv35_mm = Some(23.0),
            "Back Ultra Wide Camera" => lens.equiv35_mm = Some(13.0),
            "Back Telephoto Camera" => {
                lens.equiv35_mm = Some(69.0);
                if let TelephotoRoute::Shared { five } = &mut lens.telephoto {
                    five.equiv35_mm = Some(115.0);
                }
            }
            _ => {}
        }
    }
}

/// Fallback session preset names if an iOS 27 device plist delegates all presets to `deviceInfoBase`
/// and no sibling device carries presets.
const FALLBACK_SESSION_PRESETS: &[&str] = &[
    "Common",
    "AVCaptureSessionPresetPhoto",
    "AVCaptureSessionPresetHigh",
    "AVCaptureSessionPreset1920x1080",
    "AVCaptureSessionPresetMedium",
    "AVCaptureSessionPresetLow",
    "AVCaptureSessionPreset1280x720",
    "AVCaptureSessionPreset640x480",
    "AVCaptureSessionPreset352x288",
    "AVCaptureSessionPresetInputPriority",
];

fn strip_model_suffix(raw: &str) -> &str {
    raw.strip_suffix("AP").or_else(|| raw.strip_suffix("DEV")).unwrap_or(raw)
}

fn disable_device_framing_capabilities(d: &mut Dictionary) {
    for &k in &["CenterStageSupported", "CinematicFramingSupported", "SmartFramingSupported"] {
        d.insert(k.into(), b(false));
    }
}

fn disable_ane_isp_keys(d: &mut Dictionary) {
    for &k in DISABLED_BOOL_SETTINGS {
        if d.contains_key(k) {
            d.insert(k.into(), b(false));
        }
    }
    for &k in ZEROED_VERSION_SETTINGS {
        if d.contains_key(k) {
            d.insert(k.into(), int(0));
        }
    }
    for (k, v) in d.iter_mut() {
        if k == "iDroidLensProperties" || k == "iDroidTele5LensProperties" {
            continue;
        }
        if let Some(sub) = v.as_dictionary_mut() {
            disable_ane_isp_keys(sub);
        }
    }
}

/// Resolves `CMCapture.framework/<TARGET>/AVCaptureSession.plist` from `System/Library/Caches/idroid/identity`
/// (`target_type=V54` or `board=V54AP` on iPhone18,2 -> `V54/AVCaptureSession.plist`), falling back to `V54`, `V68`, `D27`,
/// or any `<dir>/AVCaptureSession.plist` present under `CMCapture.framework`.
pub fn camera_profile_path(root: &Path) -> PathBuf {
    let cm_root = root.join(CMCAPTURE_REL);
    let candidate_for = |target: &str| -> Option<PathBuf> {
        if target.is_empty() || !target.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        let cand = cm_root.join(target).join("AVCaptureSession.plist");
        cand.exists().then_some(cand)
    };

    let id_path = root.join(REGISTRY_DIR).join(crate::identity::IDENTITY_FILE);
    if let Ok(raw) = read_file(&id_path) {
        let text = String::from_utf8_lossy(&raw);
        let mut candidates = Vec::new();
        for prefix in ["target_type=", "board="] {
            for line in text.lines() {
                if let Some(val) = line.strip_prefix(prefix).map(str::trim) {
                    if !val.is_empty() {
                        let val = val.to_ascii_uppercase();
                        candidates.push(val.clone());
                        let stripped = strip_model_suffix(&val);
                        if stripped != val && !stripped.is_empty() {
                            candidates.push(stripped.to_string());
                        }
                    }
                }
            }
        }
        for target in candidates {
            if let Some(cand) = candidate_for(&target) {
                return cand;
            }
        }
    }

    // Keep this order aligned with oneios_load_camera_profile in the native guest provider.
    for fallback in ["V54", "V68", "D27"] {
        if let Some(cand) = candidate_for(fallback) {
            return cand;
        }
    }

    if let Ok(entries) = std::fs::read_dir(&cm_root) {
        let mut dirs: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        dirs.sort();
        for dir in dirs {
            let cand = dir.join("AVCaptureSession.plist");
            if cand.exists() {
                return cand;
            }
        }
    }

    root.join(DEFAULT_CAMERA_PROFILE)
}

fn parse_lenses(inventory: &[u8]) -> Result<HashMap<String, CameraLens>> {
    let val: JsonValue = serde_json::from_slice(inventory).map_err(|e| errorf!("{e}"))?;
    if val.is_null() {
        return Ok(HashMap::new());
    }
    let Some(map) = val.as_object() else {
        return Err(errorf!("json: cannot unmarshal into camera lens map"));
    };
    let mut lenses = HashMap::with_capacity(map.len());
    for (name, entry) in map {
        let Some(obj) = entry.as_object() else {
            return Err(errorf!("json: cannot unmarshal lens {name}"));
        };
        let mut lens = CameraLens::default();
        for (k, v) in obj {
            if v.is_null() {
                continue;
            }
            if k.eq_ignore_ascii_case("width") {
                lens.width = v.as_i64().ok_or_else(|| errorf!("json: invalid width for {name}"))?;
            } else if k.eq_ignore_ascii_case("height") {
                lens.height = v.as_i64().ok_or_else(|| errorf!("json: invalid height for {name}"))?;
            } else if k.eq_ignore_ascii_case("pixelsize") {
                lens.pixel_size = Some(v.as_f64().ok_or_else(|| errorf!("json: invalid pixelSize for {name}"))?);
            } else if k.eq_ignore_ascii_case("focallength") {
                lens.focal_length = Some(v.as_f64().ok_or_else(|| errorf!("json: invalid focalLength for {name}"))?);
            } else if k.eq_ignore_ascii_case("focallengthin35mmfilm") || k.eq_ignore_ascii_case("equiv35mm") {
                lens.equiv35_mm =
                    Some(v.as_f64().ok_or_else(|| errorf!("json: invalid focalLengthIn35mmFilm for {name}"))?);
            } else if k.eq_ignore_ascii_case("lensfnumber") {
                lens.lens_f_number = Some(v.as_f64().ok_or_else(|| errorf!("json: invalid lensFNumber for {name}"))?);
            } else if k.eq_ignore_ascii_case("hasautofocus") {
                lens.has_auto_focus =
                    Some(v.as_bool().ok_or_else(|| errorf!("json: invalid hasAutoFocus for {name}"))?);
            }
        }
        lenses.insert(name.clone(), lens);
    }
    Ok(lenses)
}

pub fn camera_cmd(args: &[String]) -> Result<()> {
    let microphone = args.len() == 4 && args[3] == "-microphone";
    if args.len() != 3 && !microphone {
        return Err(errorf!("camera needs ROOT PROVIDER CAPABILITIES.json [-microphone]"));
    }
    let inventory = read_file(&args[2])?;
    let lenses = parse_lenses(&inventory)?;
    for (name, lens) in &lenses {
        if !supported_lens_name(name)
            || lens.width <= 0
            || lens.height <= 0
            || lens.width > 4096
            || lens.height > 4096
            || lens.width * lens.height > 4096 * 3072
            || (lens.width | lens.height) & 1 != 0
        {
            return Err(errorf!("unsupported camera {} geometry {}x{}", quote(name), lens.width, lens.height));
        }
    }
    let root = Path::new(&args[0]);
    let path = camera_profile_path(root);
    let original = PathBuf::from(format!("{}.idroid-original", path.display()));
    let source = match read_file(&original) {
        Ok(raw) => raw,
        Err(err) if err.is_not_exist() => {
            let raw = read_file(&path)?;
            write_file_atomic(&original, &raw)?;
            raw
        }
        Err(err) => return Err(err),
    };
    let input = if microphone { CameraMicrophone::Firmware } else { CameraMicrophone::Disabled };
    let profile = configure_camera_profile_with_input(&source, &lenses, "unknown", input)?;
    let module = read_file(&args[1])?;
    if module.is_empty() {
        return Err(errorf!("empty camera provider"));
    }
    let target = root.join("System/Library/MediaCapture/ISP.mediacapture");
    mkdir_all(target.parent().unwrap_or(Path::new("")), 0o755)?;
    write_camera_file(&target, &module)?;
    write_camera_file(&path, &profile)?;
    default_camera_encoding(root)?;
    publish_camera_services(&root.join(REGISTRY_DIR).join(REGISTRY_FILE))
}

/// Configure a camera profile using the physical Android model observed by the caller.
pub fn configure_camera_profile(source: &[u8], lenses: &HashMap<String, CameraLens>, model: &str) -> Result<Vec<u8>> {
    configure_camera_profile_with_input(source, lenses, model, CameraMicrophone::Disabled)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CameraMicrophone {
    Disabled,
    Firmware,
    IDroidPcm,
}

impl CameraMicrophone {
    pub fn idroid_pcm(available: bool) -> Self {
        if available {
            Self::IDroidPcm
        } else {
            Self::Disabled
        }
    }
}

/// Keep the firmware audio presets only when the installed guest has microphone input.
pub fn configure_camera_profile_with_input(
    source: &[u8],
    lenses: &HashMap<String, CameraLens>,
    model: &str,
    input: CameraMicrophone,
) -> Result<Vec<u8>> {
    let s26_ultra = model.starts_with("SM-S948");
    let five_only =
        matches!(lenses.get("Back Telephoto Camera").map(|lens| &lens.telephoto), Some(TelephotoRoute::FiveOnly));
    let tele_zoom = if five_only { 5.0 } else { 3.0 };
    let mut profile =
        unmarshal(source)?.into_dictionary().ok_or_else(|| errorf!("camera profile is not a dictionary"))?;
    let devices = profile.get("AVCaptureDevices").and_then(PlistValue::as_array).cloned().unwrap_or_default();
    let has_explicit_front = devices.iter().any(|entry| {
        entry.as_dictionary().and_then(|d| d.get("uniqueName")).and_then(PlistValue::as_string) == Some("Front Camera")
    });
    let has_front_ultra_wide = devices.iter().any(|entry| {
        entry.as_dictionary().and_then(|d| d.get("uniqueName")).and_then(PlistValue::as_string)
            == Some("Front Ultra Wide Camera")
    });
    // V54 (iPhone18,2) delegates Front Ultra Wide Camera presets to a sidecar deviceInfoBase plist;
    // keep Back Camera's preset keys as fallback when normalizing it into "Front Camera".
    let fallback_presets = devices
        .iter()
        .filter_map(|entry| {
            let d = entry.as_dictionary()?;
            let presets = d.get("MultiStream")?.as_dictionary()?.get("AVCaptureSessionPresets")?.as_dictionary()?;
            if presets.is_empty() {
                None
            } else {
                Some(presets.clone())
            }
        })
        .next()
        .unwrap_or_default();

    let build_multistream = |wide: bool,
                             existing_presets: Option<&Dictionary>,
                             lens: &CameraLens,
                             sensor: &CameraLens,
                             max_zoom: f64,
                             auto_focus: bool,
                             has_video_inventory: bool,
                             available_video: Vec<VideoConfiguration>|
     -> PlistValue {
        let mut presets = existing_presets.cloned().unwrap_or_default();
        if presets.is_empty() {
            presets = fallback_presets.clone();
        }
        if presets.is_empty() {
            for &preset in FALLBACK_SESSION_PRESETS {
                presets.insert(preset.into(), dict([]));
            }
        }
        if s26_ultra && !has_video_inventory {
            // Old inventory has no video evidence; retain the established conservative profile.
            presets.retain(|name, _| !is_unsupported_s26_video_preset(name));
        }
        // A sidecar may leave only video presets on the physical device.
        if !presets.contains_key("AVCaptureSessionPresetPhoto") {
            presets.insert("AVCaptureSessionPresetPhoto".into(), dict([]));
        }
        if !has_video_inventory
            && lens.width >= 1920
            && lens.height >= 1080
            && !presets.contains_key("AVCaptureSessionPreset1920x1080")
        {
            presets.insert("AVCaptureSessionPreset1920x1080".into(), dict([]));
        }
        if has_video_inventory {
            presets.retain(|name, _| {
                name.contains("Photo") || name == "Common" || preset_format(name, &available_video).is_some()
            });
            for &(width, height) in VIDEO_TARGETS {
                let Some((_, _, fps)) = available_video
                    .iter()
                    .filter(|(w, h, _)| *w == width && *h == height)
                    .max_by_key(|(_, _, fps)| fps)
                else {
                    continue;
                };
                let key = format!("AVCaptureSessionPreset{width}x{height}");
                presets.insert(
                    key,
                    dict([
                        ("DeviceFormat", s(&video_format_name(width, height, *fps))),
                        ("MinFrameRate", int(*fps as i64)),
                        ("MaxFrameRate", int(*fps as i64)),
                    ]),
                );
            }
        }
        let format = format!("{}x{}", lens.width, lens.height);
        // CMCapture resolves the virtual device's Fig mode on every constituent port.
        // Keep native photo dimensions independent from the shared transport format.
        let photo_stream_name = format!("{}x{}", sensor.width, sensor.height);
        let has_1080p = if has_video_inventory {
            available_video.iter().any(|(w, h, _)| *w == 1920 && *h == 1080)
        } else {
            lens.width >= 1920 && lens.height >= 1080
        };
        let has_720p = if has_video_inventory {
            available_video.iter().any(|(w, h, _)| *w == 1280 && *h == 720)
        } else {
            lens.width >= 1280 && lens.height >= 720
        };
        let high_video = if has_1080p {
            "1080p30".to_string()
        } else if has_720p {
            "720p30".to_string()
        } else {
            format.clone()
        };
        let low_video = if has_720p { "720p30".to_string() } else { format.clone() };
        let af_system = if auto_focus { 2 } else { 0 };
        let make_format_dict = |w: i64, h: i64, stream_format: &str, fps: u32| -> PlistValue {
            let mut d = Dictionary::new();
            d.insert("Width".into(), int(w));
            d.insert("Height".into(), int(h));
            d.insert("CaptureStreamFormat".into(), s(stream_format));
            d.insert("MaxFrameRateOverride".into(), int(fps as i64));
            d.insert("AutoFocusSystem".into(), int(af_system));
            d.insert("VideoMaxZoomFactor".into(), PlistValue::Real(max_zoom));
            d.insert("HDR10BitVideoSupported".into(), b(false));
            d.insert("DolbyVisionSupported".into(), b(false));
            d.insert("AppleLogSupported".into(), b(false));
            d.insert("StereoVideoCaptureSupported".into(), b(false));
            d.insert("SpatialOverCaptureSupported".into(), b(false));
            d.insert("CinematicVideoSupported".into(), b(false));
            if lens.width >= 1920 && lens.height >= 1080 {
                d.insert(
                    "HighResStillImageDimensions".into(),
                    PlistValue::Array(vec![dict([("Width", int(lens.width)), ("Height", int(lens.height))])]),
                );
            }
            PlistValue::Dictionary(d)
        };
        let mut formats = Dictionary::new();
        formats.insert("Common".into(), dict([]));
        formats.insert(format.clone(), make_format_dict(lens.width, lens.height, &photo_stream_name, 30));
        if has_video_inventory {
            for &(width, height, fps) in &available_video {
                let name = video_format_name(width, height, fps);
                let mut format = make_format_dict(width, height, &name, fps).into_dictionary().unwrap();
                format.insert("MaxFrameRateOverride".into(), int(fps as i64));
                formats.insert(name, PlistValue::Dictionary(format));
            }
        } else {
            if has_1080p {
                formats.insert("1080p30".into(), make_format_dict(1920, 1080, &photo_stream_name, 30));
            }
            if has_720p {
                formats.insert("720p30".into(), make_format_dict(1280, 720, &photo_stream_name, 30));
            }
        }
        if wide {
            for (w, h) in [(1920, 1440), (1440, 1080)] {
                if lens.width < w
                    || lens.height < h
                    || (has_video_inventory && !supported_video_rates(lens, w, h).contains(&30))
                {
                    continue;
                }
                let key = format!("{w}x{h}");
                let mut device_format = formats
                    .remove(&key)
                    .unwrap_or_else(|| make_format_dict(w, h, &photo_stream_name, 30))
                    .into_dictionary()
                    .unwrap();
                device_format.insert("MultiCamSupported".into(), b(true));
                formats.insert(key, PlistValue::Dictionary(device_format));
            }
        }
        for (p, val) in presets.iter_mut() {
            if p == "Common" {
                continue;
            }
            if has_video_inventory {
                if p.contains("Photo") {
                    *val = dict([("DeviceFormat", s(&format))]);
                    continue;
                }
                if p.ends_with("640x480") && lens.width >= 640 && lens.height >= 480 {
                    // A VGA data output needs a 4:3 device format even when the
                    // same physical stream also supplies 720p/1080p video (iDroid #2658, #2842).
                    formats.insert("640x480".into(), make_format_dict(640, 480, &photo_stream_name, 30));
                    *val = dict([("DeviceFormat", s("640x480")), ("MinFrameRate", int(15)), ("MaxFrameRate", int(30))]);
                    continue;
                }
                if let Some(selected) = preset_format(p, &available_video) {
                    let fps = available_video
                        .iter()
                        .find(|(w, h, rate)| video_format_name(*w, *h, *rate) == selected)
                        .map(|(_, _, rate)| *rate)
                        .unwrap_or(0);
                    *val = dict([
                        ("DeviceFormat", s(&selected)),
                        ("MinFrameRate", int(fps as i64)),
                        ("MaxFrameRate", int(fps as i64)),
                    ]);
                }
                continue;
            }
            let f: String = if p.contains("Photo") {
                format.clone()
            } else if p.ends_with("640x480") && lens.width >= 640 && lens.height >= 480 {
                // Keep the physical stream across resolution changes, but give explicit
                // VGA / 1080p / 4K presets their own output geometry (iDroid #2842, #3462).
                formats.insert("640x480".into(), make_format_dict(640, 480, &photo_stream_name, 30));
                "640x480".to_string()
            } else if p.ends_with("3840x2160") && lens.width >= 3840 && lens.height >= 2160 {
                formats.insert("3840x2160".into(), make_format_dict(3840, 2160, &photo_stream_name, 30));
                "3840x2160".to_string()
            } else if p.contains("1280x720")
                || p.contains("720")
                || p.contains("Medium")
                || p.contains("Low")
                || p.contains("640")
                || p.contains("352")
            {
                low_video.clone()
            } else {
                high_video.clone()
            };
            *val = dict([("DeviceFormat", s(&f)), ("MinFrameRate", int(15)), ("MaxFrameRate", int(30))]);
        }
        let mut ms = Dictionary::new();
        ms.insert("AVCaptureSessionPresets".into(), PlistValue::Dictionary(presets));
        ms.insert("AVCaptureDeviceFormats".into(), PlistValue::Dictionary(formats));
        // Photo retains the shared sensor-mode name. Capability-driven video entries
        // use a common exact resolution/rate across every constituent route so zoom
        // switching stays supported; the runtime serializes capture to one route.
        let mut stream_formats = Dictionary::new();
        stream_formats.insert(
            photo_stream_name.clone(),
            dict([("SensorWidth", int(sensor.width)), ("SensorHeight", int(sensor.height)), ("MaxFrameRate", int(30))]),
        );
        for &(width, height, fps) in &available_video {
            let name = video_format_name(width, height, fps);
            stream_formats.insert(
                name,
                dict([("SensorWidth", int(width)), ("SensorHeight", int(height)), ("MaxFrameRate", int(fps as i64))]),
            );
        }
        ms.insert("FigCaptureStreamFormats".into(), PlistValue::Dictionary(stream_formats));
        PlistValue::Dictionary(ms)
    };

    let mut active = Vec::new();
    let mut matched = std::collections::HashSet::new();
    let mut matched_virtual = std::collections::HashSet::new();
    let mut mic = None;
    for entry in devices {
        let Some(mut device) = entry.into_dictionary() else {
            continue;
        };
        let raw_name = device.get("uniqueName").and_then(PlistValue::as_string).unwrap_or_default().to_string();
        if raw_name == "Microphone" {
            if input != CameraMicrophone::Disabled {
                // /dev/idroid-mic-pcm carries one 48 kHz input duplicated to stereo.
                // Advertising the iPhone microphone array also selects the cinematic
                // Audio Remix analysis graph, which crashes cameracaptured in BNNS.
                if input == CameraMicrophone::IDroidPcm && device.contains_key("cinematicAudioCaptureSupported") {
                    device.insert("cinematicAudioCaptureSupported".into(), b(false));
                }
                mic = Some(PlistValue::Dictionary(device));
            }
            continue;
        }
        if let Some(required) = virtual_camera_requirements(&raw_name) {
            if !required.iter().all(|req| lenses.contains_key(*req)) || !matched_virtual.insert(raw_name.clone()) {
                continue;
            }
            let Some(base_lens) = lenses.get("Back Camera") else {
                continue;
            };
            // Strip sidecar/depth/ANE keys on virtual multi-camera devices so Camera.app exposes the
            // 0.5x / 1x / 3x / 5x lens switcher cleanly without Depth/Portrait/SmartStyle/HDR10 failures.
            device.remove("deviceInfoBase");
            device.remove("stillImageDepthDataType");
            device.remove("PortraitEffectsMatteMainImageDownscalingFactor");
            device.remove("constituentPhotoCalibrationDataSupported");
            // V54 calibrates its 4032-pixel readout and GDC corrections against iPhone optics.
            // The passthrough uses explicit zoom factors and the Android camera's own correction.
            device.remove("synchronizedStreamsBaseZoomFactorCalibrations");
            device.insert("mediaType".into(), s("vide"));
            device.insert("baseCaptureDeviceUniqueName".into(), s("Back Camera"));
            device.insert("stillImageNoiseReductionAndFusionScheme".into(), int(0));
            let has_af = base_lens.has_auto_focus.unwrap_or(true);
            let (has_video_inventory, available_video) = virtual_camera_video_modes(required, lenses);
            if let Some(mm) = required.iter().filter_map(|name| lenses[*name].minimum_focus_distance_mm).min() {
                device.insert("minimumFocusDistance".into(), int(mm));
            } else {
                device.remove("minimumFocusDistance");
            }
            device.insert("hasAutoFocus".into(), b(has_af));
            device.insert("smoothAutoFocusSupported".into(), b(has_af));
            device.insert("manualFocusSupported".into(), b(has_af));
            device.insert("manualExposureSupported".into(), b(true));
            let (client_zooms, max_zoom) = match raw_name.as_str() {
                "Back Dual Wide Camera" => (
                    dict([("PortTypeBackSuperWide", PlistValue::Real(1.0)), ("PortTypeBack", PlistValue::Real(2.0))]),
                    10.0,
                ),
                "Back Dual Camera" => (
                    dict([
                        ("PortTypeBack", PlistValue::Real(1.0)),
                        ("PortTypeBackTelephoto", PlistValue::Real(tele_zoom)),
                    ]),
                    15.0,
                ),
                _ => (
                    // Triple-camera client zoom starts at the ultrawide. Wide is 2.0.
                    dict([
                        ("PortTypeBackSuperWide", PlistValue::Real(1.0)),
                        ("PortTypeBack", PlistValue::Real(2.0)),
                        ("PortTypeBackTelephoto", PlistValue::Real(2.0 * tele_zoom)),
                    ]),
                    20.0,
                ),
            };
            device.insert("synchronizedStreamsClientBaseZoomFactorsByPortType".into(), client_zooms.clone());
            device.insert("synchronizedStreamsBaseZoomFactorOverrides".into(), client_zooms);
            disable_ane_isp_keys(&mut device);
            disable_device_framing_capabilities(&mut device);
            let existing_presets = device
                .get("MultiStream")
                .and_then(PlistValue::as_dictionary)
                .and_then(|m| m.get("AVCaptureSessionPresets"))
                .and_then(PlistValue::as_dictionary)
                .cloned();
            device.insert(
                "MultiStream".into(),
                build_multistream(
                    false,
                    existing_presets.as_ref(),
                    base_lens,
                    base_lens,
                    max_zoom,
                    has_af,
                    has_video_inventory,
                    available_video,
                ),
            );
            active.push(PlistValue::Dictionary(device));
            continue;
        }
        let normalized_v54_front = !has_explicit_front
            && lenses.contains_key("Front Camera")
            && (raw_name == "Front Ultra Wide Camera" || (!has_front_ultra_wide && raw_name == "Front Virtual Camera"));
        let name = if normalized_v54_front { "Front Camera".to_string() } else { raw_name };
        let Some(lens) = lenses.get(&name) else {
            continue;
        };
        if !matched.insert(name.clone()) {
            continue;
        }
        // Strip sidecar deviceInfoBase on ALL kept lenses (both Back and Front): on V54 (iOS 27)
        // sidecar plists otherwise re-inject dozens of unconfigured stream formats, SensorRaw, and ANE features.
        device.remove("deviceInfoBase");
        if !device.contains_key("mediaType") {
            device.insert("mediaType".into(), s("vide"));
        }
        if normalized_v54_front {
            device.insert("uniqueName".into(), s("Front Camera"));
            for port_key in ["PortType", "portType"] {
                if device.get(port_key).and_then(PlistValue::as_string) == Some("PortTypeFrontSuperWide") {
                    device.insert(port_key.into(), s("PortTypeFront"));
                }
            }
            for type_key in ["deviceType", "DeviceType", "AVCaptureDeviceType", "captureDeviceType"] {
                if let Some(val) = device.get(type_key).and_then(PlistValue::as_string).map(str::to_owned) {
                    if val.contains("UltraWide") {
                        device.insert(type_key.into(), s(&val.replace("UltraWide", "WideAngle")));
                    }
                }
            }
        }
        let (port_type, role_id) = lens_port_and_role(&name, five_only);
        device.insert("iDroidPortType".into(), s(port_type));
        device.insert("iDroidCameraRole".into(), int(role_id));
        // On SM-S948, camera_preview_request uses a 4:3 HAL preview for Photo
        // and a native 16:9 mode for fixed-rate wide video, even at 30 fps.
        if s26_ultra && name == "Back Camera" {
            device.insert("iDroidSeparateVideoTransport".into(), b(true));
        } else {
            device.remove("iDroidSeparateVideoTransport");
        }
        let existing_presets = device
            .get("MultiStream")
            .and_then(PlistValue::as_dictionary)
            .and_then(|m| m.get("AVCaptureSessionPresets"))
            .and_then(PlistValue::as_dictionary)
            .cloned();
        device.insert("stillImageNoiseReductionAndFusionScheme".into(), int(0));
        disable_ane_isp_keys(&mut device);
        disable_device_framing_capabilities(&mut device);
        let has_af = lens.has_auto_focus.unwrap_or(true);
        let sensor = if name.starts_with("Back ") { lenses.get("Back Camera").unwrap_or(lens) } else { lens };
        let (has_video_inventory, available_video) = physical_camera_video_modes(&name, lens);
        device.insert(
            "MultiStream".into(),
            build_multistream(
                name == "Back Camera",
                existing_presets.as_ref(),
                lens,
                sensor,
                10.0,
                has_af,
                has_video_inventory,
                available_video,
            ),
        );
        if let Some(mm) = lens.minimum_focus_distance_mm {
            device.insert("minimumFocusDistance".into(), int(mm));
        } else {
            device.remove("minimumFocusDistance");
        }
        device.insert("hasAutoFocus".into(), b(has_af));
        device.insert("smoothAutoFocusSupported".into(), b(has_af));
        device.insert("manualFocusSupported".into(), b(has_af));
        device.insert("manualExposureSupported".into(), b(true));
        device.insert("iDroidLensProperties".into(), lens.optics());
        if let TelephotoRoute::Shared { five } = &lens.telephoto {
            device.insert("iDroidTele5LensProperties".into(), five.optics());
        } else {
            device.remove("iDroidTele5LensProperties");
        }
        active.push(PlistValue::Dictionary(device));
    }
    if active.is_empty() || matched.len() != lenses.len() {
        return Err(errorf!("no matching camera profile for the available lenses"));
    }
    active.extend(mic);
    profile.insert("AVCaptureDevices".into(), PlistValue::Array(active));
    // Trim the firmware's large initial camera memory pools and turn off Apple-ISP/Neural/Prewarm
    // effects (Portrait blur/lighting, SmartStyle/TextureStyle, SemanticRendering, SoftISP, DeepFusion,
    // Demosaic, DeferredProcessing, boot shader prewarming) so cameracaptured stays idle at boot and fits
    // under iOS's daemon jetsam ceiling on Android without ANE/shader failures.
    if !profile.contains_key("AVCaptureDeviceCommonSettings") {
        profile.insert("AVCaptureDeviceCommonSettings".into(), dict([]));
    }
    if let Some(common) = profile.get_mut("AVCaptureDeviceCommonSettings").and_then(PlistValue::as_dictionary_mut) {
        common.insert(
            "initialMemoryPoolSizeDistributionsMB".into(),
            dict([("Default", int(8)), ("RealTime", int(24)), ("WriteCombine", int(4))]),
        );
        disable_ane_isp_keys(common);
        for &k in FORCED_COMMON_DISABLED_BOOLS {
            common.insert(k.into(), b(false));
        }
        for &k in FORCED_COMMON_ZEROED_VERSIONS {
            common.insert(k.into(), int(0));
        }
    }
    marshal_binary(&PlistValue::Dictionary(profile))
}

fn write_camera_file(path: &Path, data: &[u8]) -> Result<()> {
    match read_file(path) {
        Ok(old) if old == data => Ok(()),
        Ok(_) => write_file_atomic(path, data),
        Err(err) if err.is_not_exist() => write_file_atomic(path, data),
        Err(err) => Err(err),
    }
}

// The software capture path can encode JPEG. Only seed the default when
// the guest user has not already selected a capture format.
pub fn default_camera_encoding(root: &Path) -> Result<()> {
    let path = root.join("private/var/mobile/Library/Preferences/com.apple.camera.plist");
    let mut prefs = match read_file(&path) {
        Ok(raw) => {
            unmarshal(&raw)?.into_dictionary().ok_or_else(|| errorf!("camera preferences are not a dictionary"))?
        }
        Err(err) if err.is_not_exist() => Dictionary::new(),
        Err(err) => return Err(err),
    };
    if prefs.contains_key("CAMUserPreferenceCaptureEncodingBehavior") {
        return Ok(());
    }
    prefs.insert("CAMUserPreferenceCaptureEncodingBehavior".into(), int(1));
    // CameraUI otherwise migrates Most Compatible back to High Efficiency
    // on first launch, requesting a file type the software encoder lacks.
    let migration = "CAMUserPreferenceDidPerformSpatialOverCaptureHighEfficiencyUpgrade";
    if !prefs.contains_key(migration) {
        prefs.insert(migration.into(), b(true));
    }
    let out = marshal_binary(&PlistValue::Dictionary(prefs))?;
    mkdir_all(path.parent().unwrap_or(Path::new("")), 0o755)?;
    write_file_atomic(&path, &out)
}

/// Disable unsupported framing controls without overriding CameraUI's selected video mode.
pub fn disable_s26_smart_framing(root: &Path) -> Result<()> {
    let path = root.join("private/var/mobile/Library/Preferences/com.apple.camera.plist");
    let mut prefs = match read_file(&path) {
        Ok(raw) => {
            unmarshal(&raw)?.into_dictionary().ok_or_else(|| errorf!("camera preferences are not a dictionary"))?
        }
        Err(err) if err.is_not_exist() => Dictionary::new(),
        Err(err) => return Err(err),
    };
    let bool_keys = [
        "CAMUserPreferencesWantsSmartFramingAutoZoomDefault",
        "CAMUserPreferencesWantsSmartFramingAutoRotationDefault",
        "CAMFeatureDevelopmentAllowSmartFraming",
        "CAMFeatureDevelopmentAllowAutoSmartFraming",
        "CAMFeatureDevelopmentAllowSmartFramingUsingDynamicAspectRatio",
        "CAMFeatureDevelopmentUserSelectableAspectRatio",
        "CAMFeatureDevelopmentAllowPortraitAspectRatio",
        "CAMFeatureDevelopmentAspectRatioCropThreeTwoSupported",
    ];
    let crop_key = "CAMUserPreferenceAspectRatioCrop";
    let video_control_key = "CAMUserPreferenceEnableVideoConfigurationControl";
    let video_configuration_key = "CAMUserPreferenceVideoConfiguration";
    let stale_forced_video_preferences = prefs.get(video_control_key).and_then(PlistValue::as_boolean) == Some(false)
        && prefs.get(video_configuration_key).and_then(PlistValue::as_signed_integer) == Some(13);
    let already_configured =
        bool_keys.iter().all(|key| prefs.get(*key).and_then(PlistValue::as_boolean) == Some(false))
            && prefs.get(crop_key).and_then(PlistValue::as_signed_integer) == Some(0)
            && !stale_forced_video_preferences;
    if already_configured {
        return Ok(());
    }
    for key in bool_keys {
        prefs.insert(key.into(), b(false));
    }
    prefs.insert(crop_key.into(), int(0));
    if stale_forced_video_preferences {
        prefs.remove(video_control_key);
        prefs.remove(video_configuration_key);
    }
    let out = marshal_binary(&PlistValue::Dictionary(prefs))?;
    mkdir_all(path.parent().unwrap_or(Path::new("")), 0o755)?;
    write_file_atomic(&path, &out)
}

/// Refresh only the camera services of an existing native registry.
pub fn publish_camera_services(path: &Path) -> Result<()> {
    let mut tree = read_registry(path)?;
    let next_id = max_registry_id(&tree) + 1;
    let RegValue::Dict(root_dict) = &mut tree else {
        return Err(errorf!("camera registry has no AppleARMPE"));
    };
    let Some(RegValue::Array(children)) = root_dict.get_mut("children") else {
        return Err(errorf!("camera registry has no AppleARMPE"));
    };
    for child in children.iter_mut() {
        let RegValue::Dict(platform) = child else {
            continue;
        };
        if platform.get("class") != Some(&v_str("AppleARMPE")) {
            continue;
        }
        let mut ids = Ids { next: next_id };
        let mut services = match platform.get("children") {
            Some(RegValue::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        for mut svc in camera_services(&mut ids) {
            let mut idx = None;
            for (i, entry) in services.iter().enumerate() {
                if let RegValue::Dict(node) = entry {
                    if node.get("class") == Some(&v_str(&svc.class)) {
                        match node.get("id") {
                            Some(RegValue::Num(v)) => {
                                svc.id = *v;
                                idx = Some(i);
                                break;
                            }
                            _ => return Err(errorf!("invalid {} service ID", svc.class)),
                        }
                    }
                }
            }
            let val = node_value(&svc);
            match idx {
                Some(i) => services[i] = val,
                None => services.push(val),
            }
        }
        platform.set("children", RegValue::Array(services));
        return write_camera_file(path, &serialize_registry(&tree));
    }
    Err(errorf!("camera registry has no AppleARMPE"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plistx::write_plist;
    use crate::registry::{install_registry, u32 as dt_u32, REGISTRY_TREE};
    use crate::util::testutil::TempDir;
    use std::fs;

    fn tiny_tree() -> Vec<u8> {
        let mut out = dt_u32(1);
        out.extend_from_slice(&dt_u32(0));
        let mut name = [0u8; 32];
        name[..4].copy_from_slice(b"name");
        out.extend_from_slice(&name);
        out.extend_from_slice(&dt_u32(12));
        out.extend_from_slice(b"device-tree\0");
        out
    }

    #[test]
    fn test_camera_install_and_upgrade() {
        let root_dir = TempDir::new();
        let root = root_dir.path();
        let profile_path = root.join(DEFAULT_CAMERA_PROFILE);
        fs::create_dir_all(profile_path.parent().unwrap()).unwrap();
        let devices: Vec<PlistValue> = ["Back Camera", "Front Camera"]
            .into_iter()
            .map(|name| {
                dict([
                    ("uniqueName", s(name)),
                    (
                        "MultiStream",
                        dict([(
                            "AVCaptureSessionPresets",
                            dict([("Common", dict([])), ("Photo", dict([])), ("Video", dict([]))]),
                        )]),
                    ),
                ])
            })
            .collect();
        write_plist(
            &profile_path,
            &dict([
                ("AVCaptureDevices", PlistValue::Array(devices)),
                (
                    "AVCaptureDeviceCommonSettings",
                    dict([
                        (
                            "initialMemoryPoolSizeDistributionsMB",
                            dict([("Default", int(100)), ("RealTime", int(200)), ("WriteCombine", int(50))]),
                        ),
                        ("BackgroundBlurSupported", b(true)),
                        ("SemanticRenderingVersion", int(3)),
                        ("softISPSupported", b(true)),
                    ]),
                ),
            ]),
        )
        .unwrap();

        let tree_dir = TempDir::new();
        let tree = tree_dir.join("DeviceTree");
        fs::write(&tree, tiny_tree()).unwrap();
        install_registry(root, &tree).unwrap();
        // Older local IPSW installs retain only the generated registry.
        fs::remove_file(root.join(REGISTRY_DIR).join(REGISTRY_TREE)).unwrap();

        let tmp = TempDir::new();
        let module = tmp.join("provider");
        let caps = tmp.join("caps.json");
        let run = |payload: &str, inventory: &str| {
            fs::write(&module, payload).unwrap();
            fs::write(&caps, inventory).unwrap();
            camera_cmd(&[
                root.to_string_lossy().into_owned(),
                module.to_string_lossy().into_owned(),
                caps.to_string_lossy().into_owned(),
            ])
            .unwrap();
        };

        let original = fs::read(&profile_path).unwrap();
        let rear = r#"{"Back Camera":{"width":4096,"height":3072}}"#;
        let both = r#"{"Back Camera":{"width":4096,"height":3072},"Front Camera":{"width":3264,"height":2448}}"#;
        run("first", rear);
        let registry = root.join(REGISTRY_DIR).join(REGISTRY_FILE);
        let first = fs::read(&registry).unwrap();
        run("first", rear);
        assert_eq!(first, fs::read(&registry).unwrap(), "second boot changed service IDs or duplicated services");

        let pref = root.join("private/var/mobile/Library/Preferences/com.apple.camera.plist");
        let defaults = unmarshal(&fs::read(&pref).unwrap()).unwrap();
        let defaults_dict = defaults.as_dictionary().unwrap();
        assert_eq!(
            defaults_dict.get("CAMUserPreferenceCaptureEncodingBehavior").and_then(PlistValue::as_signed_integer),
            Some(1)
        );
        assert_eq!(
            defaults_dict
                .get("CAMUserPreferenceDidPerformSpatialOverCaptureHighEfficiencyUpgrade")
                .and_then(PlistValue::as_boolean),
            Some(true)
        );

        write_plist(&pref, &dict([("CAMUserPreferenceCaptureEncodingBehavior", int(2)), ("other", b(true))])).unwrap();
        let chosen = fs::read(&pref).unwrap();
        run("updated", both);
        assert_eq!(chosen, fs::read(&pref).unwrap(), "upgrade replaced user preferences");
        assert_eq!(
            original,
            fs::read(format!("{}.idroid-original", profile_path.display())).unwrap(),
            "upgrade replaced source profile"
        );
        assert_eq!(fs::read(root.join("System/Library/MediaCapture/ISP.mediacapture")).unwrap(), b"updated");

        let got = unmarshal(&fs::read(&profile_path).unwrap()).unwrap();
        let got_dict = got.as_dictionary().unwrap();
        assert_eq!(got_dict.get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap().len(), 2);
        let common = got_dict.get("AVCaptureDeviceCommonSettings").and_then(PlistValue::as_dictionary).unwrap();
        let pools = common.get("initialMemoryPoolSizeDistributionsMB").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(pools.get("RealTime").and_then(PlistValue::as_unsigned_integer), Some(24));
        assert_eq!(common.get("BackgroundBlurSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("SemanticRenderingVersion").and_then(PlistValue::as_unsigned_integer), Some(0));

        for class in [b"AppleCamera".as_slice(), b"AppleM2ScalerCSCDriver".as_slice()] {
            assert!(
                first.windows(class.len()).any(|w| w == class),
                "missing registry class {}",
                String::from_utf8_lossy(class)
            );
        }
    }

    #[test]
    fn camera_encoding_seed_preserves_lens_and_migration_preferences_and_rejects_non_dicts() {
        let root = TempDir::new();
        let pref = root.join("private/var/mobile/Library/Preferences/com.apple.camera.plist");
        fs::create_dir_all(pref.parent().unwrap()).unwrap();
        let migration = "CAMUserPreferenceDidPerformSpatialOverCaptureHighEfficiencyUpgrade";
        let lens = "LastSelectedLens";
        write_plist(&pref, &dict([(lens, s("Front Camera")), (migration, b(false))])).unwrap();
        default_camera_encoding(root.path()).unwrap();
        let bytes = fs::read(&pref).unwrap();
        let saved = unmarshal(&bytes).unwrap();
        let prefs = saved.as_dictionary().unwrap();
        assert_eq!(prefs[lens], s("Front Camera"));
        assert_eq!(prefs[migration], b(false));
        assert_eq!(prefs["CAMUserPreferenceCaptureEncodingBehavior"], int(1));
        default_camera_encoding(root.path()).unwrap();
        assert_eq!(fs::read(&pref).unwrap(), bytes);
        write_plist(&pref, &PlistValue::Array(vec![])).unwrap();
        let malformed = fs::read(&pref).unwrap();
        assert!(default_camera_encoding(root.path()).is_err());
        assert_eq!(fs::read(&pref).unwrap(), malformed);
    }

    #[test]
    fn s26_still_geometry_normalizes_every_lens_and_shared_telephoto() {
        let mut lenses = s24_ultra_default_lenses();
        // Actual SM-S948 HAL readouts: tele3 is 3648x2736 and the other 4:3 stills are 4080x3060.
        let tele3 = lenses.get_mut("Back Telephoto Camera").unwrap();
        tele3.width = 3648;
        tele3.height = 2736;
        if let TelephotoRoute::Shared { five } = &mut tele3.telephoto {
            five.width = 4080;
            five.height = 3060;
        }
        lenses.get_mut("Back Camera").unwrap().width = 4080;
        lenses.get_mut("Back Camera").unwrap().height = 3060;
        lenses.get_mut("Back Ultra Wide Camera").unwrap().width = 4080;
        lenses.get_mut("Back Ultra Wide Camera").unwrap().height = 3060;
        normalize_s26_ultra_stills(&mut lenses);
        for lens in lenses.values() {
            assert_eq!((lens.width, lens.height), (4000, 3000));
        }
        let shared = lenses.values().find_map(|lens| match &lens.telephoto {
            TelephotoRoute::Shared { five } => Some(five),
            _ => None,
        });
        assert!(shared.is_some_and(|five| (five.width, five.height) == (4000, 3000)));

        let mk_dev = |name: &str| {
            dict([
                ("uniqueName", s(name)),
                (
                    "MultiStream",
                    dict([(
                        "AVCaptureSessionPresets",
                        dict([
                            ("AVCaptureSessionPresetPhoto", dict([])),
                            ("AVCaptureSessionPresetPhoto2592x1936", dict([])),
                            ("AVCaptureSessionPreset3840x2160", dict([])),
                            ("AVCaptureSessionPresetHigh120", dict([])),
                            ("AVCaptureSessionPresetHigh", dict([])),
                        ]),
                    )]),
                ),
            ])
        };
        let src = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![
                mk_dev("Back Camera"),
                mk_dev("Front Camera"),
                mk_dev("Back Ultra Wide Camera"),
                mk_dev("Back Telephoto Camera"),
            ]),
        )]))
        .unwrap();
        let parsed = unmarshal(&configure_camera_profile(&src, &lenses, "SM-S948B").unwrap()).unwrap();
        let other_model = unmarshal(&configure_camera_profile(&src, &lenses, "SM-S918").unwrap()).unwrap();
        let other_presets = other_model.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0]
            .as_dictionary()
            .unwrap()["MultiStream"]
            .as_dictionary()
            .unwrap()["AVCaptureSessionPresets"]
            .as_dictionary()
            .unwrap();
        assert!(other_presets.contains_key("AVCaptureSessionPreset3840x2160"));
        assert!(other_presets.contains_key("AVCaptureSessionPresetHigh120"));
        assert!(!other_model.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0]
            .as_dictionary()
            .unwrap()
            .contains_key("iDroidSeparateVideoTransport"));
        for device in parsed.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap() {
            let profile = device.as_dictionary().unwrap();
            assert_eq!(
                profile.get("iDroidSeparateVideoTransport").and_then(PlistValue::as_boolean),
                (profile["uniqueName"].as_string() == Some("Back Camera")).then_some(true)
            );
            let ms = device.as_dictionary().unwrap()["MultiStream"].as_dictionary().unwrap();
            let formats = ms["AVCaptureDeviceFormats"].as_dictionary().unwrap();
            let presets = ms["AVCaptureSessionPresets"].as_dictionary().unwrap();
            assert!(!presets.contains_key("AVCaptureSessionPreset3840x2160"));
            assert!(!presets.contains_key("AVCaptureSessionPresetHigh120"));
            assert!(presets.contains_key("AVCaptureSessionPresetPhoto"));
            assert!(presets.contains_key("AVCaptureSessionPresetPhoto2592x1936"));
            assert_eq!(
                presets["AVCaptureSessionPresetHigh"].as_dictionary().unwrap()["DeviceFormat"].as_string(),
                Some("1080p30")
            );
            let photo = formats["4000x3000"].as_dictionary().unwrap();
            assert_eq!(
                photo["HighResStillImageDimensions"],
                PlistValue::Array(vec![dict([("Width", int(4000)), ("Height", int(3000))])])
            );
            let fig = ms["FigCaptureStreamFormats"].as_dictionary().unwrap()["4000x3000"].as_dictionary().unwrap();
            assert_eq!(fig["SensorWidth"].as_signed_integer(), Some(4000));
            assert_eq!(fig["SensorHeight"].as_signed_integer(), Some(3000));
        }
    }

    #[test]
    fn s26_camera_preferences_disable_framing_without_overriding_video_mode() {
        let root = TempDir::new();
        let pref = root.join("private/var/mobile/Library/Preferences/com.apple.camera.plist");
        fs::create_dir_all(pref.parent().unwrap()).unwrap();
        let zoom = "CAMUserPreferencesWantsSmartFramingAutoZoomDefault";
        let rotation = "CAMUserPreferencesWantsSmartFramingAutoRotationDefault";
        write_plist(
            &pref,
            &dict([
                (zoom, b(true)),
                (rotation, b(true)),
                ("CAMFeatureDevelopmentAllowSmartFraming", b(true)),
                ("CAMFeatureDevelopmentUserSelectableAspectRatio", b(true)),
                ("CAMUserPreferenceEnableVideoConfigurationControl", b(true)),
                ("CAMUserPreferenceVideoConfiguration", int(7)),
                ("CAMUserPreferenceAspectRatioCrop", int(1)),
                ("LastSelectedLens", s("Front Camera")),
            ]),
        )
        .unwrap();

        disable_s26_smart_framing(root.path()).unwrap();
        let bytes = fs::read(&pref).unwrap();
        let saved = unmarshal(&bytes).unwrap();
        let prefs = saved.as_dictionary().unwrap();
        for key in [
            zoom,
            rotation,
            "CAMFeatureDevelopmentAllowSmartFraming",
            "CAMFeatureDevelopmentAllowAutoSmartFraming",
            "CAMFeatureDevelopmentAllowSmartFramingUsingDynamicAspectRatio",
            "CAMFeatureDevelopmentUserSelectableAspectRatio",
            "CAMFeatureDevelopmentAllowPortraitAspectRatio",
            "CAMFeatureDevelopmentAspectRatioCropThreeTwoSupported",
        ] {
            assert_eq!(prefs[key], b(false), "expected {key}=false");
        }
        assert_eq!(prefs["CAMUserPreferenceEnableVideoConfigurationControl"], b(true));
        assert_eq!(prefs["CAMUserPreferenceVideoConfiguration"], int(7));
        assert_eq!(prefs["CAMUserPreferenceAspectRatioCrop"], int(0));
        assert_eq!(prefs["LastSelectedLens"], s("Front Camera"));
        disable_s26_smart_framing(root.path()).unwrap();
        assert_eq!(fs::read(&pref).unwrap(), bytes);

        let stale_forced = dict([
            ("CAMUserPreferenceEnableVideoConfigurationControl", b(false)),
            ("CAMUserPreferenceVideoConfiguration", int(13)),
            ("LastSelectedLens", s("Front Camera")),
        ]);
        write_plist(&pref, &stale_forced).unwrap();
        disable_s26_smart_framing(root.path()).unwrap();
        let migrated = unmarshal(&fs::read(&pref).unwrap()).unwrap();
        let migrated = migrated.as_dictionary().unwrap();
        assert!(!migrated.contains_key("CAMUserPreferenceEnableVideoConfigurationControl"));
        assert!(!migrated.contains_key("CAMUserPreferenceVideoConfiguration"));
        assert_eq!(migrated["LastSelectedLens"], s("Front Camera"));
        let migrated_bytes = fs::read(&pref).unwrap();
        disable_s26_smart_framing(root.path()).unwrap();
        assert_eq!(fs::read(&pref).unwrap(), migrated_bytes);
        write_plist(&pref, &PlistValue::Array(vec![])).unwrap();
        let malformed = fs::read(&pref).unwrap();
        assert!(disable_s26_smart_framing(root.path()).is_err());
        assert_eq!(fs::read(&pref).unwrap(), malformed);
    }

    #[test]
    fn test_camera_profile_path_prefers_v68_for_iphone19_4() {
        let dir = TempDir::new();
        let root = dir.path();
        let id = root.join(REGISTRY_DIR);
        fs::create_dir_all(&id).unwrap();
        fs::write(id.join(crate::identity::IDENTITY_FILE), b"machine=iPhone19,4\ntarget_type=v68\n").unwrap();
        for target in ["D27", "V54", "V68"] {
            let path = root.join(CMCAPTURE_REL).join(target);
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("AVCaptureSession.plist"), b"test").unwrap();
        }
        assert_eq!(camera_profile_path(root), root.join(CMCAPTURE_REL).join("V68/AVCaptureSession.plist"));
        fs::write(id.join(crate::identity::IDENTITY_FILE), b"board=v68ap\n").unwrap();
        assert_eq!(camera_profile_path(root), root.join(CMCAPTURE_REL).join("V68/AVCaptureSession.plist"));
        fs::remove_file(id.join(crate::identity::IDENTITY_FILE)).unwrap();
        assert_eq!(camera_profile_path(root), root.join(CMCAPTURE_REL).join("V54/AVCaptureSession.plist"));
    }

    #[test]
    fn test_camera_profile_path_prefers_v54_for_iphone18_2() {
        let root_dir = TempDir::new();
        let root = root_dir.path();
        let id_dir = root.join(REGISTRY_DIR);
        let v54_plist = root.join("System/Library/PrivateFrameworks/CMCapture.framework/V54/AVCaptureSession.plist");
        fs::create_dir_all(&id_dir).unwrap();
        fs::create_dir_all(v54_plist.parent().unwrap()).unwrap();
        fs::write(id_dir.join(crate::identity::IDENTITY_FILE), b"machine=iPhone18,2\ntarget_type=V54\n").unwrap();
        fs::write(&v54_plist, b"v54").unwrap();
        assert_eq!(camera_profile_path(root), v54_plist);
    }

    #[test]
    fn test_configure_camera_profile_supports_v54_front_ultra_wide() {
        let v54 = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![
                dict([
                    ("uniqueName", s("Back Camera")),
                    (
                        "MultiStream",
                        dict([(
                            "AVCaptureSessionPresets",
                            dict([("AVCaptureSessionPresetPhoto", dict([])), ("AVCaptureSessionPresetHigh", dict([]))]),
                        )]),
                    ),
                ]),
                dict([
                    ("uniqueName", s("Front Ultra Wide Camera")),
                    ("deviceInfoBase", s("Charleston-v1-Camera.plist")),
                    ("minimumFocusDistance", int(250)),
                    (
                        "MultiStream",
                        dict([("AVCaptureSessionPresets", dict([("AVCaptureSessionPresetHigh", dict([]))]))]),
                    ),
                ]),
            ]),
        )]))
        .unwrap();

        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".into(), CameraLens { width: 1280, height: 720, ..Default::default() });
        lenses.insert(
            "Front Camera".into(),
            CameraLens { width: 1280, height: 720, has_auto_focus: Some(false), ..Default::default() },
        );

        let out = configure_camera_profile(&v54, &lenses, "unknown").unwrap();
        let parsed = unmarshal(&out).unwrap();
        let devices = parsed.as_dictionary().unwrap().get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap();
        assert_eq!(devices.len(), 2);
        let front = devices[1].as_dictionary().unwrap();
        assert_eq!(front.get("uniqueName").and_then(PlistValue::as_string), Some("Front Camera"));
        assert!(!front.contains_key("deviceInfoBase"));
        assert!(!front.contains_key("minimumFocusDistance"));
        assert_eq!(front["manualFocusSupported"], b(false));
        assert_eq!(front.get("mediaType").and_then(PlistValue::as_string), Some("vide"));
        let presets = front
            .get("MultiStream")
            .and_then(PlistValue::as_dictionary)
            .and_then(|m| m.get("AVCaptureSessionPresets"))
            .and_then(PlistValue::as_dictionary)
            .unwrap();
        assert!(presets.contains_key("AVCaptureSessionPresetPhoto"));
        assert!(presets.contains_key("AVCaptureSessionPresetHigh"));
    }

    #[test]
    fn test_camera_profile_path_strips_ap_and_scans_fallback() {
        let root_dir = TempDir::new();
        let root = root_dir.path();
        let id_dir = root.join(REGISTRY_DIR);
        let v54_plist = root.join("System/Library/PrivateFrameworks/CMCapture.framework/V54/AVCaptureSession.plist");
        fs::create_dir_all(&id_dir).unwrap();
        fs::create_dir_all(v54_plist.parent().unwrap()).unwrap();
        fs::write(&v54_plist, b"v54").unwrap();

        // board=V54AP without target_type still strips AP -> V54.
        fs::write(id_dir.join(crate::identity::IDENTITY_FILE), b"machine=iPhone18,2\nboard=V54AP\n").unwrap();
        assert_eq!(camera_profile_path(root), v54_plist);

        // target_type=V54AP strips AP -> V54.
        fs::write(id_dir.join(crate::identity::IDENTITY_FILE), b"target_type=V54AP\n").unwrap();
        assert_eq!(camera_profile_path(root), v54_plist);

        // Missing identity still discovers V54 when D27 is absent.
        fs::remove_file(id_dir.join(crate::identity::IDENTITY_FILE)).unwrap();
        assert_eq!(camera_profile_path(root), v54_plist);

        // Unknown future target (e.g. V99) discovered by directory scan when neither D27 nor V54 exists.
        fs::remove_dir_all(v54_plist.parent().unwrap()).unwrap();
        let v99_plist = root.join("System/Library/PrivateFrameworks/CMCapture.framework/V99/AVCaptureSession.plist");
        fs::create_dir_all(v99_plist.parent().unwrap()).unwrap();
        fs::write(&v99_plist, b"v99").unwrap();
        assert_eq!(camera_profile_path(root), v99_plist);
    }

    #[test]
    fn test_configure_camera_profile_disables_v54_ane_smartstyle_and_normalizes_ports() {
        let v54 = marshal_binary(&dict([
            (
                "AVCaptureDevices",
                PlistValue::Array(vec![
                    dict([
                        ("uniqueName", s("Back Camera")),
                        ("deviceInfoBase", s("BackCamera-DeviceInfoBase.plist")),
                        ("SmartStyleRenderingSupported", b(true)),
                        ("TextureStyleSupported", b(true)),
                        ("sensorRawStillImageOutputEnabled", b(true)),
                        ("DeepFusionSupported", b(true)),
                        (
                            "MultiStream",
                            dict([(
                                "AVCaptureSessionPresets",
                                dict([
                                    ("AVCaptureSessionPresetPhoto", dict([])),
                                    ("AVCaptureSessionPresetHigh", dict([])),
                                ]),
                            )]),
                        ),
                    ]),
                    dict([
                        ("uniqueName", s("Front Ultra Wide Camera")),
                        ("deviceInfoBase", s("FrontUltraWideCamera-DeviceInfoBase.plist")),
                        ("PortType", s("PortTypeFrontSuperWide")),
                        ("deviceType", s("AVCaptureDeviceTypeBuiltInUltraWideCamera")),
                        ("SmartStyleRenderingSupported", b(true)),
                        ("MultiStream", dict([("AVCaptureDeviceFormats", dict([]))])),
                    ]),
                ]),
            ),
            (
                "AVCaptureDeviceCommonSettings",
                dict([
                    ("SmartStyleRenderingVersion", int(1)),
                    ("SmartStyleRenderingSupported", b(true)),
                    ("TextureStyleRenderingVersion", int(1)),
                    ("TextureStyleSupported", b(true)),
                    ("SemanticRenderingVersion", int(3)),
                    ("DeepFusionSupported", b(true)),
                    ("SoftISPSupported", b(true)),
                ]),
            ),
        ]))
        .unwrap();

        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".into(), CameraLens { width: 1280, height: 720, ..Default::default() });
        lenses.insert("Front Camera".into(), CameraLens { width: 1280, height: 720, ..Default::default() });

        let out = configure_camera_profile(&v54, &lenses, "unknown").unwrap();
        let parsed = unmarshal(&out).unwrap();
        let root = parsed.as_dictionary().unwrap();
        let devices = root.get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap();
        assert_eq!(devices.len(), 2);

        let back = devices[0].as_dictionary().unwrap();
        assert!(!back.contains_key("deviceInfoBase"));
        assert_eq!(back.get("iDroidPortType").and_then(PlistValue::as_string), Some("PortTypeBack"));
        assert_eq!(back.get("SmartStyleRenderingSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("TextureStyleSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("sensorRawStillImageOutputEnabled").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("DeepFusionSupported").and_then(PlistValue::as_boolean), Some(false));

        let front = devices[1].as_dictionary().unwrap();
        assert_eq!(front.get("uniqueName").and_then(PlistValue::as_string), Some("Front Camera"));
        assert!(!front.contains_key("deviceInfoBase"));
        assert_eq!(front.get("PortType").and_then(PlistValue::as_string), Some("PortTypeFront"));
        assert_eq!(front.get("iDroidPortType").and_then(PlistValue::as_string), Some("PortTypeFront"));
        assert_eq!(
            front.get("deviceType").and_then(PlistValue::as_string),
            Some("AVCaptureDeviceTypeBuiltInWideAngleCamera")
        );
        assert_eq!(front.get("SmartStyleRenderingSupported").and_then(PlistValue::as_boolean), Some(false));

        let common = root.get("AVCaptureDeviceCommonSettings").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(common.get("SmartStyleRenderingVersion").and_then(PlistValue::as_unsigned_integer), Some(0));
        assert_eq!(common.get("SmartStyleRenderingSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("TextureStyleRenderingVersion").and_then(PlistValue::as_unsigned_integer), Some(0));
        assert_eq!(common.get("TextureStyleSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("SemanticRenderingVersion").and_then(PlistValue::as_unsigned_integer), Some(0));
        assert_eq!(common.get("DeepFusionSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("SoftISPSupported").and_then(PlistValue::as_boolean), Some(false));
    }

    #[test]
    fn test_configure_camera_profile_forces_common_prewarm_off_and_recursive_disable() {
        // Source plist omits AVCaptureDeviceCommonSettings and nests prewarm/StyleEngine/Demosaic keys inside dicts.
        let src = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![dict([
                ("uniqueName", s("Back Camera")),
                ("ShaderPrecompilationEnabled", b(true)),
                ("PhotographicStylesSupported", b(true)),
                (
                    "NestedCaptureSettings",
                    dict([
                        ("DemosaicSupported", b(true)),
                        ("DeferredPhotoProcessingSupported", b(true)),
                        ("PrewarmingEnabled", b(true)),
                        ("SmartStyleRenderingVersion", int(2)),
                    ]),
                ),
                ("MultiStream", dict([("AVCaptureSessionPresets", dict([("AVCaptureSessionPresetPhoto", dict([]))]))])),
            ])]),
        )]))
        .unwrap();

        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".into(), CameraLens { width: 1280, height: 720, ..Default::default() });

        let out = configure_camera_profile(&src, &lenses, "unknown").unwrap();
        let parsed = unmarshal(&out).unwrap();
        let root = parsed.as_dictionary().unwrap();
        let devices = root.get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap();
        let back = devices[0].as_dictionary().unwrap();
        assert_eq!(back.get("ShaderPrecompilationEnabled").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("PhotographicStylesSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("CenterStageSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(back.get("CinematicFramingSupported").and_then(PlistValue::as_boolean), Some(false));
        let nested = back.get("NestedCaptureSettings").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(nested.get("DemosaicSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(nested.get("DeferredPhotoProcessingSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(nested.get("PrewarmingEnabled").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(nested.get("SmartStyleRenderingVersion").and_then(PlistValue::as_unsigned_integer), Some(0));

        // AVCaptureDeviceCommonSettings must be created and populated with forced prewarm/video/pool clamps.
        let common = root.get("AVCaptureDeviceCommonSettings").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(common.get("HDR10BitVideoSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("DolbyVisionSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("AppleLogSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("StereoVideoCaptureSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("CenterStageSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("CinematicFramingSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(common.get("ProResSupported").and_then(PlistValue::as_boolean), Some(false));
        let pools = common.get("initialMemoryPoolSizeDistributionsMB").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(pools.get("Default").and_then(PlistValue::as_unsigned_integer), Some(8));
        assert_eq!(pools.get("RealTime").and_then(PlistValue::as_unsigned_integer), Some(24));
        assert_eq!(pools.get("WriteCombine").and_then(PlistValue::as_unsigned_integer), Some(4));
        for &k in FORCED_COMMON_DISABLED_BOOLS {
            assert_eq!(common.get(k).and_then(PlistValue::as_boolean), Some(false), "expected {k}=false");
        }
        for &k in FORCED_COMMON_ZEROED_VERSIONS {
            assert_eq!(common.get(k).and_then(PlistValue::as_unsigned_integer), Some(0), "expected {k}=0");
        }
    }

    #[test]
    fn test_configure_camera_profile_multi_lens_ultrawide_and_telephoto() {
        let mk_dev = |name: &str| {
            dict([
                ("uniqueName", s(name)),
                ("MultiStream", dict([("AVCaptureSessionPresets", dict([("AVCaptureSessionPresetPhoto", dict([]))]))])),
            ])
        };
        let src = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![
                mk_dev("Back Camera"),
                mk_dev("Front Camera"),
                mk_dev("Back Ultra Wide Camera"),
                mk_dev("Back Telephoto Camera"),
            ]),
        )]))
        .unwrap();

        let mut lenses = HashMap::new();
        for name in ["Back Camera", "Front Camera", "Back Ultra Wide Camera", "Back Telephoto Camera"] {
            lenses.insert(name.into(), CameraLens { width: 1280, height: 720, ..Default::default() });
        }

        let out = configure_camera_profile(&src, &lenses, "unknown").unwrap();
        let parsed = unmarshal(&out).unwrap();
        let devices = parsed.as_dictionary().unwrap().get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap();
        assert_eq!(devices.len(), 4);
        let expected = [
            ("Back Camera", "PortTypeBack", 1u64),
            ("Front Camera", "PortTypeFront", 2u64),
            ("Back Ultra Wide Camera", "PortTypeBackSuperWide", 3u64),
            ("Back Telephoto Camera", "PortTypeBackTelephoto", 4u64),
        ];
        for (idx, (name, port, role)) in expected.into_iter().enumerate() {
            let d = devices[idx].as_dictionary().unwrap();
            assert_eq!(d.get("uniqueName").and_then(PlistValue::as_string), Some(name));
            assert_eq!(d.get("iDroidPortType").and_then(PlistValue::as_string), Some(port));
            assert_eq!(d.get("iDroidCameraRole").and_then(PlistValue::as_unsigned_integer), Some(role));
        }
    }

    #[test]
    fn video_inventory_maps_all_nine_modes_to_distinct_fig_streams() {
        let source = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![dict([("uniqueName", s("Back Camera"))])]),
        )]))
        .unwrap();
        let lens = CameraLens {
            width: 4000,
            height: 3000,
            video_modes: VIDEO_TARGETS
                .iter()
                .map(|&(width, height)| VideoMode { width, height, min_frame_duration_ns: 16_666_667 })
                .collect(),
            fps_ranges: VIDEO_RATES.iter().map(|&fps| FpsRange { min: fps, max: fps }).collect(),
            ..Default::default()
        };
        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".to_owned(), lens);
        let output = configure_camera_profile(&source, &lenses, "SM-S948B").unwrap();
        let profile = unmarshal(&output).unwrap();
        let device =
            profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0].as_dictionary().unwrap();
        let multistream = device["MultiStream"].as_dictionary().unwrap();
        let device_formats = multistream["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        let fig_formats = multistream["FigCaptureStreamFormats"].as_dictionary().unwrap();

        for &(width, height) in VIDEO_TARGETS {
            for &fps in VIDEO_RATES {
                let name = video_format_name(width, height, fps);
                let format = device_formats[&name].as_dictionary().unwrap();
                assert_eq!(format["Width"], int(width), "{name}");
                assert_eq!(format["Height"], int(height), "{name}");
                assert_eq!(format["MaxFrameRateOverride"], int(fps as i64), "{name}");
                assert_eq!(format["CaptureStreamFormat"], s(&name), "{name}");
                let stream = fig_formats[&name].as_dictionary().unwrap();
                assert_eq!(stream["SensorWidth"], int(width), "{name}");
                assert_eq!(stream["SensorHeight"], int(height), "{name}");
                assert_eq!(stream["MaxFrameRate"], int(fps as i64), "{name}");
            }
        }

        let photo = device_formats["4000x3000"].as_dictionary().unwrap();
        assert_eq!(photo["CaptureStreamFormat"], s("4000x3000"));
        let photo_stream = fig_formats["4000x3000"].as_dictionary().unwrap();
        assert_eq!(photo_stream["SensorWidth"], int(4000));
        assert_eq!(photo_stream["SensorHeight"], int(3000));
    }

    #[test]
    fn virtual_camera_uses_only_common_shared_telephoto_video_modes() {
        let mk_dev = |name: &str| {
            dict([
                ("uniqueName", s(name)),
                (
                    "MultiStream",
                    dict([(
                        "AVCaptureSessionPresets",
                        dict([("AVCaptureSessionPresetPhoto", dict([])), ("AVCaptureSessionPresetHigh", dict([]))]),
                    )]),
                ),
            ])
        };
        let source = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![mk_dev("Back Camera"), mk_dev("Back Telephoto Camera"), mk_dev("Back Dual Camera")]),
        )]))
        .unwrap();
        let full_video = || CameraLens {
            width: 4000,
            height: 3000,
            video_modes: VIDEO_TARGETS
                .iter()
                .map(|&(width, height)| VideoMode { width, height, min_frame_duration_ns: 16_666_667 })
                .collect(),
            fps_ranges: VIDEO_RATES.iter().map(|&fps| FpsRange { min: fps, max: fps }).collect(),
            ..Default::default()
        };
        let mut tele = full_video();
        tele.telephoto = TelephotoRoute::Shared {
            five: Box::new(CameraLens {
                width: 4000,
                height: 3000,
                video_modes: vec![VideoMode { width: 1280, height: 720, min_frame_duration_ns: 41_666_667 }],
                fps_ranges: vec![FpsRange { min: 24, max: 24 }],
                ..Default::default()
            }),
        };
        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".to_owned(), full_video());
        lenses.insert("Back Telephoto Camera".to_owned(), tele);
        let output = configure_camera_profile(&source, &lenses, "SM-S948B").unwrap();
        let profile = unmarshal(&output).unwrap();
        let devices = profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap();
        let wide_device = devices
            .iter()
            .filter_map(PlistValue::as_dictionary)
            .find(|device| device["uniqueName"].as_string() == Some("Back Camera"))
            .unwrap();
        let tele_device = devices
            .iter()
            .filter_map(PlistValue::as_dictionary)
            .find(|device| device["uniqueName"].as_string() == Some("Back Telephoto Camera"))
            .unwrap();
        let dual = devices
            .iter()
            .filter_map(PlistValue::as_dictionary)
            .find(|device| device["uniqueName"].as_string() == Some("Back Dual Camera"))
            .unwrap();
        let wide = wide_device["MultiStream"].as_dictionary().unwrap();
        let tele = tele_device["MultiStream"].as_dictionary().unwrap();
        let dual_multistream = dual["MultiStream"].as_dictionary().unwrap();

        let common = "720p24";
        for multistream in [wide, tele, dual_multistream] {
            let formats = multistream["AVCaptureDeviceFormats"].as_dictionary().unwrap();
            let fig = multistream["FigCaptureStreamFormats"].as_dictionary().unwrap();
            assert!(formats.contains_key(common));
            let video = formats[common].as_dictionary().unwrap();
            assert_eq!(video["CaptureStreamFormat"], s(common));
            let stream = fig[common].as_dictionary().unwrap();
            assert_eq!(stream["SensorWidth"], int(1280));
            assert_eq!(stream["SensorHeight"], int(720));
            assert_eq!(stream["MaxFrameRate"], int(24));
        }
        let wide_formats = wide["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(wide_formats.contains_key("1080p30"));
        assert!(wide_formats.contains_key("2160p60"));
        for (multistream, name) in [(tele, "telephoto"), (dual_multistream, "dual")] {
            let formats = multistream["AVCaptureDeviceFormats"].as_dictionary().unwrap();
            assert!(!formats.contains_key("1080p30"), "{name} must not claim a non-common rate/size");
            assert!(!formats.contains_key("2160p60"), "{name} must not claim 4K absent on the 5x route");
        }
        let tele_formats = tele["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert_eq!(tele_formats.len(), 3); // Common, photo, and the shared 720p24 mode.
        let dual_presets = dual_multistream["AVCaptureSessionPresets"].as_dictionary().unwrap();
        assert_eq!(dual_presets["AVCaptureSessionPresetHigh"].as_dictionary().unwrap()["DeviceFormat"], s(common));
    }

    #[test]
    fn test_inventory_capabilities_gate_formats_by_exact_fps_and_duration() {
        let src = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![dict([
                ("uniqueName", s("Back Camera")),
                (
                    "MultiStream",
                    dict([(
                        "AVCaptureSessionPresets",
                        dict([("AVCaptureSessionPresetPhoto", dict([])), ("AVCaptureSessionPresetHigh", dict([]))]),
                    )]),
                ),
            ])]),
        )]))
        .unwrap();

        let mut lens = CameraLens {
            width: 4000,
            height: 3000,
            video_modes: vec![
                VideoMode { width: 1280, height: 720, min_frame_duration_ns: 41_666_667 },
                VideoMode { width: 1920, height: 1080, min_frame_duration_ns: 33_333_334 },
                VideoMode { width: 3840, height: 2160, min_frame_duration_ns: 16_666_667 },
            ],
            fps_ranges: vec![
                FpsRange { min: 24, max: 24 },
                FpsRange { min: 24, max: 30 },
                FpsRange { min: 30, max: 30 },
                FpsRange { min: 60, max: 60 },
            ],
            ..Default::default()
        };
        let mut lenses = HashMap::new();
        lenses.insert("Back Camera".to_owned(), lens.clone());
        let output = configure_camera_profile(&src, &lenses, "SM-S948B").unwrap();
        let profile = unmarshal(&output).unwrap();
        let device =
            profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0].as_dictionary().unwrap();
        let multistream = device["MultiStream"].as_dictionary().unwrap();
        let formats = multistream["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(formats.contains_key("720p24"));
        assert!(formats.contains_key("1080p30"));
        assert!(formats.contains_key("2160p60"));
        assert!(!formats.contains_key("720p30"));
        assert!(formats.contains_key("1080p24"));
        assert_eq!(formats["720p24"].as_dictionary().unwrap()["MaxFrameRateOverride"], int(24));
        let presets = multistream["AVCaptureSessionPresets"].as_dictionary().unwrap();
        assert_eq!(presets["AVCaptureSessionPreset1280x720"].as_dictionary().unwrap()["MaxFrameRate"], int(24));
        assert_eq!(presets["AVCaptureSessionPreset1920x1080"].as_dictionary().unwrap()["MaxFrameRate"], int(30));
        assert_eq!(presets["AVCaptureSessionPreset3840x2160"].as_dictionary().unwrap()["MaxFrameRate"], int(60));
        assert_eq!(presets["AVCaptureSessionPresetHigh"].as_dictionary().unwrap()["DeviceFormat"], s("2160p60"));
        assert_eq!(presets["AVCaptureSessionPresetPhoto"].as_dictionary().unwrap()["DeviceFormat"], s("4000x3000"));

        lens.fps_ranges = vec![FpsRange { min: 24, max: 30 }, FpsRange { min: 30, max: 60 }];
        lens.video_modes[0].min_frame_duration_ns = 41_666_668;
        lens.video_modes[1].min_frame_duration_ns = 33_333_335;
        lens.video_modes[2].min_frame_duration_ns = 16_666_668;
        lenses.insert("Back Camera".to_owned(), lens);
        let output = configure_camera_profile(&src, &lenses, "SM-S948B").unwrap();
        let profile = unmarshal(&output).unwrap();
        let device =
            profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0].as_dictionary().unwrap();
        let multistream = device["MultiStream"].as_dictionary().unwrap();
        let formats = multistream["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(!formats.contains_key("720p24"));
        assert!(!formats.contains_key("1080p30"));
        assert!(!formats.contains_key("2160p60"));
        assert!(formats.contains_key("4000x3000"));
        let presets = multistream["AVCaptureSessionPresets"].as_dictionary().unwrap();
        assert!(presets.contains_key("AVCaptureSessionPresetPhoto"));
        assert!(!presets.contains_key("AVCaptureSessionPreset3840x2160"));
        assert!(!presets.contains_key("AVCaptureSessionPresetHigh"));
    }

    #[test]
    fn measured_probe_can_confirm_wide_4k60_without_promoting_other_routes() {
        let source = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![
                dict([
                    ("uniqueName", s("Back Camera")),
                    (
                        "MultiStream",
                        dict([(
                            "AVCaptureSessionPresets",
                            dict([("AVCaptureSessionPresetPhoto", dict([])), ("AVCaptureSessionPresetHigh", dict([]))]),
                        )]),
                    ),
                ]),
                dict([
                    ("uniqueName", s("Back Telephoto Camera")),
                    (
                        "MultiStream",
                        dict([(
                            "AVCaptureSessionPresets",
                            dict([("AVCaptureSessionPresetPhoto", dict([])), ("AVCaptureSessionPresetHigh", dict([]))]),
                        )]),
                    ),
                ]),
            ]),
        )]))
        .unwrap();
        let mut wide = CameraLens {
            width: 4000,
            height: 3000,
            video_modes: vec![VideoMode { width: 3840, height: 2160, min_frame_duration_ns: 33_333_333 }],
            fps_ranges: vec![FpsRange { min: 60, max: 60 }],
            measured_video_modes: vec![MeasuredVideoMode {
                width: 3840,
                height: 2160,
                fps: 60,
                frame_timestamps_ns: (0..60).map(|frame| frame * 16_940_000).collect(),
                missed_frames: 0,
            }],
            ..Default::default()
        };
        let tele3 = CameraLens {
            width: 3648,
            height: 2052,
            video_modes: vec![VideoMode { width: 3648, height: 2052, min_frame_duration_ns: 16_666_667 }],
            fps_ranges: vec![FpsRange { min: 30, max: 60 }],
            ..Default::default()
        };
        let mut lenses = HashMap::from([
            ("Back Camera".to_owned(), wide.clone()),
            ("Back Telephoto Camera".to_owned(), tele3.clone()),
        ]);
        let profile_with = |lenses: &HashMap<String, CameraLens>| {
            unmarshal(&configure_camera_profile(&source, lenses, "SM-S948B").unwrap()).unwrap()
        };
        let profile = profile_with(&lenses);
        let device =
            profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0].as_dictionary().unwrap();
        let formats = device["MultiStream"].as_dictionary().unwrap()["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(formats.contains_key("2160p60"));
        let tele = profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[1].as_dictionary().unwrap();
        let tele_formats =
            tele["MultiStream"].as_dictionary().unwrap()["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(!tele_formats.contains_key("2160p60"));

        wide.measured_video_modes[0].missed_frames = 1;
        lenses.insert("Back Camera".to_owned(), wide);
        let profile = profile_with(&lenses);
        let device =
            profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0].as_dictionary().unwrap();
        let formats = device["MultiStream"].as_dictionary().unwrap()["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(!formats.contains_key("2160p60"));
        let tele = profile.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[1].as_dictionary().unwrap();
        let tele_formats =
            tele["MultiStream"].as_dictionary().unwrap()["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert!(!tele_formats.contains_key("2160p60"));
    }

    #[test]
    fn test_configure_camera_profile_s24u_1080p_12mp_af_ae_and_virtual_triple_camera() {
        let mk_dev = |name: &str| {
            if virtual_camera_requirements(name).is_some() {
                // Real V54 virtual devices inherit presets and have partial stream overrides.
                return dict([
                    ("uniqueName", s(name)),
                    ("baseCaptureDeviceUniqueName", s("Back Camera")),
                    ("stillImageDepthDataType", int(8)),
                    (
                        "synchronizedStreamsBaseZoomFactorCalibrations",
                        dict([("PortTypeBack", dict([("referenceSensorReadoutWidth", int(4032))]))]),
                    ),
                    ("MultiStream", dict([("FigCaptureStreamFormats", dict([("Photo", dict([]))]))])),
                ]);
            }
            dict([
                ("uniqueName", s(name)),
                ("minimumFocusDistance", int(1160)),
                ("manualFocusSupported", b(false)),
                ("manualExposureSupported", b(false)),
                ("stillImageDepthDataType", int(8)),
                (
                    "MultiStream",
                    dict([(
                        "AVCaptureSessionPresets",
                        dict([
                            ("Common", dict([])),
                            ("AVCaptureSessionPresetPhoto", dict([])),
                            ("AVCaptureSessionPresetHigh", dict([])),
                            ("AVCaptureSessionPreset1280x720", dict([])),
                        ]),
                    )]),
                ),
            ])
        };
        let src = marshal_binary(&dict([(
            "AVCaptureDevices",
            PlistValue::Array(vec![
                mk_dev("Back Camera"),
                mk_dev("Back Ultra Wide Camera"),
                mk_dev("Back Telephoto Camera"),
                mk_dev("Back Dual Camera"),
                mk_dev("Back Dual Wide Camera"),
                mk_dev("Back Triple Camera"),
                mk_dev("Front Ultra Wide Camera"),
            ]),
        )]))
        .unwrap();

        let lenses = s24_ultra_default_lenses();
        let out = configure_camera_profile(&src, &lenses, "unknown").unwrap();
        assert_eq!(configure_camera_profile(&out, &lenses, "unknown").unwrap(), out);
        let parsed = unmarshal(&out).unwrap();
        let devices = parsed.as_dictionary().unwrap().get("AVCaptureDevices").and_then(PlistValue::as_array).unwrap();
        // 4 physical lenses + 3 virtual multi-camera devices (Dual, Dual Wide, Triple).
        assert_eq!(devices.len(), 7);

        let by_name = |want: &str| {
            devices
                .iter()
                .find_map(|v| {
                    let d = v.as_dictionary()?;
                    (d.get("uniqueName").and_then(PlistValue::as_string) == Some(want)).then_some(d)
                })
                .unwrap_or_else(|| panic!("missing device {want}"))
        };

        let back = by_name("Back Camera");
        // The HAL rounds to whole mm and wide uses 4080x3060.
        // Reconstruct equivalent focal length from the serialized Fig properties to catch
        // both millimetres leaking into PixelSize and the wrong sensor's pitch.
        for (name, equiv_mm) in [
            ("Back Camera", 22.0),
            ("Back Ultra Wide Camera", 14.0),
            ("Back Telephoto Camera", 61.0),
            ("Front Camera", 25.0),
        ] {
            let props = by_name(name)["iDroidLensProperties"].as_dictionary().unwrap();
            let pitch_um = props["PixelSize"].as_real().unwrap();
            let focal_mm = props["FocalLength"].as_real().unwrap();
            let lens = &lenses[name];
            let diagonal_mm = (lens.width as f64).hypot(lens.height as f64) * pitch_um / 1000.0;
            let projected = focal_mm * 43.27 / diagonal_mm;
            assert!((projected - equiv_mm).abs() < 1.0, "{name} projects to {projected} mm");
        }
        assert_eq!(back.get("hasAutoFocus").and_then(PlistValue::as_boolean), Some(true));
        assert_eq!(back.get("manualFocusSupported").and_then(PlistValue::as_boolean), Some(true));
        assert_eq!(back.get("manualExposureSupported").and_then(PlistValue::as_boolean), Some(true));
        let back_ms = back.get("MultiStream").and_then(PlistValue::as_dictionary).unwrap();
        for (name, mm) in [
            ("Back Camera", 100),
            ("Back Ultra Wide Camera", 50),
            ("Back Telephoto Camera", 400),
            ("Front Camera", 200),
            ("Back Dual Camera", 100),
            ("Back Dual Wide Camera", 50),
            ("Back Triple Camera", 50),
        ] {
            let device = by_name(name);
            assert_eq!(device["minimumFocusDistance"], int(mm), "{name}");
            let ms = device["MultiStream"].as_dictionary().unwrap();
            let lens = lenses.get(name).unwrap_or(&lenses["Back Camera"]);
            if virtual_camera_requirements(name).is_some() {
                assert_eq!(ms["FigCaptureStreamFormats"], back_ms["FigCaptureStreamFormats"], "{name}");
                assert!(!device.contains_key("synchronizedStreamsBaseZoomFactorCalibrations"));
                assert!(!device.contains_key("iDroidCameraRole"));
                assert_eq!(device["baseCaptureDeviceUniqueName"], s("Back Camera"));
            }
            let presets = ms["AVCaptureSessionPresets"].as_dictionary().unwrap();
            for preset in
                ["AVCaptureSessionPresetPhoto", "AVCaptureSessionPresetHigh", "AVCaptureSessionPreset1280x720"]
            {
                let mode = presets[preset].as_dictionary().unwrap()["DeviceFormat"].as_string().unwrap();
                let fmt = ms["AVCaptureDeviceFormats"].as_dictionary().unwrap()[mode].as_dictionary().unwrap();
                let stream = fmt["CaptureStreamFormat"].as_string().unwrap();
                let fig = ms["FigCaptureStreamFormats"].as_dictionary().unwrap()[stream].as_dictionary().unwrap();
                let sensor = if name.starts_with("Back ") { &lenses["Back Camera"] } else { lens };
                assert_eq!(fig["SensorWidth"], int(sensor.width), "{name} {preset}");
                assert_eq!(fig["SensorHeight"], int(sensor.height), "{name} {preset}");
                if name.starts_with("Back ") {
                    assert_eq!(stream, "4080x3060");
                }
                assert_eq!(
                    fmt["HighResStillImageDimensions"],
                    PlistValue::Array(vec![dict([("Width", int(lens.width)), ("Height", int(lens.height))])])
                );
            }
        }
        let back_fmts = back_ms.get("AVCaptureDeviceFormats").and_then(PlistValue::as_dictionary).unwrap();
        assert!(back_fmts.contains_key("4080x3060"));
        assert!(back_fmts.contains_key("1080p30"));
        assert!(back_fmts.contains_key("720p30"));
        // The full sensor mode is retained for photos, while the tested video transport is 1080p30.
        // Never infer a 4K/120 video mode from still-image dimensions.
        let fmt_still = back_fmts.get("4080x3060").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(fmt_still.get("MaxFrameRateOverride").and_then(PlistValue::as_signed_integer), Some(30));
        assert_eq!(
            fmt_still.get("HighResStillImageDimensions"),
            Some(&PlistValue::Array(vec![dict([("Width", int(4080)), ("Height", int(3060))])]))
        );
        let stream_formats = back_ms.get("FigCaptureStreamFormats").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(
            stream_formats
                .get("4080x3060")
                .and_then(PlistValue::as_dictionary)
                .and_then(|format| format.get("MaxFrameRate"))
                .and_then(PlistValue::as_signed_integer),
            Some(30)
        );
        let fmt_1080 = back_fmts.get("1080p30").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(fmt_1080.get("Width").and_then(PlistValue::as_signed_integer), Some(1920));
        assert_eq!(fmt_1080.get("Height").and_then(PlistValue::as_signed_integer), Some(1080));
        assert_eq!(fmt_1080.get("HDR10BitVideoSupported").and_then(PlistValue::as_boolean), Some(false));
        assert_eq!(fmt_1080.get("StereoVideoCaptureSupported").and_then(PlistValue::as_boolean), Some(false));
        assert!(fmt_1080.contains_key("HighResStillImageDimensions"));

        let back_presets = back_ms.get("AVCaptureSessionPresets").and_then(PlistValue::as_dictionary).unwrap();
        assert_eq!(
            back_presets
                .get("AVCaptureSessionPresetPhoto")
                .and_then(PlistValue::as_dictionary)
                .and_then(|d| d.get("DeviceFormat"))
                .and_then(PlistValue::as_string),
            Some("4080x3060")
        );
        assert_eq!(
            back_presets
                .get("AVCaptureSessionPresetHigh")
                .and_then(PlistValue::as_dictionary)
                .and_then(|d| d.get("DeviceFormat"))
                .and_then(PlistValue::as_string),
            Some("1080p30")
        );
        assert_eq!(
            back_presets
                .get("AVCaptureSessionPreset1280x720")
                .and_then(PlistValue::as_dictionary)
                .and_then(|d| d.get("DeviceFormat"))
                .and_then(PlistValue::as_string),
            Some("720p30")
        );
        for preset in ["AVCaptureSessionPresetHigh", "AVCaptureSessionPreset1280x720"] {
            let configured = back_presets[preset].as_dictionary().unwrap();
            assert_eq!(configured["MinFrameRate"], int(15));
            assert_eq!(configured["MaxFrameRate"], int(30));
        }

        let triple = by_name("Back Triple Camera");
        assert!(!triple.contains_key("stillImageDepthDataType"));
        assert_eq!(triple.get("manualFocusSupported").and_then(PlistValue::as_boolean), Some(true));
        assert_eq!(triple.get("manualExposureSupported").and_then(PlistValue::as_boolean), Some(true));
        let zooms = triple
            .get("synchronizedStreamsClientBaseZoomFactorsByPortType")
            .and_then(PlistValue::as_dictionary)
            .unwrap();
        assert_eq!(zooms.get("PortTypeBackSuperWide").and_then(PlistValue::as_real), Some(1.0));
        assert_eq!(zooms.get("PortTypeBack").and_then(PlistValue::as_real), Some(2.0));
        assert_eq!(zooms.get("PortTypeBackTelephoto").and_then(PlistValue::as_real), Some(6.0));

        // Front Ultra Wide normalized to Front Camera at 4000x3000 + 1080p30.
        let front = by_name("Front Camera");
        assert_eq!(front.get("iDroidPortType").and_then(PlistValue::as_string), Some("PortTypeFront"));
        let front_props = front["iDroidLensProperties"].as_dictionary().unwrap();
        assert_eq!(front_props["FocalLength"].as_real(), Some(3.3));
        assert_eq!(front_props["LensFNumber"].as_real(), Some(2.2));
        let tele = by_name("Back Telephoto Camera");
        assert_eq!(tele["iDroidCameraRole"], int(4));
        let five = tele["iDroidTele5LensProperties"].as_dictionary().unwrap();
        assert_eq!(five["FocalLength"].as_real(), Some(18.6));
        assert_eq!(five["PixelSize"].as_real(), Some(1.4));
        assert_eq!(five["LensFNumber"].as_real(), Some(3.4));

        // Reprofiling a shared port for a phone with only tele5 must drop stale 3x routing.
        let mut five_only = lenses;
        let tele = five_only.get_mut("Back Telephoto Camera").unwrap();
        let TelephotoRoute::Shared { five } = std::mem::take(&mut tele.telephoto) else { panic!() };
        *tele = *five;
        tele.telephoto = TelephotoRoute::FiveOnly;
        let updated = unmarshal(&configure_camera_profile(&out, &five_only, "unknown").unwrap()).unwrap();
        let devices = updated.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap();
        for d in devices {
            let device = d.as_dictionary().unwrap();
            match device["uniqueName"].as_string().unwrap() {
                "Back Telephoto Camera" => {
                    assert!(!device.contains_key("iDroidTele5LensProperties"));
                    assert_eq!(device["iDroidCameraRole"], int(5));
                    assert_eq!(device["iDroidLensProperties"], five_only["Back Telephoto Camera"].optics());
                    assert_eq!(device["minimumFocusDistance"], int(800));
                }
                name @ ("Back Dual Camera" | "Back Triple Camera") => {
                    let zoom = if name == "Back Dual Camera" { 5.0 } else { 10.0 };
                    for key in [
                        "synchronizedStreamsClientBaseZoomFactorsByPortType",
                        "synchronizedStreamsBaseZoomFactorOverrides",
                    ] {
                        assert_eq!(device[key].as_dictionary().unwrap()["PortTypeBackTelephoto"].as_real(), Some(zoom));
                    }
                }
                _ => {}
            }
        }
    }

    #[test]
    fn test_camera_resolution_presets_vga_1080p_and_4k() {
        for (width, height) in [(4096, 3072), (2304, 1728), (640, 480), (320, 240)] {
            let mut presets = Dictionary::new();
            for p in [
                "AVCaptureSessionPreset640x480",
                "AVCaptureSessionPreset1280x720",
                "AVCaptureSessionPreset1920x1080",
                "AVCaptureSessionPreset3840x2160",
                "High",
                "Photo",
            ] {
                presets.insert(p.into(), dict([]));
            }
            let source = marshal_binary(&dict([(
                "AVCaptureDevices",
                PlistValue::Array(vec![dict([
                    ("uniqueName", s("Front Camera")),
                    ("MultiStream", dict([("AVCaptureSessionPresets", PlistValue::Dictionary(presets))])),
                ])]),
            )]))
            .unwrap();
            let mut lenses = HashMap::new();
            lenses.insert("Front Camera".to_string(), CameraLens { width, height, ..Default::default() });
            let out = configure_camera_profile(&source, &lenses, "unknown").unwrap();
            let parsed = unmarshal(&out).unwrap();
            let ms = parsed.as_dictionary().unwrap()["AVCaptureDevices"].as_array().unwrap()[0]
                .as_dictionary()
                .unwrap()["MultiStream"]
                .as_dictionary()
                .unwrap();
            let got_presets = ms["AVCaptureSessionPresets"].as_dictionary().unwrap();
            let got_formats = ms["AVCaptureDeviceFormats"].as_dictionary().unwrap();
            let sensor = format!("{width}x{height}");
            let fmt_for = |preset: &str| {
                let name = got_presets[preset].as_dictionary().unwrap()["DeviceFormat"].as_string().unwrap();
                let d = got_formats[name].as_dictionary().unwrap();
                (
                    d["Width"].as_signed_integer().unwrap(),
                    d["Height"].as_signed_integer().unwrap(),
                    d["CaptureStreamFormat"].as_string().unwrap().to_string(),
                )
            };

            // Explicit 4:3 VGA preset keeps 640x480 on lenses >= 640x480.
            assert_eq!(fmt_for("AVCaptureSessionPreset640x480"), (width.min(640), height.min(480), sensor.clone()));
            // Explicit 720p, 1080p, 4K presets preserve their dimensions when the lens fits.
            for (tw, th) in [(1280, 720), (1920, 1080), (3840, 2160)] {
                let key = format!("AVCaptureSessionPreset{tw}x{th}");
                let (gw, gh, gstream) = fmt_for(&key);
                assert_eq!(gstream, sensor, "{sensor} {key}");
                if width >= tw && height >= th {
                    assert_eq!((gw, gh), (tw, th), "{sensor} {key}");
                }
            }
            assert_eq!(
                got_presets["Photo"].as_dictionary().unwrap()["DeviceFormat"].as_string(),
                Some(sensor.as_str())
            );
        }
    }
}

#[test]
fn rear_multicam_and_firmware_audio_follow_inventory() {
    let mic = dict([
        ("uniqueName", s("Microphone")),
        ("mediaType", s("soun")),
        ("AVCaptureSessionPresetHigh", dict([("RequiredSampleRate", int(48000))])),
        ("cinematicAudioCaptureSupported", b(true)),
        ("stereoAudioCaptureSupported", b(true)),
        ("windNoiseRemovalSupported", b(true)),
    ]);
    let source = marshal_binary(&dict([
        (
            "AVCaptureDevices",
            PlistValue::Array(vec![
                dict([("uniqueName", s("Back Camera")), ("visionDataDeliverySupported", b(true))]),
                mic.clone(),
            ]),
        ),
        ("AVCaptureDeviceCommonSettings", dict([("visionDataDeliverySupported", b(true))])),
    ]))
    .unwrap();
    let lens = CameraLens {
        width: 4000,
        height: 3000,
        video_modes: vec![VideoMode { width: 1440, height: 1080, min_frame_duration_ns: 16_666_666 }],
        fps_ranges: vec![FpsRange { min: 30, max: 30 }],
        ..Default::default()
    };
    let lenses = HashMap::from([("Back Camera".to_string(), lens)]);
    for input in [CameraMicrophone::Firmware, CameraMicrophone::idroid_pcm(true), CameraMicrophone::idroid_pcm(false)] {
        let bytes = configure_camera_profile_with_input(&source, &lenses, "SM-S948B", input).unwrap();
        let profile = unmarshal(&bytes).unwrap().into_dictionary().unwrap();
        let devices = profile["AVCaptureDevices"].as_array().unwrap();
        assert_eq!(devices.len(), 1 + usize::from(input != CameraMicrophone::Disabled));
        if input != CameraMicrophone::Disabled {
            let mut expected = mic.clone();
            if input == CameraMicrophone::IDroidPcm {
                expected.as_dictionary_mut().unwrap().insert("cinematicAudioCaptureSupported".into(), b(false));
            }
            assert_eq!(devices[1], expected);
        }
        let wide = devices[0].as_dictionary().unwrap();
        assert_eq!(wide["visionDataDeliverySupported"], b(false));
        assert_eq!(
            profile["AVCaptureDeviceCommonSettings"].as_dictionary().unwrap()["visionDataDeliverySupported"],
            b(false)
        );
        let formats = wide["MultiStream"].as_dictionary().unwrap()["AVCaptureDeviceFormats"].as_dictionary().unwrap();
        assert_eq!(formats["1440x1080"].as_dictionary().unwrap()["MultiCamSupported"], b(true));
        assert!(!formats.contains_key("1920x1440"));
    }
}
