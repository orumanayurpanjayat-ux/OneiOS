// SPDX-License-Identifier: MIT
//! The Android encoder backend (backend_ndk.c): the NDK's AMediaCodec. "video/hevc" reaches Codec2's
//! c2.qti.hevc.encoder on the S24 Ultra, "video/avc" the AVC encoder; both the samsung and treble hardware backends use
//! this same path, so one file serves both. ByteBuffer input (NV12, COLOR_FormatYUV420SemiPlanar; or P010,
//! COLOR_FormatYUVP010, for HEVC Main10); the output is an Annex-B byte stream (start codes), which is what
//! DroidVMVTHost.cpp and CMPhoto expect.
//!
//! 10-bit pictures (2026-11-23): a session of P010 frames is opened as HEVC Main10 with P010 input when the encoder
//! offers it at that size (its capabilities say so, or none can be read and the configure is tried), first at constant
//! quality, then at a bit rate; else as 8-bit, each sample's high byte into NV12 ([`Coding`]). A size refused for
//! Main10 is remembered by the process and not tried again.
//!
//! The codec's size (2026-11-23): with Android 16's codec capabilities (AMediaCodecStore, API 36, found with dlsym:
//! the programs are built for API 30), the encoder is the first vendor encoder of the type, opened by its name, and a
//! picture smaller than its smallest size, or not of its alignment, is coded at the next size it takes, the frame's
//! last column and row repeated (the guest crops the SPS back). Without them: the type's first encoder at the
//! picture's size. NV12 video prefers a hardware encoder that advertises the requested stream if the ordinary
//! choice does not. `encctl caps` prints the basic encoder choices, before session-specific checks.
//!
//! The codec's input layout: its input format's "stride" and "slice-height" (MediaCodec's, after start) place the
//! frame in the input buffer; a codec that says nothing gets the frame tightly packed.
//!
//! [I] NV12 as COLOR_FormatYUV420SemiPlanar (21) with ByteBuffer input: c2.qti.hevc.encoder accepts it (`encctl hevc`,
//! 2026-11-22). P010 (54) with HEVCProfileMain10 (2): not yet run on the phone. The still-image settings (one keyframe,
//! no reordering, constant-quality) are in `ffi::MediaCodec::open`.
//!
//! The session's logic ([`CodecSession`], [`Layout`]) is over a [`Codec`]: MediaCodec on Android (`ffi`), a fake in the
//! host tests.
use crate::backend::{BitrateMode, Coding, EncoderConfig, Polled, Session};
use std::sync::atomic::{AtomicU8, Ordering};

/// MediaCodecInfo.EncoderCapabilities bitrate modes (`KEY_BITRATE_MODE`).
pub const BITRATE_MODE_CQ: i32 = 0;
pub const BITRATE_MODE_VBR: i32 = 1;
pub const BITRATE_MODE_CBR: i32 = 2;

/// Resolved MediaCodec configuration parameters derived from codec, dimensions, and V4L2 [`EncoderConfig`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaCodecParams {
    pub fps: i32,
    /// `i-frame-interval` in seconds (-1 = sender requests, 0 = all-intra, positive = periodic).
    pub i_frame_interval_sec: i32,
    /// `bitrate-mode`: [`BITRATE_MODE_CQ`], [`BITRATE_MODE_VBR`], or [`BITRATE_MODE_CBR`].
    pub bitrate_mode: i32,
    /// Target bitrate in bits/sec (`AMEDIAFORMAT_KEY_BIT_RATE`).
    pub bitrate_bps: i32,
    /// `quality` (set only when `bitrate_mode == BITRATE_MODE_CQ`).
    pub quality: Option<i32>,
    /// `prepend-sps-pps-to-idr-frames` (`1` in streaming mode so receivers recover on any IDR).
    pub prepend_headers: bool,
    /// `low-latency` (`1` in streaming mode to minimize encoder buffering delay).
    pub low_latency: bool,
    /// `max-bframes` (`Some(0)` in streaming mode for zero reordering latency).
    pub max_bframes: Option<i32>,
}

#[cfg(any(target_os = "android", test))]
impl MediaCodecParams {
    /// A codec may decline CBR alone. Retain the sender's keyframe timing
    /// and zero-delay settings on the first screen VBR retry. If optional
    /// keys fail too, the old two-second streaming fallback still works.
    fn retries(self) -> impl Iterator<Item = Self> {
        let screen = self.i_frame_interval_sec == -1;
        let vbr = Self { bitrate_mode: BITRATE_MODE_VBR, ..self };
        let simpler = Self {
            bitrate_mode: if self.quality.is_some() { self.bitrate_mode } else { BITRATE_MODE_VBR },
            i_frame_interval_sec: if screen { 2 } else { self.i_frame_interval_sec },
            low_latency: false,
            max_bframes: None,
            ..self
        };
        let optional = self.low_latency || self.max_bframes.is_some() || self.bitrate_mode != BITRATE_MODE_VBR;
        [
            (screen && vbr != self).then_some(vbr),
            (optional && simpler != self).then_some(simpler),
            (optional && simpler.prepend_headers).then_some(Self { prepend_headers: false, ..simpler }),
        ]
        .into_iter()
        .flatten()
    }
}

/// Resolution- and framerate-scaled default bitrate (bps) for streaming video when the guest has not set an explicit
/// `V4L2_CID_MPEG_VIDEO_BITRATE`. Yields ~1.2 Mbps at 480p30, ~3.7 Mbps at 720p30, ~8.3 Mbps at 1080p30, ~16.6 Mbps at
/// 1080p60, clamped to `[500 kbps, 25 Mbps]`; from 3840x2160 up (a 4K recording, 2026-12-10) to `[500 kbps, 100 Mbps]`:
/// ~33 Mbps at 4K30, ~66 Mbps at 4K60 (an iPhone records 4K60 HEVC at about 50 Mbps: a guess, not measured here).
pub fn default_streaming_bitrate(width: u32, height: u32, fps: u32) -> i32 {
    let pixels = u64::from(width) * u64::from(height);
    let bps = pixels * 4 * u64::from(fps.max(1)) / 30;
    let top = if pixels >= 3840 * 2160 { 100_000_000 } else { 25_000_000 };
    bps.clamp(500_000, top) as i32
}

/// A camera recording's HEVC bitrate (a video size, no bitrate from the guest), about an iPhone's (2026-12-12): 5/4 of
/// [`default_streaming_bitrate`], 10.4 Mbit/s at 1080p30, 41 at 4K30, 4.6 at 720p30 (an iPhone's 1080p30 HEVC movie
/// is about 10 Mbit/s). AirPlay and screen recordings (H.264, other sizes) keep the streaming default.
pub fn camera_hevc_bitrate(width: u32, height: u32, fps: u32) -> i32 {
    let pixels = u64::from(width) * u64::from(height);
    let bps = pixels * 5 * u64::from(fps.max(1)) / 30;
    let top = if pixels >= 3840 * 2160 { 100_000_000 } else { 25_000_000 };
    bps.clamp(500_000, top) as i32
}

/// Maps V4L2 [`EncoderConfig`] into concrete MediaCodec parameters, preserving still-image HEVC defaults (CQ quality
/// 90, `i-frame-interval = 0`) when no streaming controls are set while configuring VBR/CBR, inter-frame GOP, inline
/// SPS/PPS on IDRs, and zero B-frames for video streaming (AirPlay Mirroring, screen recording, H.264).
pub fn resolve_codec_params(
    codec: u32,
    width: u32,
    height: u32,
    config: &EncoderConfig,
    cq_allowed: bool,
) -> MediaCodecParams {
    let fps = if config.fps > 0 { config.fps.clamp(1, 240) as i32 } else { 30 };
    let streaming = config.is_streaming_at(codec, width, height);
    let i_frame_interval_sec = match config.gop_frames {
        Some(crate::backend::AIRPLAY_SCREEN_GOP) if streaming && codec == crate::proto::MEDIA_PIXFMT_HEVC => -1,
        Some(0 | 1) => 0,
        Some(gop) => gop.div_ceil(fps as u32).clamp(1, i32::MAX as u32) as i32,
        None => {
            if streaming {
                2
            } else {
                0
            }
        }
    };
    let bitrate_mode = match config.bitrate_mode {
        BitrateMode::Cq => {
            if cq_allowed {
                BITRATE_MODE_CQ
            } else {
                BITRATE_MODE_VBR
            }
        }
        BitrateMode::Vbr => BITRATE_MODE_VBR,
        BitrateMode::Cbr => BITRATE_MODE_CBR,
        BitrateMode::Default => {
            if streaming || !cq_allowed || config.bitrate_bps > 0 {
                BITRATE_MODE_VBR
            } else {
                BITRATE_MODE_CQ
            }
        }
    };
    let bitrate_bps = if config.bitrate_bps > 0 {
        config.bitrate_bps.clamp(64_000, 200_000_000) as i32
    } else if streaming && codec == crate::proto::MEDIA_PIXFMT_HEVC && crate::backend::video_size(width, height) {
        camera_hevc_bitrate(width, height, fps as u32)
    } else if streaming {
        default_streaming_bitrate(width, height, fps as u32)
    } else {
        (u64::from(width) * u64::from(height) * 4).clamp(64_000, i32::MAX as u64) as i32
    };
    let quality = (bitrate_mode == BITRATE_MODE_CQ).then_some(90);
    let prepend_headers = config.prepend_headers.unwrap_or(streaming);
    MediaCodecParams {
        fps,
        i_frame_interval_sec,
        bitrate_mode,
        bitrate_bps,
        quality,
        prepend_headers,
        low_latency: streaming,
        max_bframes: streaming.then_some(0),
    }
}

/// AMediaCodecBufferInfo's flags.
pub const BUFFER_FLAG_KEY_FRAME: u32 = 1;
pub const BUFFER_FLAG_CODEC_CONFIG: u32 = 2;
pub const BUFFER_FLAG_END_OF_STREAM: u32 = 4;
/// dequeueOutputBuffer's answers that are not a buffer.
pub const INFO_TRY_AGAIN_LATER: isize = -1;
pub const INFO_OUTPUT_FORMAT_CHANGED: isize = -2;
pub const INFO_OUTPUT_BUFFERS_CHANGED: isize = -3;
/// MediaCodecInfo.CodecCapabilities' color formats: COLOR_FormatYUV420SemiPlanar (NV12), COLOR_FormatYUVP010.
pub const COLOR_FORMAT_NV12: i32 = 21;
pub const COLOR_FORMAT_P010: i32 = 54;
/// MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10.
pub const HEVC_PROFILE_MAIN10: i32 = 2;

