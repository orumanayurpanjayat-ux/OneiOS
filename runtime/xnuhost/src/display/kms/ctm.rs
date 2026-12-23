// SPDX-License-Identifier: MIT
//! DRM/KMS CRTC colour-matrix property lifecycle for Night Shift and True Tone.
//!
//! Discovers a writable CRTC `DRM_MODE_PROP_BLOB` colour-matrix property at DRM init, preferring standard Linux
//! `"CTM"` (`struct drm_color_ctm`, 72 bytes, S31.32 sign-magnitude) and falling back to Qualcomm MSM/SDE DSPP
//! Polynomial Color Correction (`"SDE_DSPP_PCC_V5"`, `"SDE_DSPP_PCC_V4"`, `"SDE_DSPP_PCC_V3"`, `struct drm_msm_pcc`,
//! 144 bytes, S3.15 two's complement) on downstream Qualcomm kernels that omit `"CTM"`.
//!
//! When active, encodes a 3x3 row-major linear-RGB matrix into the discovered blob format, commits it atomically
//! onto the CRTC, and destroys the previously held blob only after the replacement commit succeeds so blobs never
//! leak. On `None` or `display::close()`, resets the property to blob ID `0` (identity / disabled) and destroys any
//! held blob before `DROP_MASTER` so One UI never inherits a warm tint.

use super::*;

// Linux `struct drm_color_ctm { __u64 matrix[9]; }`.
const _: () = assert!(std::mem::size_of::<[u64; 9]>() == 72);

/// Qualcomm MSM/SDE DSPP PCC per-channel coefficients (`struct drm_msm_pcc_coeff` in `include/uapi/drm/msm_drm_pp.h`).
///
/// Each coefficient is S3.15 signed fixed-point two's complement (`1.0 = 0x8000`, stored in `u32` as `i32 as u32`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrmMsmPccCoeff {
    pub c: u32,
    pub r: u32,
    pub g: u32,
    pub b: u32,
    pub rg: u32,
    pub gb: u32,
    pub rb: u32,
    pub rgb: u32,
}

impl DrmMsmPccCoeff {
    fn write_ne_bytes(self, dst: &mut [u8]) {
        let fields = [self.c, self.r, self.g, self.b, self.rg, self.gb, self.rb, self.rgb];
        for (chunk, val) in dst.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
            *chunk = val.to_ne_bytes();
        }
    }
}

/// Qualcomm MSM/SDE DSPP PCC blob payload (`struct drm_msm_pcc` in `include/uapi/drm/msm_drm_pp.h`, 144 bytes = `0x90`,
/// including 4 bytes of `#[repr(C)]` tail alignment padding after `b_bb`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DrmMsmPcc {
    pub flags: u64,
    pub r: DrmMsmPccCoeff,
    pub g: DrmMsmPccCoeff,
    pub b: DrmMsmPccCoeff,
    pub r_rr: u32,
    pub r_gg: u32,
    pub r_bb: u32,
    pub g_rr: u32,
    pub g_gg: u32,
    pub g_bb: u32,
    pub b_rr: u32,
    pub b_gg: u32,
    pub b_bb: u32,
}

const _: () = assert!(std::mem::size_of::<DrmMsmPccCoeff>() == 32);
const _: () = assert!(std::mem::size_of::<DrmMsmPcc>() == 144);
const _: () = assert!(std::mem::offset_of!(DrmMsmPcc, r) == 8);
const _: () = assert!(std::mem::offset_of!(DrmMsmPcc, g) == 40);
const _: () = assert!(std::mem::offset_of!(DrmMsmPcc, b) == 72);
const _: () = assert!(std::mem::offset_of!(DrmMsmPcc, r_rr) == 104);
const _: () = assert!(std::mem::offset_of!(DrmMsmPcc, b_bb) == 136);

impl DrmMsmPcc {
    /// Serializes `struct drm_msm_pcc` into its exact 144-byte native-endian UAPI layout, with the 4-byte
    /// `#[repr(C)]` tail padding explicitly zeroed.
    pub(super) fn to_bytes(self) -> [u8; std::mem::size_of::<Self>()] {
        let mut out = [0u8; std::mem::size_of::<Self>()];
        out[0..8].copy_from_slice(&self.flags.to_ne_bytes());
        self.r.write_ne_bytes(&mut out[8..40]);
        self.g.write_ne_bytes(&mut out[40..72]);
        self.b.write_ne_bytes(&mut out[72..104]);
        let quad = [self.r_rr, self.r_gg, self.r_bb, self.g_rr, self.g_gg, self.g_bb, self.b_rr, self.b_gg, self.b_bb];
        for (chunk, val) in out[104..140].as_chunks_mut::<4>().0.iter_mut().zip(quad) {
            *chunk = val.to_ne_bytes();
        }
        out
    }
}

/// S3.15 fixed-point scale (`1.0 = 0x8000 = 32768`) and symmetric 18-bit signed hardware limits (`[-131071, 131071]`,
/// i.e. `[-3.9999695, +3.9999695]`).
const PCC_SCALE: f64 = 32_768.0;
const PCC_MAX: i32 = 131_071;
const PCC_MIN: i32 = -131_071;

fn encode_pcc_coeff(coeff: f32, ident: f32) -> u32 {
    let v = if coeff.is_finite() { f64::from(coeff) } else { f64::from(ident) };
    let clamped = (v * PCC_SCALE).round().clamp(f64::from(PCC_MIN), f64::from(PCC_MAX)) as i32;
    clamped as u32
}

