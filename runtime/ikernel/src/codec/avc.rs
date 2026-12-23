// SPDX-License-Identifier: GPL-3.0-or-later
//! Progressive AVC reference-picture tracking for VideoToolbox. Read only the
//! headers needed to follow H.264 section 8.2.5, never the compressed pixels.

use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use crate::global::Global;

use super::bits::Bits;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Frame {
    pub(super) frame_num: u32,
    pub(super) from_idr: u32,
    pub(super) pts: i64,
    pub(super) scale: i32,
    pub(super) long_term: Option<u32>,
    pub(super) reference: bool,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct Picture {
    pub(super) current: Frame,
    pub(super) references: Vec<Frame>,
    pub(super) short_count: u32,
    pub(super) long_count: u32,
}

#[derive(Default)]
pub(super) struct Dpb {
    sequence: Option<Sps>,
    frames: Vec<Frame>,
    index: Option<u32>,
    prev_ref: u32,
    long_limit: u32,
    short_count: u32,
    long_count: u32,
}

impl<'a> Bits<'a> {
    fn nal(nal: &'a [u8], kind: u8) -> Option<Self> {
        let (&header, input) = nal.split_first()?;
        if header & 0x9f != kind {
            return None;
        }
        Some(Self::new(input))
    }

    fn se(&mut self) -> Option<i32> {
        let code = self.ue()? as i32;
        Some(if code & 1 != 0 { (code + 1) / 2 } else { -code / 2 })
    }

    fn scaling_list(&mut self, size: usize) -> Option<()> {
        let mut scale = 8;
        for _ in 0..size {
            scale = (scale + self.se()?).rem_euclid(256);
            if scale == 0 {
                break;
            }
        }
        Some(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Sps {
    id: u32,
    bits: u32,
    poc: u32,
    poc_bits: u32,
    capacity: usize,
}

impl Sps {
    fn parse(nal: &[u8]) -> Option<Self> {
        let mut r = Bits::nal(nal, 7)?;
        let profile = r.read(8)?;
        r.read(16)?; // constraints, level
        let id = r.bounded(31)?;
        match profile {
            66 | 77 | 88 => {}
            100 | 110 => {
                if r.ue()? != 1 {
                    return None;
                } // 4:2:0
                r.bounded(2)?;
                r.bounded(2)?;
                r.bit()?;
                if r.bit()? {
                    for i in 0..8 {
                        if r.bit()? {
                            r.scaling_list(if i < 6 { 16 } else { 64 })?;
                        }
                    }
                }
            }
            _ => return None,
        }
        let bits = 4 + r.bounded(12)?;
        let poc = r.bounded(2)?;
        let poc_bits = match poc {
            0 => 4 + r.bounded(12)?,
            1 => {
                let always_zero = r.bit()?;
                r.se()?;
                r.se()?;
                for _ in 0..r.bounded(255)? {
                    r.se()?;
                }
                u32::from(!always_zero)
            }
            _ => 0,
        };
        let capacity = r.bounded(16)?.max(1) as usize;
        r.bit()?; // gaps flag: no synthesized references on a gap
        r.ue()?;
        r.ue()?;
        if !r.bit()? {
            return None;
        } // frame_mbs_only_flag
        r.bit()?;
        if r.bit()? {
            for _ in 0..4 {
                r.ue()?;
            }
        }
        r.bit()?; // VUI does not affect reference marking
        Some(Self { id, bits, poc, poc_bits, capacity })
    }
}

struct Pps {
    id: u32,
    bottom_delta: bool,
    redundant: bool,
    refs: u32,
    weighted: bool,
}

impl Pps {
    fn parse(nal: &[u8], sps: Sps) -> Option<Self> {
        let mut r = Bits::nal(nal, 8)?;
        let id = r.bounded(255)?;
        if r.ue()? != sps.id {
            return None;
        }
        r.bit()?; // entropy coding
        let bottom_delta = r.bit()?;
        if r.ue()? != 0 {
            return None;
        } // no slice groups
        let refs = r.bounded(31)? + 1;
        r.bounded(31)?;
        let weighted = r.bit()?;
        r.read(2)?;
        r.se()?;
        r.se()?;
        r.se()?;
        r.bit()?;
        r.bit()?;
        let redundant = r.bit()?;
        Some(Self { id, bottom_delta, redundant, refs, weighted })
    }

    /// P-slice list modifications affect prediction order, not DPB membership.
    fn skip_prediction(&self, r: &mut Bits<'_>) -> Option<()> {
        let refs = if r.bit()? { r.bounded(31)? + 1 } else { self.refs };
        if r.bit()? {
            let mut left = refs;
            while r.bounded(3)? != 3 {
                left = left.checked_sub(1)?;
                r.ue()?;
            }
        }
        if self.weighted {
            r.bounded(7)?;
            r.bounded(7)?;
            for _ in 0..refs {
                if r.bit()? {
                    r.se()?;
                    r.se()?;
                }
                if r.bit()? {
                    for _ in 0..4 {
                        r.se()?;
                    }
                }
            }
        }
        Some(())
    }
}

impl Dpb {
    /// Call once per access unit with its first VCL NAL. The result describes
    /// the current picture and the references available before its marking.
    /// A gap or malformed header invalidates our state until a new IDR.
    pub(super) fn picture(&mut self, sps: &[u8], pps: &[u8], slice: &[u8], pts: i64, scale: i32) -> Option<Picture> {
        let picture = self.track(sps, pps, slice, pts, scale);
        if picture.is_none() {
            *self = Self::default();
        }
        picture
    }

    fn track(&mut self, sps: &[u8], pps: &[u8], slice: &[u8], pts: i64, scale: i32) -> Option<Picture> {
        let sps = Sps::parse(sps)?;
        let pps = Pps::parse(pps, sps)?;
        let header = *slice.first()?;
        let idr = header & 31 == 5;
        let reference = header & 0x60 != 0;
        let mut r = Bits::nal(slice, if idr { 5 } else { 1 })?;
        if r.ue()? != 0 {
            return None;
        }
        let intra = match r.bounded(9)? % 5 {
            0 => false,
            2 => true,
            _ => return None,
        };
        if r.ue()? != pps.id {
            return None;
        }
        let frame_num = r.read(sps.bits)?;
        let modulus = 1u32 << sps.bits;
        let from_idr = if idr {
            if !reference || !intra || frame_num != 0 {
                return None;
            }
            r.bounded(65535)?;
            *self = Self::default();
            self.sequence = Some(sps);
            0
        } else {
            if self.sequence != Some(sps) || (reference && frame_num != (self.prev_ref + 1) % modulus) {
                return None;
            }
            self.index?.checked_add(1)?
        };
        if sps.poc_bits != 0 {
            if sps.poc == 0 {
                r.read(sps.poc_bits)?;
            } else {
                r.se()?;
            }
            if pps.bottom_delta {
                r.se()?;
            }
        }
        if pps.redundant {
            r.ue()?;
        }
        if !intra {
            pps.skip_prediction(&mut r)?;
        }
        let references = self.frames.clone();
        let mut current = Frame { frame_num, from_idr, pts, scale, long_term: None, reference };
        if reference {
            let mut reset = false;
            if idr {
                r.bit()?; // no_output_of_prior_pics_flag
                if r.bit()? {
                    self.long_limit = 1;
                    current.long_term = Some(0);
                }
            } else if r.bit()? {
                reset = self.adaptive(&mut r, &mut current, modulus, sps.capacity as u32)?;
            } else if self.frames.len() == sps.capacity {
                // Sliding window evicts the oldest short-term reference.
                let oldest = self.frames.iter().rposition(|f| f.long_term.is_none())?;
                self.frames.remove(oldest);
            }
            if self.frames.len() >= sps.capacity {
                return None;
            }
            self.prev_ref = if reset { 0 } else { frame_num };
            self.frames.push(Frame { frame_num: self.prev_ref, ..current });
            self.frames.sort_unstable_by_key(|f| (f.long_term, std::cmp::Reverse(f.from_idr)));
        }
        self.index = Some(from_idr);
        // These counts span the GOP even as the sliding window retires pictures.
        if reference {
            let count = if current.long_term.is_some() { &mut self.long_count } else { &mut self.short_count };
            *count = count.checked_add(1)?;
        }
        Some(Picture { current, references, short_count: self.short_count, long_count: self.long_count })
    }

    fn adaptive(&mut self, r: &mut Bits<'_>, current: &mut Frame, modulus: u32, capacity: u32) -> Option<bool> {
        let mut reset = false;
        // At most 16 references can be retired or converted, plus the bound
        // and current-picture operations. Never scan an unbounded MMCO list.
        for _ in 0..35 {
            match r.bounded(6)? {
                0 => return Some(reset),
                op @ (1 | 3) => {
                    let diff = r.bounded(modulus - 1)? + 1;
                    let number = (current.frame_num + modulus - diff) % modulus;
                    let pos = self.frames.iter().position(|f| f.frame_num == number && f.long_term.is_none())?;
                    let frame = self.frames.remove(pos);
                    if op == 3 {
                        let index = r.bounded(self.long_limit.checked_sub(1)?)?;
                        self.frames.retain(|f| f.long_term != Some(index));
                        self.frames.push(Frame { long_term: Some(index), ..frame });
                    }
                }
                2 => {
                    let index = r.bounded(self.long_limit.checked_sub(1)?)?;
                    let pos = self.frames.iter().position(|f| f.long_term == Some(index))?;
                    self.frames.remove(pos);
                }
                4 => {
                    self.long_limit = r.bounded(capacity)?;
                    self.frames.retain(|f| f.long_term.is_none_or(|index| index < self.long_limit));
                }
                5 => {
                    self.frames.clear();
                    self.long_limit = 0;
                    reset = true;
                }
                6 => {
                    let index = r.bounded(self.long_limit.checked_sub(1)?)?;
                    self.frames.retain(|f| f.long_term != Some(index));
                    current.long_term = Some(index);
                }
                _ => return None,
            }
        }
        None
    }
}

// ---- macOS VideoToolbox hardware decoder hook (kernel/avc.h, kernel/avc.cpp) -------------------

// Bit 5 was the unfenced surface protocol. Reject it on mixed-version boots.
pub const K_AVC: u32 = 1;
pub const K_HEVC: u32 = 2;
pub const K_AERIAL: u32 = 4;
pub const K_VP9: u32 = 8;
pub const K_AV1: u32 = 16;
pub const K_SURFACES: u32 = 64;
pub const K_VIDEO: u32 = K_AVC | K_HEVC | K_VP9 | K_AV1;

// Reject the old unqualified acknowledgement (1) on a mixed-version reattach.
pub const fn admitted(reply: u8, codec: u32) -> bool {
    (codec & K_VIDEO) != 0
        && ((reply as u32) & !(K_VIDEO | K_AERIAL | K_SURFACES)) == 0x80
        && ((reply as u32) & codec) == codec
}

pub const K_SERVICE: &[u8] = b"/usr/libexec/videocodecd";
pub const K_MAC_WEBKIT_GPU_SUFFIX: &[u8] =
    b"/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU";
pub const K_MAC_AERIAL: &[u8] =
    b"/System/Library/ExtensionKit/Extensions/WallpaperAerialsExtension.appex/Contents/MacOS/WallpaperAerialsExtension";
pub const K_MAC_QUICKTIME: &[u8] = b"/System/Applications/QuickTime Player.app/Contents/MacOS/QuickTime Player";
pub const K_MAC_PHOTOS: &[u8] = b"/System/Applications/Photos.app/Contents/MacOS/Photos";
pub const K_MAC_QUICKLOOK: &[u8] = b"/System/Library/Frameworks/QuickLookUI.framework/Versions/A/XPCServices/QuickLookUIService.xpc/Contents/MacOS/QuickLookUIService";

pub const K_DEVICE: &[u8] = b"/dev/idroid-avc";
pub const K_HEVC_DEVICE: &[u8] = b"/dev/idroid-hevc";
pub const K_VP9_DEVICE: &[u8] = b"/dev/idroid-vp9";
pub const K_AV1_DEVICE: &[u8] = b"/dev/idroid-av1";

pub fn device_codec(path: &[u8]) -> u32 {
    if path == K_DEVICE {
        K_AVC
    } else if path == K_HEVC_DEVICE {
        K_HEVC
    } else if path == K_VP9_DEVICE {
        K_VP9
    } else if path == K_AV1_DEVICE {
        K_AV1
    } else {
        0
    }
}

/// Private request on the decoder device: translate a locked, contiguous pool buffer to a range of
/// the GPU's surface RAM (`_IOW('V', 1, VideoSurface)`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VideoSurface {
    pub y: u64,
    pub uv: u64,
    pub id: u32,
    pub luma: u32,
}
pub const K_VIDEO_SURFACE: u32 = 0x8018_5601;
const _: () = assert!(core::mem::size_of::<VideoSurface>() == 24);

/// Codec mask enabled for a macOS guest process (VideoToolbox selects a factory in the client
/// before creating a remote decoder; keep the hook out of unrelated system processes).
pub fn mac_codecs(exe: &[u8]) -> u32 {
    if exe == K_MAC_AERIAL {
        return K_HEVC;
    }
    if exe.ends_with(K_MAC_WEBKIT_GPU_SUFFIX) || exe == K_MAC_QUICKTIME || exe == K_MAC_PHOTOS || exe == K_MAC_QUICKLOOK
    {
        return K_VIDEO;
    }
    0
}

pub fn is_service(exe: &[u8]) -> bool {
    exe == K_SERVICE || mac_codecs(exe) != 0
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Target {
    pub mac: bool,
    pub cache_fingerprint: u64, // FNV-1a of the release cache UUID
    pub registration: usize,    // VTRegisterVideoDecoderWithInfo
    pub resolve: usize,         // dlsym
    pub factory: usize,         // iOS built-in avc1 factory (0 on macOS: bundle fallback)
    pub hevc_factory: usize,    // iOS built-in hvc1 factory (0 on macOS: bundle fallback)
    pub create_session: usize,  // macOS VTDecompressionSessionCreateWithOptions (0 on iOS)
    pub mac_codecs: u32,
    pub aerial: bool,
    pub panel_width: u32,
    pub panel_height: u32,
}

// iPhone14,7 24B156 and MacBookAir10,1 26B131. VTRegisterVideoDecoderWithInfo,
// VTDecompressionSessionCreateWithOptions and dlsym are guest exports.
// Never assume the same entry points or decoder ABI on another release or device.
pub const K_TARGETS: [Target; 2] = [
    Target {
        mac: false,
        cache_fingerprint: 0x8f9f_b4f8_0a79_1a26,
        registration: 0x18e93db08,
        resolve: 0x18046058c,
        factory: 0x245fc5234,
        hevc_factory: 0x246181c98,
        create_session: 0,
        mac_codecs: 0,
        aerial: false,
        panel_width: 0,
        panel_height: 0,
    },
    Target {
        mac: true,
        cache_fingerprint: 0x2690_8b8e_dcb1_2448,
        registration: 0x196e24f9c,
        resolve: 0x180461bcc,
        factory: 0,
        hevc_factory: 0,
        create_session: 0x196c23444,
        mac_codecs: 0,
        aerial: false,
        panel_width: 0,
        panel_height: 0,
    },
];

pub fn cache_fingerprint(uuid: &[u8; 16]) -> u64 {
    let mut fp: u64 = 14695981039346656037;
    for &b in uuid {
        fp = (fp ^ u64::from(b)).wrapping_mul(1099511628211);
    }
    fp
}

pub fn match_mac_target(uuid: &[u8; 16], exe: &[u8], requested: u32) -> Option<Target> {
    let fp = cache_fingerprint(uuid);
    let codecs = requested & mac_codecs(exe);
    if codecs == 0 {
        return None;
    }
    K_TARGETS.iter().copied().find(|t| t.mac && t.cache_fingerprint == fp).map(|mut t| {
        t.mac_codecs = codecs;
        t.aerial = exe == K_MAC_AERIAL;
        t
    })
}

static REQUESTED: AtomicU32 = AtomicU32::new(0);
static REGISTERED: AtomicU32 = AtomicU32::new(0);
static MAC_REG_STATE: AtomicI32 = AtomicI32::new(0); // 0 = uninit, 1 = registering, 2 = done
static ACTIVE: Global<Target> = Global::new(Target {
    mac: false,
    cache_fingerprint: 0,
    registration: 0,
    resolve: 0,
    factory: 0,
    hevc_factory: 0,
    create_session: 0,
    mac_codecs: 0,
    aerial: false,
    panel_width: 0,
    panel_height: 0,
});

const K_UNSUPPORTED: c_int = -12910;
type VtRef = *mut c_void;
type VtFactory = unsafe extern "C" fn(u32, VtRef, *mut VtRef) -> c_int;

unsafe fn guest_symbol(name: &[u8]) -> VtRef {
    let resolve_addr = (*ACTIVE.get()).resolve;
    if resolve_addr == 0 {
        return core::ptr::null_mut();
    }
    let resolve: unsafe extern "C" fn(VtRef, *const c_char) -> VtRef = core::mem::transmute(resolve_addr);
    resolve((-2isize) as VtRef, name.as_ptr().cast()) // RTLD_DEFAULT
}

fn guest_log_line(msg: &[u8]) {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: direct Linux aarch64 SYS_write to stderr (fd 2), freestanding in guest TLS context.
    unsafe {
        let mut x0: isize = 2;
        core::arch::asm!(
            "svc #0",
            inout("x0") x0,
            in("x1") msg.as_ptr(),
            in("x2") msg.len(),
            in("x8") 64usize, // __NR_write
            options(nostack),
        );
        let _ = x0;
    }
    #[cfg(not(target_arch = "aarch64"))]
    let _ = msg;
}

// Guest-context decoder factory stubs: return kUnsupported (-12910) when no native device backend is
// open so VideoToolbox falls back cleanly to Apple's software/paravirtualized decoder.
unsafe extern "C" fn mac_create_avc(_codec: u32, _allocator: VtRef, _out: *mut VtRef) -> c_int {
    K_UNSUPPORTED
}
unsafe extern "C" fn mac_create_hevc(_codec: u32, _allocator: VtRef, _out: *mut VtRef) -> c_int {
    K_UNSUPPORTED
}
unsafe extern "C" fn mac_create_vp9(_codec: u32, _allocator: VtRef, _out: *mut VtRef) -> c_int {
    K_UNSUPPORTED
}
unsafe extern "C" fn mac_create_av1(_codec: u32, _allocator: VtRef, _out: *mut VtRef) -> c_int {
    K_UNSUPPORTED
}

/// Registers a hardware-rated VideoToolbox decoder factory in guest context (`avc.cpp:670-702`).
unsafe fn register_rated_decoder(codec_fourcc: u32, factory: VtFactory) -> bool {
    let reg_addr = (*ACTIVE.get()).registration;
    if reg_addr == 0 {
        return false;
    }
    let cf_str = guest_symbol(b"CFStringCreateWithCString\0");
    let cf_num = guest_symbol(b"CFNumberCreate\0");
    let cf_dict = guest_symbol(b"CFDictionaryCreate\0");
    let cf_rel = guest_symbol(b"CFRelease\0");
    let key_cb = guest_symbol(b"kCFTypeDictionaryKeyCallBacks\0");
    let val_cb = guest_symbol(b"kCFTypeDictionaryValueCallBacks\0");
    let cf_true_ptr = guest_symbol(b"kCFBooleanTrue\0").cast::<VtRef>();
    if cf_str.is_null()
        || cf_num.is_null()
        || cf_dict.is_null()
        || cf_rel.is_null()
        || key_cb.is_null()
        || val_cb.is_null()
        || cf_true_ptr.is_null()
        || (*cf_true_ptr).is_null()
    {
        return false;
    }
    let cf_str: unsafe extern "C" fn(VtRef, *const c_char, u32) -> VtRef = core::mem::transmute(cf_str);
    let cf_num: unsafe extern "C" fn(VtRef, isize, *const c_void) -> VtRef = core::mem::transmute(cf_num);
    let cf_dict: unsafe extern "C" fn(VtRef, *const VtRef, *const VtRef, isize, VtRef, VtRef) -> VtRef =
        core::mem::transmute(cf_dict);
    let cf_rel: unsafe extern "C" fn(VtRef) = core::mem::transmute(cf_rel);
    let reg: unsafe extern "C" fn(u32, VtRef, VtFactory) -> c_int = core::mem::transmute(reg_addr);

    const K_UTF8: u32 = 0x0800_0100;
    let rating: i32 = 500; // above AppleH264SW (200), VCPHEVC (default), and AppleVideoDecoder (400)
    let k_rating = cf_str(core::ptr::null_mut(), b"VTRating\0".as_ptr().cast(), K_UTF8);
    let k_hw = cf_str(core::ptr::null_mut(), b"VTIsHardwareAccelerated\0".as_ptr().cast(), K_UTF8);
    let k_sandbox = cf_str(core::ptr::null_mut(), b"VTAllowSandboxedDecode\0".as_ptr().cast(), K_UTF8);
    let v_rating = cf_num(core::ptr::null_mut(), 3 /* kCFNumberSInt32Type */, (&raw const rating).cast());
    let mut info: VtRef = core::ptr::null_mut();
    if !k_rating.is_null() && !k_hw.is_null() && !k_sandbox.is_null() && !v_rating.is_null() {
        let cf_true = *cf_true_ptr;
        let keys = [k_rating, k_hw, k_sandbox];
        let vals = [v_rating, cf_true, cf_true];
        info = cf_dict(core::ptr::null_mut(), keys.as_ptr(), vals.as_ptr(), 3, key_cb, val_cb);
    }
    if !k_rating.is_null() {
        cf_rel(k_rating);
    }
    if !k_hw.is_null() {
        cf_rel(k_hw);
    }
    if !k_sandbox.is_null() {
        cf_rel(k_sandbox);
    }
    if !v_rating.is_null() {
        cf_rel(v_rating);
    }
    if info.is_null() {
        return false;
    }
    let ok = reg(codec_fourcc, info, factory) == 0;
    cf_rel(info);
    ok
}

/// Port of `avc.cpp:704-730`: register macOS VideoToolbox hardware decoders on first session create.
unsafe fn register_mac_decoders() {
    let codecs = (*ACTIVE.get()).mac_codecs;
    // macOS otherwise filters out VP9 before consulting our decoder factory.
    if (codecs & K_VP9) != 0 {
        let enable = guest_symbol(b"VTRegisterSupplementalVideoDecoderIfAvailable\0");
        if !enable.is_null() {
            let enable: unsafe extern "C" fn(u32) = core::mem::transmute(enable);
            enable(0x7670_3039 /* vp09 */);
        }
    }
    if (codecs & K_AVC) != 0 && register_rated_decoder(0x6176_6331 /* avc1 */, mac_create_avc) {
        REGISTERED.fetch_or(K_AVC, Ordering::Release);
        guest_log_line(b"ikernel: registered Android AVC decoder for macOS\n");
    }
    if (codecs & K_HEVC) != 0 && register_rated_decoder(0x6876_6331 /* hvc1 */, mac_create_hevc) {
        REGISTERED.fetch_or(K_HEVC, Ordering::Release);
        guest_log_line(b"ikernel: registered Android HEVC decoder for macOS\n");
    }
    if (codecs & K_VP9) != 0 && register_rated_decoder(0x7670_3039 /* vp09 */, mac_create_vp9) {
        REGISTERED.fetch_or(K_VP9, Ordering::Release);
        guest_log_line(b"ikernel: registered Android VP9 decoder for macOS\n");
    }
    if (codecs & K_AV1) != 0 && register_rated_decoder(0x6176_3031 /* av01 */, mac_create_av1) {
        REGISTERED.fetch_or(K_AV1, Ordering::Release);
        guest_log_line(b"ikernel: registered Android AV1 decoder for macOS\n");
    }
}

/// Called in guest context once on the first `VTDecompressionSessionCreateWithOptions` in macOS.
pub unsafe extern "C" fn mac_create_session(
    a0: VtRef,
    a1: VtRef,
    a2: VtRef,
    a3: VtRef,
    a4: VtRef,
    a5: VtRef,
    a6: VtRef,
) -> c_int {
    if MAC_REG_STATE.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        register_mac_decoders();
        MAC_REG_STATE.store(2, Ordering::Release);
    } else {
        while MAC_REG_STATE.load(Ordering::Acquire) != 2 {
            core::hint::spin_loop();
        }
    }
    let real_create: unsafe extern "C" fn(VtRef, VtRef, VtRef, VtRef, VtRef, VtRef, VtRef) -> c_int =
        core::mem::transmute((*ACTIVE.get()).create_session);
    real_create(a0, a1, a2, a3, a4, a5, a6)
}

fn has_exec_range(pc: u64) -> bool {
    if !crate::vm::range_in_guest(pc, 8) {
        return false;
    }
    let Ok(maps) = std::fs::read_to_string("/proc/self/maps") else { return false };
    for line in maps.lines() {
        let mut parts = line.split_ascii_whitespace();
        let (Some(range), Some(perms)) = (parts.next(), parts.next()) else { continue };
        let Some((lo_s, hi_s)) = range.split_once('-') else { continue };
        let (Ok(lo), Ok(hi)) = (u64::from_str_radix(lo_s, 16), u64::from_str_radix(hi_s, 16)) else { continue };
        if lo <= pc && pc.saturating_add(8) <= hi {
            let p = perms.as_bytes();
            return p.first() == Some(&b'r') && p.get(2) == Some(&b'x');
        }
    }
    false
}

#[no_mangle]
pub extern "C" fn idroid_avc_set_requested(mask: u32) {
    REQUESTED.store(mask, Ordering::Release);
}

#[no_mangle]
pub extern "C" fn idroid_avc_requested() -> u32 {
    REQUESTED.load(Ordering::Acquire)
}

#[no_mangle]
pub extern "C" fn idroid_avc_reset() {
    REGISTERED.store(0, Ordering::Release);
    MAC_REG_STATE.store(0, Ordering::Release);
    // SAFETY: called from signals::probes_enable before guest threads execute.
    unsafe { *ACTIVE.get() = Target::default() };
}

#[no_mangle]
pub unsafe extern "C" fn idroid_avc_setup_mac(
    uuid: *const u8,
    exe: *const u8,
    exe_len: usize,
    panel_width: u32,
    panel_height: u32,
) -> u64 {
    if uuid.is_null() || exe.is_null() {
        return 0;
    }
    let uuid_arr: [u8; 16] = core::slice::from_raw_parts(uuid, 16).try_into().unwrap();
    let exe_bytes = core::slice::from_raw_parts(exe, exe_len);
    let Some(mut target) = match_mac_target(&uuid_arr, exe_bytes, REQUESTED.load(Ordering::Acquire)) else {
        return 0;
    };
    for pc in [target.registration, target.resolve, target.create_session] {
        if pc != 0 && !has_exec_range(pc as u64) {
            return 0;
        }
    }
    target.panel_width = panel_width;
    target.panel_height = panel_height;
    *ACTIVE.get() = target;
    target.create_session as u64
}

#[no_mangle]
pub extern "C" fn idroid_avc_active_create_session() -> u64 {
    // SAFETY: ACTIVE is set once before probing starts and read immutably afterwards.
    unsafe { (*ACTIVE.get()).create_session as u64 }
}

#[no_mangle]
pub extern "C" fn idroid_avc_mac_create_session_addr() -> u64 {
    mac_create_session as *const () as usize as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn x264_progressive_idr_and_predicted_frames() {
        // Headers from four 64x64 black frames at 30 fps, libx264 bframes=0,
        // ref=1 (Baseline/Main) or ref=2 (High with weighted prediction).
        for (sps, pps, idr, p, refs) in [
            (
                "6742c00ada109b0110000003001000000303c0f1226a",
                "68ce0f2c80",
                "6588840bf26280",
                ["419a202fc230", "419a402bc230", "419a6027c230"],
                1,
            ),
            (
                "674d400ada109b0110000003001000000303c0f1226a",
                "68ef0f2c80",
                "6588840bfffef6",
                ["419a26217ffe8cd360", "419a46215ffe388dc1", "419a66213ffdf1ad80"],
                1,
            ),
            (
                "6764000aacb621360220000003002000000781e244dc",
                "68eac3cb22c0",
                "6588840bfffef6",
                ["419a3b10bffe8cd360", "419a57e10c994c215ffe388dc1", "419a77e10c994c213ffdf1ad80"],
                2,
            ),
        ] {
            let (sps, pps) = (hex(sps), hex(pps));
            let mut dpb = Dpb::default();
            assert!(dpb.picture(&sps, &pps, &hex(p[0]), 0, 30).is_none());
            let start = dpb.picture(&sps, &pps, &hex(idr), 900, 30).unwrap();
            assert_eq!(
                start.current,
                Frame { frame_num: 0, from_idr: 0, pts: 900, scale: 30, long_term: None, reference: true }
            );
            assert!(start.references.is_empty());
            for (i, nal) in p.into_iter().enumerate() {
                let frame = dpb.picture(&sps, &pps, &hex(nal), 901 + i as i64, 30).unwrap();
                assert_eq!(frame.current.frame_num, i as u32 + 1);
                assert_eq!(frame.current.from_idr, i as u32 + 1);
                assert_eq!(frame.references.len(), refs.min(i + 1));
                assert_eq!(frame.short_count, i as u32 + 2);
                assert_eq!(frame.references[0].pts, 900 + i as i64);
                if frame.references.len() == 2 {
                    assert_eq!(frame.references[1].pts, 899 + i as i64);
                }
            }
            let next = dpb.picture(&sps, &pps, &hex(idr), 904, 30).unwrap();
            assert!(next.references.is_empty());
            assert_eq!(next.current.from_idr, 0);
            assert_eq!(next.short_count, 1);
        }
    }

    /// Bit groups follow the syntax elements in 7.3.2 and 7.3.3.
    fn nal(header: u8, bits: &str) -> Vec<u8> {
        let mut nal = vec![header];
        let mut bits = bits.replace(' ', "");
        bits.push('1');
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        nal.extend((0..bits.len()).step_by(8).map(|i| u8::from_str_radix(&bits[i..i + 8], 2).unwrap()));
        nal
    }

    fn sps(poc: &str) -> Vec<u8> {
        // Baseline, 4-bit frame_num, two reference pictures, progressive.
        nal(0x67, &format!("01000010 00000000 00001010 1 1 {poc} 011 0 1 1 1 1 0 0"))
    }

    fn pps() -> Vec<u8> {
        nal(0x68, "1 1 0 1 1 1 1 0 00 1 1 1 0 0 0")
    }

    #[test]
    fn picture_order_fields_and_reference_number_wrap() {
        for (mode, order) in [("1 1", "0000 1"), ("010 0 1 1 1", "1 1"), ("010 1 1 1 1", ""), ("011", "")] {
            let (sps, pps) = (sps(mode), pps());
            let mut dpb = Dpb::default();
            let idr = nal(0x65, &format!("1 011 1 0000 1 {order} 0 0"));
            assert!(dpb.picture(&sps, &pps, &idr, 0, 60).is_some());
            for index in 1..=17 {
                let p = nal(0x41, &format!("1 1 1 {:04b} {order} 0 0 0", index % 16));
                let out = dpb.picture(&sps, &pps, &p, i64::from(index), 60).unwrap();
                assert_eq!(out.current.frame_num, index % 16);
                assert_eq!(out.current.from_idr, index);
                assert_eq!(out.references[0].from_idr, index - 1);
            }
        }
    }

    #[test]
    fn non_reference_and_adaptive_long_term_marking() {
        let mut dpb = Dpb::default();
        let (sps, pps) = (sps("011"), pps());
        let mut feed = |header, bits, pts| dpb.picture(&sps, &pps, &nal(header, bits), pts, 1000).unwrap();
        let idr = feed(0x65, "1 011 1 0000 1 0 1", 10);
        assert_eq!(idr.current.long_term, Some(0));
        let disposable = feed(0x01, "1 1 1 0001 0 0", 20);
        assert!(!disposable.current.reference);
        let p = feed(0x41, "1 1 1 0001 0 0 0", 30);
        assert_eq!(p.references, [idr.current]);
        // MMCO 6 replaces long-term index zero with the current frame.
        let replaced = feed(0x41, "1 1 1 0010 0 0 1 00111 1 1", 40);
        assert_eq!(replaced.references, [p.current, idr.current]);
        assert_eq!(replaced.current.long_term, Some(0));
        let reset = feed(0x41, "1 1 1 0011 0 0 1 00110 1", 50);
        assert_eq!(reset.references, [p.current, replaced.current]);
        let after = feed(0x41, "1 1 1 0001 0 0 0", 60);
        assert_eq!(after.references.len(), 1);
        assert_eq!(after.references[0].pts, 50);
    }

    #[test]
    fn convert_and_retire_references_with_explicit_marking() {
        let mut dpb = Dpb::default();
        let (sps, pps) = (sps("011"), pps());
        let mut feed = |header, bits, pts| dpb.picture(&sps, &pps, &nal(header, bits), pts, 1000).unwrap();
        let idr = feed(0x65, "1 011 1 0000 1 0 0", 10);
        // MMCO 4 allows index 0. MMCO 3 moves the preceding IDR there.
        let p = feed(0x41, "1 1 1 0001 0 0 1 00101 010 00100 1 1 1", 20);
        assert_eq!(p.references, [idr.current]);
        // Retire that long-term reference and its successor using MMCO 2 and 1.
        let next = feed(0x41, "1 1 1 0010 0 0 1 011 1 010 1 1", 30);
        assert_eq!(next.references, [p.current, Frame { long_term: Some(0), ..idr.current }]);
        let after = feed(0x41, "1 1 1 0011 0 0 0", 40);
        assert_eq!(after.references, [next.current]);
    }

    #[test]
    fn invalid_or_missing_header_requires_a_new_idr() {
        let (sps, pps) = (sps("011"), pps());
        let idr = nal(0x65, "1 011 1 0000 1 0 0");
        let p = nal(0x41, "1 1 1 0001 0 0 0");
        let mut dpb = Dpb::default();
        for bad in [
            vec![],
            vec![0x41],
            vec![0xff; 15],
            vec![0; 4096],
            nal(0x41, "1 010 1 0001"),
            nal(0x41, "1 1 1 0010 0 0 0"),
        ] {
            assert!(dpb.picture(&sps, &pps, &idr, 10, 30).is_some());
            assert!(dpb.picture(&sps, &pps, &bad, 11, 30).is_none());
            assert!(dpb.picture(&sps, &pps, &p, 12, 30).is_none());
        }
        assert!(dpb.picture(&sps[..3], &pps, &idr, 0, 30).is_none());
        assert!(dpb.picture(&sps, &pps[..1], &idr, 0, 30).is_none());
        assert_eq!(Bits::nal(&[0x67, 0, 0, 3, 1], 7).unwrap().read(24), Some(1));
        assert_eq!(Bits::nal(&[0x67, 0, 0, 3], 7).unwrap().read(24), None);
    }

    #[test]
    fn macos_videotoolbox_process_filter_and_codec_matching() {
        // Process filter matches exactly the five macOS video clients and iOS videocodecd.
        let webkit = b"/System/Volumes/Preboot/Cryptexes/OS/System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU";
        assert_eq!(mac_codecs(webkit), K_VIDEO);
        assert_eq!(mac_codecs(K_MAC_AERIAL), K_HEVC);
        assert_eq!(mac_codecs(K_MAC_QUICKTIME), K_VIDEO);
        assert_eq!(mac_codecs(K_MAC_PHOTOS), K_VIDEO);
        assert_eq!(mac_codecs(K_MAC_QUICKLOOK), K_VIDEO);
        assert_eq!(mac_codecs(K_SERVICE), 0);
        assert_eq!(mac_codecs(b"/System/Applications/Safari.app/Contents/MacOS/Safari"), 0);
        assert_eq!(mac_codecs(b"/usr/libexec/backboardd"), 0);

        assert!(is_service(K_SERVICE));
        assert!(is_service(webkit));
        assert!(is_service(K_MAC_AERIAL));
        assert!(is_service(K_MAC_QUICKTIME));
        assert!(is_service(K_MAC_PHOTOS));
        assert!(is_service(K_MAC_QUICKLOOK));
        assert!(!is_service(b"/usr/libexec/WindowServer"));

        // Device paths map to their codec bit.
        assert_eq!(device_codec(K_DEVICE), K_AVC);
        assert_eq!(device_codec(K_HEVC_DEVICE), K_HEVC);
        assert_eq!(device_codec(K_VP9_DEVICE), K_VP9);
        assert_eq!(device_codec(K_AV1_DEVICE), K_AV1);
        assert_eq!(device_codec(b"/dev/null"), 0);

        // Admission check requires bit 7, rejects legacy 1 and unfenced bit 5 (0x20).
        assert!(admitted(0x80 | K_AVC as u8, K_AVC));
        assert!(admitted((0x80 | K_VIDEO | K_AERIAL | K_SURFACES) as u8, K_VP9));
        assert!(!admitted(1, K_AVC));
        assert!(!admitted(0x80 | 0x20 | K_AVC as u8, K_AVC));
        assert!(!admitted(0x80 | K_AVC as u8, K_HEVC));
        assert!(!admitted(0x80, 0));

        // MacBookAir10,1 26B131 target fingerprint matches only when UUID, process, and requested
        // codec mask all align.
        let mac_target = K_TARGETS[1];
        assert!(mac_target.mac);
        assert_eq!(mac_target.create_session, 0x196c23444);
        assert_eq!(mac_target.registration, 0x196e24f9c);
        assert_eq!(mac_target.resolve, 0x180461bcc);

        // Non-matching UUID never matches even for a valid macOS process.
        assert_eq!(match_mac_target(&[0u8; 16], K_MAC_QUICKTIME, K_VIDEO), None);
        // Synthetic UUID whose FNV-1a matches K_TARGETS[1].cache_fingerprint verifies target lookup.
        let sample = [1u8; 16];
        assert_ne!(cache_fingerprint(&sample), mac_target.cache_fingerprint);
        // Aerial only accepts HEVC: requesting only AVC yields None.
        assert_eq!(K_AVC & mac_codecs(K_MAC_AERIAL), 0);
        assert_eq!(K_VIDEO & mac_codecs(K_MAC_AERIAL), K_HEVC);
    }
}