/// Where this process's MediaCodec open is ([`OPEN_STEPS`]; 0: in none): the helper's watchdog names it when an open
/// takes long (MediaCodec's open did not come back in the phone's helper, 2026-11-23).
pub static OPEN_STEP: AtomicU8 = AtomicU8::new(0);
pub const OPEN_STEPS: [&str; 6] = [
    "none",
    "the codec list (AMediaCodecStore_findNextEncoderForFormat)",
    "AMediaCodec_createCodecByName / createEncoderByType",
    "AMediaCodec_configure",
    "AMediaCodec_start",
    "AMediaCodec_getInputFormat",
];

std::thread_local! {
    /// True on the warm-up thread so its background MediaCodec probe does not overwrite the main thread's OPEN_STEP.
    // Rust 1.100's Android TLS macro wraps even a const block in an initializer function.
    #[cfg_attr(target_os = "android", allow(clippy::missing_const_for_thread_local))]
    static IGNORE_OPEN_STEP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks the current thread (warm-up) so its MediaCodec calls do not clobber the watchdog's OPEN_STEP.
pub fn ignore_open_step_on_thread() {
    IGNORE_OPEN_STEP.with(|f| f.set(true));
}

pub fn set_open_step(step: u8) {
    if !IGNORE_OPEN_STEP.with(|f| f.get()) {
        OPEN_STEP.store(step, Ordering::Relaxed);
    }
}

/// The name of the step an open is in now.
pub fn open_step() -> &'static str {
    OPEN_STEPS.get(OPEN_STEP.load(Ordering::Relaxed) as usize).copied().unwrap_or("?")
}

/// An output buffer's description (AMediaCodecBufferInfo).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct BufferInfo {
    pub offset: i32,
    pub size: i32,
    pub presentation_time_us: i64,
    pub flags: u32,
}

/// What a session needs of a MediaCodec encoder (the AMediaCodec calls backend_ndk.c made).
pub trait Codec: Send {
    /// An input buffer's index, or < 0 (after `timeout_us`).
    fn dequeue_input(&mut self, timeout_us: i64) -> isize;
    fn input_buffer(&mut self, index: usize) -> Option<&mut [u8]>;
    /// Queues `size` bytes of input buffer `index`; whether MediaCodec took it.
    fn queue_input(&mut self, index: usize, size: usize, pts_us: u64, flags: u32) -> bool;
    /// An output buffer's index (its description into `info`), or an INFO_* value or another error (< 0).
    fn dequeue_output(&mut self, info: &mut BufferInfo, timeout_us: i64) -> isize;
    fn output_buffer(&mut self, index: usize) -> Option<&[u8]>;
    /// Annex-B parameter sets, when present in the output format.
    fn output_headers(&mut self) -> Option<OutputHeaders> {
        None
    }
    fn release_output(&mut self, index: usize);
    /// Requests an immediate IDR sync frame (`AMediaCodec_setParameters` with `"request-sync" = 1`).
    fn request_sync(&mut self) -> bool {
        true
    }
    /// Updates the running encoder's target bitrate (`AMediaCodec_setParameters` with `"video-bitrate"`).
    fn set_bitrate(&mut self, _bitrate_bps: i32) -> bool {
        true
    }
    /// Takes the codec out of its end of stream (`AMediaCodec_flush`: a codec in synchronous mode runs again from its
    /// next input buffer); whether it did.
    fn flush(&mut self) -> bool {
        true
    }
}

/// How a fed frame goes into the codec's input buffer: the frames' samples and size, the codec's samples, size and
/// rows. Two-plane 4:2:0 both sides (NV12 or P010); every size even.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    /// bytes a sample of the frames fed and of the codec's input (1: NV12, 2: P010)
    pub input_bytes: u32,
    pub codec_bytes: u32,
    /// the frames' size, and the codec's: at least as large (the frame's last column and row repeated)
    pub width: u32,
    pub height: u32,
    pub coded_width: u32,
    pub coded_height: u32,
    /// the codec's rows: bytes a row, and the luma rows before the chroma plane
    pub stride: u32,
    pub slice_height: u32,
}

impl Layout {
    /// Tightly packed in the codec's buffer.
    pub fn new(
        input_bytes: u32,
        codec_bytes: u32,
        width: u32,
        height: u32,
        coded_width: u32,
        coded_height: u32,
    ) -> Layout {
        Layout {
            input_bytes,
            codec_bytes,
            width,
            height,
            coded_width,
            coded_height,
            stride: coded_width * codec_bytes,
            slice_height: coded_height,
        }
    }

    /// The codec's own rows (its input format's "stride" and "slice-height"), where they hold the picture: a stride
    /// shorter than a row in bytes but not in samples is taken as samples (P010's is said either way).
    pub fn with_rows(mut self, stride: i32, slice_height: i32) -> Layout {
        let row = self.coded_width * self.codec_bytes;
        if let Ok(stride) = u32::try_from(stride) {
            if stride >= row {
                self.stride = stride;
            } else if stride * self.codec_bytes >= row {
                self.stride = stride * self.codec_bytes;
            }
        }
        if let Ok(slice) = u32::try_from(slice_height) {
            if slice >= self.coded_height {
                self.slice_height = slice;
            }
        }
        self
    }

    /// The bytes of a fed frame.
    pub fn frame_bytes(&self) -> usize {
        self.width as usize * self.height as usize * 3 / 2 * self.input_bytes as usize
    }

    /// The bytes of the codec's input: the luma plane's rows, then the chroma plane's.
    pub fn buffer_bytes(&self) -> usize {
        self.stride as usize * (self.slice_height as usize + self.coded_height as usize / 2)
    }

    /// A fed frame into the codec's buffer `to`: each row (converted between 8 and 16 bits: an 8-bit sample is v *
    /// 257 in 16, the low 6 bits cleared; a 16-bit sample is its high byte in 8), the last column and row repeated to
    /// the codec's size. False when either is too small or a size is odd.
    pub fn place(&self, frame: &[u8], to: &mut [u8]) -> bool {
        let (w, h) = (self.width as usize, self.height as usize);
        let (cw, ch) = (self.coded_width as usize, self.coded_height as usize);
        let (ib, cb, stride) = (self.input_bytes as usize, self.codec_bytes as usize, self.stride as usize);
        if w == 0 || h == 0 || w % 2 != 0 || h % 2 != 0 || cw < w || ch < h || cw % 2 != 0 || ch % 2 != 0 {
            return false;
        }
        if !matches!(ib, 1 | 2)
            || !matches!(cb, 1 | 2)
            || frame.len() < self.frame_bytes()
            || to.len() < self.buffer_bytes()
        {
            return false;
        }
        let sample = |row: &[u8], i: usize| -> u32 {
            if ib == 2 {
                u32::from(row[2 * i]) | u32::from(row[2 * i + 1]) << 8
            } else {
                u32::from(row[i]) * 257
            }
        };
        let put = |line: &mut [u8], i: usize, v: u32| {
            if cb == 2 {
                line[2 * i] = (v & 0xc0) as u8;
                line[2 * i + 1] = (v >> 8) as u8;
            } else {
                line[i] = (v >> 8) as u8;
            }
        };
        let copy = |src: &[u8], dst: &mut [u8]| {
            if ib == cb {
                dst[..w * cb].copy_from_slice(&src[..w * ib]);
            } else {
                for x in 0..w {
                    put(dst, x, sample(src, x));
                }
            }
        };
        for y in 0..ch {
            let src = &frame[y.min(h - 1) * w * ib..][..w * ib];
            let dst = &mut to[y * stride..][..cw * cb];
            copy(src, dst);
            let last = sample(src, w - 1);
            for x in w..cw {
                put(dst, x, last);
            }
        }
        let (from, at) = (w * h * ib, stride * self.slice_height as usize);
        for y in 0..ch / 2 {
            let src = &frame[from + y.min(h / 2 - 1) * w * ib..][..w * ib];
            let dst = &mut to[at + y * stride..][..cw * cb];
            copy(src, dst);
            let (u, v) = (sample(src, w - 2), sample(src, w - 1));
            for x in (w..cw).step_by(2) {
                put(dst, x, u);
                put(dst, x + 1, v);
            }
        }
        true
    }
}

/// MediaCodec publishes H.264 Annex B in csd-0 and csd-1 or both in
/// csd-0. Read the borrowed spans before releasing the media format.
/// A format can supplement a missing configuration packet only if it
/// describes one unambiguous pair. In-band packets remain authoritative.
#[cfg(any(target_os = "android", test))]
fn avc_headers(csd0: &[u8], csd1: &[u8]) -> Option<Vec<u8>> {
    fn take<'a>(bytes: &mut &'a [u8], kind: u8) -> Option<&'a [u8]> {
        let prefix = bytes.iter().position(|&b| b != 0)?;
        if prefix < 2 || bytes[prefix] != 1 {
            return None;
        }
        let data = &bytes[prefix + 1..];
        let end = crate::decoder::find_start_code(data, 0).unwrap_or(data.len());
        let (nal, rest) = data.split_at(end);
        *bytes = rest;
        let nal = &nal[..=nal.iter().rposition(|&b| b != 0)?];
        let header = nal[0];
        ((2..=u16::MAX as usize).contains(&nal.len())
            && header & 0x80 == 0
            && header & 0x60 != 0
            && header & 0x1f == kind)
            .then_some(nal)
    }
    let mut first = csd0;
    let sps = take(&mut first, 7)?;
    let mut second = if first.is_empty() {
        csd1
    } else if csd1.is_empty() {
        first
    } else {
        return None;
    };
    let pps = take(&mut second, 8)?;
    if !second.is_empty() {
        return None;
    }
    let start = [0, 0, 0, 1];
    Some([&start[..], sps, &start, pps].concat())
}

/// Android's screen encoder puts all three HEVC parameter sets in one
/// Annex-B span, sometimes with access-unit delimiters or SEI. Keep the
/// first of each, in decoder order, and drop the Annex-B trailing zeros.
#[cfg(any(target_os = "android", test))]
fn hevc_headers(csd: &[u8]) -> Option<Vec<u8>> {
    let mut sets = [None; 3];
    for nal in crate::decoder::nal_units(csd) {
        let ty = (nal[0] >> 1) & 63;
        if (32..=34).contains(&ty) {
            let nal = &nal[..=nal.iter().rposition(|&b| b != 0)?];
            if !(3..=u16::MAX as usize).contains(&nal.len()) || nal[0] & 0x80 != 0 || nal[1] & 7 == 0 {
                return None;
            }
            sets[usize::from(ty - 32)].get_or_insert(nal);
        }
    }
    let start = &[0, 0, 0, 1][..];
    Some([start, sets[0]?, start, sets[1]?, start, sets[2]?].concat())
}

/// A complete configuration borrowed from the codec's output format and
/// copied into Annex-B before the format is released.
pub enum OutputHeaders {
    Avc(Vec<u8>),
    Hevc(Vec<u8>),
}