/// Converts a row-major 3x3 linear-RGB matrix into Qualcomm `struct drm_msm_pcc` S3.15 two's complement coefficients.
///
/// Non-finite entries (`NaN`, `±Inf`) fall back to the corresponding `IDENTITY` entry (matching `to_drm_ctm`), and
/// finite out-of-range values are clamped to `[-131071, 131071]` so they fit cleanly in 18-bit signed PCC registers.
pub(super) fn to_qcom_sde_pcc(m: &[f32; 9]) -> DrmMsmPcc {
    let ident = crate::ikernel_host::color_transform::IDENTITY;
    DrmMsmPcc {
        flags: 0,
        r: DrmMsmPccCoeff {
            r: encode_pcc_coeff(m[0], ident[0]),
            g: encode_pcc_coeff(m[1], ident[1]),
            b: encode_pcc_coeff(m[2], ident[2]),
            ..Default::default()
        },
        g: DrmMsmPccCoeff {
            r: encode_pcc_coeff(m[3], ident[3]),
            g: encode_pcc_coeff(m[4], ident[4]),
            b: encode_pcc_coeff(m[5], ident[5]),
            ..Default::default()
        },
        b: DrmMsmPccCoeff {
            r: encode_pcc_coeff(m[6], ident[6]),
            g: encode_pcc_coeff(m[7], ident[7]),
            b: encode_pcc_coeff(m[8], ident[8]),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn drm_ctm_to_bytes(ctm: &[u64; 9]) -> [u8; 72] {
    let mut out = [0u8; 72];
    for (chunk, &val) in out.as_chunks_mut::<8>().0.iter_mut().zip(ctm.iter()) {
        *chunk = val.to_ne_bytes();
    }
    out
}

/// Wire format of the discovered CRTC colour-matrix blob property.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CtmFormat {
    /// Standard Linux DRM CRTC `"CTM"` blob (`struct drm_color_ctm`, 72 bytes, S31.32 sign-magnitude).
    DrmCtm,
    /// Qualcomm MSM/SDE CRTC `"SDE_DSPP_PCC_V{5,4,3}"` blob (`struct drm_msm_pcc`, 144 bytes, S3.15 two's complement).
    QcomSdePcc,
}

/// Discovery priority: standard upstream DRM `"CTM"` always wins when present and writable; Qualcomm SDE DSPP PCC
/// properties are checked in descending version order only when `"CTM"` is absent or invalid.
const CANDIDATE_PROPS: &[(&str, CtmFormat)] = &[
    ("CTM", CtmFormat::DrmCtm),
    ("SDE_DSPP_PCC_V5", CtmFormat::QcomSdePcc),
    ("SDE_DSPP_PCC_V4", CtmFormat::QcomSdePcc),
    ("SDE_DSPP_PCC_V3", CtmFormat::QcomSdePcc),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EncodedBlob {
    DrmCtm([u8; 72]),
    QcomSdePcc([u8; 144]),
}

impl EncodedBlob {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::DrmCtm(b) => b,
            Self::QcomSdePcc(b) => b,
        }
    }
}

/// Low-level DRM blob & CRTC atomic commit operations (real KMS ioctls in production, mocked in unit tests).
pub(super) trait CtmOps {
    fn create_blob(&mut self, data: &[u8]) -> std::io::Result<u32>;
    fn destroy_blob(&mut self, blob_id: u32);
    fn commit_crtc_ctm(&mut self, crtc: u32, prop_id: u32, blob_id: u32, flags: u32) -> std::io::Result<()>;
}

struct KmsCtmOps(RawFd);

impl CtmOps for KmsCtmOps {
    fn create_blob(&mut self, data: &[u8]) -> std::io::Result<u32> {
        let length = u32::try_from(data.len())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "CTM blob too large"))?;
        let mut blob = CreateBlob { data: data.as_ptr() as u64, length, blob_id: 0 };
        if !call(self.0, CREATEPROPBLOB, &mut blob) {
            return Err(std::io::Error::last_os_error());
        }
        if blob.blob_id == 0 {
            return Err(std::io::Error::other("DRM CREATEPROPBLOB returned blob_id 0"));
        }
        Ok(blob.blob_id)
    }

    fn destroy_blob(&mut self, blob_id: u32) {
        if blob_id != 0 {
            let mut destroy = DestroyBlob { blob_id };
            let _ = call(self.0, DESTROYPROPBLOB, &mut destroy);
        }
    }

    fn commit_crtc_ctm(&mut self, crtc: u32, prop_id: u32, blob_id: u32, flags: u32) -> std::io::Result<()> {
        let mut obj = crtc;
        let mut count = 1u32;
        let mut prop = prop_id;
        let mut val = u64::from(blob_id);
        let mut req = Atomic {
            flags,
            count_objs: 1,
            objs_ptr: &mut obj as *mut u32 as u64,
            count_props_ptr: &mut count as *mut u32 as u64,
            props_ptr: &mut prop as *mut u32 as u64,
            prop_values_ptr: &mut val as *mut u64 as u64,
            reserved: 0,
            user_data: 0,
        };
        if !call(self.0, ATOMIC, &mut req) {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Validates a DRM property descriptor `(prop_id, flags, name)` as a writable blob property matching `expected_name`.
pub(super) fn is_valid_blob_prop(prop_id: u32, flags: u32, name: &str, expected_name: &str) -> bool {
    prop_id != 0 && name == expected_name && (flags & PROP_BLOB != 0) && (flags & PROP_IMMUTABLE == 0)
}

/// Discovers a writable CRTC colour-matrix blob property (`"CTM"`, else `"SDE_DSPP_PCC_V{5,4,3}"`) using
/// caller-supplied property lookup hooks.
pub(super) fn discover_with<F>(crtc: u32, props: &[PropEntry], mut get_prop_flags: F) -> Option<CtmState>
where
    F: FnMut(u32) -> Option<(u32, String)>,
{
    for &(want_name, format) in CANDIDATE_PROPS {
        let Some((prop_id, _)) = find_prop_opt(props, want_name) else { continue };
        let Some((flags, name)) = get_prop_flags(prop_id) else { continue };
        if is_valid_blob_prop(prop_id, flags, &name, want_name) {
            return Some(CtmState::new(crtc, prop_id, want_name, format));
        }
    }
    None
}

/// Collects CRTC property names related to colour / PCC / CTM / gamma for diagnostic logging when no supported
/// writable colour-matrix property was discovered.
pub(super) fn diagnostic_color_props(props: &[PropEntry]) -> Vec<String> {
    props
        .iter()
        .filter(|(_, _, name)| {
            let lower = name.to_ascii_lowercase();
            lower.contains("color")
                || lower.contains("colour")
                || lower.contains("pcc")
                || lower.contains("ctm")
                || lower.contains("gamma")
        })
        .map(|(_, _, name)| name.clone())
        .collect()
}

/// Active CRTC colour-matrix state held inside `Drm`.
#[derive(Debug)]
pub(crate) struct CtmState {
    crtc: u32,
    prop_id: u32,
    prop_name: &'static str,
    format: CtmFormat,
    /// Userspace blob ID currently committed to the CRTC property, destroyed after a replacement commit or on close.
    active_blob: Option<u32>,
    /// Last encoded payload committed to the CRTC property (for exact deduplication).
    active_payload: Option<EncodedBlob>,
    /// True once a non-identity matrix has been committed and not yet confirmed cleared by a synchronous `blob = 0`.
    needs_sync_reset: bool,
    /// Rate-limits commit failure logs to once per failure streak.
    commit_err_logged: bool,
}

impl CtmState {
    pub(super) fn new(crtc: u32, prop_id: u32, prop_name: &'static str, format: CtmFormat) -> Self {
        Self {
            crtc,
            prop_id,
            prop_name,
            format,
            active_blob: None,
            active_payload: None,
            needs_sync_reset: false,
            commit_err_logged: false,
        }
    }

    /// Discovers a writable CRTC colour-matrix `DRM_MODE_PROP_BLOB` property (`"CTM"` first, else Qualcomm
    /// `"SDE_DSPP_PCC_V{5,4,3}"`) on `crtc`. On failure, returns any color/pcc/ctm/gamma CRTC property names found
    /// for diagnostic logging.
    pub(crate) fn discover_with_diag(raw: RawFd, crtc: u32) -> Result<Self, Vec<String>> {
        let props = object_props(raw, crtc, OBJECT_CRTC);
        discover_with(crtc, &props, |prop_id| {
            let mut gp = GetProperty { prop_id, ..Default::default() };
            call(raw, GETPROPERTY, &mut gp).then(|| (gp.flags, prop_name(&gp.name).to_owned()))
        })
        .ok_or_else(|| diagnostic_color_props(&props))
    }

    pub(crate) fn prop_id(&self) -> u32 {
        self.prop_id
    }

    pub(crate) fn prop_name(&self) -> &'static str {
        self.prop_name
    }

    #[cfg(test)]
    pub(super) fn format(&self) -> CtmFormat {
        self.format
    }

    fn encode(&self, m: &[f32; 9]) -> EncodedBlob {
        match self.format {
            CtmFormat::DrmCtm => {
                EncodedBlob::DrmCtm(drm_ctm_to_bytes(&crate::ikernel_host::color_transform::to_drm_ctm(m)))
            }
            CtmFormat::QcomSdePcc => EncodedBlob::QcomSdePcc(to_qcom_sde_pcc(m).to_bytes()),
        }
    }

    /// Commits CRTC `prop_id = blob_id` atomically: tries `ATOMIC_NONBLOCK` first so idle updates do not stall behind
    /// vblank, falling back to a synchronous commit (`flags = 0`) when a flip is in flight (`EBUSY`) or the driver
    /// rejects non-blocking CRTC-only updates (`EINVAL`). Returns `Ok(used_sync)`.
    fn commit_runtime(&self, ops: &mut impl CtmOps, blob_id: u32) -> std::io::Result<bool> {
        match ops.commit_crtc_ctm(self.crtc, self.prop_id, blob_id, ATOMIC_NONBLOCK) {
            Ok(()) => Ok(false),
            Err(e) if matches!(e.raw_os_error(), Some(libc::EBUSY | libc::EINVAL)) => {
                ops.commit_crtc_ctm(self.crtc, self.prop_id, blob_id, 0).map(|()| true)
            }
            Err(e) => Err(e),
        }
    }

    /// Applies `Some(matrix)` via a new `DRM_MODE_PROP_BLOB` or clears the property back to `0` (identity) on `None`.
    pub(crate) fn apply(&mut self, raw: RawFd, matrix: Option<[f32; 9]>) -> std::io::Result<()> {
        let mut ops = KmsCtmOps(raw);
        let res = self.apply_with(&mut ops, matrix);
        match &res {
            Ok(()) => {
                self.commit_err_logged = false;
            }
            Err(e) => {
                if !self.commit_err_logged {
                    self.commit_err_logged = true;
                    xh_core::loge!(
                        "display: KMS CRTC {} colour matrix ({}) update failed ({}); continuing without hardware colour matrix",
                        self.crtc,
                        self.prop_name,
                        e
                    );
                }
            }
        }
        res
    }

    pub(super) fn apply_with(&mut self, ops: &mut impl CtmOps, matrix: Option<[f32; 9]>) -> std::io::Result<()> {
        match matrix {
            Some(m) => {
                let payload = self.encode(&m);
                if self.active_payload == Some(payload) && self.active_blob.is_some() {
                    return Ok(());
                }
                let new_blob = ops.create_blob(payload.as_bytes())?;
                match self.commit_runtime(ops, new_blob) {
                    Ok(_) => {
                        let prev = self.active_blob.replace(new_blob);
                        self.active_payload = Some(payload);
                        self.needs_sync_reset = true;
                        if let Some(old_id) = prev {
                            ops.destroy_blob(old_id);
                        }
                        Ok(())
                    }
                    Err(e) => {
                        ops.destroy_blob(new_blob);
                        Err(e)
                    }
                }
            }
            None => {
                if self.active_blob.is_none() && self.active_payload.is_none() {
                    return Ok(());
                }
                let used_sync = self.commit_runtime(ops, 0)?;
                let prev = self.active_blob.take();
                self.active_payload = None;
                if used_sync {
                    self.needs_sync_reset = false;
                }
                if let Some(old_id) = prev {
                    ops.destroy_blob(old_id);
                }
                Ok(())
            }
        }
    }

    /// Always resets the CRTC colour-matrix property to `0` (identity / disabled) and destroys any held blob during
    /// `display::close()` before `DROP_MASTER`, so One UI never inherits a warm tint.
    ///
    /// During a normal close (`aborted == false`), commits `blob_id = 0` synchronously (`flags = 0`) so hardware
    /// finishes latching identity before `DROP_MASTER`. If KMS already aborted (`aborted == true`), only issues a
    /// best-effort `ATOMIC_NONBLOCK` reset when a colour matrix was active/unconfirmed so return to One UI can never
    /// hang, while still destroying any held blob unconditionally.
    pub(crate) fn reset_on_close(&mut self, raw: RawFd, aborted: bool) {
        let mut ops = KmsCtmOps(raw);
        if let Err(e) = self.reset_on_close_with(&mut ops, aborted) {
            xh_core::loge!(
                "display: KMS CRTC {} colour matrix ({}) reset failed before DROP_MASTER: {}",
                self.crtc,
                self.prop_name,
                e
            );
        }
    }

    pub(super) fn reset_on_close_with(&mut self, ops: &mut impl CtmOps, aborted: bool) -> std::io::Result<()> {
        let prev = self.active_blob.take();
        let was_active = prev.is_some() || self.needs_sync_reset;
        self.active_payload = None;
        self.needs_sync_reset = false;
        let res = if !aborted {
            ops.commit_crtc_ctm(self.crtc, self.prop_id, 0, 0)
        } else if was_active {
            ops.commit_crtc_ctm(self.crtc, self.prop_id, 0, ATOMIC_NONBLOCK)
        } else {
            Ok(())
        };
        if let Some(old_id) = prev {
            ops.destroy_blob(old_id);
        }
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, VecDeque};

    #[derive(Debug, PartialEq, Eq)]
    enum Op {
        Create { id: u32, data: Vec<u8> },
        Commit { crtc: u32, prop_id: u32, blob_id: u32, flags: u32 },
        Destroy { id: u32 },
    }

    struct MockCtmOps {
        next_blob: u32,
        live_blobs: BTreeMap<u32, Vec<u8>>,
        ops: Vec<Op>,
        create_results: VecDeque<std::io::Result<()>>,
        commit_results: VecDeque<std::io::Result<()>>,
        double_destroys: usize,
    }

    impl MockCtmOps {
        fn new() -> Self {
            Self {
                next_blob: 100,
                live_blobs: BTreeMap::new(),
                ops: Vec::new(),
                create_results: VecDeque::new(),
                commit_results: VecDeque::new(),
                double_destroys: 0,
            }
        }
    }

    impl CtmOps for MockCtmOps {
        fn create_blob(&mut self, data: &[u8]) -> std::io::Result<u32> {
            if let Some(res) = self.create_results.pop_front() {
                res?;
            }
            let id = self.next_blob;
            self.next_blob += 1;
            let owned = data.to_vec();
            self.live_blobs.insert(id, owned.clone());
            self.ops.push(Op::Create { id, data: owned });
            Ok(id)
        }

        fn destroy_blob(&mut self, blob_id: u32) {
            if self.live_blobs.remove(&blob_id).is_none() {
                self.double_destroys += 1;
            }
            self.ops.push(Op::Destroy { id: blob_id });
        }

        fn commit_crtc_ctm(&mut self, crtc: u32, prop_id: u32, blob_id: u32, flags: u32) -> std::io::Result<()> {
            self.ops.push(Op::Commit { crtc, prop_id, blob_id, flags });
            if let Some(res) = self.commit_results.pop_front() {
                res?;
            }
            Ok(())
        }
    }

    #[test]
    fn drm_msm_pcc_layout_matches_qualcomm_uapi() {
        assert_eq!(std::mem::size_of::<DrmMsmPccCoeff>(), 32);
        assert_eq!(std::mem::size_of::<DrmMsmPcc>(), 144);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, flags), 0);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, r), 8);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, g), 40);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, b), 72);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, r_rr), 104);
        assert_eq!(std::mem::offset_of!(DrmMsmPcc, b_bb), 136);

        // Verify byte serialization aligns with every field offset and zeroes tail padding.
        let pcc = DrmMsmPcc {
            flags: 0x1122_3344_5566_7788,
            r: DrmMsmPccCoeff { c: 1, r: 2, g: 3, b: 4, rg: 5, gb: 6, rb: 7, rgb: 8 },
            g: DrmMsmPccCoeff { c: 11, r: 12, g: 13, b: 14, rg: 15, gb: 16, rb: 17, rgb: 18 },
            b: DrmMsmPccCoeff { c: 21, r: 22, g: 23, b: 24, rg: 25, gb: 26, rb: 27, rgb: 28 },
            r_rr: 31,
            r_gg: 32,
            r_bb: 33,
            g_rr: 34,
            g_gg: 35,
            g_bb: 36,
            b_rr: 37,
            b_gg: 38,
            b_bb: 39,
        };
        let bytes = pcc.to_bytes();
        assert_eq!(bytes.len(), 144);
        let read_u32 = |off: usize| u32::from_ne_bytes(bytes[off..off + 4].try_into().unwrap());
        assert_eq!(u64::from_ne_bytes(bytes[0..8].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(read_u32(std::mem::offset_of!(DrmMsmPcc, r) + std::mem::offset_of!(DrmMsmPccCoeff, r)), 2);
        assert_eq!(read_u32(std::mem::offset_of!(DrmMsmPcc, g) + std::mem::offset_of!(DrmMsmPccCoeff, g)), 13);
        assert_eq!(read_u32(std::mem::offset_of!(DrmMsmPcc, b) + std::mem::offset_of!(DrmMsmPccCoeff, b)), 24);
        assert_eq!(read_u32(std::mem::offset_of!(DrmMsmPcc, r_rr)), 31);
        assert_eq!(read_u32(std::mem::offset_of!(DrmMsmPcc, b_bb)), 39);
        assert_eq!(&bytes[140..144], &[0, 0, 0, 0], "tail padding must be zeroed");
    }

    #[test]
    fn qcom_sde_pcc_s3_15_encoding_handles_identity_night_shift_negative_and_clamping() {
        const ONE: u32 = 0x8000;

        // 1. Identity -> diagonal = 0x8000, all other terms = 0.
        let id = to_qcom_sde_pcc(&crate::ikernel_host::color_transform::IDENTITY);
        assert_eq!(id.flags, 0);
        assert_eq!(id.r, DrmMsmPccCoeff { r: ONE, ..Default::default() });
        assert_eq!(id.g, DrmMsmPccCoeff { g: ONE, ..Default::default() });
        assert_eq!(id.b, DrmMsmPccCoeff { b: ONE, ..Default::default() });
        assert_eq!([id.r_rr, id.r_gg, id.r_bb, id.g_rr, id.g_gg, id.g_bb, id.b_rr, id.b_gg, id.b_bb], [0; 9]);

        // 2. Warm Night Shift matrix.
        let warm = [1.0f32, 0.0, 0.0, 0.0, 0.875, 0.0, 0.0, 0.0, 0.625];
        let pcc = to_qcom_sde_pcc(&warm);
        assert_eq!(pcc.r.r, 0x8000);
        assert_eq!(pcc.g.g, 28_672); // 0.875 * 32768
        assert_eq!(pcc.b.b, 20_480); // 0.625 * 32768
        assert_eq!(pcc.r.c, 0);
        assert_eq!(pcc.r.g, 0);
        assert_eq!(pcc.r.b, 0);

        // 3. Negative off-diagonal two's complement (-0.5 -> -16384i32 as u32 = 0xffff_c000, -0.0 -> 0).
        let neg = [1.0f32, -0.5, -0.0, 0.25, 0.75, -0.125, -0.25, 0.0, 1.0];
        let pcc = to_qcom_sde_pcc(&neg);
        assert_eq!(pcc.r.r, ONE);
        assert_eq!(pcc.r.g, (-16_384i32) as u32);
        assert_eq!(pcc.r.b, 0, "-0.0 must encode to 0");
        assert_eq!(pcc.g.r, 8_192);
        assert_eq!(pcc.g.g, 24_576);
        assert_eq!(pcc.g.b, (-4_096i32) as u32);
        assert_eq!(pcc.b.r, (-8_192i32) as u32);
        assert_eq!(pcc.b.b, ONE);

        // 4. NaN / ±Inf fall back to identity; finite out-of-range clamps to 18-bit signed [-131071, 131071].
        let extreme = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 10.0, 4.0, -4.0, -100.0, f32::NAN, f32::INFINITY];
        let pcc = to_qcom_sde_pcc(&extreme);
        assert_eq!(pcc.r.r, ONE, "diagonal NaN falls back to identity 1.0");
        assert_eq!(pcc.r.g, 0, "off-diagonal +Inf falls back to identity 0.0");
        assert_eq!(pcc.r.b, 0, "off-diagonal -Inf falls back to identity 0.0");
        assert_eq!(pcc.g.r, 131_071u32, "10.0 clamps to +131071");
        assert_eq!(pcc.g.g, 131_071u32, "4.0 clamps to +131071");
        assert_eq!(pcc.g.b, (-131_071i32) as u32, "-4.0 clamps to -131071");
        assert_eq!(pcc.b.r, (-131_071i32) as u32, "-100.0 clamps to -131071");
        assert_eq!(pcc.b.g, 0, "off-diagonal NaN falls back to identity 0.0");
        assert_eq!(pcc.b.b, ONE, "diagonal +Inf falls back to identity 1.0");
    }

    #[test]
    fn discovery_requires_writable_blob_and_prioritizes_ctm_over_qcom_pcc() {
        assert!(is_valid_blob_prop(55, PROP_BLOB, "CTM", "CTM"));
        assert!(is_valid_blob_prop(55, PROP_BLOB | 0x8000_0000, "CTM", "CTM"));
        assert!(!is_valid_blob_prop(0, PROP_BLOB, "CTM", "CTM"));
        assert!(!is_valid_blob_prop(55, PROP_BLOB, "GAMMA_LUT", "CTM"));
        assert!(!is_valid_blob_prop(55, PROP_RANGE, "CTM", "CTM"));
        assert!(!is_valid_blob_prop(55, PROP_BLOB | PROP_IMMUTABLE, "CTM", "CTM"));
        assert!(is_valid_blob_prop(88, PROP_BLOB, "SDE_DSPP_PCC_V4", "SDE_DSPP_PCC_V4"));
        assert!(!is_valid_blob_prop(88, PROP_BLOB | PROP_IMMUTABLE, "SDE_DSPP_PCC_V4", "SDE_DSPP_PCC_V4"));
        assert!(!is_valid_blob_prop(88, PROP_RANGE, "SDE_DSPP_PCC_V4", "SDE_DSPP_PCC_V4"));

        // Missing CTM and PCC on CRTC degrades cleanly to None.
        let without_ctm = vec![(10, 1, "ACTIVE".to_owned()), (11, 2, "MODE_ID".to_owned())];
        assert!(discover_with(41, &without_ctm, |_| Some((PROP_BLOB, "CTM".to_owned()))).is_none());

        // Immutable CTM alone is rejected cleanly.
        let with_ctm = vec![(10, 1, "ACTIVE".to_owned()), (77, 0, "CTM".to_owned())];
        assert!(discover_with(41, &with_ctm, |id| {
            assert_eq!(id, 77);
            Some((PROP_BLOB | PROP_IMMUTABLE, "CTM".to_owned()))
        })
        .is_none());

        // Writable blob CTM is discovered cleanly and wins over SDE_DSPP_PCC_V4 when both exist.
        let with_both =
            vec![(10, 1, "ACTIVE".to_owned()), (88, 0, "SDE_DSPP_PCC_V4".to_owned()), (77, 0, "CTM".to_owned())];
        let state = discover_with(41, &with_both, |id| match id {
            77 => Some((PROP_BLOB, "CTM".to_owned())),
            88 => Some((PROP_BLOB, "SDE_DSPP_PCC_V4".to_owned())),
            _ => None,
        })
        .expect("writable CTM blob must win over SDE_DSPP_PCC_V4");
        assert_eq!(state.crtc, 41);
        assert_eq!(state.prop_id(), 77);
        assert_eq!(state.prop_name(), "CTM");
        assert_eq!(state.format(), CtmFormat::DrmCtm);
        assert_eq!(state.active_blob, None);

        // If CTM is immutable/invalid, falls back to writable SDE_DSPP_PCC_V4.
        let state = discover_with(41, &with_both, |id| match id {
            77 => Some((PROP_BLOB | PROP_IMMUTABLE, "CTM".to_owned())),
            88 => Some((PROP_BLOB, "SDE_DSPP_PCC_V4".to_owned())),
            _ => None,
        })
        .expect("fallback to writable SDE_DSPP_PCC_V4 when CTM is immutable");
        assert_eq!(state.prop_id(), 88);
        assert_eq!(state.prop_name(), "SDE_DSPP_PCC_V4");
        assert_eq!(state.format(), CtmFormat::QcomSdePcc);

        // Descending version priority: V5 > V4 > V3 when CTM is absent.
        let pcc_v5_v4 = vec![(88, 0, "SDE_DSPP_PCC_V4".to_owned()), (89, 0, "SDE_DSPP_PCC_V5".to_owned())];
        let s_v5 = discover_with(181, &pcc_v5_v4, |id| match id {
            89 => Some((PROP_BLOB, "SDE_DSPP_PCC_V5".to_owned())),
            88 => Some((PROP_BLOB, "SDE_DSPP_PCC_V4".to_owned())),
            _ => None,
        })
        .expect("V5 must be discovered");
        assert_eq!(s_v5.prop_id(), 89);
        assert_eq!(s_v5.prop_name(), "SDE_DSPP_PCC_V5");
        assert_eq!(s_v5.format(), CtmFormat::QcomSdePcc);

        let pcc_v4 = vec![(88, 0, "SDE_DSPP_PCC_V4".to_owned())];
        let s_v4 = discover_with(181, &pcc_v4, |id| {
            assert_eq!(id, 88);
            Some((PROP_BLOB, "SDE_DSPP_PCC_V4".to_owned()))
        })
        .expect("V4 must be discovered");
        assert_eq!(s_v4.prop_id(), 88);
        assert_eq!(s_v4.prop_name(), "SDE_DSPP_PCC_V4");
        assert_eq!(s_v4.format(), CtmFormat::QcomSdePcc);

        let pcc_v3 = vec![(87, 0, "SDE_DSPP_PCC_V3".to_owned())];
        let s_v3 = discover_with(181, &pcc_v3, |id| {
            assert_eq!(id, 87);
            Some((PROP_BLOB, "SDE_DSPP_PCC_V3".to_owned()))
        })
        .expect("V3 must be discovered");
        assert_eq!(s_v3.prop_id(), 87);
        assert_eq!(s_v3.prop_name(), "SDE_DSPP_PCC_V3");
        assert_eq!(s_v3.format(), CtmFormat::QcomSdePcc);

        // Immutable or non-blob PCC is rejected cleanly.
        assert!(
            discover_with(181, &pcc_v4, |_| Some((PROP_BLOB | PROP_IMMUTABLE, "SDE_DSPP_PCC_V4".to_owned()))).is_none()
        );
        assert!(discover_with(181, &pcc_v4, |_| Some((PROP_RANGE, "SDE_DSPP_PCC_V4".to_owned()))).is_none());

        // Diagnostic helper collects color/pcc/ctm/gamma properties only.
        let mixed = vec![
            (1, 0, "ACTIVE".to_owned()),
            (2, 0, "SDE_DSPP_GC_V1".to_owned()),
            (3, 0, "SDE_DSPP_PCC_V6".to_owned()),
            (4, 0, "GAMMA_LUT".to_owned()),
            (5, 0, "COLOR_RANGE".to_owned()),
        ];
        assert_eq!(diagnostic_color_props(&mixed), vec!["SDE_DSPP_PCC_V6", "GAMMA_LUT", "COLOR_RANGE"]);
    }

    #[test]
    fn blob_lifecycle_commits_replaces_dedups_and_destroys_without_leaks() {
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();

        let warm1 = [1.0f32, 0.0, 0.0, 0.0, 0.88, 0.0, 0.0, 0.0, 0.62];
        let warm2 = [1.0f32, 0.0, 0.0, 0.0, 0.80, 0.0, 0.0, 0.0, 0.50];
        let ctm1 = drm_ctm_to_bytes(&crate::ikernel_host::color_transform::to_drm_ctm(&warm1)).to_vec();
        let ctm2 = drm_ctm_to_bytes(&crate::ikernel_host::color_transform::to_drm_ctm(&warm2)).to_vec();
        assert_eq!(ctm1.len(), 72);

        // Initial neutral is a no-op.
        ctm.apply_with(&mut ops, None).unwrap();
        assert!(ops.ops.is_empty());

        // 1. Apply warm1 -> creates blob 100, commits it, holds it.
        ctm.apply_with(&mut ops, Some(warm1)).unwrap();
        assert_eq!(ctm.active_blob, Some(100));
        assert_eq!(ops.live_blobs.len(), 1);
        assert_eq!(ops.live_blobs[&100], ctm1);
        assert_eq!(
            ops.ops,
            vec![
                Op::Create { id: 100, data: ctm1 },
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 100, flags: ATOMIC_NONBLOCK },
            ]
        );

        // 2. Re-applying identical warm1 is deduplicated (zero extra ioctls or blobs).
        ops.ops.clear();
        ctm.apply_with(&mut ops, Some(warm1)).unwrap();
        assert!(ops.ops.is_empty());
        assert_eq!(ctm.active_blob, Some(100));

        // 3. Apply warm2 -> creates blob 101, commits 101, THEN destroys previous blob 100.
        ctm.apply_with(&mut ops, Some(warm2)).unwrap();
        assert_eq!(ctm.active_blob, Some(101));
        assert_eq!(ops.live_blobs.len(), 1);
        assert_eq!(ops.live_blobs[&101], ctm2);
        assert_eq!(
            ops.ops,
            vec![
                Op::Create { id: 101, data: ctm2 },
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 101, flags: ATOMIC_NONBLOCK },
                Op::Destroy { id: 100 },
            ]
        );

        // 4. Reset to None -> commits CTM = 0, THEN destroys blob 101.
        ops.ops.clear();
        ctm.apply_with(&mut ops, None).unwrap();
        assert_eq!(ctm.active_blob, None);
        assert!(ops.live_blobs.is_empty(), "all blobs must be destroyed on reset");
        assert_eq!(
            ops.ops,
            vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: ATOMIC_NONBLOCK }, Op::Destroy { id: 101 },]
        );

        // 5. Redundant None does not issue another commit.
        ops.ops.clear();
        ctm.apply_with(&mut ops, None).unwrap();
        assert!(ops.ops.is_empty());
        assert_eq!(ops.double_destroys, 0);
    }

    #[test]
    fn qcom_sde_pcc_full_lifecycle_dedups_and_resets_sync_on_close() {
        let mut pcc = CtmState::new(181, 215, "SDE_DSPP_PCC_V4", CtmFormat::QcomSdePcc);
        let mut ops = MockCtmOps::new();

        let warm1 = [1.0f32, 0.0, 0.0, 0.0, 0.88, 0.0, 0.0, 0.0, 0.62];
        let warm2 = [1.0f32, 0.0, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 0.50];
        let payload1 = to_qcom_sde_pcc(&warm1).to_bytes().to_vec();
        let payload2 = to_qcom_sde_pcc(&warm2).to_bytes().to_vec();
        assert_eq!(payload1.len(), 144);
        assert_eq!(payload2.len(), 144);

        // 1. Apply warm1 -> creates 144-byte PCC blob 100 and commits it atomically.
        pcc.apply_with(&mut ops, Some(warm1)).unwrap();
        assert_eq!(pcc.active_blob, Some(100));
        assert_eq!(ops.live_blobs[&100], payload1);
        assert_eq!(
            ops.ops,
            vec![
                Op::Create { id: 100, data: payload1 },
                Op::Commit { crtc: 181, prop_id: 215, blob_id: 100, flags: ATOMIC_NONBLOCK },
            ]
        );

        // 2. Identical matrix is deduplicated (zero extra blobs/commits).
        ops.ops.clear();
        pcc.apply_with(&mut ops, Some(warm1)).unwrap();
        assert!(ops.ops.is_empty());

        // 3. Updated matrix replaces blob 100 with 101 and destroys 100 only after commit succeeds.
        pcc.apply_with(&mut ops, Some(warm2)).unwrap();
        assert_eq!(pcc.active_blob, Some(101));
        assert_eq!(ops.live_blobs.len(), 1);
        assert_eq!(ops.live_blobs[&101], payload2);
        assert_eq!(
            ops.ops,
            vec![
                Op::Create { id: 101, data: payload2 },
                Op::Commit { crtc: 181, prop_id: 215, blob_id: 101, flags: ATOMIC_NONBLOCK },
                Op::Destroy { id: 100 },
            ]
        );

        // 4. Close commits blob_id = 0 synchronously (flags = 0) before DROP_MASTER and destroys blob 101.
        ops.ops.clear();
        pcc.reset_on_close_with(&mut ops, false).unwrap();
        assert_eq!(pcc.active_blob, None);
        assert!(ops.live_blobs.is_empty());
        assert_eq!(ops.double_destroys, 0);
        assert_eq!(
            ops.ops,
            vec![Op::Commit { crtc: 181, prop_id: 215, blob_id: 0, flags: 0 }, Op::Destroy { id: 101 },]
        );
    }

    #[test]
    fn runtime_commit_falls_back_to_sync_on_ebusy_and_einval() {
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        let warm1 = [1.0f32, 0.0, 0.0, 0.0, 0.85, 0.0, 0.0, 0.0, 0.55];
        let warm2 = [1.0f32, 0.0, 0.0, 0.0, 0.78, 0.0, 0.0, 0.0, 0.45];

        // EBUSY on ATOMIC_NONBLOCK falls back to synchronous commit (flags = 0).
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EBUSY)));
        ops.commit_results.push_back(Ok(()));
        ctm.apply_with(&mut ops, Some(warm1)).unwrap();
        assert_eq!(ctm.active_blob, Some(100));
        assert_eq!(
            ops.ops[1..],
            [
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 100, flags: ATOMIC_NONBLOCK },
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 100, flags: 0 },
            ]
        );

        // EINVAL on ATOMIC_NONBLOCK falls back to synchronous commit and destroys previous blob.
        ops.ops.clear();
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EINVAL)));
        ops.commit_results.push_back(Ok(()));
        ctm.apply_with(&mut ops, Some(warm2)).unwrap();
        assert_eq!(ctm.active_blob, Some(101));
        assert_eq!(
            ops.ops[1..],
            [
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 101, flags: ATOMIC_NONBLOCK },
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 101, flags: 0 },
                Op::Destroy { id: 100 },
            ]
        );

        // Sync fallback on None clears needs_sync_reset and destroys blob 101.
        ops.ops.clear();
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EBUSY)));
        ops.commit_results.push_back(Ok(()));
        ctm.apply_with(&mut ops, None).unwrap();
        assert_eq!(ctm.active_blob, None);
        assert!(!ctm.needs_sync_reset);
        assert!(ops.live_blobs.is_empty());
        assert_eq!(ops.double_destroys, 0);
    }

    #[test]
    fn failed_commit_destroys_new_blob_and_preserves_existing_active_blob() {
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        let warm1 = [1.0f32, 0.0, 0.0, 0.0, 0.88, 0.0, 0.0, 0.0, 0.62];
        let warm2 = [1.0f32, 0.0, 0.0, 0.0, 0.75, 0.0, 0.0, 0.0, 0.40];

        ctm.apply_with(&mut ops, Some(warm1)).unwrap();
        assert_eq!(ctm.active_blob, Some(100));
        ops.ops.clear();

        // Permanent commit error (EIO): new blob 101 must be destroyed immediately, blob 100 stays held.
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EIO)));
        assert!(ctm.apply_with(&mut ops, Some(warm2)).is_err());
        assert_eq!(ctm.active_blob, Some(100));
        assert_eq!(ops.live_blobs.keys().copied().collect::<Vec<_>>(), vec![100]);
        assert_eq!(
            ops.ops,
            vec![
                Op::Create {
                    id: 101,
                    data: drm_ctm_to_bytes(&crate::ikernel_host::color_transform::to_drm_ctm(&warm2)).to_vec(),
                },
                Op::Commit { crtc: 41, prop_id: 77, blob_id: 101, flags: ATOMIC_NONBLOCK },
                Op::Destroy { id: 101 },
            ]
        );

        // Failed create_blob leaves active blob 100 intact.
        ops.ops.clear();
        ops.create_results.push_back(Err(std::io::Error::from_raw_os_error(libc::ENOMEM)));
        assert!(ctm.apply_with(&mut ops, Some(warm2)).is_err());
        assert_eq!(ctm.active_blob, Some(100));
        assert_eq!(ops.live_blobs.keys().copied().collect::<Vec<_>>(), vec![100]);

        // Failed None commit retains blob 100 so close() still retries and cleans it up.
        ops.ops.clear();
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EIO)));
        assert!(ctm.apply_with(&mut ops, None).is_err());
        assert_eq!(ctm.active_blob, Some(100));
        assert_eq!(ops.live_blobs.keys().copied().collect::<Vec<_>>(), vec![100]);
        assert_eq!(ops.double_destroys, 0);
    }

    #[test]
    fn reset_on_close_always_commits_identity_and_destroys_held_blob() {
        let warm = [1.0f32, 0.0, 0.0, 0.0, 0.84, 0.0, 0.0, 0.0, 0.52];

        // 1. Normal close while Night Shift is active: synchronous CTM = 0, then destroy held blob.
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.apply_with(&mut ops, Some(warm)).unwrap();
        ops.ops.clear();
        ctm.reset_on_close_with(&mut ops, false).unwrap();
        assert_eq!(ctm.active_blob, None);
        assert!(ops.live_blobs.is_empty());
        assert_eq!(ops.ops, vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: 0 }, Op::Destroy { id: 100 },]);

        // Double close never double-destroys.
        ops.ops.clear();
        ctm.reset_on_close_with(&mut ops, false).unwrap();
        assert_eq!(ops.ops, vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: 0 }]);
        assert_eq!(ops.double_destroys, 0);

        // 2. Even if close commit returns an error, held blob is STILL destroyed (zero leak).
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.apply_with(&mut ops, Some(warm)).unwrap();
        ops.ops.clear();
        ops.commit_results.push_back(Err(std::io::Error::from_raw_os_error(libc::EIO)));
        assert!(ctm.reset_on_close_with(&mut ops, false).is_err());
        assert_eq!(ctm.active_blob, None);
        assert!(ops.live_blobs.is_empty(), "held blob must be destroyed even when close commit fails");
        assert_eq!(ops.double_destroys, 0);

        // 3. Normal close after non-blocking None still issues synchronous CTM = 0 before DROP_MASTER.
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.apply_with(&mut ops, Some(warm)).unwrap();
        ctm.apply_with(&mut ops, None).unwrap();
        ops.ops.clear();
        ctm.reset_on_close_with(&mut ops, false).unwrap();
        assert_eq!(ops.ops, vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: 0 }]);
        assert!(ops.live_blobs.is_empty());

        // 4. Normal close on untouched CRTC still commits synchronous CTM = 0.
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.reset_on_close_with(&mut ops, false).unwrap();
        assert_eq!(ops.ops, vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: 0 }]);

        // 5. Aborted close with active blob uses non-blocking reset (never blocks return to One UI) and destroys blob.
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.apply_with(&mut ops, Some(warm)).unwrap();
        ops.ops.clear();
        ctm.reset_on_close_with(&mut ops, true).unwrap();
        assert_eq!(ctm.active_blob, None);
        assert!(ops.live_blobs.is_empty());
        assert_eq!(
            ops.ops,
            vec![Op::Commit { crtc: 41, prop_id: 77, blob_id: 0, flags: ATOMIC_NONBLOCK }, Op::Destroy { id: 100 },]
        );

        // 6. Aborted close when CTM was never touched issues zero ioctls.
        let mut ctm = CtmState::new(41, 77, "CTM", CtmFormat::DrmCtm);
        let mut ops = MockCtmOps::new();
        ctm.reset_on_close_with(&mut ops, true).unwrap();
        assert!(ops.ops.is_empty());
        assert_eq!(ops.double_destroys, 0);
    }
}