impl OutputHeaders {
    // Only the first non-empty packet after a format change can need
    // this. Inspect just the leading NAL, with no second frame scan.
    fn prefix(&self, packet: &[u8], flags: u32) -> &[u8] {
        if flags & BUFFER_FLAG_CODEC_CONFIG != 0 {
            return &[];
        }
        let first =
            packet.strip_prefix(&[0, 0, 0, 1]).or_else(|| packet.strip_prefix(&[0, 0, 1])).and_then(|nal| nal.first());
        match (self, first) {
            (Self::Avc(sets), Some(h)) if !matches!(h & 31, 7 | 8) => sets,
            (Self::Hevc(sets), Some(h)) if !matches!((h >> 1) & 63, 32..=34) => sets,
            _ => &[],
        }
    }
}

/// One encoder session over a codec (`br_enc_session` of backend_ndk.c).
pub struct CodecSession<C: Codec> {
    codec: C,
    layout: Layout,
    coding: Coding,
    /// One fallback per output format. An in-band configuration takes precedence.
    pending_headers: Option<OutputHeaders>,
    /// a drain's end of stream is in the codec and has not come out yet
    eos_queued: bool,
    /// the codec was given an end of stream: it takes no frame until it is flushed
    ended: bool,
}

/// The encoders flushed after a drain to code again, this process (the helper's 60 s line).
pub static RESTARTS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl<C: Codec> CodecSession<C> {
    pub fn new(codec: C, layout: Layout, coding: Coding) -> CodecSession<C> {
        CodecSession { codec, layout, coding, pending_headers: None, eos_queued: false, ended: false }
    }

    /// A codec past its end of stream flushed before its next frame or drain (2026-12-11, zm110). CMCapture keeps one
    /// compression session for every movie of a camera session and completes its frames at each stop. The first
    /// movie's stop drained the codec for good: the second movie's frames went into a codec at its end of stream (host
    /// `session 15: 10 s: frames in 9, coded 0`, closed with 8 not coded), its drain was answered with no end of
    /// stream of the codec's, and the guest's encoder held the frames it had given, every buffer of the camera's
    /// preview pool, until the camera's graph stopped a minute later. A drain whose end never came out (the helper
    /// answers the guest after 2 s anyway) ends the same way.
    fn restart(&mut self) -> Result<(), i32> {
        if !self.ended {
            return Ok(());
        }
        if !self.codec.flush() {
            return Err(libc::EIO);
        }
        (self.ended, self.eos_queued) = (false, false);
        RESTARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
}

impl<C: Codec> Session for CodecSession<C> {
    fn feed(&mut self, frame: &[u8], pts_us: i64, force_key: bool) -> Result<(), i32> {
        if frame.len() < self.layout.frame_bytes() {
            return Err(libc::EINVAL);
        }
        // the first frame after a drain is a key frame: the movie that starts there opens with one
        let force_key = force_key || self.ended;
        self.restart()?;
        let ix = self.codec.dequeue_input(10_000);
        if ix < 0 {
            return Err(libc::EAGAIN);
        }
        let ix = ix as usize;
        let size = self.layout.buffer_bytes();
        let layout = self.layout;
        let placed = self.codec.input_buffer(ix).is_some_and(|input| layout.place(frame, input));
        if !placed {
            self.codec.queue_input(ix, 0, 0, 0);
            return Err(libc::EINVAL);
        }
        if force_key {
            let _ = self.codec.request_sync();
        }
        if self.codec.queue_input(ix, size, pts_us as u64, 0) {
            Ok(())
        } else {
            Err(libc::EIO)
        }
    }

    fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), i32> {
        let bps = bitrate_bps.clamp(64_000, 200_000_000) as i32;
        if self.codec.set_bitrate(bps) {
            Ok(())
        } else {
            Err(libc::EIO)
        }
    }

    fn drain(&mut self) -> Result<(), i32> {
        if self.eos_queued {
            return Ok(());
        }
        self.restart()?; // a drain after a drain: its own end of stream
        let ix = self.codec.dequeue_input(10_000);
        if ix < 0 {
            return Err(libc::EAGAIN);
        }
        self.eos_queued = self.codec.queue_input(ix as usize, 0, 0, BUFFER_FLAG_END_OF_STREAM);
        if self.eos_queued {
            self.ended = true;
            Ok(())
        } else {
            Err(libc::EIO)
        }
    }

    fn poll(&mut self, buf: &mut [u8]) -> Result<Polled, i32> {
        self.poll_with_config(buf).map(|(unit, _)| unit)
    }

    fn poll_with_config(&mut self, buf: &mut [u8]) -> Result<(Polled, bool), i32> {
        let mut info = BufferInfo::default();
        let ix = self.codec.dequeue_output(&mut info, 0);
        if ix == INFO_OUTPUT_FORMAT_CHANGED {
            self.pending_headers = self.codec.output_headers();
            return Ok((Polled::default(), false));
        }
        if matches!(ix, INFO_TRY_AGAIN_LATER | INFO_OUTPUT_BUFFERS_CHANGED) {
            return Ok((Polled::default(), false));
        }
        if ix < 0 {
            return Err(libc::EIO);
        }
        let ix = ix as usize;
        let mut p = Polled::default();
        let mut result = Ok(());
        let size = info.size.max(0) as usize;
        let at = info.offset.max(0) as usize;
        match self.codec.output_buffer(ix) {
            Some(out) if info.size >= 0 && info.offset >= 0 && size <= buf.len() && at + size <= out.len() => {
                let packet = &out[at..at + size];
                let prefix = self.pending_headers.as_ref().map_or(&[][..], |csd| csd.prefix(packet, info.flags));
                if prefix.len() <= buf.len() - size {
                    buf[..prefix.len()].copy_from_slice(prefix);
                    buf[prefix.len()..prefix.len() + size].copy_from_slice(packet);
                    p.bytes = size + prefix.len();
                    if size > 0 {
                        self.pending_headers = None;
                    }
                } else {
                    result = Err(libc::ENOSPC);
                }
                p.pts_us = info.presentation_time_us;
                p.key = info.flags & (BUFFER_FLAG_KEY_FRAME | BUFFER_FLAG_CODEC_CONFIG) != 0;
            }
            _ if size > buf.len() => result = Err(libc::ENOSPC),
            _ if size > 0 || info.size < 0 => result = Err(libc::EIO),
            _ => {}
        }
        p.eos = info.flags & BUFFER_FLAG_END_OF_STREAM != 0;
        if p.eos {
            self.eos_queued = false; // the drain is over; `ended` flushes the codec before its next frame or drain
        }
        self.codec.release_output(ix);
        let config_only = info.flags & (BUFFER_FLAG_CODEC_CONFIG | BUFFER_FLAG_KEY_FRAME) == BUFFER_FLAG_CODEC_CONFIG;
        result.map(|()| (p, config_only))
    }

    fn coding(&self) -> Coding {
        self.coding
    }
}

/// The size an encoder codes a width x height picture at: at least its smallest (`min`), rounded up to its
/// alignment (`align`, a power of two; 2 at least: 4:2:0).
pub fn coded_size(width: u32, height: u32, min: (u32, u32), align: (u32, u32)) -> (u32, u32) {
    let up = |v: u32, m: u32, a: u32| {
        let a = a.max(2);
        v.max(m).div_ceil(a) * a
    };
    (up(width, min.0, align.0), up(height, min.1, align.1))
}

/// Keep a working selection if a codec advertised for this stream refuses
/// configure. A named encoder must not be opened twice with the same options.
#[cfg(any(target_os = "android", test))]
fn open_stream<T>(
    input: u32,
    params: MediaCodecParams,
    current: Option<&std::ffi::CStr>,
    preferred: impl FnOnce() -> Option<std::ffi::CString>,
    mut open: impl FnMut(Option<&std::ffi::CStr>) -> Option<T>,
) -> Option<T> {
    if input == crate::proto::MEDIA_PIXFMT_NV12 && params.low_latency {
        if let Some(name) = preferred().filter(|name| !name.is_empty() && Some(name.as_c_str()) != current) {
            if let Some(result) = open(Some(&name)) {
                return Some(result);
            }
        }
    }
    open(current)
}

#[cfg(target_os = "android")]
pub use ffi::{caps, Caps, NdkBackend};

/// AMediaCodec of libmediandk (linked into the programs only: build.rs); Android 16's codec capabilities by dlsym.
#[cfg(target_os = "android")]
mod ffi {
    use super::{
        coded_size, resolve_codec_params, set_open_step, BufferInfo, Codec, CodecSession, Layout, MediaCodecParams,
        OutputHeaders, COLOR_FORMAT_NV12, COLOR_FORMAT_P010, HEVC_PROFILE_MAIN10,
    };
    use crate::backend::{Backend, Coding, EncoderConfig, Session};
    use crate::proto::{MEDIA_PIXFMT_HEVC, MEDIA_PIXFMT_P010};
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::sync::{Mutex, OnceLock};

    #[repr(C)]
    struct AMediaCodec {
        _p: [u8; 0],
    }
    #[repr(C)]
    struct AMediaFormat {
        _p: [u8; 0],
    }
    const AMEDIA_OK: i32 = 0;
    const CONFIGURE_FLAG_ENCODE: u32 = 1;

    extern "C" {
        static AMEDIAFORMAT_KEY_MIME: *const c_char;
        static AMEDIAFORMAT_KEY_WIDTH: *const c_char;
        static AMEDIAFORMAT_KEY_HEIGHT: *const c_char;
        static AMEDIAFORMAT_KEY_COLOR_FORMAT: *const c_char;
        static AMEDIAFORMAT_KEY_FRAME_RATE: *const c_char;
        static AMEDIAFORMAT_KEY_BIT_RATE: *const c_char;
        fn AMediaCodec_createEncoderByType(mime: *const c_char) -> *mut AMediaCodec;
        fn AMediaCodec_createCodecByName(name: *const c_char) -> *mut AMediaCodec;
        fn AMediaCodec_configure(
            c: *mut AMediaCodec,
            f: *const AMediaFormat,
            w: *mut c_void,
            crypto: *mut c_void,
            flags: u32,
        ) -> i32;
        fn AMediaCodec_start(c: *mut AMediaCodec) -> i32;
        fn AMediaCodec_stop(c: *mut AMediaCodec) -> i32;
        fn AMediaCodec_flush(c: *mut AMediaCodec) -> i32;
        fn AMediaCodec_delete(c: *mut AMediaCodec) -> i32;
        fn AMediaCodec_setParameters(c: *mut AMediaCodec, params: *const AMediaFormat) -> i32;
        fn AMediaCodec_getInputFormat(c: *mut AMediaCodec) -> *mut AMediaFormat;
        fn AMediaCodec_getOutputFormat(c: *mut AMediaCodec) -> *mut AMediaFormat;
        fn AMediaFormat_getBuffer(
            f: *mut AMediaFormat,
            key: *const c_char,
            data: *mut *mut c_void,
            len: *mut usize,
        ) -> bool;
        fn AMediaCodec_dequeueInputBuffer(c: *mut AMediaCodec, timeout_us: i64) -> isize;
        fn AMediaCodec_getInputBuffer(c: *mut AMediaCodec, idx: usize, size: *mut usize) -> *mut u8;
        fn AMediaCodec_queueInputBuffer(
            c: *mut AMediaCodec,
            idx: usize,
            offset: i64,
            size: usize,
            pts: u64,
            flags: u32,
        ) -> i32;
        fn AMediaCodec_dequeueOutputBuffer(c: *mut AMediaCodec, info: *mut BufferInfo, timeout_us: i64) -> isize;
        fn AMediaCodec_getOutputBuffer(c: *mut AMediaCodec, idx: usize, size: *mut usize) -> *mut u8;
        fn AMediaCodec_releaseOutputBuffer(c: *mut AMediaCodec, idx: usize, render: bool) -> i32;
        fn AMediaFormat_new() -> *mut AMediaFormat;
        fn AMediaFormat_delete(f: *mut AMediaFormat) -> i32;
        fn AMediaFormat_setString(f: *mut AMediaFormat, name: *const c_char, value: *const c_char);
        fn AMediaFormat_setInt32(f: *mut AMediaFormat, name: *const c_char, value: i32);
        fn AMediaFormat_getInt32(f: *mut AMediaFormat, name: *const c_char, out: *mut i32) -> bool;
    }

    fn mime(codec: u32) -> &'static CStr {
        if codec == MEDIA_PIXFMT_HEVC {
            c"video/hevc"
        } else {
            c"video/avc"
        }
    }

    /// A new AMediaFormat with the mime, optional size (omitted when either is 0, since
    /// `AMediaCodecStore_findNextEncoderForFormat` matches every key set and rejects 0x0) and,
    /// given, the color format and profile; deleted by the caller.
    ///
    /// # Safety
    /// NDK calls; the caller deletes the format.
    unsafe fn format(
        codec: u32,
        width: u32,
        height: u32,
        color: Option<i32>,
        profile: Option<i32>,
    ) -> *mut AMediaFormat {
        // SAFETY: NDK calls on the format made here, with C strings that live through them.
        unsafe {
            let f = AMediaFormat_new();
            AMediaFormat_setString(f, AMEDIAFORMAT_KEY_MIME, mime(codec).as_ptr());
            if width > 0 && height > 0 {
                AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_WIDTH, width as i32);
                AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_HEIGHT, height as i32);
            }
            if let Some(color) = color {
                AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_COLOR_FORMAT, color);
            }
            if let Some(profile) = profile {
                AMediaFormat_setInt32(f, c"profile".as_ptr(), profile);
            }
            f
        }
    }

    // ---- Android 16's codec capabilities (API 36), by dlsym ----------------------------------------------------
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct AIntRange {
        lower: i32,
        upper: i32,
    }

    type FindNext = unsafe extern "C" fn(*const AMediaFormat, *mut *const c_void) -> i32;
    type InfoName = unsafe extern "C" fn(*const c_void) -> *const c_char;
    type InfoInt = unsafe extern "C" fn(*const c_void) -> i32;
    type FormatSupported = unsafe extern "C" fn(*const c_void, *const AMediaFormat) -> i32;
    type VideoCaps = unsafe extern "C" fn(*const c_void, *mut *const c_void) -> i32;
    type Range = unsafe extern "C" fn(*const c_void, *mut AIntRange) -> i32;
    type SizeSupported = unsafe extern "C" fn(*const c_void, i32, i32) -> i32;

    /// The API 36 functions this file uses (libmediandk of Android 16 has them; an older one has none).
    struct Store {
        find_next_encoder: FindNext,
        canonical_name: InfoName,
        is_vendor: InfoInt,
        codec_type: Option<InfoInt>,
        is_format_supported: FormatSupported,
        video_caps: VideoCaps,
        widths: Range,
        heights: Range,
        width_alignment: InfoInt,
        height_alignment: InfoInt,
        size_supported: SizeSupported,
    }

    fn store() -> Option<&'static Store> {
        static STORE: OnceLock<Option<Store>> = OnceLock::new();
        STORE
            .get_or_init(|| {
                let sym = |name: &CStr| {
                    // SAFETY: dlsym of a C string in the global namespace (libmediandk is linked into this program).
                    let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
                    (!p.is_null()).then_some(p)
                };
                // SAFETY: each pointer is the API 36 function of that name, transmuted to its C signature.
                unsafe {
                    Some(Store {
                        find_next_encoder: std::mem::transmute::<*mut c_void, FindNext>(sym(
                            c"AMediaCodecStore_findNextEncoderForFormat",
                        )?),
                        canonical_name: std::mem::transmute::<*mut c_void, InfoName>(sym(
                            c"AMediaCodecInfo_getCanonicalName",
                        )?),
                        is_vendor: std::mem::transmute::<*mut c_void, InfoInt>(sym(c"AMediaCodecInfo_isVendor")?),
                        codec_type: sym(c"AMediaCodecInfo_getMediaCodecInfoType")
                            .map(|p| std::mem::transmute::<*mut c_void, InfoInt>(p)),
                        is_format_supported: std::mem::transmute::<*mut c_void, FormatSupported>(sym(
                            c"AMediaCodecInfo_isFormatSupported",
                        )?),
                        video_caps: std::mem::transmute::<*mut c_void, VideoCaps>(sym(
                            c"AMediaCodecInfo_getVideoCapabilities",
                        )?),
                        widths: std::mem::transmute::<*mut c_void, Range>(sym(
                            c"ACodecVideoCapabilities_getSupportedWidths",
                        )?),
                        heights: std::mem::transmute::<*mut c_void, Range>(sym(
                            c"ACodecVideoCapabilities_getSupportedHeights",
                        )?),
                        width_alignment: std::mem::transmute::<*mut c_void, InfoInt>(sym(
                            c"ACodecVideoCapabilities_getWidthAlignment",
                        )?),
                        height_alignment: std::mem::transmute::<*mut c_void, InfoInt>(sym(
                            c"ACodecVideoCapabilities_getHeightAlignment",
                        )?),
                        size_supported: std::mem::transmute::<*mut c_void, SizeSupported>(sym(
                            c"ACodecVideoCapabilities_isSizeSupported",
                        )?),
                    })
                }
            })
            .as_ref()
    }

    /// An encoder's capabilities (the framework's objects live for the process).
    pub struct Caps {
        pub name: CString,
        pub vendor: bool,
        /// the sizes it takes (lower, upper) and their alignment
        pub widths: (u32, u32),
        pub heights: (u32, u32),
        pub align: (u32, u32),
        codec: u32,
        info: usize,
        video: usize,
    }

    impl Caps {
        /// Whether it codes width x height (8-bit).
        pub fn size(&self, width: u32, height: u32) -> bool {
            let store = store().expect("caps without a store");
            // SAFETY: the framework's video capabilities of this encoder.
            unsafe { (store.size_supported)(self.video as *const c_void, width as i32, height as i32) == 1 }
        }

        /// Whether it takes HEVC Main10 with P010 input at width x height.
        pub fn main10(&self, width: u32, height: u32) -> bool {
            let store = store().expect("caps without a store");
            // SAFETY: NDK calls on a format made and deleted here and the framework's codec info.
            unsafe {
                let f = format(self.codec, width, height, Some(COLOR_FORMAT_P010), Some(HEVC_PROFILE_MAIN10));
                let ok = (store.is_format_supported)(self.info as *const c_void, f) == 1;
                AMediaFormat_delete(f);
                ok
            }
        }

        /// The size it codes a width x height picture at (its smallest, its alignment).
        pub fn coded_size(&self, width: u32, height: u32) -> (u32, u32) {
            coded_size(width, height, (self.widths.0, self.heights.0), self.align)
        }
    }

    /// The first vendor encoder of `codec` (else the first) and its capabilities, once a process; why not, when
    /// this Android has no codec store (before 16) or no such encoder.
    pub fn caps(codec: u32) -> Result<&'static Caps, &'static str> {
        static HEVC: OnceLock<Result<Caps, &'static str>> = OnceLock::new();
        static AVC: OnceLock<Result<Caps, &'static str>> = OnceLock::new();
        let cell = if codec == MEDIA_PIXFMT_HEVC { &HEVC } else { &AVC };
        cell.get_or_init(|| {
            let store = store().ok_or("this Android's libmediandk has no AMediaCodecStore (API 36)")?;
            set_open_step(1);
            // SAFETY: NDK calls on a format made and deleted here; the infos are the framework's, for the process.
            let found = unsafe {
                let f = format(codec, 0, 0, None, None);
                let (mut info, mut first, mut vendor): (*const c_void, *const c_void, *const c_void) =
                    (std::ptr::null(), std::ptr::null(), std::ptr::null());
                while (store.find_next_encoder)(f, &mut info) == 0 && !info.is_null() {
                    if first.is_null() {
                        first = info;
                    }
                    if vendor.is_null() && (store.is_vendor)(info) == 1 {
                        vendor = info;
                    }
                }
                AMediaFormat_delete(f);
                if vendor.is_null() {
                    first
                } else {
                    vendor
                }
            };
            set_open_step(0);
            if found.is_null() {
                return Err("no encoder of the type");
            }
            // SAFETY: the framework's codec info and its capabilities.
            unsafe {
                let name = (store.canonical_name)(found);
                let name = if name.is_null() { CString::default() } else { CStr::from_ptr(name).to_owned() };
                let mut video = std::ptr::null();
                if (store.video_caps)(found, &mut video) != 0 || video.is_null() {
                    return Err("the encoder has no video capabilities");
                }
                let (mut w, mut h) = (AIntRange::default(), AIntRange::default());
                (store.widths)(video, &mut w);
                (store.heights)(video, &mut h);
                let positive = |v: i32| v.max(0) as u32;
                Ok(Caps {
                    name,
                    vendor: (store.is_vendor)(found) == 1,
                    widths: (positive(w.lower), positive(w.upper)),
                    heights: (positive(h.lower), positive(h.upper)),
                    align: (positive((store.width_alignment)(video)), positive((store.height_alignment)(video))),
                    codec,
                    info: found as usize,
                    video: video as usize,
                })
            }
        })
        .as_ref()
        .map_err(|e| *e)
    }

    // API 36 can distinguish a hardware encoder from vendor software.
    // Query the actual input and rate at session open. A missing symbol or
    // inconclusive answer preserves the ordinary codec selection.
    fn hardware_nv12(codec: u32, w: u32, h: u32, params: MediaCodecParams, current: Option<&Caps>) -> Option<CString> {
        const HARDWARE_ACCELERATED: i32 = 2; // AMediaCodecType_HARDWARE_ACCELERATED
        let store = store()?;
        let codec_type = store.codec_type?;
        set_open_step(1);
        // SAFETY: the format is private to this call. Codec information is
        // framework-owned, and the selected canonical name is copied out.
        let selected = unsafe {
            let f = format(codec, w, h, Some(COLOR_FORMAT_NV12), None);
            AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_FRAME_RATE, params.fps);
            AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_BIT_RATE, params.bitrate_bps);
            let supported =
                |info| codec_type(info) == HARDWARE_ACCELERATED && (store.is_format_supported)(info, f) == 1;
            let mut selected = None;
            if !current.is_some_and(|c| !c.name.is_empty() && supported(c.info as *const c_void)) {
                let mut info = std::ptr::null();
                while (store.find_next_encoder)(f, &mut info) == 0 && !info.is_null() {
                    if supported(info) {
                        let name = (store.canonical_name)(info);
                        if !name.is_null() && !CStr::from_ptr(name).is_empty() {
                            selected = Some(CStr::from_ptr(name).to_owned());
                            break;
                        }
                    }
                }
            }
            AMediaFormat_delete(f);
            selected
        };
        set_open_step(0);
        selected
    }

    /// A started MediaCodec encoder; stopped and deleted on drop.
    struct MediaCodec(*mut AMediaCodec, u32);

    // SAFETY: an AMediaCodec may be used from any thread, one at a time (the session is behind the device's lock or
    // the helper's one thread).
    unsafe impl Send for MediaCodec {}

    impl MediaCodec {
        /// Opens the encoder `name` (else the type's first) of `codec` at width x height with `params`, P010 and Main10
        /// for `ten`, and reads its input rows ("stride", "slice-height"; -1 when it does not say). If optional
        /// streaming extension keys (`low-latency`, `max-bframes`, `prepend-sps-pps-to-idr-frames`) or CBR are refused
        /// by a vendor HAL, retries cleanly with plain VBR + GOP + bitrate.
        fn open(
            name: Option<&CStr>,
            codec: u32,
            ten: bool,
            params: MediaCodecParams,
            width: u32,
            height: u32,
        ) -> Option<(MediaCodec, i32, i32)> {
            if let Some(opened) = Self::open_once(name, codec, ten, params, width, height) {
                return Some(opened);
            }
            params.retries().find_map(|retry| Self::open_once(name, codec, ten, retry, width, height))
        }

        fn open_once(
            name: Option<&CStr>,
            codec: u32,
            ten: bool,
            params: MediaCodecParams,
            width: u32,
            height: u32,
        ) -> Option<(MediaCodec, i32, i32)> {
            // SAFETY: NDK calls with valid C strings; every object made here is deleted here or by Drop.
            unsafe {
                set_open_step(2);
                let c = match name {
                    Some(name) => AMediaCodec_createCodecByName(name.as_ptr()),
                    None => AMediaCodec_createEncoderByType(mime(codec).as_ptr()),
                };
                if c.is_null() {
                    set_open_step(0);
                    return None;
                }
                let (color, profile) =
                    if ten { (COLOR_FORMAT_P010, Some(HEVC_PROFILE_MAIN10)) } else { (COLOR_FORMAT_NV12, None) };
                let f = format(codec, width, height, Some(color), profile);
                AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_FRAME_RATE, params.fps);
                AMediaFormat_setInt32(f, c"i-frame-interval".as_ptr(), params.i_frame_interval_sec);
                AMediaFormat_setInt32(f, c"bitrate-mode".as_ptr(), params.bitrate_mode);
                if let Some(quality) = params.quality {
                    AMediaFormat_setInt32(f, c"quality".as_ptr(), quality);
                }
                AMediaFormat_setInt32(f, AMEDIAFORMAT_KEY_BIT_RATE, params.bitrate_bps);
                if params.prepend_headers {
                    AMediaFormat_setInt32(f, c"prepend-sps-pps-to-idr-frames".as_ptr(), 1);
                }
                if params.i_frame_interval_sec == -1 && !ten {
                    // Android MediaFormat constants for BT.709, limited
                    // range, SDR video. Only the screen sender signals this.
                    AMediaFormat_setInt32(f, c"color-standard".as_ptr(), 1);
                    AMediaFormat_setInt32(f, c"color-range".as_ptr(), 2);
                    AMediaFormat_setInt32(f, c"color-transfer".as_ptr(), 3);
                    AMediaFormat_setInt32(f, c"latency".as_ptr(), 0);
                    AMediaFormat_setInt32(f, c"priority".as_ptr(), 0);
                } else if params.low_latency {
                    AMediaFormat_setInt32(f, c"low-latency".as_ptr(), 1);
                }
                if let Some(max_bframes) = params.max_bframes {
                    AMediaFormat_setInt32(f, c"max-bframes".as_ptr(), max_bframes);
                }
                set_open_step(3);
                let rc = AMediaCodec_configure(c, f, std::ptr::null_mut(), std::ptr::null_mut(), CONFIGURE_FLAG_ENCODE);
                AMediaFormat_delete(f);
                set_open_step(4);
                if rc != AMEDIA_OK || AMediaCodec_start(c) != AMEDIA_OK {
                    AMediaCodec_delete(c);
                    set_open_step(0);
                    return None;
                }
                set_open_step(5);
                let (mut stride, mut slice) = (-1, -1);
                let input = AMediaCodec_getInputFormat(c);
                if !input.is_null() {
                    AMediaFormat_getInt32(input, c"stride".as_ptr(), &mut stride);
                    AMediaFormat_getInt32(input, c"slice-height".as_ptr(), &mut slice);
                    AMediaFormat_delete(input);
                }
                set_open_step(0);
                Some((MediaCodec(c, codec), stride, slice))
            }
        }
    }

    impl Drop for MediaCodec {
        fn drop(&mut self) {
            // SAFETY: a started codec of ours, stopped and deleted once.
            unsafe {
                AMediaCodec_stop(self.0);
                AMediaCodec_delete(self.0);
            }
        }
    }

    impl Codec for MediaCodec {
        fn dequeue_input(&mut self, timeout_us: i64) -> isize {
            // SAFETY: our codec.
            unsafe { AMediaCodec_dequeueInputBuffer(self.0, timeout_us) }
        }

        fn input_buffer(&mut self, index: usize) -> Option<&mut [u8]> {
            let mut cap = 0;
            // SAFETY: a dequeued input buffer of our codec: `cap` bytes, ours until it is queued.
            unsafe {
                let p = AMediaCodec_getInputBuffer(self.0, index, &mut cap);
                (!p.is_null()).then(|| std::slice::from_raw_parts_mut(p, cap))
            }
        }

        fn queue_input(&mut self, index: usize, size: usize, pts_us: u64, flags: u32) -> bool {
            // SAFETY: a dequeued input buffer of our codec.
            unsafe { AMediaCodec_queueInputBuffer(self.0, index, 0, size, pts_us, flags) == AMEDIA_OK }
        }

        fn dequeue_output(&mut self, info: &mut BufferInfo, timeout_us: i64) -> isize {
            // SAFETY: our codec and a BufferInfo of the NDK's layout.
            unsafe { AMediaCodec_dequeueOutputBuffer(self.0, info, timeout_us) }
        }

        fn output_buffer(&mut self, index: usize) -> Option<&[u8]> {
            let mut cap = 0;
            // SAFETY: a dequeued output buffer of our codec: `cap` bytes until it is released.
            unsafe {
                let p = AMediaCodec_getOutputBuffer(self.0, index, &mut cap);
                (!p.is_null()).then(|| std::slice::from_raw_parts(p, cap))
            }
        }

        fn output_headers(&mut self) -> Option<OutputHeaders> {
            // SAFETY: this encoder just reported a format change. MediaCodec
            // owns the two read-only buffers while the returned format lives.
            unsafe {
                let format = AMediaCodec_getOutputFormat(self.0);
                if format.is_null() {
                    return None;
                }
                let csd = |key: &CStr| {
                    let (mut data, mut len) = (std::ptr::null_mut(), 0usize);
                    if AMediaFormat_getBuffer(format, key.as_ptr(), &mut data, &mut len)
                        && !data.is_null()
                        && len <= isize::MAX as usize
                    {
                        std::slice::from_raw_parts(data.cast::<u8>(), len)
                    } else {
                        &[]
                    }
                };
                let result = if self.1 == MEDIA_PIXFMT_HEVC {
                    super::hevc_headers(csd(c"csd-0")).map(OutputHeaders::Hevc)
                } else {
                    super::avc_headers(csd(c"csd-0"), csd(c"csd-1")).map(OutputHeaders::Avc)
                };
                AMediaFormat_delete(format);
                result
            }
        }

        fn release_output(&mut self, index: usize) {
            // SAFETY: a dequeued output buffer of our codec.
            unsafe { AMediaCodec_releaseOutputBuffer(self.0, index, false) };
        }

        fn flush(&mut self) -> bool {
            // SAFETY: our started codec, in synchronous mode (no callback set): after the flush it takes input again.
            unsafe { AMediaCodec_flush(self.0) == AMEDIA_OK }
        }

        fn request_sync(&mut self) -> bool {
            // SAFETY: started codec; AMediaFormat created and deleted here; "request-sync" = 1 triggers an immediate
            // IDR frame on the next queued input buffer (AMediaCodec_setParameters is API 26+).
            unsafe {
                let params = AMediaFormat_new();
                if params.is_null() {
                    return false;
                }
                AMediaFormat_setInt32(params, c"request-sync".as_ptr(), 1);
                let rc = AMediaCodec_setParameters(self.0, params);
                AMediaFormat_delete(params);
                rc == AMEDIA_OK
            }
        }

        fn set_bitrate(&mut self, bitrate_bps: i32) -> bool {
            if bitrate_bps <= 0 {
                return false;
            }
            // SAFETY: started codec; AMediaFormat created and deleted here; "video-bitrate" updates target bitrate
            // dynamically (AMediaCodec_setParameters is API 26+).
            unsafe {
                let params = AMediaFormat_new();
                if params.is_null() {
                    return false;
                }
                AMediaFormat_setInt32(params, c"video-bitrate".as_ptr(), bitrate_bps);
                let rc = AMediaCodec_setParameters(self.0, params);
                AMediaFormat_delete(params);
                rc == AMEDIA_OK
            }
        }
    }

    /// The coded sizes MediaCodec refused Main10 at, this process: not tried again.
    fn main10_refused() -> &'static Mutex<Vec<(u32, u32)>> {
        static REFUSED: OnceLock<Mutex<Vec<(u32, u32)>>> = OnceLock::new();
        REFUSED.get_or_init(Mutex::default)
    }

    /// The backend ("mediacodec").
    #[derive(Clone, Copy, Debug, Default)]
    pub struct NdkBackend;

    impl Backend for NdkBackend {
        fn name(&self) -> &'static str {
            "mediacodec"
        }

        fn open(&self, codec: u32, input: u32, width: u32, height: u32) -> Option<Box<dyn Session>> {
            self.open_with_config(codec, input, width, height, &EncoderConfig::default())
        }

        fn open_with_config(
            &self,
            codec: u32,
            input: u32,
            width: u32,
            height: u32,
            config: &EncoderConfig,
        ) -> Option<Box<dyn Session>> {
            let caps = caps(codec).ok();
            let (cw, ch) = caps.map_or((width, height), |c| c.coded_size(width, height));
            let name = caps.map(|c| c.name.as_c_str()).filter(|n| !n.is_empty());
            let ten = input == MEDIA_PIXFMT_P010;
            let refused =
                |size| main10_refused().lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&size);
            // encoder-10bit=8bit or nv12 (docs/switches.md): Main10 is never tried
            let main10 = crate::switches::ten_bit() == crate::switches::TenBit::Main10;
            if ten
                && main10
                && codec == MEDIA_PIXFMT_HEVC
                && !refused((cw, ch))
                && caps.is_none_or(|c| c.main10(cw, ch))
            {
                let first = resolve_codec_params(codec, cw, ch, config, true);
                let second = resolve_codec_params(codec, cw, ch, config, false);
                let attempts: &[MediaCodecParams] = if first == second { &[first] } else { &[first, second] };
                for &params in attempts {
                    if let Some((c, stride, slice)) = MediaCodec::open(name, codec, true, params, cw, ch) {
                        let layout = Layout::new(2, 2, width, height, cw, ch).with_rows(stride, slice);
                        return Some(Box::new(CodecSession::new(c, layout, Coding::Main10)));
                    }
                }
                main10_refused().lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((cw, ch));
            }
            let first = resolve_codec_params(codec, cw, ch, config, true);
            let second = resolve_codec_params(codec, cw, ch, config, false);
            let opened = super::open_stream(
                input,
                first,
                name,
                || hardware_nv12(codec, cw, ch, first, caps),
                |name| {
                    MediaCodec::open(name, codec, false, first, cw, ch).or_else(|| {
                        (second != first).then(|| MediaCodec::open(name, codec, false, second, cw, ch)).flatten()
                    })
                },
            )?;
            let (c, stride, slice) = opened;
            let layout = Layout::new(if ten { 2 } else { 1 }, 1, width, height, cw, ch).with_rows(stride, slice);
            Some(Box::new(CodecSession::new(c, layout, if ten { Coding::TenAsEight } else { Coding::Eight })))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A codec of input buffers of `cap` bytes whose output is what was queued, as it was given.
    #[derive(Default)]
    struct Fake {
        cap: usize,
        inputs: Vec<Vec<u8>>,
        queued: Vec<(usize, usize, u64, u32)>,
        /// `queued.len()` at each `request_sync()` call, proving sync was requested right before the target frame.
        sync_requests: Vec<usize>,
        bitrates: Vec<i32>,
        outputs: Vec<(Vec<u8>, BufferInfo)>,
        format_headers: Option<OutputHeaders>,
        released: Vec<usize>,
        busy: bool,
        refuse: bool,
        refuse_params: bool,
        /// an end of stream was queued: as MediaCodec, no input is taken until a flush
        ended: bool,
        flushes: usize,
    }

    impl Codec for Fake {
        fn dequeue_input(&mut self, _timeout_us: i64) -> isize {
            if self.busy {
                return -1;
            }
            self.inputs.push(vec![0; self.cap]);
            self.inputs.len() as isize - 1
        }
        fn input_buffer(&mut self, index: usize) -> Option<&mut [u8]> {
            self.inputs.get_mut(index).map(|v| v.as_mut_slice())
        }
        fn queue_input(&mut self, index: usize, size: usize, pts_us: u64, flags: u32) -> bool {
            self.queued.push((index, size, pts_us, flags));
            if self.ended {
                return false;
            }
            if size > 0 {
                let info = BufferInfo {
                    offset: 2,
                    size: size as i32,
                    presentation_time_us: pts_us as i64,
                    flags: BUFFER_FLAG_KEY_FRAME,
                };
                let mut data = vec![0xee, 0xee];
                data.extend_from_slice(&self.inputs[index][..size]);
                self.outputs.push((data, info));
            }
            if flags & BUFFER_FLAG_END_OF_STREAM != 0 {
                self.outputs.push((Vec::new(), BufferInfo { flags, ..Default::default() }));
                self.ended = true;
            }
            !self.refuse
        }
        fn dequeue_output(&mut self, info: &mut BufferInfo, _timeout_us: i64) -> isize {
            if self.format_headers.is_some() {
                return INFO_OUTPUT_FORMAT_CHANGED;
            }
            match self.outputs.first() {
                Some((_, i)) => {
                    *info = *i;
                    0
                }
                None => INFO_TRY_AGAIN_LATER,
            }
        }
        fn output_headers(&mut self) -> Option<OutputHeaders> {
            self.format_headers.take()
        }
        fn output_buffer(&mut self, _index: usize) -> Option<&[u8]> {
            self.outputs.first().map(|o| o.0.as_slice())
        }
        fn release_output(&mut self, index: usize) {
            self.released.push(index);
            self.outputs.remove(0);
        }
        fn request_sync(&mut self) -> bool {
            self.sync_requests.push(self.queued.len());
            !self.refuse_params
        }
        fn set_bitrate(&mut self, bitrate_bps: i32) -> bool {
            self.bitrates.push(bitrate_bps);
            !self.refuse_params
        }
        fn flush(&mut self) -> bool {
            self.flushes += 1;
            self.outputs.clear();
            self.ended = false;
            true
        }
    }

    /// A 2x2 NV12 frame: Y 1 2 3 4, then one chroma pair 5 6.
    const NV12_2X2: [u8; 6] = [1, 2, 3, 4, 5, 6];

    #[test]
    fn standalone_headers_leave_the_first_picture_outstanding() {
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Mutex};
        let (writer, mut receiver) = UnixStream::pair().unwrap();
        receiver.set_read_timeout(Some(std::time::Duration::from_secs(1))).unwrap();
        let link = Arc::new(Mutex::new(std::fs::File::from(std::os::fd::OwnedFd::from(writer))));
        let mut s = CodecSession::new(Fake::default(), Layout::new(1, 1, 2, 2, 2, 2), Coding::Eight);
        let mut buf = [0u8; 32];
        for (flags, byte, count) in [
            (BUFFER_FLAG_CODEC_CONFIG, 0x67, 0),
            (BUFFER_FLAG_KEY_FRAME | BUFFER_FLAG_CODEC_CONFIG, 0x65, 1),
            (0, 0x41, 1),
        ] {
            s.codec.outputs.push((vec![byte], BufferInfo { size: 1, flags, ..Default::default() }));
            assert_eq!(crate::helper::after_feed(&link, 17, &mut s, &mut buf), count);
            let msg = crate::link::EncMsg::receive(&mut receiver).unwrap();
            assert_eq!((msg.session, msg.len), (17, 1));
            std::io::Read::read_exact(&mut receiver, &mut buf[..1]).unwrap();
            assert_eq!(buf[0], byte);
        }
    }

    #[test]
    fn a_frame_and_the_end() {
        let layout = Layout::new(1, 1, 2, 2, 2, 2);
        let mut s = CodecSession::new(Fake { cap: 16, ..Default::default() }, layout, Coding::Eight);
        let mut buf = [0u8; 32];
        assert_eq!(s.poll(&mut buf), Ok(Polled::default())); // try again later
        assert_eq!(s.feed(&NV12_2X2, 42, false), Ok(()));
        assert_eq!(s.poll(&mut buf), Ok(Polled { bytes: 6, key: true, pts_us: 42, eos: false }));
        assert_eq!(&buf[..6], &NV12_2X2); // from the buffer's offset
        assert_eq!(s.drain(), Ok(()));
        assert_eq!(s.drain(), Ok(())); // once
        assert_eq!(s.codec.queued.len(), 2);
        assert_eq!(s.poll(&mut buf), Ok(Polled { eos: true, ..Polled::default() }));
        assert_eq!(s.codec.released, [0, 0]);
        assert_eq!(s.coding(), Coding::Eight);
    }

    /// zm110: CMCapture's second movie on the same compression session. After the first drain's end the codec is
    /// flushed once, the next frame is a key frame and is coded, and the second drain has its own end of stream.
    #[test]
    fn a_second_movie_after_a_drain() {
        let layout = Layout::new(1, 1, 2, 2, 2, 2);
        let mut s = CodecSession::new(Fake { cap: 16, ..Default::default() }, layout, Coding::Eight);
        let mut buf = [0u8; 32];
        assert_eq!(s.feed(&NV12_2X2, 1, false), Ok(()));
        assert_eq!(s.drain(), Ok(()));
        assert_eq!(s.poll(&mut buf).map(|p| p.bytes), Ok(6));
        assert_eq!(s.poll(&mut buf), Ok(Polled { eos: true, ..Polled::default() }));
        assert_eq!(s.codec.flushes, 0); // not before the next frame
        assert_eq!(s.feed(&NV12_2X2, 2, false), Ok(()));
        assert_eq!(s.codec.flushes, 1);
        assert_eq!(s.codec.sync_requests, [s.codec.queued.len() - 1]); // a key frame asked just before it
        assert_eq!(s.poll(&mut buf), Ok(Polled { bytes: 6, key: true, pts_us: 2, eos: false }));
        assert_eq!(s.feed(&NV12_2X2, 3, false), Ok(()));
        assert_eq!(s.codec.flushes, 1); // once a drain
        assert_eq!(s.poll(&mut buf).map(|p| p.pts_us), Ok(3));
        assert_eq!(s.drain(), Ok(()));
        assert_eq!(s.poll(&mut buf), Ok(Polled { eos: true, ..Polled::default() }));
        // a drain right after a drain's end: flushed, and its own end of stream
        assert_eq!(s.drain(), Ok(()));
        assert_eq!(s.codec.flushes, 2);
        assert_eq!(s.poll(&mut buf), Ok(Polled { eos: true, ..Polled::default() }));
        // a drain whose end never came out (the helper answers the guest after 2 s anyway): the next frame flushes too
        assert_eq!(s.drain(), Ok(()));
        assert_eq!(s.codec.flushes, 3);
        assert_eq!(s.feed(&NV12_2X2, 4, false), Ok(()));
        assert_eq!(s.codec.flushes, 4);
        assert_eq!(s.poll(&mut buf).map(|p| p.pts_us), Ok(4));
    }

    #[test]
    fn avc_csd_reads_split_or_packed_sets_without_consuming_their_buffers() {
        let sps = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0d, 0, 0, 3, 0, 0x10];
        let pps = [0, 0, 1, 0x68, 0xcb, 0x83, 0xcb, 0x20];
        let packed = [&[9][..], &sps, &pps, &[0, 0, 8]].concat();
        let view = &packed[1..packed.len() - 1];
        let expected = [&sps[..], &[0], &pps].concat();
        assert_eq!(avc_headers(&sps, &pps), Some(expected.clone()));
        assert_eq!(avc_headers(view, &[]), Some(expected.clone()));
        assert_eq!(avc_headers(view, &[]), Some(expected));
        assert_eq!(packed, [&[9][..], &sps, &pps, &[0, 0, 8]].concat());
        for bad in [
            &[][..],
            &[0x67, 0x42],
            &[0, 0, 1],
            &[0, 0, 1, 0x67],
            &[0, 0, 1, 0xe7, 0x42],
            &[0, 0, 1, 0x07, 0x42],
            &[0, 0, 1, 0x65, 0x42],
            &pps,
        ] {
            assert!(avc_headers(bad, &pps).is_none());
        }
        assert!(avc_headers(&sps, &[]).is_none());
        assert!(avc_headers(view, &pps).is_none());
        assert!(avc_headers(&sps, &sps).is_none());
        assert!(avc_headers(&[view, &[0, 0, 1]].concat(), &[]).is_none());
        let mut long = vec![0x55; 4 + 65536];
        long[..5].copy_from_slice(&[0, 0, 0, 1, 0x67]);
        assert!(avc_headers(&long, &pps).is_none());
        assert!(avc_headers(&long[..long.len() - 1], &pps).is_some());
    }

    #[test]
    fn screen_hevc_csd_requires_all_three_sets_and_only_fills_a_missing_prefix() {
        let vps = [0, 0, 0, 1, 64, 1, 0x45];
        let sps = [0, 0, 1, 66, 1, 0x81, 0, 0, 3, 0, 0x13];
        let pps = [0, 0, 0, 1, 68, 1, 0x55];
        let sei = [0, 0, 1, 78, 1, 0x67];
        let packed = [&sei[..], &sps, &vps, &pps, &[0, 0]].concat();
        let expected = [&vps[..], &[0], &sps, &pps].concat();
        assert_eq!(hevc_headers(&packed), Some(expected.clone()));
        assert!(hevc_headers(&packed[..packed.len() - 4]).is_none());
        assert!(hevc_headers(&[&sps[..], &pps].concat()).is_none());
        let frame = [0, 0, 0, 1, 38, 1, 0x81];
        let headers = OutputHeaders::Hevc(expected.clone());
        assert_eq!(headers.prefix(&frame, BUFFER_FLAG_KEY_FRAME), expected);
        assert!(headers.prefix(&vps, BUFFER_FLAG_KEY_FRAME).is_empty());
        assert!(headers.prefix(&sps, BUFFER_FLAG_CODEC_CONFIG).is_empty());
        let mut codec = Fake { format_headers: Some(headers), ..Fake::default() };
        codec.outputs.push((
            frame.to_vec(),
            BufferInfo { size: frame.len() as i32, flags: BUFFER_FLAG_KEY_FRAME, ..BufferInfo::default() },
        ));
        let mut session = CodecSession::new(codec, Layout::new(1, 1, 2, 2, 2, 2), Coding::Eight);
        let mut short = [0xaa; 8];
        assert_eq!(session.poll(&mut short), Ok(Polled::default()));
        assert_eq!(session.poll(&mut short), Err(libc::ENOSPC));
        assert_eq!(short, [0xaa; 8]);
        assert_eq!(session.codec.released, [0]);
    }

    #[test]
    fn format_headers_fill_only_a_missing_output_configuration() {
        let headers = vec![0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x0d, 0, 0, 0, 1, 0x68, 0x83];
        let frame = [0, 0, 1, 0x65, 0x8f];
        let inline = [&headers[..], &frame].concat();
        for (first, flags, expect) in [
            (&frame[..], BUFFER_FLAG_KEY_FRAME, &inline[..]),
            (&inline[..], BUFFER_FLAG_KEY_FRAME, &inline[..]),
            (&headers[..], BUFFER_FLAG_CODEC_CONFIG, &headers[..]),
        ] {
            let mut fake = Fake { format_headers: Some(OutputHeaders::Avc(headers.clone())), ..Fake::default() };
            for (packet, flags) in [(first, flags), (&frame[..], BUFFER_FLAG_KEY_FRAME)] {
                fake.outputs.push((
                    [&[0x11, 0x22][..], packet, &[0xee]].concat(),
                    BufferInfo { offset: 2, size: packet.len() as i32, presentation_time_us: 12, flags },
                ));
            }
            let mut session = CodecSession::new(fake, Layout::new(1, 1, 2, 2, 2, 2), Coding::Eight);
            let mut out = [0xaa; 64];
            assert_eq!(session.poll(&mut out), Ok(Polled::default()));
            let (p, config) = session.poll_with_config(&mut out).unwrap();
            assert_eq!(p.pts_us, 12);
            assert_eq!(config, flags == BUFFER_FLAG_CODEC_CONFIG);
            assert_eq!(&out[..p.bytes], expect);
            let next = session.poll(&mut out).unwrap();
            assert_eq!(&out[..next.bytes], &frame);
            assert_eq!(session.codec.released.len(), 2);
        }
    }

    #[test]
    fn refusals() {
        let layout = Layout::new(1, 1, 2, 2, 2, 2);
        let mut s = CodecSession::new(Fake { cap: 4, ..Default::default() }, layout, Coding::Eight);
        assert_eq!(s.feed(&NV12_2X2[..5], 0, false), Err(libc::EINVAL)); // shorter than a frame: not even dequeued
        assert!(s.codec.queued.is_empty());
        assert_eq!(s.feed(&NV12_2X2, 0, false), Err(libc::EINVAL)); // larger than the input buffer: given back empty
        assert_eq!(s.codec.queued, [(0, 0, 0, 0)]);
        s.codec.busy = true;
        assert_eq!(s.feed(&NV12_2X2, 0, false), Err(libc::EAGAIN));
        assert_eq!(s.drain(), Err(libc::EAGAIN));
        s.codec.busy = false;
        s.codec.cap = 64;
        assert_eq!(s.feed(&NV12_2X2, 0, false), Ok(()));
        assert_eq!(s.poll(&mut [0u8; 4]), Err(libc::ENOSPC)); // a unit larger than the buffer: released, an error
        assert!(s.codec.outputs.is_empty());
        s.codec.refuse = true;
        assert_eq!(s.feed(&NV12_2X2, 0, false), Err(libc::EIO));
    }

    /// A tightly packed P010 frame of w x h: luma (x, y) = 10-bit (x + 4y) * 9, chroma pair x of row y = (300 + x + y,
    /// 600 + x - y), each in the high 10 bits of 16.
    fn p010(w: usize, h: usize) -> Vec<u8> {
        let mut f = Vec::new();
        let mut put = |v: usize| f.extend_from_slice(&(((v % 1024) as u16) << 6).to_le_bytes());
        for y in 0..h {
            for x in 0..w {
                put((x + 4 * y) * 9);
            }
        }
        for y in 0..h / 2 {
            for x in 0..w / 2 {
                put(300 + x + y);
                put(600 + x - y);
            }
        }
        f
    }

    fn at16(b: &[u8], i: usize) -> u32 {
        u32::from(b[2 * i]) | u32::from(b[2 * i + 1]) << 8
    }

    #[test]
    fn main10_takes_p010_as_it_is_and_pads_to_the_codec() {
        // 84x84 P010 into a codec of 96x96 with a stride of 256 bytes and 112 luma rows (its input format's)
        let layout = Layout::new(2, 2, 84, 84, 96, 96).with_rows(256, 112);
        assert_eq!((layout.stride, layout.slice_height), (256, 112));
        let frame = p010(84, 84);
        assert_eq!(frame.len(), layout.frame_bytes());
        let mut to = vec![0u8; layout.buffer_bytes()];
        assert!(layout.place(&frame, &mut to));
        let luma = |x: usize, y: usize| at16(&to[y * 256..], x);
        let chroma = |x: usize, y: usize, c: usize| at16(&to[256 * 112 + y * 256..], 2 * x + c);
        let want = |v: usize| ((v % 1024) as u32) << 6;
        assert_eq!(luma(0, 0), want(0));
        assert_eq!(luma(83, 83), want((83 + 4 * 83) * 9));
        assert_eq!(luma(95, 10), want((83 + 40) * 9)); // the last column repeated
        assert_eq!(luma(5, 95), want((5 + 4 * 83) * 9)); // the last row repeated
        assert_eq!(chroma(3, 2, 0), want(300 + 5));
        assert_eq!(chroma(41, 41, 1), want(600));
        assert_eq!(chroma(47, 47, 0), want(300 + 41 + 41)); // the last pair, last row, repeated
        assert_eq!(chroma(47, 47, 1), want(600));
    }

    #[test]
    fn ten_bit_into_an_eight_bit_codec_is_the_high_byte() {
        let layout = Layout::new(2, 1, 4, 2, 4, 2);
        let frame = p010(4, 2);
        let mut to = vec![0u8; layout.buffer_bytes()];
        assert_eq!(to.len(), 12);
        assert!(layout.place(&frame, &mut to));
        let high = |i: usize| frame[2 * i + 1];
        assert_eq!(to, (0..12).map(high).collect::<Vec<_>>());
        // and an 8-bit frame into a P010 codec: v * 257, the low 6 bits clear
        let layout = Layout::new(1, 2, 2, 2, 2, 2);
        let mut to = vec![0u8; layout.buffer_bytes()];
        assert!(layout.place(&[0, 255, 128, 1, 7, 9], &mut to));
        assert_eq!(at16(&to, 1), 0xffc0);
        assert_eq!(at16(&to, 2), (128 * 257) & 0xffc0);
        assert_eq!(at16(&to, 5), (9 * 257) & 0xffc0);
    }

    #[test]
    fn rows_and_refused_layouts() {
        // a stride given in samples for P010 is taken as bytes; one too short for the row is not taken; a slice
        // height below the picture is not taken
        assert_eq!(Layout::new(2, 2, 96, 96, 96, 96).with_rows(128, -1).stride, 256);
        assert_eq!(Layout::new(2, 2, 96, 96, 96, 96).with_rows(64, 90), Layout::new(2, 2, 96, 96, 96, 96));
        assert_eq!(Layout::new(1, 1, 96, 96, 96, 96).with_rows(128, 128).buffer_bytes(), 128 * (128 + 48));
        let mut to = vec![0u8; 64];
        assert!(!Layout::new(1, 1, 3, 2, 4, 2).place(&[0; 9], &mut to)); // an odd width
        assert!(!Layout::new(1, 1, 4, 2, 2, 2).place(&[0; 12], &mut to)); // a codec smaller than the frame
        assert!(!Layout::new(1, 1, 4, 4, 4, 4).place(&[0; 23], &mut to)); // a short frame
        assert!(!Layout::new(1, 1, 8, 8, 8, 8).place(&[0; 96], &mut to)); // a short buffer
    }

    #[test]
    fn hardware_nv12_stream_keeps_the_previous_choice_as_a_single_fallback() {
        use crate::proto::{MEDIA_PIXFMT_HEVC, MEDIA_PIXFMT_NV12, MEDIA_PIXFMT_P010};
        let video = resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 1080, &EncoderConfig::default(), true);
        let still = resolve_codec_params(MEDIA_PIXFMT_HEVC, 512, 512, &EncoderConfig::default(), true);
        for (input, params) in [(MEDIA_PIXFMT_P010, video), (MEDIA_PIXFMT_NV12, still)] {
            let result = open_stream(
                input,
                params,
                Some(c"vendor"),
                || panic!("unrelated session"),
                |n| Some(n.unwrap() == c"vendor"),
            );
            assert_eq!(result, Some(true));
        }
        for (preferred, success, expected) in [
            (Some(c"hardware"), true, vec![c"hardware"]),
            (Some(c"hardware"), false, vec![c"hardware", c"vendor"]),
            (Some(c"vendor"), false, vec![c"vendor"]),
            (None, true, vec![c"vendor"]),
        ] {
            let mut tried = Vec::new();
            let result = open_stream(
                MEDIA_PIXFMT_NV12,
                video,
                Some(c"vendor"),
                || preferred.map(ToOwned::to_owned),
                |n| {
                    let name = n.unwrap();
                    tried.push(name.to_owned());
                    (success || name == c"vendor").then_some(())
                },
            );
            assert_eq!(tried.iter().map(|n| n.as_c_str()).collect::<Vec<_>>(), expected);
            assert!(result.is_some());
        }
        let fallback = open_stream(MEDIA_PIXFMT_NV12, video, None, || None, |n| Some(n.is_none()));
        assert_eq!(fallback, Some(true));
    }

    #[test]
    fn coded_sizes() {
        assert_eq!(coded_size(84, 84, (96, 96), (2, 2)), (96, 96));
        assert_eq!(coded_size(84, 84, (128, 128), (16, 16)), (128, 128));
        assert_eq!(coded_size(130, 98, (96, 96), (16, 8)), (144, 104));
        assert_eq!(coded_size(84, 84, (0, 0), (0, 0)), (84, 84)); // no capabilities: as it is
    }

    #[test]
    fn force_key_requests_sync_before_queue_input_and_set_bitrate_forwards() {
        let layout = Layout::new(1, 1, 2, 2, 2, 2);
        let mut s = CodecSession::new(Fake { cap: 16, ..Default::default() }, layout, Coding::Eight);
        // Normal frame: no sync request.
        assert_eq!(s.feed(&NV12_2X2, 10, false), Ok(()));
        assert!(s.codec.sync_requests.is_empty());
        // Forced keyframe: request_sync runs right before frame index 1 is queued.
        assert_eq!(s.feed(&NV12_2X2, 20, true), Ok(()));
        assert_eq!(s.codec.sync_requests, [1]);
        assert_eq!(s.codec.queued.len(), 2);
        // Invalid frame or busy codec must not emit a stray sync request.
        assert_eq!(s.feed(&NV12_2X2[..5], 30, true), Err(libc::EINVAL));
        s.codec.busy = true;
        assert_eq!(s.feed(&NV12_2X2, 40, true), Err(libc::EAGAIN));
        assert_eq!(s.codec.sync_requests, [1]);
        // Dynamic bitrate updates clamp and propagate to the codec.
        assert_eq!(s.set_bitrate(4_000_000), Ok(()));
        assert_eq!(s.set_bitrate(100), Ok(()));
        assert_eq!(s.codec.bitrates, [4_000_000, 64_000]);
        s.codec.refuse_params = true;
        assert_eq!(s.set_bitrate(2_000_000), Err(libc::EIO));
        // Even if setParameters("request-sync") fails softly, the frame itself still queues.
        s.codec.busy = false;
        assert_eq!(s.feed(&NV12_2X2, 50, true), Ok(()));
        assert_eq!(s.codec.sync_requests, [1, 2]);
    }

    #[test]
    fn airplay_screen_uses_sender_timed_sync_and_retains_it_if_cbr_is_refused() {
        use crate::proto::MEDIA_PIXFMT_HEVC;
        let mut cfg = EncoderConfig {
            bitrate_bps: 10_000_000,
            gop_frames: Some(crate::backend::AIRPLAY_SCREEN_GOP),
            fps: 60,
            bitrate_mode: BitrateMode::Cbr,
            prepend_headers: Some(true),
        };
        let params = resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 886, &cfg, true);
        assert_eq!(
            (params.i_frame_interval_sec, params.bitrate_mode, params.max_bframes),
            (-1, BITRATE_MODE_CBR, Some(0))
        );
        assert_eq!((params.bitrate_bps, params.fps), (10_000_000, 60));
        assert!(params.low_latency && params.prepend_headers);
        let retries: Vec<_> = params.retries().collect();
        assert_eq!(retries.len(), 3);
        assert_eq!(retries[0], MediaCodecParams { bitrate_mode: BITRATE_MODE_VBR, ..params });
        assert_eq!((retries[1].i_frame_interval_sec, retries[1].max_bframes, retries[1].low_latency), (2, None, false));
        assert_eq!(retries[2], MediaCodecParams { prepend_headers: false, ..retries[1] });
        cfg.gop_frames = None;
        let ordinary = resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 886, &cfg, true);
        assert_eq!(ordinary.i_frame_interval_sec, 2);
        assert_eq!(ordinary.retries().collect::<Vec<_>>(), retries[1..]);
    }

    #[test]
    fn resolve_codec_params_still_hevc_vs_streaming_video() {
        use crate::proto::{MEDIA_PIXFMT_H264, MEDIA_PIXFMT_HEVC};

        // Still-image HEVC default (CMPhoto HEIC): identical to prior CQ-90 all-intra settings.
        let still = resolve_codec_params(MEDIA_PIXFMT_HEVC, 512, 512, &EncoderConfig::default(), true);
        assert_eq!(
            still,
            MediaCodecParams {
                fps: 30,
                i_frame_interval_sec: 0,
                bitrate_mode: BITRATE_MODE_CQ,
                bitrate_bps: 512 * 512 * 4,
                quality: Some(90),
                prepend_headers: false,
                low_latency: false,
                max_bframes: None,
            }
        );
        // Main10 bitrate fallback when CQ is refused keeps all-intra HEVC.
        let still_vbr = resolve_codec_params(MEDIA_PIXFMT_HEVC, 512, 512, &EncoderConfig::default(), false);
        assert_eq!(still_vbr.bitrate_mode, BITRATE_MODE_VBR);
        assert_eq!(still_vbr.i_frame_interval_sec, 0);
        assert_eq!(still_vbr.quality, None);

        // H.264 default (AirPlay Mirroring / screen recording): VBR, 2 s GOP, inline SPS/PPS, low-latency, 0 B-frames.
        let h264 = resolve_codec_params(MEDIA_PIXFMT_H264, 1920, 1080, &EncoderConfig::default(), true);
        assert_eq!(
            h264,
            MediaCodecParams {
                fps: 30,
                i_frame_interval_sec: 2,
                bitrate_mode: BITRATE_MODE_VBR,
                bitrate_bps: 8_294_400,
                quality: None,
                prepend_headers: true,
                low_latency: true,
                max_bframes: Some(0),
            }
        );
        assert_eq!(default_streaming_bitrate(256, 256, 30), 500_000);
        assert_eq!(default_streaming_bitrate(3840, 2160, 60), 66_355_200); // 4K: up to 100 Mbps
        assert_eq!(default_streaming_bitrate(3840, 2160, 240), 100_000_000);
        assert_eq!(default_streaming_bitrate(1440, 3120, 60), 25_000_000); // below 4K: the 25 Mbps cap as before
                                                                           // An HEVC recording (a video size, no control from the guest): streaming, not the still-image settings.
        for (w, h) in [(1920, 1080), (3840, 2160), (1080, 1920), (1280, 720), (1920, 1440)] {
            let p = resolve_codec_params(MEDIA_PIXFMT_HEVC, w, h, &EncoderConfig::default(), true);
            assert!(
                p.bitrate_mode == BITRATE_MODE_VBR && p.i_frame_interval_sec == 2 && p.quality.is_none(),
                "{w}x{h}"
            );
            assert!(p.prepend_headers && p.max_bframes == Some(0));
        }
        // Other HEVC sizes keep the still-image settings: tiles, thumbnails, a full photo, a screen.
        for (w, h) in [(512, 512), (256, 256), (4032, 3024), (1179, 2556)] {
            let p = resolve_codec_params(MEDIA_PIXFMT_HEVC, w, h, &EncoderConfig::default(), true);
            assert!(p.bitrate_mode == BITRATE_MODE_CQ && p.i_frame_interval_sec == 0, "{w}x{h}");
        }
        // ... at an iPhone's bitrate (2026-12-12): 10.4 Mbit/s at 1080p30, 41.5 at 4K30.
        let movie = resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 1080, &EncoderConfig::default(), true);
        assert_eq!(movie.bitrate_bps, 10_368_000);
        assert_eq!(
            resolve_codec_params(MEDIA_PIXFMT_HEVC, 3840, 2160, &EncoderConfig::default(), true).bitrate_bps,
            41_472_000
        );
        // The guest's own bitrate still wins.
        let asked = EncoderConfig { bitrate_bps: 6_000_000, ..Default::default() };
        assert_eq!(resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 1080, &asked, true).bitrate_bps, 6_000_000);
        // A CQ or all-intra request at a video size stays still-image.
        let cq = EncoderConfig { bitrate_mode: BitrateMode::Cq, ..Default::default() };
        assert_eq!(resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 1080, &cq, true).i_frame_interval_sec, 0);

        // Explicit streaming HEVC (CBR 6 Mbps, 60 fps, GOP 120 frames = 2 s).
        let stream_cfg = EncoderConfig {
            bitrate_bps: 6_000_000,
            gop_frames: Some(120),
            fps: 60,
            bitrate_mode: BitrateMode::Cbr,
            prepend_headers: None,
        };
        let hevc_stream = resolve_codec_params(MEDIA_PIXFMT_HEVC, 1920, 1080, &stream_cfg, true);
        assert_eq!(
            hevc_stream,
            MediaCodecParams {
                fps: 60,
                i_frame_interval_sec: 2,
                bitrate_mode: BITRATE_MODE_CBR,
                bitrate_bps: 6_000_000,
                quality: None,
                prepend_headers: true,
                low_latency: true,
                max_bframes: Some(0),
            }
        );

        // Explicit all-intra (gop = 0 or 1) or CQ keeps i-frame-interval = 0 and disables streaming mode.
        let intra = resolve_codec_params(
            MEDIA_PIXFMT_H264,
            640,
            480,
            &EncoderConfig { gop_frames: Some(1), bitrate_mode: BitrateMode::Cq, ..Default::default() },
            true,
        );
        assert_eq!(intra.i_frame_interval_sec, 0);
        assert_eq!(intra.bitrate_mode, BITRATE_MODE_CQ);
        assert_eq!(intra.quality, Some(90));
        assert!(!intra.low_latency);
        assert_eq!(intra.max_bframes, None);
    }
}
