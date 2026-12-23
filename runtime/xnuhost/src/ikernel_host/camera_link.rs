// SPDX-License-Identifier: MIT
//! Host camera stream link for `ikernel` (`<parent of ikernel-root>/camera.sock`, `SOCK_STREAM`).
//!
//! `ikernel`'s `/dev/idroid-camera-stream` (mode byte `5`, rear) and `/dev/idroid-camera-front-stream` (mode byte `7`,
//! front), opened by `cameracaptured` via `ISP.mediacapture`, connect here. On demand, this server spawns OneiOS's
//! `bin/oneios-camera` helper ([`onecamera::link::Camera`], which automatically selects Android AIDL `ICameraProvider`
//! HAL or Camera2 NDK with fallback), sends the 16-byte `[preview_w, preview_h, still_w, still_h]` LE header, and
//! streams NV12 frames (`[tag: u8 (0=preview, 1=still), ts_ns: u64 LE, Y, UV]`) on `Event::Frame` via `poll(2)` +
//! `eventfd` (zero polling loops).
//! Byte 3 opts into RAW16 stills. Tag 3 carries sensor dimensions and the original
//! Bayer samples, with the rotation for guest-side processing in the sensor metadata.
//!
//! Rotation matches Android `SENSOR_ORIENTATION` to iOS landscape-right (`(orientation + 270) % 360`):
//! - `0°` (standard rear `90°` mount) with `stride == width`: send the ring reader's snapshot without repacking.
//! - `90°` / `180°` (standard front `270°` mount) / `270°` (or row-padded `stride > width`): parallel multi-threaded
//!   row-strip packing/rotation on a persistent pool. Short writes retain the original buffer and a byte offset.

use std::collections::VecDeque;
use std::ffi::CString;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::strips::Strips;
use onecamera::link::{Camera, Event};
use onecamera::meta::{CAM_STILL_MAX_HEIGHT, CAM_STILL_MAX_WIDTH};
use onecamera::msg::{CameraControl, ControlState, ManualFocus, MeteringRegion};
use onecamera::proto::{
    OcCamera, OcFrame, CAM_HELPER_PREVIEW_BYTES_MAX, OC_FACING_BACK, OC_FACING_FRONT, OC_FMT_RAW16, OC_FRAME_BYTES_MAX,
    OC_RAW_HEADER_BYTES, OC_RAW_STILL_BYTES_MAX, OC_ROLE_FRONT, OC_ROLE_TELE3, OC_ROLE_TELE5, OC_ROLE_ULTRAWIDE,
    OC_ROLE_WIDE,
};
#[cfg(test)]
use onecamera::proto::{OC_MAX_HEIGHT, OC_MAX_WIDTH};
use onecamera::ring::ReadError;
use xh_core::{loge, logi};

pub const MODE_BACK: u8 = 5;
pub const MODE_FRONT: u8 = 7;
pub const MODE_ULTRAWIDE: u8 = 0x11;
pub const MODE_TELE3: u8 = 0x12;
pub const MODE_TELE5: u8 = 0x13;

pub const CMD_STILL: u8 = 1;
// A legacy server ignores this one-byte command. Only opted-in peers
// receive the tag 2 record before a preview whose sensor state changed.
const CMD_FEEDBACK: u8 = 2;
const CMD_RAW_STILL: u8 = 3;
const START_OPTIONS_WINDOW: Duration = Duration::from_millis(40);
pub const OP_SELECT_ROLE: u8 = 0x10;
pub const OP_AF_MODE: u8 = 0x14;
pub const OP_AF_TRIGGER: u8 = 0x15;
pub const OP_AF_REGION: u8 = 0x16;
pub const OP_FOCUS_DISTANCE: u8 = 0x17;
pub const OP_AE_MODE: u8 = 0x18;
pub const OP_AE_LOCK: u8 = 0x19;
pub const OP_AE_BIAS: u8 = 0x1a;
pub const OP_AE_REGION: u8 = 0x1b;
pub const OP_ISO: u8 = 0x1c;
pub const OP_EXPOSURE_DURATION: u8 = 0x1d;
pub const OP_ZOOM: u8 = 0x1e;
pub const OP_FLASH_MODE: u8 = 0x1f;
pub const OP_TORCH_LEVEL: u8 = 0x20;
pub const OP_RESET_CONTROLS: u8 = 0x21;
/// Optional pre-start preview target resolution `[width: u32 LE, height: u32 LE]`.
pub const OP_SET_SIZE: u8 = 0x22;
pub const OP_FOCUS_POSITION: u8 = 0x23;
pub const OP_RAW_RENDERED: u8 = 0x24;
/// Optional pre-start requested frame rate `[fps: u32 LE]`.
pub const OP_SET_FPS: u8 = 0x25;

const MAX_CTRL_PAYLOAD: usize = 64;
const DEFAULT_W: u32 = 1920;
const DEFAULT_H: u32 = 1080;
const DEFAULT_FPS: u32 = 30;
const HEADER_LEN: usize = 9; // tag (1) + timestamp_ns (8)
const START_ACK_TIMEOUT_MS: i32 = 8_000;
const STOP_ACK_TIMEOUT_MS: i32 = 2_000;
/// Maximum time a peer may make zero forward progress reading a frame before closing `camera.sock`.
/// Software H.264 video recording (`H264SW.videocodec`) and QuickTime writer setup can stall the synchronous guest
/// `pump()` thread for several seconds; a short 2 s blocking `SO_SNDTIMEO` prematurely killed active recordings.
const WRITE_STALL_TIMEOUT_MS: i32 = 15_000;
const PEER_SNDBUF_BYTES: libc::c_int = 4 * 1024 * 1024;

/// Decoded command sent by `ISP.mediacapture` over `camera.sock`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuestCommand {
    /// Legacy 1-byte still shutter trigger (`0x01`).
    Still,
    Feedback,
    RawStill,
    RawRendered(u8),
    /// Multi-lens role selection (`OC_ROLE_*`).
    SelectRole(u32),
    /// Live capture control (AF, AE, exposure bias, ISO, duration, zoom, flash, reset).
    Control(CameraControl),
    /// Torch brightness in milli-units (`0..=1000`).
    Torch(u32),
    /// Guest-requested preview stream resolution `(width, height)`.
    SetSize(u32, u32),
    /// Guest-requested preview frame rate in frames per second.
    SetFps(u32),
}

/// Stateful stream parser for mixed legacy 1-byte shutter (`0x01`) and extended length-prefixed
/// `[opcode >= 0x10, len <= 64, payload...]` camera control packets over `SOCK_STREAM`.
#[derive(Default)]
pub struct ControlStreamParser {
    opcode: Option<u8>,
    expected_len: Option<usize>,
    buf: Vec<u8>,
}

impl ControlStreamParser {
    // iKernel sends the mode before open() returns in the guest. A warm helper
    // can be ready before the provider sends its first options. Bound the wait
    // from the selector, including helper setup, and keep Stop interruptible.
    fn initial_batch(&mut self, fd: RawFd, stop: RawFd, opened: Instant, out: &mut Vec<GuestCommand>) -> bool {
        let left = START_OPTIONS_WINDOW.saturating_sub(opened.elapsed());
        if !left.is_zero() {
            let mut fds = [
                libc::pollfd { fd, events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop, events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: two valid stack descriptors, with a single bounded wait.
            let rc = unsafe { libc::poll(fds.as_mut_ptr(), 2, left.as_millis() as i32) };
            if fds[1].revents != 0 || (rc < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted) {
                return false;
            }
        }
        self.read_batch(fd, out)
    }

    // Each byte can finish at most one command. Leave excess bytes in the
    // level-triggered socket and retain only the current partial payload.
    fn read_batch(&mut self, fd: RawFd, out: &mut Vec<GuestCommand>) -> bool {
        const MAX_COMMANDS: usize = 64;
        let mut buf = [0u8; MAX_COMMANDS];
        let mut remaining = 4096usize;
        while remaining > 0 && out.len() < MAX_COMMANDS {
            let size = remaining.min(MAX_COMMANDS - out.len());
            // SAFETY: size never exceeds the writable buffer.
            let n = unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), size, libc::MSG_DONTWAIT) };
            if n < 0 {
                return matches!(
                    io::Error::last_os_error().kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                );
            }
            if n == 0 || self.feed(&buf[..n as usize], out).is_err() {
                return false;
            }
            remaining -= n as usize;
        }
        true
    }

    fn feed(&mut self, bytes: &[u8], out: &mut Vec<GuestCommand>) -> Result<(), ()> {
        for &b in bytes {
            match (self.opcode, self.expected_len) {
                (None, _) => {
                    if b == CMD_STILL {
                        out.push(GuestCommand::Still);
                    } else if b == CMD_FEEDBACK {
                        out.push(GuestCommand::Feedback);
                    } else if b == CMD_RAW_STILL {
                        out.push(GuestCommand::RawStill);
                    } else if b >= 0x10 {
                        self.opcode = Some(b);
                        self.expected_len = None;
                        self.buf.clear();
                    }
                }
                (Some(op), None) => {
                    let len = b as usize;
                    if len > MAX_CTRL_PAYLOAD {
                        return Err(());
                    } else if len == 0 {
                        out.push(decode_extended_command(op, &[]).ok_or(())?);
                        self.opcode = None;
                    } else {
                        self.expected_len = Some(len);
                    }
                }
                (Some(op), Some(len)) => {
                    self.buf.push(b);
                    if self.buf.len() >= len {
                        out.push(decode_extended_command(op, &self.buf[..len]).ok_or(())?);
                        self.opcode = None;
                        self.expected_len = None;
                        self.buf.clear();
                    }
                }
            }
        }
        Ok(())
    }
}

fn read_i32_le(p: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(p[off..off + 4].try_into().unwrap())
}

fn read_u32_le(p: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(p[off..off + 4].try_into().unwrap())
}

fn read_f32_le(p: &[u8], off: usize) -> f32 {
    f32::from_le_bytes(p[off..off + 4].try_into().unwrap())
}

fn read_i64_le(p: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(p[off..off + 8].try_into().unwrap())
}

fn decode_region(p: &[u8]) -> Option<MeteringRegion> {
    if p.len() != 20 {
        return None;
    }
    Some(MeteringRegion {
        x0: read_i32_le(p, 0),
        y0: read_i32_le(p, 4),
        x1: read_i32_le(p, 8),
        y1: read_i32_le(p, 12),
        weight: read_i32_le(p, 16),
    })
}

fn decode_extended_command(opcode: u8, payload: &[u8]) -> Option<GuestCommand> {
    match opcode {
        OP_SELECT_ROLE if payload.len() == 1 => {
            let role = u32::from(payload[0]);
            matches!(role, OC_ROLE_WIDE | OC_ROLE_FRONT | OC_ROLE_ULTRAWIDE | OC_ROLE_TELE3 | OC_ROLE_TELE5)
                .then_some(GuestCommand::SelectRole(role))
        }
        OP_AF_MODE if payload.len() == 1 => Some(GuestCommand::Control(CameraControl::AfMode(payload[0]))),
        OP_AF_TRIGGER if payload.len() == 1 => Some(GuestCommand::Control(CameraControl::AfTrigger(payload[0]))),
        OP_AF_REGION => decode_region(payload).map(|r| GuestCommand::Control(CameraControl::AfRegion(r))),
        OP_FOCUS_DISTANCE if payload.len() == 4 => {
            Some(GuestCommand::Control(CameraControl::FocusDistance(read_f32_le(payload, 0))))
        }
        OP_FOCUS_POSITION if payload.len() == 4 => {
            let position = read_f32_le(payload, 0);
            (0.0..=1.0).contains(&position).then_some(GuestCommand::Control(CameraControl::FocusPosition(position)))
        }
        OP_AE_MODE if payload.len() == 1 => Some(GuestCommand::Control(CameraControl::AeMode(payload[0]))),
        OP_AE_LOCK if payload.len() == 1 => Some(GuestCommand::Control(CameraControl::AeLock(payload[0] != 0))),
        OP_AE_BIAS if payload.len() == 4 => {
            Some(GuestCommand::Control(CameraControl::AeBiasMilliEv(read_i32_le(payload, 0))))
        }
        OP_AE_REGION => decode_region(payload).map(|r| GuestCommand::Control(CameraControl::AeRegion(r))),
        OP_ISO if payload.len() == 4 => Some(GuestCommand::Control(CameraControl::Iso(read_i32_le(payload, 0)))),
        OP_EXPOSURE_DURATION if payload.len() == 8 => {
            Some(GuestCommand::Control(CameraControl::ExposureDurationNs(read_i64_le(payload, 0))))
        }
        OP_ZOOM if payload.len() == 4 => {
            let zoom_milli = read_u32_le(payload, 0);
            (zoom_milli > 0).then_some(GuestCommand::Control(CameraControl::ZoomRatio(zoom_milli as f32 / 1000.0)))
        }
        OP_FLASH_MODE if payload.len() == 1 => Some(GuestCommand::Control(CameraControl::FlashMode(payload[0]))),
        OP_TORCH_LEVEL if payload.len() == 4 => Some(GuestCommand::Torch(read_u32_le(payload, 0).min(1000))),
        OP_RESET_CONTROLS if payload.is_empty() => Some(GuestCommand::Control(CameraControl::Reset)),
        OP_RAW_RENDERED if payload.len() == 1 && payload[0] <= 4 => Some(GuestCommand::RawRendered(payload[0])),
        OP_SET_SIZE if payload.len() == 8 => {
            let w = read_u32_le(payload, 0);
            let h = read_u32_le(payload, 4);
            (w >= 320
                && h >= 240
                && w <= onecamera::proto::CAM_HELPER_PREVIEW_MAX_WIDTH
                && h <= onecamera::proto::CAM_HELPER_PREVIEW_MAX_HEIGHT
                && w & 1 == 0
                && h & 1 == 0)
                .then_some(GuestCommand::SetSize(w, h))
        }
        OP_SET_FPS if payload.len() == 4 => {
            let fps = read_u32_le(payload, 0);
            matches!(fps, 24 | 30 | 60).then_some(GuestCommand::SetFps(fps))
        }
        _ => None,
    }
}

fn bind_stream(path: &str) -> io::Result<OwnedFd> {
    let cpath = CString::new(path).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: sockaddr_un contains only an integer family and a byte array, both valid when zeroed.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let bytes = cpath.as_bytes_with_nul();
    if bytes.len() > addr.sun_path.len() {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    for (d, &s) in addr.sun_path.iter_mut().zip(bytes.iter()) {
        *d = s as libc::c_char;
    }
    // SAFETY: unlinks stale socket path, binds AF_UNIX SOCK_STREAM listener.
    unsafe {
        let _ = libc::unlink(cpath.as_ptr());
        let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let owned = OwnedFd::from_raw_fd(fd);
        let len = (std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len()) as libc::socklen_t;
        if libc::bind(owned.as_raw_fd(), (&raw const addr).cast(), len) != 0 || libc::listen(owned.as_raw_fd(), 4) != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(owned)
    }
}

fn new_eventfd() -> io::Result<OwnedFd> {
    // SAFETY: creates a non-blocking, CLOEXEC eventfd.
    let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fresh descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn signal_eventfd(fd: RawFd) {
    let one: u64 = 1;
    // SAFETY: writes 8 bytes to our eventfd.
    unsafe { libc::write(fd, (&raw const one).cast(), 8) };
}

fn drain_eventfd(fd: RawFd) {
    let mut val: u64 = 0;
    // SAFETY: non-blocking 8-byte read from eventfd.
    unsafe { libc::read(fd, (&raw mut val).cast(), 8) };
}

fn set_send_buffer_size(fd: RawFd, bytes: libc::c_int) {
    // SAFETY: best-effort SO_SNDBUF increase so a 1920x1080 NV12 frame fits without stalling on the
    // default 212 KiB Linux AF_UNIX buffer.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&raw const bytes).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        );
    }
}

fn monotonic_now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: clock_gettime(CLOCK_MONOTONIC) fills ts.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 && ts.tv_sec >= 0 && ts.tv_nsec >= 0 {
        (ts.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(ts.tv_nsec as u64).max(1)
    } else {
        1
    }
}

/// Ensures frame timestamps delivered to `ISP.mediacapture` / `BWQuickTimeMovieFileSinkNode` are non-zero and strictly
/// monotonic even across dynamic lens switches (`SelectRole`) or backend timestamp glitches.
pub fn monotonic_frame_ts(raw_ts_ns: u64, last_ts_ns: &mut u64) -> u64 {
    let ts = if raw_ts_ns > 0 { raw_ts_ns } else { monotonic_now_ns() };
    let clamped = if *last_ts_ns > 0 && ts <= *last_ts_ns { last_ts_ns.saturating_add(1) } else { ts };
    *last_ts_ns = clamped;
    clamped
}

fn same_uid(fd: RawFd) -> bool {
    // SAFETY: getsockopt(SO_PEERCRED) fills ucred.
    unsafe {
        let mut cred: libc::ucred = std::mem::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut cred).cast(), &mut len) == 0
            && cred.uid == libc::getuid()
    }
}

/// Non-blocking, framing-preserving stream transmitter for `camera.sock`.
///
/// Keep the current frame in its original buffer until the guest drains it. The
/// socket may stall in the middle of the dimensions, tag, timestamp, or pixels.
/// Only offsets change on a short write. The helper's ring coalesces new preview
/// frames while controls, camera switches and shutdown remain responsive.
struct StreamTx {
    feedback: bool,
    raw_still: bool,
    sending_raw: bool,
    pending_renders: u32,
    last_feedback: Option<(u32, u32)>,
    prefix: Vec<u8>,
    raw: Vec<u8>,
    packet: Vec<u8>,
    packed: bool,
    bytes: usize,
    off: usize,
    last_progress: Instant,
}

impl StreamTx {
    fn new() -> Self {
        Self {
            prefix: Vec::with_capacity(16 + 6 + HEADER_LEN),
            feedback: false,
            raw_still: false,
            sending_raw: false,
            pending_renders: 0,
            last_feedback: None,
            raw: vec![0; OC_FRAME_BYTES_MAX as usize],
            packet: Vec::new(),
            packed: false,
            bytes: 0,
            off: 0,
            last_progress: Instant::now(),
        }
    }

    fn is_busy(&self) -> bool {
        self.off < self.prefix.len() + self.bytes
    }

    fn raw_rendered(&mut self, status: u8) {
        if self.pending_renders != 0 {
            self.pending_renders -= 1;
            let result = match status {
                1 => "ok (vImage)",
                2 => "ok (software fallback)",
                3 => "ok (Apple CIRAWFilter)",
                4 => "ok (Apple CIImage DNG)",
                _ => "failed",
            };
            logi!("ikernel: camera: RAW16 guest render {}", result);
        }
    }

    fn remaining_ms(&self, stall_timeout_ms: i32) -> i32 {
        let limit = Duration::from_millis(stall_timeout_ms.max(1) as u64);
        limit.saturating_sub(self.last_progress.elapsed()).as_millis().clamp(0, i32::MAX as u128) as i32
    }

    fn timed_out(&self, stall_timeout_ms: i32) -> bool {
        self.is_busy() && self.last_progress.elapsed() >= Duration::from_millis(stall_timeout_ms.max(1) as u64)
    }

    fn read_preview(&mut self, camera: &Camera, role: u32, frame: &mut OcFrame) -> Result<(), ReadError> {
        match camera.frame_for_role(role, frame, &mut self.raw) {
            Err(ReadError::TooBig) => {
                let needed = frame.bytes as usize;
                if needed <= self.raw.len() || needed > CAM_HELPER_PREVIEW_BYTES_MAX as usize {
                    return Err(ReadError::Corrupt);
                }
                self.raw = vec![0; needed];
                camera.frame_for_role(role, frame, &mut self.raw)
            }
            result => result,
        }
    }

    fn read_still(&mut self, camera: &Camera, role: u32, frame: &mut OcFrame) -> Result<(), ReadError> {
        // TooBig returns the verified header without consuming the slot. Retry once
        // with exactly the required bytes. Do not copy the previous preview on growth.
        match camera.still_frame_for_role(role, frame, &mut self.raw) {
            Err(ReadError::TooBig) => {
                let needed = frame.bytes as usize;
                if needed <= self.raw.len() || needed > OC_RAW_STILL_BYTES_MAX {
                    return Err(ReadError::Corrupt);
                }
                self.raw = vec![0; needed];
                camera.still_frame_for_role(role, frame, &mut self.raw)
            }
            result => result,
        }
    }

    fn send_frame(&mut self, fd: RawFd, frame: &OcFrame, tag: u8, ts_ns: u64, target: (u32, u32)) -> Result<(), ()> {
        let rotation = sensor_to_guest_rotation(frame.orientation);
        if frame.format == OC_FMT_RAW16 {
            // Do not rotate or resize Bayer data: that would change its CFA pattern.
            // The 16-byte connection header continues to describe the guest's NV12 outputs.
            if !self.raw_still
                || tag != 1
                || !(2..=CAM_STILL_MAX_WIDTH).contains(&frame.width)
                || !(2..=CAM_STILL_MAX_HEIGHT).contains(&frame.height)
                || frame.stride != frame.width * 2
                || frame.bytes as usize != OC_RAW_HEADER_BYTES + (frame.stride * frame.height) as usize
                || frame.bytes as usize > self.raw.len()
            {
                return Err(());
            }
            self.raw[124..128].copy_from_slice(&rotation.to_le_bytes());
            self.sending_raw = true;
            self.prefix.push(CMD_RAW_STILL);
            self.prefix.extend_from_slice(&ts_ns.to_le_bytes());
            self.prefix.extend_from_slice(&frame.width.to_le_bytes());
            self.prefix.extend_from_slice(&frame.height.to_le_bytes());
            self.packed = false;
            self.bytes = frame.bytes as usize;
            self.last_progress = Instant::now();
            return self.flush(fd);
        }
        let dims = rotated_dimensions(frame.width, frame.height, rotation);
        let used = (frame.bytes as usize).min(self.raw.len());
        let tight = frame.width as usize * frame.height as usize * 3 / 2;
        if tag == 0 && self.feedback {
            let current = (frame.role, frame.reserved[1]);
            if self.last_feedback != Some(current) {
                self.prefix.extend_from_slice(&[2, frame.role as u8]);
                self.prefix.extend_from_slice(&current.1.to_le_bytes());
                self.last_feedback = Some(current);
            }
        }
        if dims == target && rotation == 0 && frame.stride == frame.width && used >= tight && tight > 0 {
            self.prefix.push(tag);
            self.prefix.extend_from_slice(&ts_ns.to_le_bytes());
            self.packed = false;
            self.bytes = tight;
        } else if pack_nv12_rotated_resized(
            tag,
            ts_ns,
            frame.width,
            frame.height,
            frame.stride,
            rotation,
            target.0,
            target.1,
            &self.raw[..used],
            &mut self.packet,
        ) {
            self.packed = true;
            self.bytes = self.packet.len();
        } else {
            return Err(());
        }
        self.last_progress = Instant::now();
        self.flush(fd)
    }

    fn flush(&mut self, fd: RawFd) -> Result<(), ()> {
        let data = if self.packed { &self.packet } else { &self.raw };
        while self.is_busy() {
            let first = &self.prefix[self.off.min(self.prefix.len())..];
            let second = &data[self.off.saturating_sub(self.prefix.len())..self.bytes];
            let mut iovs = [
                libc::iovec { iov_base: first.as_ptr().cast_mut().cast(), iov_len: first.len() },
                libc::iovec { iov_base: second.as_ptr().cast_mut().cast(), iov_len: second.len() },
            ];
            // SAFETY: a zeroed msghdr has no optional address or ancillary data.
            let mut hdr: libc::msghdr = unsafe { std::mem::zeroed() };
            hdr.msg_iov = iovs.as_mut_ptr();
            hdr.msg_iovlen = iovs.len() as _;
            // SAFETY: both slices stay live during the nonblocking send.
            let n = unsafe { libc::sendmsg(fd, &hdr, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) };
            if n < 0 {
                match io::Error::last_os_error().kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => return Ok(()),
                    _ => return Err(()),
                }
            }
            if n == 0 {
                return Err(());
            }
            self.off += n as usize;
            self.last_progress = Instant::now();
        }
        if std::mem::take(&mut self.sending_raw) {
            self.pending_renders = self.pending_renders.saturating_add(1);
        }
        self.prefix.clear();
        self.off = 0;
        self.bytes = 0;
        Ok(())
    }
}

/// Maps Android `SENSOR_ORIENTATION` (`0`, `90`, `180`, `270`) to the clockwise rotation needed to match iOS's
/// landscape-right camera sensor convention (identical to iDroid `CameraLink.java`: `(mount + 270) % 360`).
/// Standard rear (`90°`) -> `0°` (zero-copy); standard front (`270°`) -> `180°`.
pub fn sensor_to_guest_rotation(sensor_orientation: u32) -> u32 {
    let snapped = (sensor_orientation / 90 * 90) % 360;
    (snapped + 270) % 360
}

/// Output `(width, height)` after applying a clockwise `rotation` (`0`, `90`, `180`, `270`).
pub fn rotated_dimensions(width: u32, height: u32, rotation: u32) -> (u32, u32) {
    if rotation == 90 || rotation == 270 {
        (height, width)
    } else {
        (width, height)
    }
}

/// Selects the best camera role, target capture resolution, and initial sensor orientation for a requested
/// `OC_ROLE_*`. Falls back cleanly to wide/telephoto/facing match if the device lacks a secondary rear lens.
pub fn select_camera_for_role(primary_role: u32, cameras: &[OcCamera]) -> Option<(u32, u32, u32, u32)> {
    let wanted_facing = match primary_role {
        OC_ROLE_FRONT => OC_FACING_FRONT as u32,
        OC_ROLE_WIDE | OC_ROLE_ULTRAWIDE | OC_ROLE_TELE3 | OC_ROLE_TELE5 => OC_FACING_BACK as u32,
        _ => return None,
    };
    // Choose the closest wider field of view that can be cropped to the request.
    // A 5x camera cannot zoom out to 3x. Never start a missing or opposite-facing camera.
    let c = cameras
        .iter()
        .filter(|c| {
            c.facing == wanted_facing
                && matches!(
                    (c.role, c.facing as i32),
                    (OC_ROLE_FRONT, OC_FACING_FRONT)
                        | (OC_ROLE_WIDE | OC_ROLE_ULTRAWIDE | OC_ROLE_TELE3 | OC_ROLE_TELE5, OC_FACING_BACK)
                )
        })
        .min_by_key(|c| {
            let delta = nominal_zoom_tenths(primary_role) - nominal_zoom_tenths(c.role);
            (delta < 0, delta.abs())
        })?;
    let (w, h) = if c.max_width >= 2 && c.max_height >= 2 {
        (c.max_width.clamp(320, DEFAULT_W) & !1, c.max_height.clamp(240, DEFAULT_H) & !1)
    } else {
        (DEFAULT_W, DEFAULT_H)
    };
    Some((c.role, w, h, c.orientation))
}

// The V54 provider sends a lens-relative ratio after OP_SELECT_ROLE. On phones with
// fewer lenses a role change can therefore need a new crop without a HAL restart.
fn nominal_zoom_tenths(role: u32) -> i32 {
    match role {
        OC_ROLE_ULTRAWIDE => 5,
        OC_ROLE_TELE3 => 30,
        OC_ROLE_TELE5 => 50,
        _ => 10,
    }
}

fn zoom_scale(requested: u32, actual: u32, cameras: &[OcCamera]) -> f32 {
    let equiv =
        |role| cameras.iter().find(|c| c.role == role && c.facing == OC_FACING_BACK as u32).map_or(0, |c| c.equiv35_mm);
    let base = match actual {
        OC_ROLE_ULTRAWIDE => {
            let (wide, ultra) = (equiv(OC_ROLE_WIDE), equiv(OC_ROLE_ULTRAWIDE));
            if wide > 0 && ultra > 0 {
                ultra as f32 / wide as f32
            } else {
                nominal_zoom_tenths(actual) as f32 / 10.0
            }
        }
        OC_ROLE_TELE3 | OC_ROLE_TELE5 => {
            onecamera::proto::Role::from_wire(actual).unwrap().tele_base_zoom(equiv(OC_ROLE_WIDE), equiv(actual))
        }
        _ => nominal_zoom_tenths(actual) as f32 / 10.0,
    };
    (nominal_zoom_tenths(requested) as f32 / 10.0) / base
}

fn routed_control(ctrl: CameraControl, ratio: f32) -> CameraControl {
    let CameraControl::ZoomRatio(z) = ctrl else { return ctrl };
    if ratio != 1.0 {
        // Logical cameras may support ratios under unity. The backend applies its own limits.
        return CameraControl::ZoomRatio((z * ratio).clamp(0.5, 100.0));
    }
    ctrl
}

/// Selects the target still capture dimensions `(width, height)` for `role`, targeting the full high-resolution
/// still lane (`CAM_STILL_MAX_WIDTH x CAM_STILL_MAX_HEIGHT`, 4096x3072) so `oneios-camera` picks the highest
/// HAL-advertised YUV_420_888 still size (e.g. 4000x3000 12 MP or 3840x2160 4K on S24 Ultra, with automatic
/// fallback down to 1920x1080 if a secondary lens refuses higher still sizes).
pub fn select_still_size_for_role(role: u32, cameras: &[OcCamera]) -> Option<(u32, u32)> {
    let _cam = cameras.iter().find(|c| c.role == role)?;
    Some((CAM_STILL_MAX_WIDTH, CAM_STILL_MAX_HEIGHT))
}

/// Keeps metering in normalized preview coordinates and undoes `rotation_cw` (`0`, `90`,
/// `180`, `270`), ensuring tap-to-focus and tap-to-expose on rotated sensors (e.g. 180° front camera) hit the
/// tapped point rather than the diagonally opposite corner.
pub fn orient_control(ctrl: CameraControl, rotation_cw: u32) -> CameraControl {
    match ctrl {
        CameraControl::AfRegion(r) => CameraControl::AfRegion(r.rotate_from_guest(rotation_cw)),
        CameraControl::AeRegion(r) => CameraControl::AeRegion(r.rotate_from_guest(rotation_cw)),
        other => other,
    }
}

/// Zoom animations can send the same rounded ratio on successive frames. Avoid
/// rebuilding an identical HAL request, but never swallow a trigger or a reset.
fn forward_control(camera: &Camera, controls: &mut ControlState, ctrl: CameraControl, rotation: u32) {
    if matches!(ctrl, CameraControl::ZoomRatio(z) if controls.zoom_ratio == Some(z)) {
        return;
    }
    if camera.set_control(orient_control(ctrl, rotation)).is_ok() {
        controls.apply(ctrl);
    }
}

/// Replays active user controls (AF mode/region, AE mode/lock/EV bias/region, ISO, duration, flash) onto the
/// newly selected lens after a live `SelectRole` switch so exposure bias / AE lock / AF settings persist across
/// 0.5x / 1x / 3x / 5x lens switches. Digital zoom is intentionally not carried across distinct optical lenses.
fn replay_controls_for_role(camera: &Camera, controls: &ControlState, rotation_cw: u32) {
    if let Some(m) = controls.af_mode.filter(|_| controls.manual_focus.is_none()) {
        let _ = camera.set_control(CameraControl::AfMode(m));
    }
    if let Some(r) = controls.af_region {
        let _ = camera.set_control(orient_control(CameraControl::AfRegion(r), rotation_cw));
    }
    // A new lens in AUTO/MACRO starts idle. Refocus the selected point once,
    // without relocking continuous AF or resurrecting a cancelled scan.
    if controls.af_trigger == 1 && matches!(controls.af_mode, Some(1 | 2)) && controls.manual_focus.is_none() {
        let _ = camera.set_control(CameraControl::AfTrigger(1));
    }
    if let Some(focus) = controls.manual_focus {
        let control = match focus {
            ManualFocus::Distance(distance) => CameraControl::FocusDistance(distance),
            ManualFocus::Position(position) => CameraControl::FocusPosition(position),
        };
        let _ = camera.set_control(control);
    }
    if let Some(m) = controls.ae_mode {
        let _ = camera.set_control(CameraControl::AeMode(m));
    }
    if let Some(locked) = controls.ae_lock {
        let _ = camera.set_control(CameraControl::AeLock(locked));
    }
    if let Some(ev) = controls.ae_bias_milli_ev {
        let _ = camera.set_control(CameraControl::AeBiasMilliEv(ev));
    }
    if let Some(r) = controls.ae_region {
        let _ = camera.set_control(orient_control(CameraControl::AeRegion(r), rotation_cw));
    }
    if let Some(iso) = controls.iso {
        let _ = camera.set_control(CameraControl::Iso(iso));
    }
    if let Some(ns) = controls.exposure_duration_ns {
        let _ = camera.set_control(CameraControl::ExposureDurationNs(ns));
    }
    if let Some(fm) = controls.flash_mode {
        let _ = camera.set_control(CameraControl::FlashMode(fm));
    }
}

/// An unobserved burst of lens selections needs only its last valid lens and
/// the zoom commands that follow it. A shutter or any other control is a
/// barrier: it must still see the lens selected before it.
fn coalesce_lens_bursts(commands: &mut Vec<GuestCommand>, cameras: &[OcCamera]) {
    let mut start = 0;
    while start < commands.len() {
        let mut end = start;
        let mut first_role = None;
        let mut last_role = None;
        while end < commands.len() {
            match commands[end] {
                GuestCommand::SelectRole(role) if select_camera_for_role(role, cameras).is_some() => {
                    first_role.get_or_insert(end);
                    last_role = Some(end);
                }
                GuestCommand::Control(CameraControl::ZoomRatio(_)) => {}
                _ => break,
            }
            end += 1;
        }
        // A trailing zoom makes the final lens state explicit, even if it
        // is the same lens that was active before the burst.
        match (first_role, last_role) {
            (Some(first), Some(last)) if first != last && last + 1 < end => {
                commands.drain(start..last);
                end -= last - start;
            }
            _ => {}
        }
        start = if end == start { start + 1 } else { end };
    }
}

/// Selects the best camera role, target capture resolution, and initial sensor orientation for `mode`
/// (`MODE_BACK`, `MODE_FRONT`, `MODE_ULTRAWIDE`, `MODE_TELE3`, or `MODE_TELE5`). Falls back by lens facing if a
/// non-standard Android device assigned a different focal-length role to its rear camera.
pub fn select_camera(mode: u8, cameras: &[OcCamera]) -> Option<(u32, u32, u32, u32)> {
    select_camera_for_role(mode_role(mode)?, cameras)
}

fn mode_role(mode: u8) -> Option<u32> {
    Some(match mode {
        MODE_BACK => OC_ROLE_WIDE,
        MODE_FRONT => OC_ROLE_FRONT,
        MODE_ULTRAWIDE => OC_ROLE_ULTRAWIDE,
        MODE_TELE3 => OC_ROLE_TELE3,
        MODE_TELE5 => OC_ROLE_TELE5,
        _ => return None,
    })
}

/// One pool for the camera server's lifetime. Reopening a lens must not leave a new
/// set of sleeping workers behind, or create fresh threads for each preview frame.
static CAMERA_STRIPS: LazyLock<Strips> = LazyLock::new(|| {
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
    Strips::for_cpus("xh-cam", cpus.max(2))
});

fn parallel_rows(dst: &mut [u8], rows: usize, row_bytes: usize, fill_strip: &(impl Fn(usize, &mut [u8]) + Sync)) {
    assert_eq!(rows.checked_mul(row_bytes), Some(dst.len()));
    let base = dst.as_mut_ptr() as usize;
    CAMERA_STRIPS.run(rows, &|range| {
        // SAFETY: run partitions the checked destination into disjoint row ranges
        // and joins every worker before the caller can reuse the packet.
        let strip = unsafe {
            std::slice::from_raw_parts_mut((base as *mut u8).add(range.start * row_bytes), range.len() * row_bytes)
        };
        fill_strip(range.start, strip);
    });
}

/// Packs and optionally rotates (`0`, `90`, `180`, `270` degrees clockwise) an NV12 frame (possibly row-padded with
/// `stride > width`) from source dimensions `(width, height)` into iDroid's tightly packed wire packet:
/// `[tag: u8, ts_ns: u64 LE, Y (out_w * out_h), UV (out_w * out_h / 2)]`.
/// Preserves Cb/Cr byte order in UV pairs under all rotations and executes multi-threaded row-strip transforms for
/// full frames.
pub fn pack_nv12_rotated(
    tag: u8,
    ts_ns: u64,
    (width, height): (u32, u32),
    stride: u32,
    rotation: u32,
    src: &[u8],
    out: &mut Vec<u8>,
) -> bool {
    let w = width as usize;
    let h = height as usize;
    let s = stride as usize;
    let rot = (rotation / 90 * 90) % 360;
    if w < 2 || h < 2 || s < w || (w & 1) != 0 || (h & 1) != 0 {
        return false;
    }
    let y_src_bytes = s * h;
    let uv_rows = h / 2;
    let uv_src_bytes = s * uv_rows;
    if src.len() < y_src_bytes + uv_src_bytes {
        return false;
    }
    let src_y = &src[..y_src_bytes];
    let src_uv = &src[y_src_bytes..y_src_bytes + uv_src_bytes];
    let payload = w * h + w * uv_rows;
    out.resize(HEADER_LEN + payload, 0);
    out[0] = tag;
    out[1..HEADER_LEN].copy_from_slice(&ts_ns.to_le_bytes());

    let cw = w / 2;
    let ch = h / 2;

    // The two planes have the same row pitch. Dispatch both together, including
    // the S24 Ultra's 180-degree front preview. UV is reversed in pairs.
    if rot == 0 || rot == 180 {
        parallel_rows(&mut out[HEADER_LEN..], h + ch, w, &|start, strip| {
            for (i, dst) in strip.chunks_exact_mut(w).enumerate() {
                let row = start + i;
                let sy = match (rot, row < h) {
                    (180, true) => h - 1 - row,
                    (180, false) => h + ch - 1 - (row - h),
                    _ => row,
                };
                let src_row = &src[sy * s..sy * s + w];
                if rot == 0 {
                    dst.copy_from_slice(src_row);
                } else if row < h {
                    for (d, &v) in dst.iter_mut().zip(src_row.iter().rev()) {
                        *d = v;
                    }
                } else {
                    for (d, &uv) in dst.as_chunks_mut::<2>().0.iter_mut().zip(src_row.as_chunks::<2>().0.iter().rev()) {
                        *d = uv;
                    }
                }
            }
        });
        return true;
    }

    let (dst_y, dst_uv) = out[HEADER_LEN..].split_at_mut(w * h);
    match rot {
        90 => {
            // 90 deg CW: out_w = h, out_h = w; dst(dx, dy) = src(dy, h - 1 - dx).
            parallel_rows(dst_y, w, h, &|start_dy, strip| {
                for (local_dy, dst_row) in strip.chunks_exact_mut(h).enumerate() {
                    let sx = start_dy + local_dy;
                    for (dx, d) in dst_row.iter_mut().enumerate() {
                        let sy = h - 1 - dx;
                        *d = src_y[sy * s + sx];
                    }
                }
            });
            // UV out has out_ch = cw rows of out_w = h bytes (ch UV pairs per row).
            parallel_rows(dst_uv, cw, h, &|start_dcy, strip| {
                for (local_dcy, dst_row) in strip.chunks_exact_mut(h).enumerate() {
                    let scx = start_dcy + local_dcy;
                    for (dcx, pair) in dst_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        let scy = ch - 1 - dcx;
                        let off = scy * s + scx * 2;
                        pair[0] = src_uv[off];
                        pair[1] = src_uv[off + 1];
                    }
                }
            });
        }
        270 => {
            // 270 deg CW (90 deg CCW): out_w = h, out_h = w; dst(dx, dy) = src(w - 1 - dy, dx).
            parallel_rows(dst_y, w, h, &|start_dy, strip| {
                for (local_dy, dst_row) in strip.chunks_exact_mut(h).enumerate() {
                    let sx = w - 1 - (start_dy + local_dy);
                    for (dx, d) in dst_row.iter_mut().enumerate() {
                        *d = src_y[dx * s + sx];
                    }
                }
            });
            parallel_rows(dst_uv, cw, h, &|start_dcy, strip| {
                for (local_dcy, dst_row) in strip.chunks_exact_mut(h).enumerate() {
                    let scx = cw - 1 - (start_dcy + local_dcy);
                    for (dcx, pair) in dst_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        let off = dcx * s + scx * 2;
                        pair[0] = src_uv[off];
                        pair[1] = src_uv[off + 1];
                    }
                }
            });
        }
        _ => return false,
    }
    true
}

/// A live lens switch keeps the first lens's wire dimensions. Sample stills at
/// pixel centres with one scale on both axes, so a 16:9 preview fallback does
/// not stretch into a 4:3 photo. Rotate in the same pass. C is 1 for Y, 2 for UV.
fn resize_still_plane<const C: usize>(
    src: &[u8],
    stride: usize,
    rotated: (usize, usize),
    rotation: u32,
    dst: &mut [u8],
    dst_w: usize,
) {
    let (rw, rh) = rotated;
    let dst_h = dst.len() / (dst_w * C);
    let step = (((rw << 16) + dst_w / 2) / dst_w).min(((rh << 16) + dst_h / 2) / dst_h) as i64;
    // Split the source byte offset into independent column and row contributions.
    let (x_stride, y_stride) = if matches!(rotation, 90 | 270) { (stride, C) } else { (C, stride) };
    let axis = |i: usize, len: usize, extent: usize, pitch: usize, flip: bool| {
        let i = if flip { len - 1 - i } else { i };
        let max = ((extent - 1) as i64) << 16;
        let pos = ((max + (2 * i as i64 + 1 - len as i64) * step) / 2).clamp(0, max) as usize;
        let lo = pos >> 16;
        (lo * pitch, (lo + 1).min(extent - 1) * pitch, ((pos >> 8) & 255) as u32)
    };
    parallel_rows(dst, dst_h, dst_w * C, &|start, strip| {
        for (dy, row) in strip.chunks_exact_mut(dst_w * C).enumerate() {
            let (y0, y1, fy) = axis(start + dy, dst_h, rh, y_stride, matches!(rotation, 180 | 270));
            for (dx, pixel) in row.as_chunks_mut::<C>().0.iter_mut().enumerate() {
                let (x0, x1, fx) = axis(dx, dst_w, rw, x_stride, matches!(rotation, 90 | 180));
                for (channel, byte) in pixel.iter_mut().enumerate() {
                    let mix = |y| u32::from(src[y + x0 + channel]) * (256 - fx) + u32::from(src[y + x1 + channel]) * fx;
                    *byte = ((mix(y0) * (256 - fy) + mix(y1) * fy + 32768) >> 16) as u8;
                }
            }
        }
    });
}

/// Rotates (`0`, `90`, `180`, `270` deg CW) and scales an NV12 frame into exact `(dst_w, dst_h)` wire packet dimensions
/// using multi-threaded row strips (`parallel_rows`, never single-threaded). Used when a mid-stream `SelectRole` lens
/// switch negotiates a different still or preview size than the already-sent `camera.sock` header so photos are never
/// dropped and stream framing never drifts.
#[allow(clippy::too_many_arguments)]
pub fn pack_nv12_rotated_resized(
    tag: u8,
    ts_ns: u64,
    src_w: u32,
    src_h: u32,
    stride: u32,
    rotation: u32,
    dst_w: u32,
    dst_h: u32,
    src: &[u8],
    out: &mut Vec<u8>,
) -> bool {
    let rot = (rotation / 90 * 90) % 360;
    if rotated_dimensions(src_w, src_h, rot) == (dst_w, dst_h) {
        return pack_nv12_rotated(tag, ts_ns, (src_w, src_h), stride, rot, src, out);
    }
    let (sw, sh, s) = (src_w as usize, src_h as usize, stride as usize);
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    if sw < 2 || sh < 2 || dw < 2 || dh < 2 || s < sw || ((sw | sh | dw | dh) & 1) != 0 {
        return false;
    }
    let src_ch = sh / 2;
    let y_src_bytes = s * sh;
    let uv_src_bytes = s * src_ch;
    if src.len() < y_src_bytes + uv_src_bytes {
        return false;
    }
    let src_y = &src[..y_src_bytes];
    let src_uv = &src[y_src_bytes..y_src_bytes + uv_src_bytes];
    let (rot_w, rot_h) = if rot == 90 || rot == 270 { (sh, sw) } else { (sw, sh) };
    let (rot_cw, rot_ch) = (rot_w / 2, rot_h / 2);
    let (dst_cw, dst_ch) = (dw / 2, dh / 2);
    let payload = dw * dh + dw * dst_ch;
    out.resize(HEADER_LEN + payload, 0);
    out[0] = tag;
    out[1..HEADER_LEN].copy_from_slice(&ts_ns.to_le_bytes());

    let (dst_y, dst_uv) = out[HEADER_LEN..].split_at_mut(dw * dh);
    if tag == 1 {
        resize_still_plane::<1>(src_y, s, (rot_w, rot_h), rot, dst_y, dw);
        resize_still_plane::<2>(src_uv, s, (rot_cw, rot_ch), rot, dst_uv, dst_cw);
        return true;
    }
    // Crop to the destination aspect ratio rather than stretching a preview
    // when the new lens uses a different HAL stream shape. Align to UV pairs.
    let (crop_w, crop_h) = if rot_w * dh > rot_h * dw {
        (((rot_h * dw / dh) & !1).max(2), rot_h)
    } else {
        (rot_w, ((rot_w * dh / dw) & !1).max(2))
    };
    let (crop_x, crop_y) = (((rot_w - crop_w) / 2) & !1, ((rot_h - crop_h) / 2) & !1);
    if rot == 0 && crop_w == dw && crop_h == dh {
        parallel_rows(dst_y, dh, dw, &|start, strip| {
            for (i, row) in strip.chunks_exact_mut(dw).enumerate() {
                let offset = (crop_y + start + i) * s + crop_x;
                row.copy_from_slice(&src_y[offset..offset + dw]);
            }
        });
        parallel_rows(dst_uv, dst_ch, dw, &|start, strip| {
            for (i, row) in strip.chunks_exact_mut(dw).enumerate() {
                let offset = (crop_y / 2 + start + i) * s + crop_x;
                row.copy_from_slice(&src_uv[offset..offset + dw]);
            }
        });
        return true;
    }
    let (src_cw_max, src_ch_max) = (sw / 2 - 1, src_ch - 1);
    parallel_rows(dst_y, dh, dw, &|start_dy, strip| {
        for (local_dy, dst_row) in strip.chunks_exact_mut(dw).enumerate() {
            let dy = start_dy + local_dy;
            let ry = crop_y + dy * crop_h / dh;
            for (dx, px) in dst_row.iter_mut().enumerate() {
                let rx = crop_x + dx * crop_w / dw;
                let (sx, sy) = match rot {
                    180 => (sw - 1 - rx, sh - 1 - ry),
                    90 => (ry, sh - 1 - rx),
                    270 => (sw - 1 - ry, rx),
                    _ => (rx, ry),
                };
                *px = src_y[sy * s + sx];
            }
        }
    });
    parallel_rows(dst_uv, dst_ch, dw, &|start_dcy, strip| {
        for (local_dcy, dst_row) in strip.chunks_exact_mut(dw).enumerate() {
            let dcy = start_dcy + local_dcy;
            let rcy = crop_y / 2 + dcy * (crop_h / 2) / dst_ch;
            for (dcx, pair) in dst_row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let rcx = crop_x / 2 + dcx * (crop_w / 2) / dst_cw;
                let (scx, scy) = match rot {
                    180 => (src_cw_max - rcx, src_ch_max - rcy),
                    90 => (rcy, src_ch_max - rcx),
                    270 => (src_cw_max - rcy, rcx),
                    _ => (rcx, rcy),
                };
                let off = scy * s + scx * 2;
                pair[0] = src_uv[off];
                pair[1] = src_uv[off + 1];
            }
        }
    });
    true
}

/// Packs an unrotated NV12 frame (possibly row-padded with `stride > width`) into iDroid's tightly packed wire packet:
/// `[tag: u8, ts_ns: u64 LE, Y (width*height), UV (width*height/2)]`.
pub fn pack_nv12_packet(
    tag: u8,
    ts_ns: u64,
    width: u32,
    height: u32,
    stride: u32,
    src: &[u8],
    out: &mut Vec<u8>,
) -> bool {
    pack_nv12_rotated(tag, ts_ns, (width, height), stride, 0, src, out)
}

type HelperFactory = Box<dyn Fn() -> Option<Camera> + Send + 'static>;

/// The flashlight and camera have separate guest sockets but must use one HAL client.
/// Only creation is serialized. No lock spans a Binder call, frame delivery or torch reply.
#[derive(Clone)]
pub(super) struct SharedCamera(Arc<Mutex<HelperSlot>>);

struct HelperSlot {
    factory: HelperFactory,
    camera: Option<Arc<Camera>>,
}

impl SharedCamera {
    pub(super) fn new(factory: HelperFactory) -> Self {
        Self(Arc::new(Mutex::new(HelperSlot { factory, camera: None })))
    }

    pub(super) fn from_path(path: String) -> Self {
        Self::new(Box::new(move || {
            std::path::Path::new(&path).is_file().then(|| Camera::helper(&path, None)).flatten()
        }))
    }

    pub(super) fn acquire(&self) -> Option<Arc<Camera>> {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slot.camera.as_ref().is_some_and(|cam| cam.is_gone()) {
            if let Some(old) = slot.camera.take() {
                old.close();
            }
        }
        if slot.camera.is_none() {
            slot.camera = (slot.factory)().map(Arc::new);
        }
        slot.camera.clone()
    }

    /// Closes and reaps `camera` while serializing against `acquire()` so a concurrent flashlight command cannot
    /// spawn a competing `oneios-camera` helper before the recycled process exits cleanly.
    fn recycle(&self, camera: &Arc<Camera>) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let matches = slot.camera.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, camera));
        camera.close();
        if matches {
            slot.camera = None;
        }
    }

    fn close(&self) {
        let mut slot = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(camera) = slot.camera.take() {
            camera.close();
        }
    }
}

#[derive(Clone, Copy)]
struct ServerTimeouts {
    start_ack_ms: i32,
    stop_ack_ms: i32,
    write_stall_ms: i32,
}

impl Default for ServerTimeouts {
    fn default() -> Self {
        Self {
            start_ack_ms: START_ACK_TIMEOUT_MS,
            stop_ack_ms: STOP_ACK_TIMEOUT_MS,
            write_stall_ms: WRITE_STALL_TIMEOUT_MS,
        }
    }
}

/// Active `camera.sock` listener backed by `bin/oneios-camera`.
pub struct CameraServer {
    pub(super) helper: SharedCamera,
    path: String,
    stop: OwnedFd,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CameraServer {
    pub fn start(path: String, helper_path: String) -> Option<Self> {
        if !std::path::Path::new(&helper_path).is_file() {
            logi!("ikernel: camera: helper {} not present (camera.sock disabled)", helper_path);
            return None;
        }
        let helper_for_log = helper_path.clone();
        let factory: HelperFactory = Box::new(move || Camera::helper(&helper_path, None));
        let server = Self::start_with_factory(path.clone(), factory, ServerTimeouts::default())?;
        logi!("ikernel: camera: listening on {} (helper {})", path, helper_for_log);
        Some(server)
    }

    fn start_with_factory(path: String, factory: HelperFactory, timeouts: ServerTimeouts) -> Option<Self> {
        let listener = match bind_stream(&path) {
            Ok(fd) => fd,
            Err(e) => {
                loge!("ikernel: camera: cannot listen on {}: {}", path, e);
                return None;
            }
        };
        let stop = new_eventfd().ok()?;
        let Ok(stop_rx) = stop.try_clone() else { return None };
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_t = stopped.clone();
        let path_t = path.clone();
        let helper = SharedCamera::new(factory);
        let source = helper.clone();
        let thread = std::thread::Builder::new()
            .name("xh-ik-camera".into())
            .spawn(move || serve_loop(listener, stop_rx, stopped_t, source, timeouts, &path_t))
            .ok()?;
        Some(Self { helper, path, stop, stopped, thread: Some(thread) })
    }

    pub fn stop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        signal_eventfd(self.stop.as_raw_fd());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // The torch may have warmed the helper without ever starting a capture stream.
        self.helper.close();
        if let Ok(cpath) = CString::new(self.path.as_str()) {
            // SAFETY: unlinks our socket path on shutdown.
            unsafe { libc::unlink(cpath.as_ptr()) };
        }
    }
}

impl Drop for CameraServer {
    fn drop(&mut self) {
        self.stop();
    }
}

struct HelperSession {
    camera: Arc<Camera>,
    cameras: Vec<OcCamera>,
}

/// Like iDroid, accept and validate a replacement before disconnecting the
/// current lens. A connect alone (including a cancelled open) is not a switch.
struct Incoming {
    listener: OwnedFd,
    pending: Option<OwnedFd>,
    /// An automatic RAW start hung. Subsequent opens default to YUV.
    raw_hung: bool,
}

impl Incoming {
    fn accept(&mut self) {
        // SAFETY: nonblocking listener, no address requested.
        let fd = unsafe {
            libc::accept4(self.listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC)
        };
        if fd >= 0 {
            // SAFETY: accept4 returned a fresh descriptor.
            let peer = unsafe { OwnedFd::from_raw_fd(fd) };
            if same_uid(fd) {
                self.pending = Some(peer);
            }
        }
    }

    fn valid_replacement(&mut self, events: i16) -> bool {
        let Some(peer) = &self.pending else { return false };
        if events & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) == 0 {
            let mut mode = 0u8;
            // SAFETY: leave the selector queued for read_mode_byte after Stop.
            let n =
                unsafe { libc::recv(peer.as_raw_fd(), (&raw mut mode).cast(), 1, libc::MSG_PEEK | libc::MSG_DONTWAIT) };
            if n == 1 && valid_mode(mode) {
                return true;
            }
            if n < 0
                && matches!(io::Error::last_os_error().kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock)
            {
                return false;
            }
        }
        self.pending = None;
        false
    }
}

fn valid_mode(mode: u8) -> bool {
    matches!(mode, MODE_BACK | MODE_FRONT | MODE_ULTRAWIDE | MODE_TELE3 | MODE_TELE5)
}

fn serve_loop(
    listener: OwnedFd,
    stop: OwnedFd,
    stopped: Arc<AtomicBool>,
    source: SharedCamera,
    timeouts: ServerTimeouts,
    path: &str,
) {
    // Keep a single persistent `oneios-camera` helper across connections (it holds a camera HAL session only between
    // START and STOP) so Back <-> Front switches never spawn competing helpers against Samsung's AIDL HAL. Any wedged
    // or crashed helper is killed and reaped immediately via `Camera::close()`.
    let mut helper: Option<HelperSession> = None;
    let mut incoming = Incoming { listener, pending: None, raw_hung: false };
    while !stopped.load(Ordering::Acquire) {
        if let Some(peer) = incoming.pending.take() {
            stream_peer(peer, &mut incoming, &stop, &stopped, &source, timeouts, &mut helper);
            continue;
        }
        let mut fds = [
            libc::pollfd { fd: incoming.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: blocks until a camera stream client connects or stop fires.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
        if r <= 0 {
            continue;
        }
        if fds[1].revents != 0 || stopped.load(Ordering::Acquire) {
            break;
        }
        incoming.accept();
    }
    if let Some(h) = helper.take() {
        let _ = h.camera.stop();
        h.camera.close();
    }
    logi!("ikernel: camera: stopped ({})", path);
}

struct StreamNotify {
    frame_ready: AtomicBool,
    still_ready: AtomicBool,
    stream_err: AtomicI32,
    state_seq: AtomicU64,
    wake_fd: OwnedFd,
}

fn read_mode_byte(peer: RawFd, stop: RawFd, stopped: &AtomicBool) -> Option<u8> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if stopped.load(Ordering::Acquire) {
            return None;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return None;
        }
        let mut pfd = [
            libc::pollfd { fd: peer, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop, events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: bounded poll waiting for 1-byte stream selector or stop.
        let r = unsafe { libc::poll(pfd.as_mut_ptr(), 2, rem.as_millis().clamp(1, i32::MAX as u128) as i32) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if r == 0 || pfd[1].revents != 0 {
            return None;
        }
        let mut mode = 0u8;
        loop {
            // SAFETY: reads 1 byte from peer.
            let n = unsafe { libc::read(peer, (&raw mut mode).cast(), 1) };
            if n == 1 {
                return valid_mode(mode).then_some(mode);
            }
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
    }
}

fn peer_already_closed(peer: RawFd) -> bool {
    let mut pfd = libc::pollfd { fd: peer, events: libc::POLLIN | libc::POLLHUP, revents: 0 };
    // SAFETY: zero-timeout check for premature peer hangup before opening HAL.
    let r = unsafe { libc::poll(&mut pfd, 1, 0) };
    r > 0 && (pfd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0
}

fn wait_stop_ack(
    camera: &Camera,
    notify: &StreamNotify,
    stop: &OwnedFd,
    stopped: &AtomicBool,
    target_seq: u64,
    timeout_ms: i32,
) -> bool {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1) as u64);
    while !stopped.load(Ordering::Acquire) {
        if camera.is_gone() {
            return false;
        }
        if notify.state_seq.load(Ordering::Acquire) >= target_seq && !camera.is_running() {
            return true;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        let mut fds = [
            libc::pollfd { fd: notify.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: bounded poll waiting for helper's Kind::State stop acknowledgement.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), 2, rem.as_millis().clamp(1, i32::MAX as u128) as i32) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if r == 0 || fds[1].revents != 0 {
            break;
        }
        if fds[0].revents != 0 {
            drain_eventfd(notify.wake_fd.as_raw_fd());
        }
    }
    !camera.is_gone() && !camera.is_running() && notify.state_seq.load(Ordering::Acquire) >= target_seq
}

fn close_helper(helper: &mut Option<HelperSession>, source: &SharedCamera) {
    if let Some(h) = helper.take() {
        h.camera.listen(None);
        source.recycle(&h.camera);
    }
}

/// The models whose stills are YUV unless `ONEIOS_CAMERA_RAW` asks for RAW16: the S26 Ultra, and the Z Fold5, whose
/// HAL does not return from the rear camera's start with a RAW16 stream (#416).
const YUV_STILL_MODELS: [&str; 2] = ["SM-S948", "SM-F946"];

fn yuv_still_model(model: &str) -> bool {
    YUV_STILL_MODELS.iter().any(|m| model.starts_with(m))
}

fn raw_camera_allowed(setting: Option<&std::ffi::OsStr>, yuv_default: bool) -> bool {
    match setting {
        Some(value) => value != std::ffi::OsStr::new("0"),
        None => !yuv_default,
    }
}

/// Only automatic RAW can fall back. The session latch bounds retries across all guest opens.
fn note_raw_hang(raw_still: bool, forced: bool, raw_hung: &mut bool) -> bool {
    if raw_still && !forced && !*raw_hung {
        *raw_hung = true;
        logi!("ikernel: camera: that start asked for RAW16 stills: YUV stills from now on in this session");
        return true;
    }
    false
}

/// S26 preview and still outputs share the 4:3 aspect ratio on the HAL side. A 16:9 preview makes the
/// telephoto HAL crop or zero the 4:3 still (3x looks digitally zoomed; 5x turns black). Use 1440x1080
/// for the HAL preview and let the guest stream crop it to its unchanged 16:9 wire shape.
fn camera_preview_request(
    is_s26: bool,
    raw_still: bool,
    role: u32,
    fixed_rate: bool,
    width: u32,
    height: u32,
) -> (u32, u32) {
    // A fixed-rate rear wide stream is selected by its exact HAL video mode.
    // Only the photo preview and the other routes need the 4:3 still workaround.
    if fixed_rate && role == OC_ROLE_WIDE {
        return (width, height);
    }
    if is_s26 && !raw_still && width == 1920 && height == 1080 {
        (1440, 1080)
    } else {
        (width, height)
    }
}

fn camera_preview_fps(is_s26: bool, raw_still: bool, role: u32) -> u32 {
    if is_s26 && !raw_still && role == OC_ROLE_TELE5 {
        60
    } else {
        DEFAULT_FPS
    }
}

/// How long a started stream waits for its first preview frame: after this a frame that misses the
/// acknowledged mode is used anyway, and no frame at all recycles the helper.
const FIRST_FRAME_WAIT: Duration = Duration::from_millis(1500);

/// Whether the first preview frame may define the 16-byte header: an exact match with the
/// acknowledged mode, or any frame once the wait expired (the HAL may have negotiated a fallback).
fn header_mode_ready(expected: Option<(u32, u32, u32)>, frame: (u32, u32, u32), waited: Duration) -> bool {
    match expected {
        None => true,
        Some(expected) => expected == frame || waited >= FIRST_FRAME_WAIT,
    }
}

/// Time left before a started stream without a header gives up on the helper, if it has a deadline.
fn first_frame_remaining(deadline: Option<Instant>, now: Instant) -> Option<Duration> {
    deadline.map(|deadline| deadline.saturating_duration_since(now))
}

/// A first preview frame kept for the header fallback, with its pixels copied out of the ring scratch
/// buffer: a later read can overwrite that buffer even when it is rejected.
struct HeaderCandidate {
    frame: OcFrame,
    pixels: Vec<u8>,
}

impl HeaderCandidate {
    fn save(raw: &[u8], frame: OcFrame) -> Self {
        Self { frame, pixels: raw[..frame.bytes as usize].to_vec() }
    }

    /// Puts the saved pixels back into the scratch buffer and returns the frame they belong to.
    fn restore(self, raw: &mut [u8]) -> OcFrame {
        raw[..self.pixels.len()].copy_from_slice(&self.pixels);
        self.frame
    }
}

/// What the first-frame loop does after trying the queued preview read.
#[derive(Debug, PartialEq, Eq)]
enum FirstFrameChoice {
    /// The read produced a usable frame: it wins over any saved candidate.
    Fresh,
    /// The read failed or was invalid at the deadline: use the candidate from this start.
    Candidate,
    /// The read failed or was invalid at the deadline and nothing valid arrived: recycle the helper.
    Recycle,
    /// Keep waiting: the deadline has not expired yet.
    Wait,
}

fn first_frame_choice(read_valid: bool, has_candidate: bool, deadline_expired: bool) -> FirstFrameChoice {
    match (read_valid, has_candidate, deadline_expired) {
        (true, _, _) => FirstFrameChoice::Fresh,
        (false, true, true) => FirstFrameChoice::Candidate,
        (false, _, true) => FirstFrameChoice::Recycle,
        (false, _, false) => FirstFrameChoice::Wait,
    }
}

/// One UI's 12 MP stills on the SM-S948 are 4000x3000 (portrait 3000x4000) on every lens.
/// The 200 MP wide sensor and 3x telephoto advertise other 4:3 readouts in the HAL; the host
/// stream uniformly scales the 3x 3648x2736 output to this geometry without cropping.
const S26_STILL_WIDTH: u32 = 4000;
const S26_STILL_HEIGHT: u32 = 3000;

fn camera_still_request(is_s26: bool, role: u32, cameras: &[OcCamera]) -> Option<(u32, u32)> {
    // Ask the helper for the largest advertised still rather than the 4000x3000 output geometry: tele5 advertises
    // 4080x3060, and a 4000x3000 cap makes pick_still_size skip it and fall back to 1920x1440. The iKernel stream
    // still scales every lens to S26_STILL_WIDTH x S26_STILL_HEIGHT in the guest header.
    let _ = is_s26;
    select_still_size_for_role(role, cameras)
}

#[allow(clippy::too_many_arguments)]
fn restart_preview_for_options(
    camera: &Camera,
    role: u32,
    is_s26: bool,
    raw_still: bool,
    (req_w, req_h): (u32, u32),
    requested_fps: Option<u32>,
    cameras: &[OcCamera],
    expected_start_seq: &mut u64,
    start_deadline: &mut Instant,
    start_ack_ms: i32,
) -> Result<(u32, u32, u32), i32> {
    let (preview_w, preview_h) = camera_preview_request(is_s26, raw_still, role, requested_fps.is_some(), req_w, req_h);
    let preview_fps = requested_fps.unwrap_or_else(|| camera_preview_fps(is_s26, raw_still, role));
    let still = camera_still_request(is_s26 && !raw_still, role, cameras);
    *expected_start_seq += 1;
    *start_deadline = Instant::now() + Duration::from_millis(start_ack_ms.max(1) as u64);
    camera.start_with_raw_still_and_fps(
        role,
        preview_w,
        preview_h,
        preview_fps,
        still,
        raw_still,
        requested_fps.is_some(),
    )?;
    Ok((preview_w, preview_h, preview_fps))
}

struct PendingStreamStart<'a> {
    expected_start_seq: &'a mut u64,
    start_deadline: &'a mut Instant,
    stream_started: &'a mut bool,
    negotiated_still: &'a mut Option<(u32, u32)>,
    pending_still_tags: &'a mut VecDeque<u32>,
    header_mode: &'a mut Option<(u32, u32, u32)>,
}

#[allow(clippy::too_many_arguments)]
fn restart_before_header(
    camera: &Camera,
    notify: &StreamNotify,
    role: u32,
    is_s26: bool,
    raw_still: bool,
    requested_size: (u32, u32),
    requested_fps: Option<u32>,
    cameras: &[OcCamera],
    active_controls: &ControlState,
    rotation: u32,
    start_ack_ms: i32,
    state: PendingStreamStart<'_>,
) -> Result<(), i32> {
    *state.stream_started = false;
    *state.negotiated_still = None;
    state.pending_still_tags.clear();
    notify.frame_ready.store(false, Ordering::Release);
    notify.still_ready.store(false, Ordering::Release);
    notify.stream_err.store(0, Ordering::Release);

    let mode = restart_preview_for_options(
        camera,
        role,
        is_s26,
        raw_still,
        requested_size,
        requested_fps,
        cameras,
        state.expected_start_seq,
        state.start_deadline,
        start_ack_ms,
    )?;
    *state.header_mode = Some(mode);
    replay_controls_for_role(camera, active_controls, rotation);
    if let Some(zoom) = active_controls.zoom_ratio {
        let _ = camera.set_control(CameraControl::ZoomRatio(zoom));
    }
    Ok(())
}

fn camera_session<'a>(helper: &'a mut Option<HelperSession>, source: &SharedCamera) -> Option<&'a HelperSession> {
    if helper.as_ref().is_some_and(|h| h.camera.is_gone()) {
        logi!("ikernel: camera: previous helper exited; respawning");
        close_helper(helper, source);
    }
    if helper.is_none() {
        let Some(camera) = source.acquire() else {
            loge!("ikernel: camera: failed to start helper");
            return None;
        };
        let cameras = camera.list(8, Duration::from_secs(3));
        if camera.is_gone() {
            loge!("ikernel: camera: helper exited before listing cameras");
            source.recycle(&camera);
            return None;
        }
        if cameras.is_empty() {
            loge!("ikernel: camera: helper pid {} listed 0 cameras; recycling helper", camera.pid());
            source.recycle(&camera);
            return None;
        }
        *helper = Some(HelperSession { camera, cameras });
    }
    helper.as_ref()
}

fn listen_camera(session: &HelperSession) -> Option<Arc<StreamNotify>> {
    let Ok(wake_fd) = new_eventfd() else {
        return None;
    };
    let notify = Arc::new(StreamNotify {
        frame_ready: AtomicBool::new(false),
        still_ready: AtomicBool::new(false),
        stream_err: AtomicI32::new(0),
        state_seq: AtomicU64::new(0),
        wake_fd,
    });
    let notify_cb = notify.clone();
    session.camera.listen(Some(Arc::new(move |ev| {
        match ev {
            Event::Frame => notify_cb.frame_ready.store(true, Ordering::Release),
            Event::StillFrame(_) => notify_cb.still_ready.store(true, Ordering::Release),
            Event::State(code) => {
                if code != 0 {
                    notify_cb.stream_err.store(code, Ordering::Release);
                }
                notify_cb.state_seq.fetch_add(1, Ordering::AcqRel);
            }
        }
        signal_eventfd(notify_cb.wake_fd.as_raw_fd());
    })));
    Some(notify)
}

fn stream_peer(
    peer: OwnedFd,
    incoming: &mut Incoming,
    stop: &OwnedFd,
    stopped: &AtomicBool,
    source: &SharedCamera,
    timeouts: ServerTimeouts,
    helper: &mut Option<HelperSession>,
) {
    set_send_buffer_size(peer.as_raw_fd(), PEER_SNDBUF_BYTES);
    // Read the 1-byte stream selector (5 = back, 7 = front).
    let Some(mode) = read_mode_byte(peer.as_raw_fd(), stop.as_raw_fd(), stopped) else {
        return;
    };
    let opened = Instant::now();
    // Native iKernel does not run the hosted session's host_env_apply. Detect the
    // physical model once and cache it; other devices keep RAW by default.
    static HOST_MODEL: LazyLock<Option<String>> =
        LazyLock::new(|| onebridges::hw::host_read("", "").ok().map(|facts| facts.model));
    let raw_setting = std::env::var_os("ONEIOS_CAMERA_RAW");
    let model = HOST_MODEL.as_deref();
    let yuv_default = model.is_some_and(yuv_still_model);
    let mut raw_allowed = raw_camera_allowed(raw_setting.as_deref(), yuv_default || incoming.raw_hung);
    let is_s26 = model.is_some_and(|model| model.starts_with("SM-S948"));

    let Some(mut session) = camera_session(helper, source) else { return };
    // Drain any immediately-queued extended control packets (e.g. OP_SELECT_ROLE for Ultrawide/Telephoto or initial
    // AF/AE/Zoom overrides sent right after open("/dev/idroid-camera-stream")) before opening the HAL stream.
    let mut parser = ControlStreamParser::default();
    let mut initial_cmds = Vec::new();
    if !parser.initial_batch(peer.as_raw_fd(), stop.as_raw_fd(), opened, &mut initial_cmds) {
        return;
    }
    let Some(mut requested_role) = mode_role(mode) else { return };
    let mut selected = select_camera(mode, &session.cameras);
    let mut requested_size: Option<(u32, u32)> = None;
    let mut requested_fps: Option<u32> = None;
    let mut initial_controls = Vec::new();
    let mut requested_torch: Option<u32> = None;
    let mut initial_stills = 0u32;
    let mut feedback = false;
    let mut raw_still = false;
    for cmd in initial_cmds {
        match cmd {
            GuestCommand::SelectRole(r) => {
                if let Some(sel) = select_camera_for_role(r, &session.cameras) {
                    if requested_role != r {
                        initial_controls.retain(|c| !matches!(c, CameraControl::ZoomRatio(_)));
                    }
                    requested_role = r;
                    selected = Some(sel);
                }
            }
            GuestCommand::SetSize(w, h) => requested_size = Some((w, h)),
            GuestCommand::SetFps(fps) => requested_fps = Some(fps),
            GuestCommand::Control(c) => initial_controls.push(c),
            GuestCommand::Torch(lvl) => requested_torch = Some(lvl),
            GuestCommand::Still => initial_stills = initial_stills.saturating_add(1),
            GuestCommand::Feedback => feedback = true,
            GuestCommand::RawStill => raw_still = raw_allowed,
            GuestCommand::RawRendered(_) => {} // No still delivered on this connection yet.
        }
    }
    let Some((mut role, mut req_w, mut req_h, default_orientation)) = selected else {
        return;
    };
    if let Some((sw, sh)) = requested_size {
        // OP_SET_SIZE was validated, bounded and aligned by the parser.
        (req_w, req_h) = (sw, sh);
    }
    if peer_already_closed(peer.as_raw_fd()) {
        return;
    }

    let Some(mut notify) = listen_camera(session) else { return };
    let mut active_rotation = sensor_to_guest_rotation(default_orientation);
    let mut zoom_factor = zoom_scale(requested_role, role, &session.cameras);
    let mut active_controls = ControlState::default();
    let still_req = camera_still_request(is_s26 && !raw_still, role, &session.cameras);
    let (preview_w, preview_h) = camera_preview_request(is_s26, raw_still, role, requested_fps.is_some(), req_w, req_h);
    let preview_fps = requested_fps.unwrap_or_else(|| camera_preview_fps(is_s26, raw_still, role));
    logi!(
        "ikernel: camera: mode {} -> starting role {} {}x{}@{} still={:?} (helper pid {})",
        mode,
        role,
        preview_w,
        preview_h,
        preview_fps,
        still_req,
        session.camera.pid()
    );
    if let Err(e) = session.camera.start_with_raw_still_and_fps(
        role,
        preview_w,
        preview_h,
        preview_fps,
        still_req,
        raw_still,
        requested_fps.is_some(),
    ) {
        loge!("ikernel: camera: start role {} failed (errno {}); recycling helper", role, e);
        close_helper(helper, source);
        return;
    }
    // As with a live lens switch, queue controls behind Start so they reach
    // the selected backend even if opening it required a teardown and retry.
    for ctrl in initial_controls {
        let ctrl = routed_control(ctrl, zoom_factor);
        forward_control(&session.camera, &mut active_controls, ctrl, active_rotation);
    }
    if zoom_factor != 1.0 && active_controls.zoom_ratio.is_none() {
        let zoom = routed_control(CameraControl::ZoomRatio(1.0), zoom_factor);
        forward_control(&session.camera, &mut active_controls, zoom, active_rotation);
    }
    // Send after Start on the ordered helper socket so the HAL patches the active
    // capture request instead of engaging an idle torch lock before opening the lens.
    if let Some(lvl) = requested_torch {
        let _ = session.camera.set_torch(role, lvl);
    }

    // A late RAW opt-in only affects the next Start, not the one in flight.
    let mut started_raw = raw_still && still_req.is_some();
    let mut invalid_first_frame = false;
    let mut frame = OcFrame::default();
    let mut still_frame = OcFrame::default();
    let mut tx = StreamTx::new();
    tx.feedback = feedback;
    tx.raw_still = raw_still;
    let mut last_preview_ts_ns = 0u64;
    let mut last_still_ts_ns = 0u64;
    let mut header_sent = false;
    let mut header_prev_dims = (0u32, 0u32);
    let mut header_still_dims = (0u32, 0u32);
    let mut stream_started = false;
    let mut negotiated_still: Option<(u32, u32)> = None;
    // Set only after a late pre-header option forces a new start. Ignore frames
    // left in the ring by the superseded start until the requested mode arrives.
    let mut pending_header_mode: Option<(u32, u32, u32)> = None;
    let mut header_wait: Option<Instant> = None;
    let mut header_deadline: Option<Instant> = None;
    // A valid frame read from the stream that only missed the acknowledged mode. The deadline decides
    // whether it is used for the header instead of recycling the helper.
    let mut candidate_frame: Option<HeaderCandidate> = None;
    let mut recycle_helper = false;
    let mut expected_start_seq = 1u64;
    let mut deferred_stills = initial_stills;
    let mut fallback_still_pending = 0u32;
    let mut next_still_tag = 1u32;
    let mut pending_still_tags: VecDeque<u32> = VecDeque::new();
    let mut start_deadline = Instant::now() + Duration::from_millis(timeouts.start_ack_ms.max(1) as u64);
    let mut cmds = Vec::new();

    const MAX_PENDING_STILLS: usize = 16;
    let enqueue_still = |camera: &Camera,
                         role: u32,
                         negotiated: Option<(u32, u32)>,
                         header_prev: (u32, u32),
                         header_still: (u32, u32),
                         next_tag: &mut u32,
                         pending: &mut VecDeque<u32>,
                         fallback: &mut u32| {
        if negotiated.is_some() {
            let tag = *next_tag;
            *next_tag = tag.wrapping_add(1).max(1);
            if camera.request_still(role, 0, tag).is_ok() {
                if pending.len() >= MAX_PENDING_STILLS {
                    pending.pop_front();
                }
                pending.push_back(tag);
                return;
            }
        }
        // Explicit preview fallback when no dedicated still stream was negotiated (or request_still failed and
        // still header dimensions match preview).
        if negotiated.is_none() || header_still == header_prev {
            *fallback = fallback.saturating_add(1);
        }
    };

    while !stopped.load(Ordering::Acquire) {
        let now = Instant::now();
        let frame_remaining = first_frame_remaining(header_deadline, now);
        let start_timeout = !stream_started && now >= start_deadline;
        let frame_timeout = stream_started
            && !header_sent
            && frame_remaining == Some(Duration::ZERO)
            && (invalid_first_frame || !notify.frame_ready.load(Ordering::Acquire))
            && candidate_frame.is_none();
        if start_timeout || frame_timeout {
            if start_timeout {
                loge!(
                    "ikernel: camera: role {} start timed out after {} ms (helper pid {} wedged); recycling helper",
                    role,
                    timeouts.start_ack_ms,
                    session.camera.pid()
                );
            } else {
                loge!("ikernel: camera: role {} acknowledged the start but sent no usable preview frame in {} ms; recycling helper (helper pid {})",
                    role, FIRST_FRAME_WAIT.as_millis(), session.camera.pid());
            }
            let retry = note_raw_hang(started_raw, raw_setting.is_some(), &mut incoming.raw_hung);
            close_helper(helper, source);
            if !retry || header_sent || stopped.load(Ordering::Acquire) || peer_already_closed(peer.as_raw_fd()) {
                return;
            }
            // Keep the socket, partial command parser and requested options. A fresh
            // listener and sequence prevent a stale State or frame satisfying Start.
            let Some(fresh) = camera_session(helper, source) else { return };
            session = fresh;
            if stopped.load(Ordering::Acquire) || peer_already_closed(peer.as_raw_fd()) {
                return;
            }
            let Some(listener) = listen_camera(session) else { return };
            notify = listener;
            raw_allowed = false;
            started_raw = false;
            invalid_first_frame = false;
            tx.raw_still = false;
            expected_start_seq = 0;
            header_deadline = None;
            header_wait = None;
            deferred_stills =
                deferred_stills.saturating_add(pending_still_tags.len() as u32).min(MAX_PENDING_STILLS as u32);
            logi!("ikernel: camera: retrying role {} with YUV stills on the same connection", role);
            if let Err(e) = restart_before_header(
                &session.camera,
                &notify,
                role,
                is_s26,
                false,
                (req_w, req_h),
                requested_fps,
                &session.cameras,
                &active_controls,
                active_rotation,
                timeouts.start_ack_ms,
                PendingStreamStart {
                    expected_start_seq: &mut expected_start_seq,
                    start_deadline: &mut start_deadline,
                    stream_started: &mut stream_started,
                    negotiated_still: &mut negotiated_still,
                    pending_still_tags: &mut pending_still_tags,
                    header_mode: &mut pending_header_mode,
                },
            ) {
                loge!("ikernel: camera: YUV retry failed (errno {}); recycling helper", e);
                close_helper(helper, source);
                return;
            }
            if let Some(lvl) = requested_torch {
                let _ = session.camera.set_torch(role, lvl);
            }
            continue;
        }
        let mut poll_timeout_ms = if !stream_started {
            start_deadline.saturating_duration_since(now).as_millis().clamp(1, i32::MAX as u128) as i32
        } else if header_sent {
            -1
        } else {
            frame_remaining.map_or(-1, |rem| rem.as_millis().clamp(1, i32::MAX as u128) as i32)
        };
        if tx.is_busy() {
            if tx.timed_out(timeouts.write_stall_ms) {
                loge!(
                    "ikernel: camera: role {} peer write stalled for {} ms; closing stream",
                    role,
                    timeouts.write_stall_ms
                );
                break;
            }
            let tx_rem = tx.remaining_ms(timeouts.write_stall_ms).max(1);
            poll_timeout_ms = if poll_timeout_ms < 0 { tx_rem } else { poll_timeout_ms.min(tx_rem) };
        }
        let peer_events = libc::POLLIN | libc::POLLHUP | if tx.is_busy() { libc::POLLOUT } else { 0 };
        let mut fds = [
            libc::pollfd { fd: peer.as_raw_fd(), events: peer_events, revents: 0 },
            libc::pollfd { fd: incoming.listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: notify.wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd {
                fd: incoming.pending.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: blocks event-driven until frame arrival, socket drain, control command, camera switch, disconnect,
        // stop, or timeout.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, poll_timeout_ms) };
        if r < 0 {
            if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        if r == 0 {
            if tx.timed_out(timeouts.write_stall_ms) {
                loge!(
                    "ikernel: camera: role {} peer write stalled for {} ms; closing stream",
                    role,
                    timeouts.write_stall_ms
                );
                break;
            }
            let first_frame_due = stream_started
                && !header_sent
                && first_frame_remaining(header_deadline, Instant::now()) == Some(Duration::ZERO);
            if !first_frame_due || (!notify.frame_ready.load(Ordering::Acquire) && candidate_frame.is_none()) {
                continue;
            }
        }
        if fds[2].revents != 0 || stopped.load(Ordering::Acquire) {
            break;
        }
        if fds[4].revents != 0 && incoming.valid_replacement(fds[4].revents) {
            logi!("ikernel: camera: preempting role {} for incoming stream request", role);
            break;
        }
        if fds[1].revents & libc::POLLIN != 0 {
            incoming.accept();
        }
        if fds[0].revents != 0 {
            let mut peer_closed = (fds[0].revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL)) != 0;
            cmds.clear();
            if fds[0].revents & libc::POLLIN != 0 && !parser.read_batch(peer.as_raw_fd(), &mut cmds) {
                break;
            }
            coalesce_lens_bursts(&mut cmds, &session.cameras);
            for cmd in cmds.drain(..) {
                match cmd {
                    GuestCommand::Feedback => tx.feedback = true,
                    // A late opt-in applies at the next lens open. Do not interrupt preview.
                    GuestCommand::RawStill => tx.raw_still = raw_allowed,
                    GuestCommand::RawRendered(status) => tx.raw_rendered(status),
                    GuestCommand::Still => {
                        if stream_started {
                            enqueue_still(
                                &session.camera,
                                role,
                                negotiated_still,
                                header_prev_dims,
                                header_still_dims,
                                &mut next_still_tag,
                                &mut pending_still_tags,
                                &mut fallback_still_pending,
                            );
                        } else {
                            deferred_stills = deferred_stills.saturating_add(1).min(MAX_PENDING_STILLS as u32);
                        }
                    }
                    GuestCommand::Control(ctrl) => {
                        let ctrl = routed_control(ctrl, zoom_factor);
                        forward_control(&session.camera, &mut active_controls, ctrl, active_rotation);
                        if zoom_factor != 1.0 && ctrl == CameraControl::Reset {
                            let zoom = routed_control(CameraControl::ZoomRatio(1.0), zoom_factor);
                            forward_control(&session.camera, &mut active_controls, zoom, active_rotation);
                        }
                    }
                    GuestCommand::SetSize(sw, sh) => {
                        // A late option can arrive while HAL is opening. Restart before
                        // committing the header so it cannot merely change bookkeeping.
                        if !header_sent && (sw, sh) != (req_w, req_h) {
                            requested_size = Some((sw, sh));
                            (req_w, req_h) = (sw, sh);
                            candidate_frame = None;
                            started_raw = tx.raw_still
                                && camera_still_request(is_s26 && !tx.raw_still, role, &session.cameras).is_some();
                            if let Err(e) = restart_before_header(
                                &session.camera,
                                &notify,
                                role,
                                is_s26,
                                tx.raw_still,
                                (req_w, req_h),
                                requested_fps,
                                &session.cameras,
                                &active_controls,
                                active_rotation,
                                timeouts.start_ack_ms,
                                PendingStreamStart {
                                    expected_start_seq: &mut expected_start_seq,
                                    start_deadline: &mut start_deadline,
                                    stream_started: &mut stream_started,
                                    negotiated_still: &mut negotiated_still,
                                    pending_still_tags: &mut pending_still_tags,
                                    header_mode: &mut pending_header_mode,
                                },
                            ) {
                                loge!("ikernel: camera: size restart failed (errno {}); recycling helper", e);
                                recycle_helper = true;
                                peer_closed = true;
                                break;
                            }
                        }
                    }
                    GuestCommand::SetFps(fps) => {
                        // Include whether the request is explicit: even an explicit 30 fps
                        // must replace the legacy variable-range/default selection.
                        if !header_sent && requested_fps != Some(fps) {
                            requested_fps = Some(fps);
                            candidate_frame = None;
                            started_raw = tx.raw_still
                                && camera_still_request(is_s26 && !tx.raw_still, role, &session.cameras).is_some();
                            if let Err(e) = restart_before_header(
                                &session.camera,
                                &notify,
                                role,
                                is_s26,
                                tx.raw_still,
                                (req_w, req_h),
                                requested_fps,
                                &session.cameras,
                                &active_controls,
                                active_rotation,
                                timeouts.start_ack_ms,
                                PendingStreamStart {
                                    expected_start_seq: &mut expected_start_seq,
                                    start_deadline: &mut start_deadline,
                                    stream_started: &mut stream_started,
                                    negotiated_still: &mut negotiated_still,
                                    pending_still_tags: &mut pending_still_tags,
                                    header_mode: &mut pending_header_mode,
                                },
                            ) {
                                loge!("ikernel: camera: FPS restart failed (errno {}); recycling helper", e);
                                recycle_helper = true;
                                peer_closed = true;
                                break;
                            }
                        }
                    }
                    GuestCommand::Torch(lvl) => {
                        requested_torch = Some(lvl);
                        let _ = session.camera.set_torch(role, lvl);
                    }
                    GuestCommand::SelectRole(wanted_role) => {
                        if wanted_role == requested_role {
                            continue;
                        }
                        if let Some((new_role, new_w, new_h, new_orient)) =
                            select_camera_for_role(wanted_role, &session.cameras)
                        {
                            requested_role = wanted_role;
                            let same_lens = new_role == role;
                            if new_role != role {
                                let new_rot = sensor_to_guest_rotation(new_orient);
                                let (target_w, target_h) =
                                    if header_sent { (req_w, req_h) } else { requested_size.unwrap_or((new_w, new_h)) };
                                // The wire header stays fixed for this connection. The sensor selection does
                                // not. Capping a 4080x3060 lens at the previous lens's 4000x3000 can make
                                // Camera3 choose a preview-sized source, then enlarge it to the wire dimensions.
                                let target_still =
                                    camera_still_request(is_s26 && !tx.raw_still, new_role, &session.cameras);
                                let (preview_w, preview_h) = camera_preview_request(
                                    is_s26,
                                    tx.raw_still,
                                    new_role,
                                    requested_fps.is_some(),
                                    target_w,
                                    target_h,
                                );
                                let preview_fps =
                                    requested_fps.unwrap_or_else(|| camera_preview_fps(is_s26, tx.raw_still, new_role));
                                logi!(
                                    "ikernel: camera: switching active role {} -> {} ({}x{}@{} still={:?})",
                                    role,
                                    new_role,
                                    preview_w,
                                    preview_h,
                                    preview_fps,
                                    target_still
                                );
                                role = new_role;
                                req_w = target_w;
                                req_h = target_h;
                                active_rotation = new_rot;
                                active_controls.zoom_ratio = None;
                                stream_started = false;
                                negotiated_still = None;
                                if !header_sent {
                                    pending_header_mode = Some((preview_w, preview_h, preview_fps));
                                    header_wait = Some(Instant::now());
                                    candidate_frame = None;
                                    notify.frame_ready.store(false, Ordering::Release);
                                    notify.still_ready.store(false, Ordering::Release);
                                    notify.stream_err.store(0, Ordering::Release);
                                }
                                pending_still_tags.clear();
                                // Each queued Start owns one reply, even when multiple selectors
                                // arrived before the first HAL open finished. An earlier reply
                                // must not release shutters with that lens's still dimensions.
                                expected_start_seq += 1;
                                start_deadline =
                                    Instant::now() + Duration::from_millis(timeouts.start_ack_ms.max(1) as u64);
                                started_raw = tx.raw_still && target_still.is_some();
                                if let Err(e) = session.camera.start_with_raw_still_and_fps(
                                    role,
                                    preview_w,
                                    preview_h,
                                    preview_fps,
                                    target_still,
                                    tx.raw_still,
                                    requested_fps.is_some(),
                                ) {
                                    loge!(
                                        "ikernel: camera: switch to role {} failed (errno {}); recycling helper",
                                        role,
                                        e
                                    );
                                    recycle_helper = true;
                                    peer_closed = true;
                                    break;
                                }
                                // Start stops the old lens and resets its controls before opening the new one.
                                replay_controls_for_role(&session.camera, &active_controls, active_rotation);
                            }
                            zoom_factor = zoom_scale(requested_role, role, &session.cameras);
                            if same_lens || zoom_factor != 1.0 {
                                let zoom = routed_control(CameraControl::ZoomRatio(1.0), zoom_factor);
                                forward_control(&session.camera, &mut active_controls, zoom, active_rotation);
                            }
                        }
                    }
                }
            }
            if peer_closed {
                break;
            }
            if (fds[0].revents & libc::POLLOUT) != 0 && tx.is_busy() && tx.flush(peer.as_raw_fd()).is_err() {
                break;
            }
        }
        if fds[3].revents != 0 {
            drain_eventfd(notify.wake_fd.as_raw_fd());
        }
        let err = notify.stream_err.load(Ordering::Acquire);
        if err != 0 {
            loge!("ikernel: camera: role {} stream error (errno {}, helper pid {})", role, err, session.camera.pid());
            if err == libc::EPIPE {
                recycle_helper = true;
            }
            break;
        }
        if !stream_started
            && session.camera.is_running()
            && notify.state_seq.load(Ordering::Acquire) >= expected_start_seq
        {
            stream_started = true;
            header_wait = Some(Instant::now());
            header_deadline = Some(Instant::now() + FIRST_FRAME_WAIT);
            let (aw, ah, afps) = session.camera.active_mode();
            if pending_header_mode.is_some() {
                pending_header_mode = Some((aw, ah, afps));
            }
            negotiated_still = session.camera.still_mode();
            logi!(
                "ikernel: camera: role {} started ({}x{}@{}, still={:?}, helper pid {})",
                role,
                aw,
                ah,
                afps,
                negotiated_still,
                session.camera.pid()
            );
            while deferred_stills > 0 {
                deferred_stills -= 1;
                enqueue_still(
                    &session.camera,
                    role,
                    negotiated_still,
                    header_prev_dims,
                    header_still_dims,
                    &mut next_still_tag,
                    &mut pending_still_tags,
                    &mut fallback_still_pending,
                );
            }
        }
        // While a frame is still draining into `peer`, leave `notify.frame_ready` / `notify.still_ready` armed so
        // redundant preview frames coalesce in the ring (latest-frame-wins) and framing stays intact.
        if tx.is_busy() {
            continue;
        }
        // Deliver any completed dedicated still frame matched by request tag before preview frames.
        if stream_started && header_sent && notify.still_ready.swap(false, Ordering::AcqRel) {
            if tx.read_still(&session.camera, role, &mut still_frame).is_ok()
                && still_frame.status == 0
                && still_frame.bytes > 0
            {
                let tag = still_frame.still_tag();
                let matched = if let Some(pos) = pending_still_tags.iter().position(|&t| t == tag) {
                    pending_still_tags.remove(pos);
                    true
                } else {
                    false
                };
                if matched {
                    let ts_ns = monotonic_frame_ts(still_frame.timestamp_ns, &mut last_still_ts_ns);
                    if tx.send_frame(peer.as_raw_fd(), &still_frame, 1, ts_ns, header_still_dims).is_err() {
                        break;
                    }
                }
            }
            if tx.is_busy() {
                continue;
            }
        }
        let deadline_expired =
            !header_sent && first_frame_remaining(header_deadline, Instant::now()) == Some(Duration::ZERO);
        if notify.frame_ready.swap(false, Ordering::AcqRel) {
            if !stream_started {
                // Wait for Kind::State so negotiated still dimensions are known before emitting the header.
                notify.frame_ready.store(true, Ordering::Release);
                continue;
            }
            let read_valid =
                tx.read_preview(&session.camera, role, &mut frame).is_ok() && frame.status == 0 && frame.bytes > 0;
            match first_frame_choice(read_valid, candidate_frame.is_some(), deadline_expired) {
                // A fresh frame wins: never replay a saved candidate afterwards.
                FirstFrameChoice::Fresh => candidate_frame = None,
                FirstFrameChoice::Candidate => {
                    if let Some(candidate) = candidate_frame.take() {
                        frame = candidate.restore(&mut tx.raw);
                    }
                }
                FirstFrameChoice::Recycle => {
                    invalid_first_frame = true;
                    continue;
                }
                FirstFrameChoice::Wait => continue,
            }
        } else if deadline_expired {
            match candidate_frame.take() {
                Some(candidate) => frame = candidate.restore(&mut tx.raw),
                None => continue,
            }
        } else {
            continue;
        }
        if let Some(expected) = pending_header_mode {
            let waited = header_wait.map_or(Duration::ZERO, |t| t.elapsed());
            if !header_mode_ready(Some(expected), (frame.width, frame.height, frame.fps), waited) {
                candidate_frame = Some(HeaderCandidate::save(&tx.raw, frame));
                continue;
            }
            pending_header_mode = None;
            header_wait = None;
        }
        if !header_sent {
            active_rotation = sensor_to_guest_rotation(frame.orientation);
            let (out_w, out_h) = if is_s26 && role == OC_ROLE_TELE5 && !started_raw {
                rotated_dimensions(req_w, req_h, active_rotation)
            } else {
                rotated_dimensions(frame.width, frame.height, active_rotation)
            };
            let (still_out_w, still_out_h) = if is_s26 && !tx.raw_still && negotiated_still.is_some() {
                rotated_dimensions(S26_STILL_WIDTH, S26_STILL_HEIGHT, active_rotation)
            } else {
                negotiated_still.map_or((out_w, out_h), |(sw, sh)| rotated_dimensions(sw, sh, active_rotation))
            };
            header_prev_dims = (out_w, out_h);
            header_still_dims = (still_out_w, still_out_h);
            let mut dims = [0u8; 16];
            dims[0..4].copy_from_slice(&out_w.to_le_bytes());
            dims[4..8].copy_from_slice(&out_h.to_le_bytes());
            dims[8..12].copy_from_slice(&still_out_w.to_le_bytes());
            dims[12..16].copy_from_slice(&still_out_h.to_le_bytes());
            // Send dimensions and first frame together, even if the first write is short.
            tx.prefix.extend_from_slice(&dims);
            header_sent = true;
            header_deadline = None;
            candidate_frame = None;
            logi!(
                "ikernel: camera: role {} streaming {}x{} NV12 (sensor {}°, rotate {}° -> preview {}x{}, still {}x{})",
                role,
                frame.width,
                frame.height,
                frame.orientation,
                active_rotation,
                out_w,
                out_h,
                still_out_w,
                still_out_h
            );
        }
        let tag = if fallback_still_pending > 0 {
            fallback_still_pending -= 1;
            1u8
        } else {
            0u8
        };
        let ts_ns = monotonic_frame_ts(
            frame.timestamp_ns,
            if tag == 1 { &mut last_still_ts_ns } else { &mut last_preview_ts_ns },
        );
        let target_dims = if tag == 1 { header_still_dims } else { header_prev_dims };
        if tx.send_frame(peer.as_raw_fd(), &frame, tag, ts_ns, target_dims).is_err() {
            break;
        }
    }

    // Stop Android camera capture and wait for helper's stop acknowledgement before reusing or closing so
    // HAL/NDK releases the device cleanly before a Back <-> Front switch or return to One UI. If the helper
    // is wedged (timed out on start or stop) or gone, kill and reap it immediately so HAL sessions never leak.
    if recycle_helper || session.camera.is_gone() {
        close_helper(helper, source);
        return;
    }
    let before_stop = notify.state_seq.load(Ordering::Acquire);
    // Account for any in-flight Kind::Start reply (initial or dynamic SelectRole switch) so a delayed Start ack
    // is never mistaken for Stop and never leaks into the next connection.
    let target_seq = before_stop.max(expected_start_seq) + 1;
    let stop_ok = session.camera.stop().is_ok()
        && wait_stop_ack(&session.camera, &notify, stop, stopped, target_seq, timeouts.stop_ack_ms);
    let pid = session.camera.pid();
    session.camera.listen(None);
    if !stop_ok {
        loge!("ikernel: camera: helper pid {} did not acknowledge stop cleanly; killing and reaping", pid);
        close_helper(helper, source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onecamera::proto::OC_ROLE_ULTRAWIDE;
    use std::os::fd::AsFd;
    use xh_core::fd::{poll_one, recv_with_fds};

    #[test]
    fn pack_nv12_strips_row_padding() {
        // 4x2 NV12 with stride 6 (Y: 2 rows of 6, UV: 1 row of 6).
        let mut src = vec![0u8; 6 * 2 + 6];
        src[0..4].copy_from_slice(&[1, 2, 3, 4]);
        src[6..10].copy_from_slice(&[5, 6, 7, 8]);
        src[12..16].copy_from_slice(&[9, 10, 11, 12]);
        let mut out = Vec::new();
        assert!(pack_nv12_packet(1, 0x1122_3344_5566_7788, 4, 2, 6, &src, &mut out));
        assert_eq!(out.len(), HEADER_LEN + 4 * 2 + 4);
        assert_eq!(out[0], 1);
        assert_eq!(u64::from_le_bytes(out[1..9].try_into().unwrap()), 0x1122_3344_5566_7788);
        assert_eq!(&out[9..], &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    #[test]
    fn sensor_rotation_matches_android_mounts() {
        assert_eq!(sensor_to_guest_rotation(90), 0); // standard rear -> zero-copy
        assert_eq!(sensor_to_guest_rotation(270), 180); // standard front -> 180 deg
        assert_eq!(sensor_to_guest_rotation(180), 90);
        assert_eq!(sensor_to_guest_rotation(0), 270);
        assert_eq!(rotated_dimensions(1280, 720, 0), (1280, 720));
        assert_eq!(rotated_dimensions(1280, 720, 180), (1280, 720));
        assert_eq!(rotated_dimensions(1280, 720, 90), (720, 1280));
        assert_eq!(rotated_dimensions(1280, 720, 270), (720, 1280));
    }

    #[test]
    fn pack_nv12_uhd_rotation_fits_wire_and_buffer_sizes() {
        let (w, h) = (3840u32, 2160u32);
        let src = vec![0u8; (w * h * 3 / 2) as usize];
        let mut out = Vec::new();
        assert!(pack_nv12_rotated(0, 1, (w, h), w, 90, &src, &mut out));
        assert_eq!(rotated_dimensions(w, h, 90), (2160, 3840));
        assert_eq!(out.len(), HEADER_LEN + src.len());
    }

    #[test]
    fn pack_nv12_rotated_180_preserves_uv_pairs() {
        // 4x2 NV12: Y rows [1,2,3,4], [5,6,7,8]; UV row [(10,20), (30,40)].
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40];
        let mut out = Vec::new();
        assert!(pack_nv12_rotated(0, 99, (4, 2), 4, 180, &src, &mut out));
        assert_eq!(out[0], 0);
        assert_eq!(u64::from_le_bytes(out[1..9].try_into().unwrap()), 99);
        // Y reversed: [8,7,6,5], [4,3,2,1]; UV pairs reversed without swapping U/V: [(30,40), (10,20)].
        assert_eq!(&out[9..], &[8, 7, 6, 5, 4, 3, 2, 1, 30, 40, 10, 20]);
    }

    #[test]
    fn pack_nv12_rotated_90_and_270_swap_dims_and_preserve_uv_pairs() {
        // 4x2 NV12 -> rotated 90 or 270 gives 2x4 NV12 (UV is 1 pair x 2 rows = 4 bytes).
        let src = [1u8, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40];
        let mut out90 = Vec::new();
        assert!(pack_nv12_rotated(1, 7, (4, 2), 4, 90, &src, &mut out90));
        // 90 deg CW: dst(dx, dy) = src(dy, 1 - dx)
        // dy=0: [5, 1], dy=1: [6, 2], dy=2: [7, 3], dy=3: [8, 4]
        // UV: dcy=0 -> (10,20), dcy=1 -> (30,40)
        assert_eq!(&out90[9..], &[5, 1, 6, 2, 7, 3, 8, 4, 10, 20, 30, 40]);

        let mut out270 = Vec::new();
        assert!(pack_nv12_rotated(1, 7, (4, 2), 4, 270, &src, &mut out270));
        // 270 deg CW: dst(dx, dy) = src(3 - dy, dx)
        // dy=0: [4, 8], dy=1: [3, 7], dy=2: [2, 6], dy=3: [1, 5]
        // UV: dcy=0 -> (30,40), dcy=1 -> (10,20)
        assert_eq!(&out270[9..], &[4, 8, 3, 7, 2, 6, 1, 5, 30, 40, 10, 20]);
    }

    #[test]
    fn pack_nv12_parallel_strip_path_matches_expected_for_large_frame() {
        // 64x64 exercises the multi-threaded strip path (>= 32 rows) for both Y (64 rows) and UV (32 rows).
        let (w, h) = (64usize, 64usize);
        let mut src = vec![0u8; w * h * 3 / 2];
        for y in 0..h {
            for x in 0..w {
                src[y * w + x] = ((x + y * 3) & 0xff) as u8;
            }
        }
        for r in 0..h / 2 {
            for p in 0..w / 2 {
                let off = w * h + r * w + p * 2;
                src[off] = (r * 2 + p) as u8; // U
                src[off + 1] = (200u8).wrapping_sub((r + p) as u8); // V
            }
        }
        let mut out = Vec::new();
        assert!(pack_nv12_rotated(0, 1234, (w as u32, h as u32), w as u32, 180, &src, &mut out));
        assert_eq!(out.len(), HEADER_LEN + src.len());
        // Check corners of Y and UV after 180 deg rotation.
        assert_eq!(out[HEADER_LEN], src[(h - 1) * w + (w - 1)]);
        assert_eq!(out[HEADER_LEN + w * h - 1], src[0]);
        let uv_dst = &out[HEADER_LEN + w * h..];
        let last_uv = w * h + (h / 2 - 1) * w + (w / 2 - 1) * 2;
        assert_eq!(&uv_dst[0..2], &src[last_uv..last_uv + 2]);
        assert_eq!(&uv_dst[w * (h / 2) - 2..w * (h / 2)], &src[w * h..w * h + 2]);
    }

    #[test]
    fn select_camera_falls_back_by_facing_and_handles_zero_max_size() {
        let uw_only = [OcCamera {
            role: OC_ROLE_ULTRAWIDE,
            facing: OC_FACING_BACK as u32,
            orientation: 90,
            max_width: 1920,
            max_height: 1080,
            ..Default::default()
        }];
        assert_eq!(select_camera(MODE_BACK, &uw_only), Some((OC_ROLE_ULTRAWIDE, 1920, 1080, 90)));

        let front_zero =
            [OcCamera { role: OC_ROLE_FRONT, facing: OC_FACING_FRONT as u32, orientation: 270, ..Default::default() }];
        assert_eq!(select_camera(MODE_FRONT, &front_zero), Some((OC_ROLE_FRONT, 1920, 1080, 270)));

        assert_eq!(select_camera(99, &uw_only), None);
    }

    #[test]
    fn raw_startup_handles_guest_options_and_stop() {
        use std::io::Write;
        let (host, mut guest) = std::os::unix::net::UnixStream::pair().unwrap();
        let stop = new_eventfd().unwrap();
        let mut parser = ControlStreamParser::default();
        let mut commands = Vec::new();
        guest.write_all(&[CMD_RAW_STILL, CMD_FEEDBACK, OP_SELECT_ROLE, 1, 3, CMD_STILL]).unwrap();
        assert!(parser.initial_batch(host.as_raw_fd(), stop.as_raw_fd(), Instant::now(), &mut commands));
        assert_eq!(
            commands,
            [GuestCommand::RawStill, GuestCommand::Feedback, GuestCommand::SelectRole(3), GuestCommand::Still]
        );
        signal_eventfd(stop.as_raw_fd());
        assert!(!parser.initial_batch(host.as_raw_fd(), stop.as_raw_fd(), Instant::now(), &mut commands));
        commands.clear();
        parser.feed(&[OP_RAW_RENDERED, 1], &mut commands).unwrap();
        parser.feed(&[1, OP_RAW_RENDERED, 1, 0, OP_RAW_RENDERED, 1, 2], &mut commands).unwrap();
        assert_eq!(
            commands,
            [GuestCommand::RawRendered(1), GuestCommand::RawRendered(0), GuestCommand::RawRendered(2)]
        );
        parser.feed(&[OP_RAW_RENDERED, 1, 3, OP_RAW_RENDERED, 1, 4], &mut commands).unwrap();
        assert_eq!(&commands[3..], &[GuestCommand::RawRendered(3), GuestCommand::RawRendered(4)]);
        assert!(parser.feed(&[OP_RAW_RENDERED, 1, 5], &mut commands).is_err());
    }

    #[test]
    fn raw_camera_default_is_scoped_and_explicit_setting_wins() {
        use std::ffi::OsStr;
        assert!(!raw_camera_allowed(None, true));
        assert!(raw_camera_allowed(None, false));
        assert!(raw_camera_allowed(Some(OsStr::new("1")), true));
        assert!(!raw_camera_allowed(Some(OsStr::new("0")), false));
        assert!(yuv_still_model("SM-S948B") && yuv_still_model("SM-F946B"));
        assert!(!yuv_still_model("SM-S928B") && !yuv_still_model(""));
        let mut hung = false;
        assert!(!yuv_still_model("SM-S911U1"));
        assert!(!note_raw_hang(true, true, &mut hung), "forced RAW must stay enabled");
        assert!(!note_raw_hang(false, false, &mut hung));
        assert!(!hung, "a hang without RAW says nothing about RAW");
        assert!(note_raw_hang(true, false, &mut hung));
        assert!(!note_raw_hang(true, false, &mut hung));
        assert!(hung);
    }

    #[test]
    fn s26_tele5_keeps_legacy_60_fps_when_no_rate_was_requested() {
        assert_eq!(camera_preview_fps(true, false, OC_ROLE_TELE5), 60);
        assert_eq!(camera_preview_fps(true, false, OC_ROLE_WIDE), DEFAULT_FPS);
        assert_eq!(camera_preview_fps(true, true, OC_ROLE_TELE5), DEFAULT_FPS);
        assert_eq!(camera_preview_fps(false, false, OC_ROLE_TELE5), DEFAULT_FPS);
    }

    #[test]
    fn s26_stills_request_the_largest_advertised_size_for_every_lens() {
        let cam = |role, facing| OcCamera { role, facing: facing as u32, ..Default::default() };
        let cameras = [
            cam(OC_ROLE_WIDE, OC_FACING_BACK),
            cam(OC_ROLE_FRONT, OC_FACING_FRONT),
            cam(OC_ROLE_ULTRAWIDE, OC_FACING_BACK),
            cam(OC_ROLE_TELE3, OC_FACING_BACK),
            cam(OC_ROLE_TELE5, OC_FACING_BACK),
        ];
        for role in [OC_ROLE_WIDE, OC_ROLE_FRONT, OC_ROLE_ULTRAWIDE, OC_ROLE_TELE3, OC_ROLE_TELE5] {
            assert_eq!(camera_still_request(true, role, &cameras), Some((CAM_STILL_MAX_WIDTH, CAM_STILL_MAX_HEIGHT)));
            assert_eq!(select_still_size_for_role(role, &cameras), Some((CAM_STILL_MAX_WIDTH, CAM_STILL_MAX_HEIGHT)));
        }
        assert_eq!(
            camera_still_request(false, OC_ROLE_WIDE, &cameras),
            Some((CAM_STILL_MAX_WIDTH, CAM_STILL_MAX_HEIGHT))
        );
        assert_eq!(camera_still_request(true, OC_ROLE_WIDE, &[]), None);
    }

    #[test]
    fn still_resize_scales_four_by_three_without_cropping() {
        let mut src = vec![0u8; 8 * 6 * 3 / 2];
        for y in 0..6 {
            for x in 0..8 {
                src[y * 8 + x] = (y * 10 + x) as u8;
            }
        }
        src[8 * 6..].fill(128);
        let mut out = Vec::new();
        assert!(pack_nv12_rotated_resized(1, 7, 8, 6, 8, 0, 16, 12, &src, &mut out));
        assert_eq!(out.len(), HEADER_LEN + 16 * 12 * 3 / 2);
        assert_eq!(out[HEADER_LEN], 0);
        assert_eq!(out[HEADER_LEN + 16 * 12 - 1], 57);
    }

    #[test]
    fn s26_preview_uses_a_four_by_three_hal_preview_without_1920x1440() {
        assert_eq!(camera_preview_request(true, false, OC_ROLE_WIDE, true, 1920, 1080), (1920, 1080));
        assert_eq!(camera_preview_request(true, false, OC_ROLE_TELE5, true, 1920, 1080), (1440, 1080));
        assert_eq!(camera_preview_request(true, false, OC_ROLE_TELE5, false, 1920, 1080), (1440, 1080));
        assert_eq!(camera_preview_request(true, false, OC_ROLE_TELE3, false, 1920, 1080), (1440, 1080));
        assert_eq!(camera_preview_request(true, false, OC_ROLE_WIDE, false, 1920, 1080), (1440, 1080));
        assert_eq!(camera_preview_request(true, false, OC_ROLE_TELE5, false, 1440, 1080), (1440, 1080));
        assert_eq!(camera_preview_request(true, true, OC_ROLE_TELE5, false, 1920, 1080), (1920, 1080));
        assert_eq!(camera_preview_request(false, false, OC_ROLE_TELE5, false, 1920, 1080), (1920, 1080));
        assert_eq!(camera_preview_fps(true, false, OC_ROLE_TELE5), 60);
        assert_eq!(camera_preview_fps(true, true, OC_ROLE_TELE5), DEFAULT_FPS);
        assert_eq!(camera_preview_fps(true, false, OC_ROLE_WIDE), DEFAULT_FPS);
        assert_eq!(camera_preview_fps(false, false, OC_ROLE_TELE5), DEFAULT_FPS);
    }

    #[test]
    fn resized_preview_crops_without_stretching_and_keeps_chroma_aligned() {
        let mut src = vec![0u8; 8 * 8 * 3 / 2];
        for y in 0..8 {
            src[y * 8..(y + 1) * 8].fill(y as u8);
        }
        for y in 0..4 {
            src[64 + y * 8..64 + (y + 1) * 8].fill(100 + y as u8);
        }
        let mut out = Vec::new();
        assert!(pack_nv12_rotated_resized(0, 1, 8, 8, 8, 0, 8, 4, &src, &mut out));
        assert!(out[HEADER_LEN..HEADER_LEN + 8].iter().all(|&v| v == 2));
        assert!(out[HEADER_LEN + 24..HEADER_LEN + 32].iter().all(|&v| v == 5));
        assert!(out[HEADER_LEN + 32..HEADER_LEN + 40].iter().all(|&v| v == 101));
        assert!(out[HEADER_LEN + 40..].iter().all(|&v| v == 102));

        for y in 0..8 {
            for x in 0..8 {
                src[y * 8 + x] = (y * 8 + x) as u8;
            }
        }
        for (rotation, first, last) in [(0, 16, 47), (90, 58, 5), (180, 47, 16), (270, 5, 58)] {
            assert!(pack_nv12_rotated_resized(0, 1, 8, 8, 8, rotation, 8, 4, &src, &mut out));
            assert_eq!(out[HEADER_LEN], first, "rotation {rotation}");
            assert_eq!(out[HEADER_LEN + 31], last, "rotation {rotation}");
        }
    }

    #[test]
    fn raw_still_requires_opt_in_and_preserves_sensor_order_and_framing() {
        use std::io::Read;
        let (fd, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut tx = StreamTx::new();
        tx.feedback = true;
        let frame = OcFrame {
            width: 4,
            height: 2,
            stride: 8,
            format: OC_FMT_RAW16,
            orientation: 270,
            bytes: (OC_RAW_HEADER_BYTES + 16) as u32,
            ..Default::default()
        };
        let timestamp = 0x0102_0304_0506_0708u64;
        let send = |tx: &mut StreamTx, frame: &OcFrame, tag| {
            tx.send_frame(fd.as_raw_fd(), frame, tag, timestamp, (4000, 3000))
        };
        assert!(send(&mut tx, &frame, 1).is_err());
        tx.raw_still = true;
        assert!(send(&mut tx, &frame, 0).is_err());
        assert!(send(&mut tx, &OcFrame { stride: 10, ..frame }, 1).is_err());
        assert!(send(&mut tx, &OcFrame { bytes: frame.bytes - 1, ..frame }, 1).is_err());
        assert!(send(&mut tx, &OcFrame { width: u32::MAX, ..frame }, 1).is_err());
        assert!(!tx.is_busy());
        tx.raw[..124].fill(0x64);
        let samples = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        tx.raw[OC_RAW_HEADER_BYTES..frame.bytes as usize].copy_from_slice(&samples);
        send(&mut tx, &frame, 1).unwrap();
        assert_eq!(tx.pending_renders, 1);
        tx.raw_rendered(1);
        tx.raw_rendered(0);
        assert_eq!(tx.pending_renders, 0);
        assert!(tx.packet.is_empty());
        let mut bytes = [0; 17 + OC_RAW_HEADER_BYTES + 16];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes[0], 3);
        assert_eq!(bytes[1..9], timestamp.to_le_bytes());
        assert_eq!(bytes[9..13], 4u32.to_le_bytes());
        assert_eq!(bytes[13..17], 2u32.to_le_bytes());
        assert_eq!(bytes[17..17 + 124], [0x64; 124]);
        assert_eq!(bytes[17 + 124..17 + 128], 180u32.to_le_bytes());
        assert_eq!(bytes[17 + 128..], samples);
        // A later lens can fall back to ordinary NV12 on this same socket.
        let yuv = OcFrame { format: onecamera::proto::OC_FMT_NV12, stride: 4, bytes: 12, orientation: 90, ..frame };
        tx.send_frame(fd.as_raw_fd(), &yuv, 1, 9, (4, 2)).unwrap();
        peer.read_exact(&mut bytes[..HEADER_LEN + 12]).unwrap();
        assert_eq!(bytes[0], 1);
        assert_eq!(bytes[1..9], 9u64.to_le_bytes());
    }

    #[test]
    fn preview_feedback_requires_opt_in_and_tracks_lens_changes() {
        use std::io::Read;
        let (fd, mut peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let mut tx = StreamTx::new();
        let mut frame = OcFrame {
            width: 2,
            height: 2,
            stride: 2,
            bytes: 6,
            orientation: 90,
            role: 1,
            reserved: [0, 0xfe70_0f80],
            ..Default::default()
        };
        let mut commands = vec![];
        ControlStreamParser::default().feed(&[CMD_FEEDBACK, CMD_STILL], &mut commands).unwrap();
        assert_eq!(commands, [GuestCommand::Feedback, GuestCommand::Still]);
        for (enabled, role, tag, record) in
            [(false, 1, 0, false), (true, 1, 0, true), (true, 1, 0, false), (true, 2, 1, false), (true, 2, 0, true)]
        {
            tx.feedback = enabled;
            frame.role = role;
            tx.send_frame(fd.as_raw_fd(), &frame, tag, 3, (2, 2)).unwrap();
            let mut bytes = [0; HEADER_LEN + 6];
            peer.read_exact(&mut bytes).unwrap();
            if record {
                assert_eq!(&bytes[..6], &[2, role as u8, 128, 15, 112, 254]);
                assert_eq!(bytes[6], tag);
                peer.read_exact(&mut bytes[..6]).unwrap();
            } else {
                assert_eq!(bytes[0], tag);
            }
        }
    }

    #[test]
    fn stream_tx_streams_zero_copy_and_drains_partial_writes() {
        use std::io::Read;
        let (tx_fd, mut rx_fd) = std::os::unix::net::UnixStream::pair().unwrap();
        set_send_buffer_size(tx_fd.as_raw_fd(), 64 * 1024);

        let mut tx = StreamTx::new();
        let mut hdr = [0u8; HEADER_LEN];
        hdr[0] = 1;
        hdr[1..HEADER_LEN].copy_from_slice(&0x0102_0304_0506_0708u64.to_le_bytes());
        let payload = [10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let mut frame = OcFrame { width: 4, height: 2, stride: 4, bytes: 12, orientation: 90, ..Default::default() };
        tx.raw[..payload.len()].copy_from_slice(&payload);
        let timestamp = 0x0102_0304_0506_0708;
        tx.send_frame(tx_fd.as_raw_fd(), &frame, 1, timestamp, (4, 2)).unwrap();
        assert!(!tx.is_busy(), "small frame must finish without buffering");

        // A full preview is bigger than the default socket buffer. Only the
        // header and cursor are needed to continue from the original storage.
        let big_len = tx.raw.len();
        tx.raw.fill(0x5a);
        frame.width = OC_MAX_WIDTH;
        frame.stride = OC_MAX_WIDTH;
        frame.height = OC_MAX_HEIGHT;
        frame.bytes = big_len as u32;
        tx.send_frame(tx_fd.as_raw_fd(), &frame, 1, timestamp, (OC_MAX_WIDTH, OC_MAX_HEIGHT)).unwrap();
        assert!(tx.is_busy());
        assert!(tx.packet.is_empty());
        assert_eq!(tx.prefix.len(), HEADER_LEN);

        let reader = std::thread::spawn(move || {
            let mut first = vec![0u8; HEADER_LEN + payload.len()];
            rx_fd.read_exact(&mut first).unwrap();
            let mut second = vec![0u8; HEADER_LEN + big_len];
            rx_fd.read_exact(&mut second).unwrap();
            (first, second)
        });

        while tx.is_busy() {
            let mut pfd = libc::pollfd { fd: tx_fd.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
            // SAFETY: one writable pollfd referring to the live sender.
            assert!(unsafe { libc::poll(&mut pfd, 1, 2_000) } > 0);
            tx.flush(tx_fd.as_raw_fd()).unwrap();
        }
        drop(tx_fd);
        let (first, second) = reader.join().unwrap();
        assert_eq!(first[0], 1);
        assert_eq!(u64::from_le_bytes(first[1..9].try_into().unwrap()), 0x0102_0304_0506_0708);
        assert_eq!(&first[9..], &payload);
        assert_eq!(&second[..9], &hdr);
        assert!(second[9..].iter().all(|&b| b == 0x5a));
    }

    #[test]
    fn monotonic_frame_ts_never_regresses_or_returns_zero() {
        let mut last = 0u64;
        let t0 = monotonic_frame_ts(0, &mut last);
        assert!(t0 > 0);
        let t1 = monotonic_frame_ts(100, &mut last);
        assert!(t1 > t0, "regression below last timestamp must clamp forward");
        let t2 = monotonic_frame_ts(t1, &mut last);
        assert_eq!(t2, t1 + 1, "duplicate timestamp must increment by 1 ns");
        let t3 = monotonic_frame_ts(t2 + 33_333_333, &mut last);
        assert_eq!(t3, t2 + 33_333_333);
    }

    fn spawn_inproc_helper(
        hang_on_start: bool,
        spawns: Arc<AtomicU64>,
        live: Arc<AtomicU64>,
        joins: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
    ) -> Option<Camera> {
        spawn_inproc_helper_opts(hang_on_start, |_| true, spawns, live, joins, None, None, None)
    }

    type ControlLog = Arc<Mutex<Vec<(u32, CameraControl)>>>;
    type TorchLog = Arc<Mutex<Vec<(u32, u32)>>>;

    fn spawn_inproc_helper_with_log(
        hang_on_start: bool,
        spawns: Arc<AtomicU64>,
        live: Arc<AtomicU64>,
        joins: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
        controls_log: Option<ControlLog>,
        torch_log: Option<TorchLog>,
    ) -> Option<Camera> {
        spawn_inproc_helper_opts(hang_on_start, |_| true, spawns, live, joins, controls_log, torch_log, None)
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inproc_helper_opts(
        hang_on_start: bool,
        allow_still: fn(u32) -> bool,
        spawns: Arc<AtomicU64>,
        live: Arc<AtomicU64>,
        joins: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
        controls_log: Option<ControlLog>,
        torch_log: Option<TorchLog>,
        frame_gate: Option<Arc<AtomicBool>>,
    ) -> Option<Camera> {
        spawn_inproc_helper_full(
            hang_on_start,
            allow_still,
            spawns,
            live,
            joins,
            controls_log,
            torch_log,
            frame_gate,
            None,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_inproc_helper_full(
        hang_on_start: bool,
        allow_still: fn(u32) -> bool,
        spawns: Arc<AtomicU64>,
        live: Arc<AtomicU64>,
        joins: Arc<std::sync::Mutex<Vec<JoinHandle<()>>>>,
        controls_log: Option<ControlLog>,
        torch_log: Option<TorchLog>,
        frame_gate: Option<Arc<AtomicBool>>,
        state_override: Option<(u32, u32, u32)>,
        raw_starts: Option<Arc<Mutex<Vec<bool>>>>,
    ) -> Option<Camera> {
        use onecamera::core::Core;
        use onecamera::msg::{self, Kind, Msg};
        use onecamera::pod::Pod;
        use onecamera::proto::{Role, OC_MAX_CAMERAS};
        use onecamera::ring::CAM_RING_VERSION;

        let (ours, theirs) = xh_core::fd::socket_pair(libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC).ok()?;
        let camera = Camera::from_socket(ours, 0)?;
        spawns.fetch_add(1, Ordering::AcqRel);
        live.fetch_add(1, Ordering::AcqRel);
        let live_t = live.clone();
        let handle = std::thread::spawn(move || {
            let fd = theirs.as_raw_fd();
            let on_frame = Box::new(move |seq: u64| {
                if frame_gate.as_ref().is_some_and(|gate| !gate.load(Ordering::Acquire)) {
                    return;
                }
                // SAFETY: `theirs` stays alive until this helper thread returns after Core::stop().
                let ch = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
                let _ = msg::send(ch, &Msg { seq, ..Msg::new(Kind::Frame) }, &[], None);
            });
            let mut core = Core::new(Some("test"), Some(on_frame), None).expect("test core");
            core.set_on_still(Some(Box::new(move |seq: u64, tag: u32| {
                // SAFETY: `theirs` stays alive until this helper thread returns after Core::stop().
                let ch = unsafe { std::os::fd::BorrowedFd::borrow_raw(fd) };
                let _ = msg::send(ch, &Msg { a: tag, seq, ..Msg::new(Kind::StillFrame) }, &[], None);
            })));
            core.list().expect("test list");
            let ring = core.ring_fd().expect("ring fd");
            msg::send(theirs.as_fd(), &Msg { a: CAM_RING_VERSION, ..Msg::new(Kind::Hello) }, &[], Some(ring.as_fd()))
                .expect("hello");
            drop(ring);
            let list: Vec<OcCamera> = core
                .cameras()
                .iter()
                .filter(|c| c.role != Role::Other && c.role != Role::None)
                .take(OC_MAX_CAMERAS as usize)
                .map(|c| c.to_wire())
                .collect();
            let payload: Vec<u8> = list.iter().flat_map(|c| c.as_bytes().to_vec()).collect();
            msg::send(theirs.as_fd(), &Msg { a: list.len() as u32, ..Msg::new(Kind::Cameras) }, &payload, None)
                .expect("cameras");

            while poll_one(theirs.as_fd(), libc::POLLIN, -1, false).is_ok() {
                let mut m = Msg::default();
                let Ok(packet) = recv_with_fds(theirs.as_fd(), m.as_bytes_mut(), 0, libc::MSG_DONTWAIT) else {
                    break;
                };
                if packet.length == 0 {
                    break;
                }
                match Kind::from_wire(m.kind) {
                    Some(Kind::Start) => {
                        if let Some(log) = &raw_starts {
                            log.lock().unwrap().push(m.seq & msg::START_FLAG_RAW_STILL != 0);
                        }
                        if hang_on_start {
                            // Simulate a helper wedged inside HalBackend::open until its socket closes.
                            while let Ok(events) = poll_one(theirs.as_fd(), libc::POLLIN, -1, false) {
                                if (events & (libc::POLLHUP | libc::POLLERR)) != 0 {
                                    break;
                                }
                                let mut drain = [0u8; 64];
                                let Ok(packet) = recv_with_fds(theirs.as_fd(), &mut drain, 0, libc::MSG_DONTWAIT)
                                else {
                                    break;
                                };
                                if packet.length == 0 {
                                    break;
                                }
                            }
                            break;
                        }
                        let still = if allow_still(m.a) {
                            // Each physical lens negotiates against the full still lane.
                            // A 4000x3000 header from the previous lens must not constrain it.
                            assert_eq!(msg::unpack_dims(m.status), Some((CAM_STILL_MAX_WIDTH, CAM_STILL_MAX_HEIGHT)));
                            msg::unpack_dims(m.status).map(|(w, h)| (w as i32, h as i32))
                        } else {
                            None
                        };
                        let rc = match core.by_role(m.a) {
                            Some(i) => core.start_with_still(i, m.b as i32, m.c as i32, m.d as i32, still),
                            None => Err(libc::ENODEV),
                        };
                        let still_packed = core.still_size().map_or(0, |(w, h)| msg::pack_dims(w as u32, h as u32));
                        let (b, c, d) =
                            state_override.unwrap_or((core.width() as u32, core.height() as u32, core.fps() as u32));
                        let st = Msg {
                            status: rc.err().unwrap_or(0) as u32,
                            a: u32::from(core.running()),
                            b,
                            c,
                            d,
                            seq: u64::from(still_packed),
                            ..Msg::new(Kind::State)
                        };
                        let _ = msg::send(theirs.as_fd(), &st, &[], None);
                    }
                    Some(Kind::Stop) => {
                        core.stop();
                        let st = Msg { status: 0, a: 0, ..Msg::new(Kind::State) };
                        let _ = msg::send(theirs.as_fd(), &st, &[], None);
                    }
                    Some(Kind::Control) => {
                        if let Some(ctrl) = onecamera::msg::CameraControl::from_msg(&m) {
                            let _ = core.set_control(ctrl);
                            if let Some(ref log) = controls_log {
                                log.lock().unwrap().push((core.camera().map_or(0, |c| c.role as u32), ctrl));
                            }
                        }
                    }
                    Some(Kind::Torch) => {
                        if let Some(ref log) = torch_log {
                            log.lock().unwrap().push((m.a, m.b));
                        }
                    }
                    Some(Kind::Still) => {
                        let _ = core.request_still(m.b as i32, m.c);
                    }
                    _ => {}
                }
            }
            core.stop();
            drop(theirs);
            live_t.fetch_sub(1, Ordering::AcqRel);
        });
        joins.lock().unwrap().push(handle);
        Some(camera)
    }

    #[test]
    fn header_mode_accepts_the_first_frame_after_the_wait() {
        let acked = Some((1920, 1440, 30));
        assert!(header_mode_ready(None, (640, 480, 24), Duration::ZERO));
        assert!(header_mode_ready(acked, (1920, 1440, 30), Duration::ZERO));
        assert!(!header_mode_ready(acked, (1440, 1080, 30), Duration::ZERO));
        assert!(header_mode_ready(acked, (1440, 1080, 30), FIRST_FRAME_WAIT));
    }

    #[test]
    fn first_frame_choice_prefers_fresh_frames_and_keeps_the_deadline() {
        assert_eq!(first_frame_choice(true, true, false), FirstFrameChoice::Fresh);
        assert_eq!(first_frame_choice(true, false, true), FirstFrameChoice::Fresh);
        assert_eq!(first_frame_choice(false, true, false), FirstFrameChoice::Wait);
        assert_eq!(first_frame_choice(false, true, true), FirstFrameChoice::Candidate);
        assert_eq!(first_frame_choice(false, false, true), FirstFrameChoice::Recycle);
    }

    #[test]
    fn header_candidate_keeps_its_pixels_across_a_later_read() {
        let frame = OcFrame { bytes: 4, ..OcFrame::default() };
        let mut raw = [1u8, 2, 3, 4, 5, 6];
        let candidate = HeaderCandidate::save(&raw, frame);
        // A later read can fill the scratch buffer and still be rejected.
        raw.copy_from_slice(&[9; 6]);
        let restored = candidate.restore(&mut raw);
        assert_eq!(restored.bytes, 4);
        assert_eq!(raw[..4], [1, 2, 3, 4]);
    }

    #[test]
    fn first_frame_deadline_counts_down_from_the_ack() {
        let now = Instant::now();
        assert_eq!(first_frame_remaining(None, now), None);
        assert_eq!(first_frame_remaining(Some(now + FIRST_FRAME_WAIT), now), Some(FIRST_FRAME_WAIT));
        assert_eq!(first_frame_remaining(Some(now - FIRST_FRAME_WAIT), now), Some(Duration::ZERO));
    }

    #[test]
    fn preview_reader_reads_helper_only_1440p_frames() {
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let camera = spawn_inproc_helper_opts(false, |_| false, spawns, live, joins.clone(), None, None, None).unwrap();
        assert!(!camera.list(8, Duration::from_secs(2)).is_empty());
        let (send, recv) = std::sync::mpsc::channel();
        camera.listen(Some(Arc::new(move |event| {
            if matches!(event, Event::Frame) {
                let _ = send.send(());
            }
        })));
        camera.start(OC_ROLE_TELE5, 1920, 1440, 30).unwrap();
        let mut tx = StreamTx::new();
        let mut frame = OcFrame::default();
        let mut received = false;
        for _ in 0..30 {
            recv.recv_timeout(Duration::from_secs(5)).unwrap();
            if tx.read_preview(&camera, OC_ROLE_TELE5, &mut frame).is_ok() {
                received = true;
                break;
            }
        }
        assert!(received);
        assert_eq!((frame.width, frame.height), (1920, 1440));
        let expected_bytes = 1920 * 1440 * 3 / 2;
        assert_eq!(frame.bytes, expected_bytes);
        // The reader is preallocated for the largest frame the transport carries (4K NV12).
        assert_eq!(tx.raw.len(), OC_FRAME_BYTES_MAX as usize);
        camera.close();
        for thread in joins.lock().unwrap().drain(..) {
            thread.join().unwrap();
        }
    }

    fn connect_unix_client(path: &str) -> std::os::unix::net::UnixStream {
        let s = std::os::unix::net::UnixStream::connect(path).expect("connect camera.sock");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
        s
    }

    #[test]
    fn camera_server_handshake_streams_and_reuses_single_helper_across_back_and_front_switch() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-reuse.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || spawn_inproc_helper(false, spawns_f.clone(), live_f.clone(), joins_f.clone())),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");

        // 1. Back camera (mode 5): 16-byte header advertises 1920x1080 preview AND full 4000x3000 still dimensions.
        let mut back = connect_unix_client(&sock_path);
        back.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        back.read_exact(&mut hdr).unwrap();
        let pw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let ph = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let sw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let sh = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        assert_eq!((pw, ph, sw, sh), (1920, 1080, 4000, 3000));

        let read_tagged_frame =
            |stream: &mut std::os::unix::net::UnixStream, pw: u32, ph: u32, sw: u32, sh: u32| -> (u8, u64, Vec<u8>) {
                let mut frame_hdr = [0u8; HEADER_LEN];
                stream.read_exact(&mut frame_hdr).unwrap();
                let tag = frame_hdr[0];
                let ts = u64::from_le_bytes(frame_hdr[1..HEADER_LEN].try_into().unwrap());
                let (fw, fh) = if tag == 1 { (sw, sh) } else { (pw, ph) };
                let mut payload = vec![0u8; (fw as usize) * (fh as usize) * 3 / 2];
                stream.read_exact(&mut payload).unwrap();
                (tag, ts, payload)
            };

        let (tag, ts, preview_payload) = read_tagged_frame(&mut back, pw, ph, sw, sh);
        assert_eq!(tag, 0); // preview tag
        assert_ne!(ts, 0);
        assert_eq!(preview_payload.len(), 1920 * 1080 * 3 / 2);

        back.write_all(&[1u8]).unwrap();
        let mut saw_still = false;
        for _ in 0..12 {
            let (tag, ts, payload) = read_tagged_frame(&mut back, pw, ph, sw, sh);
            if tag == 1 {
                assert_ne!(ts, 0);
                assert_eq!(payload.len(), 4000 * 3000 * 3 / 2, "still must carry negotiated 4000x3000 payload");
                let marker = payload[..4000].iter().position(|&v| v == 255);
                assert!(marker.is_some(), "still payload must be valid 4000x3000 NV12 test picture");
                saw_still = true;
                break;
            }
        }
        assert!(saw_still, "expected still frame with tag 1 and 4000x3000 payload after shutter byte");
        assert_eq!(spawns.load(Ordering::Acquire), 1);

        // An abandoned or invalid open must not interrupt an active rear preview.
        let mut invalid = connect_unix_client(&sock_path);
        invalid.write_all(&[0xff]).unwrap();
        match invalid.read(&mut [0]) {
            Ok(n) => assert_eq!(n, 0),
            Err(e) => assert_eq!(e.kind(), io::ErrorKind::ConnectionReset),
        }
        assert_eq!(read_tagged_frame(&mut back, pw, ph, sw, sh).0, 0);

        // 2. Front camera (mode 7) connects while back is still open: preempts back and REUSES the same helper.
        let mut front = connect_unix_client(&sock_path);
        front.write_all(&[MODE_FRONT]).unwrap();
        front.read_exact(&mut hdr).unwrap();
        let fw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let fh = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let fsw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let fsh = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        assert_eq!((fw, fh, fsw, fsh), (1920, 1080, 4000, 3000));
        let (ftag, _, _) = read_tagged_frame(&mut front, fw, fh, fsw, fsh);
        assert_eq!(ftag, 0);
        assert_eq!(spawns.load(Ordering::Acquire), 1, "Back <-> Front switch must reuse single persistent helper");

        // 3. Switch from the 180-degree front preview back to the rear on the same helper.
        let mut rear = connect_unix_client(&sock_path);
        rear.write_all(&[MODE_BACK]).unwrap();
        rear.read_exact(&mut hdr).unwrap();
        assert_eq!(read_tagged_frame(&mut rear, pw, ph, sw, sh).0, 0);
        assert_eq!(spawns.load(Ordering::Acquire), 1);
        drop(rear);
        drop(back);
        drop(front);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0, "zero leaked helpers after CameraServer::stop()");
    }

    #[test]
    fn raw_start_timeout_retries_once_on_the_same_socket_and_reaps_helpers() {
        use std::io::{Read, Write};
        for retry_hangs in [false, true] {
            let path = format!("/tmp/oneios-cam-{}-raw-{retry_hangs}.sock", std::process::id());
            let spawns = Arc::new(AtomicU64::new(0));
            let live = Arc::new(AtomicU64::new(0));
            let joins = Arc::new(Mutex::new(Vec::new()));
            let starts = Arc::new(Mutex::new(Vec::new()));
            let (count, active, threads, log) = (spawns.clone(), live.clone(), joins.clone(), starts.clone());
            let mut server = CameraServer::start_with_factory(
                path.clone(),
                Box::new(move || {
                    let first = count.load(Ordering::Acquire) == 0;
                    spawn_inproc_helper_full(
                        first || retry_hangs,
                        |_| true,
                        count.clone(),
                        active.clone(),
                        threads.clone(),
                        None,
                        None,
                        None,
                        None,
                        Some(log.clone()),
                    )
                }),
                ServerTimeouts { start_ack_ms: 250, ..ServerTimeouts::default() },
            )
            .unwrap();
            let mut client = connect_unix_client(&path);
            let mut options = vec![MODE_BACK, CMD_RAW_STILL];
            push_ext(&mut options, OP_SET_SIZE, &[1280u32.to_le_bytes(), 720u32.to_le_bytes()].concat());
            client.write_all(&options).unwrap();
            let mut header = [0u8; 16];
            if retry_hangs {
                assert_eq!(client.read(&mut header).unwrap(), 0);
            } else {
                client.read_exact(&mut header).unwrap();
                assert_eq!(&header[..8], &[1280u32.to_le_bytes(), 720u32.to_le_bytes()].concat());
                let mut frame = vec![0u8; HEADER_LEN + 1280 * 720 * 3 / 2];
                client.read_exact(&mut frame).unwrap();
                assert_eq!(frame[0], 0);
            }
            drop(client);
            server.stop();
            for thread in joins.lock().unwrap().drain(..) {
                thread.join().unwrap();
            }
            assert_eq!(*starts.lock().unwrap(), [true, false]);
            assert_eq!(spawns.load(Ordering::Acquire), 2);
            assert_eq!(live.load(Ordering::Acquire), 0);
        }
    }

    #[test]
    fn camera_server_kills_wedged_helper_on_start_timeout_and_recovers_on_next_open() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-wedge.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // First helper wedges on Kind::Start (reproducing Boot #15 pid 929); second helper works normally.
                let is_first = spawns_f.load(Ordering::Acquire) == 0;
                spawn_inproc_helper(is_first, spawns_f.clone(), live_f.clone(), joins_f.clone())
            }),
            ServerTimeouts { start_ack_ms: 150, stop_ack_ms: 150, write_stall_ms: WRITE_STALL_TIMEOUT_MS },
        )
        .expect("start CameraServer");

        // First client hits wedged helper -> server times out start, closes/kills wedged helper, closes peer.
        let mut first = connect_unix_client(&sock_path);
        first.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        assert!(first.read_exact(&mut hdr).is_err(), "wedged helper must fail cleanly after start timeout");
        drop(first);

        // Second client immediately spawns a fresh helper and streams frames cleanly.
        let mut second = connect_unix_client(&sock_path);
        second.write_all(&[MODE_BACK]).unwrap();
        second.read_exact(&mut hdr).unwrap();
        let pw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let ph = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        assert_eq!((pw, ph), (1920, 1080));
        let mut pkt = vec![0u8; HEADER_LEN + (pw as usize) * (ph as usize) * 3 / 2];
        second.read_exact(&mut pkt).unwrap();
        assert_eq!(pkt[0], 0);
        assert_eq!(spawns.load(Ordering::Acquire), 2, "wedged helper must be replaced by a fresh one");

        drop(second);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0, "zero leaked helpers after wedged recovery + stop");
    }

    #[test]
    fn camera_server_recycles_helper_that_acks_but_sends_no_frames() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-noframe.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());
        let gate = Arc::new(AtomicBool::new(false));

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // The helper answers Start (Kind::State) but never publishes a frame.
                spawn_inproc_helper_opts(
                    false,
                    |_| false,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    None,
                    None,
                    Some(gate.clone()),
                )
            }),
            ServerTimeouts { start_ack_ms: 150, stop_ack_ms: 150, write_stall_ms: WRITE_STALL_TIMEOUT_MS },
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        client.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        let err = client.read_exact(&mut hdr).unwrap_err();
        assert!(
            !matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
            "an acknowledged start without frames must recycle the helper instead of waiting: {err}"
        );
        assert_eq!(spawns.load(Ordering::Acquire), 1);
        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0, "no leaked helper");
    }

    #[test]
    fn camera_server_starts_preview_with_restart_frames_that_miss_the_acked_mode() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-restart-mode.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());
        let gate = Arc::new(AtomicBool::new(false));
        let gate_f = gate.clone();

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // The acknowledgement reports a mode the ring never carries, like a HAL fallback.
                spawn_inproc_helper_full(
                    false,
                    |_| false,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    None,
                    None,
                    Some(gate_f.clone()),
                    Some((1280, 720, 30)),
                    None,
                )
            }),
            ServerTimeouts { start_ack_ms: 150, stop_ack_ms: 150, write_stall_ms: WRITE_STALL_TIMEOUT_MS },
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        client.write_all(&[MODE_BACK]).unwrap();
        // The size option arrives after the first Start: the stream restarts before the header.
        std::thread::sleep(Duration::from_millis(200));
        let mut opt = vec![OP_SET_SIZE, 8];
        opt.extend_from_slice(&1440u32.to_le_bytes());
        opt.extend_from_slice(&1080u32.to_le_bytes());
        client.write_all(&opt).unwrap();
        gate.store(true, Ordering::Release);

        let mut hdr = [0u8; 16];
        client.read_exact(&mut hdr).unwrap();
        let (pw, ph) =
            (u32::from_le_bytes(hdr[0..4].try_into().unwrap()), u32::from_le_bytes(hdr[4..8].try_into().unwrap()));
        // The frame's own dimensions, not the acknowledged 1280x720.
        assert_eq!((pw, ph), (1440, 1080));
        assert_eq!(spawns.load(Ordering::Acquire), 1, "the same helper keeps streaming");

        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0, "no leaked helper");
    }

    #[test]
    fn camera_server_reopens_cleanly_after_stop_and_recycles_empty_list_helper() {
        use onecamera::msg::{self, Kind, Msg};
        use onecamera::ring::CAM_RING_VERSION;
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-reopen.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // First helper lists 0 cameras (must be recycled); second helper serves Back -> Stop -> Front -> Back.
                if spawns_f.load(Ordering::Acquire) == 0 {
                    let (ours, theirs) = xh_core::fd::socket_pair(libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC).ok()?;
                    let camera = Camera::from_socket(ours, 0)?;
                    spawns_f.fetch_add(1, Ordering::AcqRel);
                    live_f.fetch_add(1, Ordering::AcqRel);
                    let live_t = live_f.clone();
                    let handle = std::thread::spawn(move || {
                        let ring = onecamera::ring::RingWriter::create(4, OC_FRAME_BYTES_MAX).unwrap();
                        let rfd = ring.fd().try_clone_to_owned().unwrap();
                        let _ = msg::send(
                            theirs.as_fd(),
                            &Msg { a: CAM_RING_VERSION, ..Msg::new(Kind::Hello) },
                            &[],
                            Some(rfd.as_fd()),
                        );
                        let _ = msg::send(theirs.as_fd(), &Msg { a: 0, ..Msg::new(Kind::Cameras) }, &[], None);
                        let mut buf = [0u8; 32];
                        let _ = msg::recv(theirs.as_fd(), &mut buf);
                        drop(theirs);
                        live_t.fetch_sub(1, Ordering::AcqRel);
                    });
                    joins_f.lock().unwrap().push(handle);
                    return Some(camera);
                }
                spawn_inproc_helper(false, spawns_f.clone(), live_f.clone(), joins_f.clone())
            }),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");

        // Attempt 1 hits 0-camera helper -> closed cleanly and helper recycled.
        let mut empty_client = connect_unix_client(&sock_path);
        empty_client.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        assert!(empty_client.read_exact(&mut hdr).is_err());
        drop(empty_client);

        // Attempt 2..4: Back -> clean Stop -> Front -> clean Stop -> Back, all reusing the second helper.
        for mode in [MODE_BACK, MODE_FRONT, MODE_BACK] {
            let mut client = connect_unix_client(&sock_path);
            client.write_all(&[mode]).unwrap();
            client.read_exact(&mut hdr).unwrap();
            let w = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
            let h = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
            assert_eq!((w, h), (1920, 1080));
            let mut pkt = vec![0u8; HEADER_LEN + (w as usize) * (h as usize) * 3 / 2];
            client.read_exact(&mut pkt).unwrap();
            assert_eq!(pkt[0], 0);
            drop(client);
        }
        assert_eq!(
            spawns.load(Ordering::Acquire),
            2,
            "empty helper recycled once; persistent helper reused across reopen"
        );

        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    fn push_ext(buf: &mut Vec<u8>, op: u8, payload: &[u8]) {
        buf.push(op);
        buf.push(payload.len() as u8);
        buf.extend_from_slice(payload);
    }

    #[test]
    fn set_size_and_fps_commands_preserve_requested_modes_without_truncation() {
        let high_frame_bytes = 3840u32 * 2160 * 3 / 2;
        assert!(high_frame_bytes <= CAM_HELPER_PREVIEW_BYTES_MAX);
        for (width, height) in [(1280u32, 720u32), (1920, 1080), (3840, 2160)] {
            for fps in [24u32, 30, 60] {
                let mut commands = Vec::new();
                push_ext(&mut commands, OP_SET_SIZE, &[width.to_le_bytes(), height.to_le_bytes()].concat());
                push_ext(&mut commands, OP_SET_FPS, &fps.to_le_bytes());
                let mut parser = ControlStreamParser::default();
                let mut parsed = Vec::new();
                for byte in commands {
                    parser.feed(&[byte], &mut parsed).unwrap();
                }
                assert_eq!(parsed, [GuestCommand::SetSize(width, height), GuestCommand::SetFps(fps)]);
            }
        }
        let odd_size = [3841u32.to_le_bytes(), 2160u32.to_le_bytes()].concat();
        assert!(decode_extended_command(OP_SET_SIZE, &odd_size).is_none());
        let too_tall = [3840u32.to_le_bytes(), 2162u32.to_le_bytes()].concat();
        assert!(decode_extended_command(OP_SET_SIZE, &too_tall).is_none());

        for fps in [24_u32, 30, 60] {
            assert_eq!(decode_extended_command(OP_SET_FPS, &fps.to_le_bytes()), Some(GuestCommand::SetFps(fps)));
        }
        assert!(decode_extended_command(OP_SET_FPS, &25u32.to_le_bytes()).is_none());
    }

    #[test]
    fn control_stream_parser_handles_legacy_extended_fragmented() {
        let mut stream = Vec::new();
        stream.push(1u8); // legacy still
        push_ext(&mut stream, OP_SELECT_ROLE, &[OC_ROLE_ULTRAWIDE as u8]);
        push_ext(&mut stream, OP_SET_SIZE, &[3840u32.to_le_bytes(), 2160u32.to_le_bytes()].concat());
        push_ext(&mut stream, OP_SET_FPS, &60u32.to_le_bytes());
        push_ext(&mut stream, OP_AF_MODE, &[1]);
        push_ext(&mut stream, OP_AF_TRIGGER, &[1]);
        let mut reg = Vec::new();
        for v in [4000i32, 2000, 6000, 4000, 1000] {
            reg.extend_from_slice(&v.to_le_bytes());
        }
        push_ext(&mut stream, OP_AF_REGION, &reg);
        push_ext(&mut stream, OP_FOCUS_DISTANCE, &2.5f32.to_le_bytes());
        push_ext(&mut stream, OP_FOCUS_POSITION, &0.6f32.to_le_bytes());
        assert!(decode_extended_command(OP_FOCUS_POSITION, &f32::NAN.to_le_bytes()).is_none());
        assert!(decode_extended_command(OP_FOCUS_POSITION, &1.25f32.to_le_bytes()).is_none());
        push_ext(&mut stream, OP_AE_MODE, &[1]);
        push_ext(&mut stream, OP_AE_LOCK, &[1]);
        push_ext(&mut stream, OP_AE_BIAS, &(-1250i32).to_le_bytes());
        push_ext(&mut stream, OP_AE_REGION, &reg);
        push_ext(&mut stream, OP_ISO, &800i32.to_le_bytes());
        push_ext(&mut stream, OP_EXPOSURE_DURATION, &16_666_666i64.to_le_bytes());
        push_ext(&mut stream, OP_ZOOM, &3250u32.to_le_bytes());
        push_ext(&mut stream, OP_FLASH_MODE, &[2]);
        push_ext(&mut stream, OP_TORCH_LEVEL, &750u32.to_le_bytes());
        push_ext(&mut stream, OP_RESET_CONTROLS, &[]);
        stream.push(1u8); // trailing legacy still

        let region = MeteringRegion { x0: 4000, y0: 2000, x1: 6000, y1: 4000, weight: 1000 };
        let expected = vec![
            GuestCommand::Still,
            GuestCommand::SelectRole(OC_ROLE_ULTRAWIDE),
            GuestCommand::SetSize(3840, 2160),
            GuestCommand::SetFps(60),
            GuestCommand::Control(CameraControl::AfMode(1)),
            GuestCommand::Control(CameraControl::AfTrigger(1)),
            GuestCommand::Control(CameraControl::AfRegion(region)),
            GuestCommand::Control(CameraControl::FocusDistance(2.5)),
            GuestCommand::Control(CameraControl::FocusPosition(0.6)),
            GuestCommand::Control(CameraControl::AeMode(1)),
            GuestCommand::Control(CameraControl::AeLock(true)),
            GuestCommand::Control(CameraControl::AeBiasMilliEv(-1250)),
            GuestCommand::Control(CameraControl::AeRegion(region)),
            GuestCommand::Control(CameraControl::Iso(800)),
            GuestCommand::Control(CameraControl::ExposureDurationNs(16_666_666)),
            GuestCommand::Control(CameraControl::ZoomRatio(3.25)),
            GuestCommand::Control(CameraControl::FlashMode(2)),
            GuestCommand::Torch(750),
            GuestCommand::Control(CameraControl::Reset),
            GuestCommand::Still,
        ];

        // Coalesced delivery.
        let mut p1 = ControlStreamParser::default();
        let mut out1 = Vec::new();
        p1.feed(&stream, &mut out1).unwrap();
        assert_eq!(out1, expected);

        // Byte-by-byte fragmented delivery.
        let mut p2 = ControlStreamParser::default();
        let mut out2 = Vec::new();
        for &b in &stream {
            p2.feed(&[b], &mut out2).unwrap();
        }
        assert_eq!(out2, expected);
    }

    #[test]
    fn rapid_lens_bursts_keep_shutter_and_other_control_boundaries() {
        use CameraControl::ZoomRatio;
        let cam = |role| OcCamera { role, facing: OC_FACING_BACK as u32, ..Default::default() };
        let cameras = [cam(OC_ROLE_WIDE), cam(OC_ROLE_TELE3), cam(OC_ROLE_TELE5)];
        let mut commands = vec![
            GuestCommand::SelectRole(OC_ROLE_WIDE),
            GuestCommand::Control(ZoomRatio(2.0)),
            GuestCommand::SelectRole(OC_ROLE_TELE3),
            GuestCommand::Control(ZoomRatio(1.0)),
            GuestCommand::SelectRole(OC_ROLE_TELE5),
            GuestCommand::Control(ZoomRatio(1.6)),
            GuestCommand::Still,
            GuestCommand::SelectRole(OC_ROLE_TELE3),
            GuestCommand::Control(ZoomRatio(1.0)),
            GuestCommand::Control(CameraControl::AfTrigger(1)),
            GuestCommand::SelectRole(OC_ROLE_TELE5),
            GuestCommand::Control(ZoomRatio(2.0)),
        ];
        coalesce_lens_bursts(&mut commands, &cameras);
        assert_eq!(
            commands,
            [
                GuestCommand::SelectRole(OC_ROLE_TELE5),
                GuestCommand::Control(ZoomRatio(1.6)),
                GuestCommand::Still,
                GuestCommand::SelectRole(OC_ROLE_TELE3),
                GuestCommand::Control(ZoomRatio(1.0)),
                GuestCommand::Control(CameraControl::AfTrigger(1)),
                GuestCommand::SelectRole(OC_ROLE_TELE5),
                GuestCommand::Control(ZoomRatio(2.0)),
            ]
        );

        // An unavailable role is ignored by the normal command loop and must not
        // erase the valid lens and zoom updates that precede or follow it.
        let mut invalid = vec![
            GuestCommand::SelectRole(OC_ROLE_TELE3),
            GuestCommand::Control(ZoomRatio(1.5)),
            GuestCommand::SelectRole(255),
            GuestCommand::Control(ZoomRatio(2.0)),
            GuestCommand::SelectRole(OC_ROLE_TELE5),
        ];
        let unchanged = invalid.clone();
        coalesce_lens_bursts(&mut invalid, &cameras);
        assert_eq!(invalid, unchanged);

        // Without a final zoom, a round trip back to the active lens can
        // implicitly reset its prior zoom. Keep that legacy ordering intact.
        let mut no_final_zoom = vec![
            GuestCommand::SelectRole(OC_ROLE_TELE3),
            GuestCommand::Control(ZoomRatio(1.5)),
            GuestCommand::SelectRole(OC_ROLE_WIDE),
        ];
        let unchanged = no_final_zoom.clone();
        coalesce_lens_bursts(&mut no_final_zoom, &cameras);
        assert_eq!(no_final_zoom, unchanged);
    }

    #[test]
    fn malformed_controls_end_batch_without_interpreting_payload_as_shutters() {
        use std::io::Write;
        for len in [0, 2, 65, 255] {
            let (mut tx, rx) = std::os::unix::net::UnixStream::pair().unwrap();
            tx.write_all(&[OP_AF_MODE, len, 1, 1, 1]).unwrap();
            let mut cmds = Vec::new();
            assert!(!ControlStreamParser::default().read_batch(rx.as_raw_fd(), &mut cmds));
            assert!(cmds.is_empty());
        }
    }

    #[test]
    fn camera_server_stops_under_continuous_commands() {
        use std::io::{Read, Write};
        let path = format!("/tmp/oneios-cam-link-test-{}-flood.sock", std::process::id());
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let handles = joins.clone();
        let mut server = CameraServer::start_with_factory(
            path.clone(),
            Box::new(move || spawn_inproc_helper(false, Arc::default(), Arc::default(), handles.clone())),
            ServerTimeouts::default(),
        )
        .unwrap();
        let mut client = connect_unix_client(&path);
        client.write_all(&[MODE_BACK]).unwrap();
        client.read_exact(&mut [0; 16]).unwrap();
        let mut reader = client.try_clone().unwrap();
        let drain = std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
        let (ready, started) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            let batch = [CMD_STILL; 4096];
            client.write_all(&batch).unwrap();
            ready.send(()).unwrap();
            while client.write_all(&batch).is_ok() {}
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let start = Instant::now();
        server.stop();
        assert!(start.elapsed() < Duration::from_secs(1));
        writer.join().unwrap();
        let _ = drain.join().unwrap();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
    }

    #[test]
    fn select_camera_supports_multi_lens_and_fallbacks() {
        let cam = |role, facing, orient| OcCamera {
            role,
            facing: facing as u32,
            orientation: orient,
            max_width: 1920,
            max_height: 1080,
            ..Default::default()
        };
        let full = [
            cam(OC_ROLE_WIDE, OC_FACING_BACK, 90),
            cam(OC_ROLE_FRONT, OC_FACING_FRONT, 270),
            cam(OC_ROLE_ULTRAWIDE, OC_FACING_BACK, 90),
            cam(OC_ROLE_TELE3, OC_FACING_BACK, 90),
            cam(OC_ROLE_TELE5, OC_FACING_BACK, 90),
        ];
        assert_eq!(select_camera(MODE_BACK, &full).unwrap().0, OC_ROLE_WIDE);
        assert_eq!(select_camera(MODE_FRONT, &full).unwrap().0, OC_ROLE_FRONT);
        assert_eq!(select_camera(MODE_ULTRAWIDE, &full).unwrap().0, OC_ROLE_ULTRAWIDE);
        assert_eq!(select_camera(MODE_TELE3, &full).unwrap().0, OC_ROLE_TELE3);
        assert_eq!(select_camera(MODE_TELE5, &full).unwrap().0, OC_ROLE_TELE5);

        // Phone without ultrawide/telephoto falls back to Wide for secondary rear roles.
        let dual = [cam(OC_ROLE_WIDE, OC_FACING_BACK, 90), cam(OC_ROLE_FRONT, OC_FACING_FRONT, 270)];
        assert_eq!(select_camera(MODE_ULTRAWIDE, &dual).unwrap().0, OC_ROLE_WIDE);
        assert_eq!(select_camera(MODE_TELE3, &dual).unwrap().0, OC_ROLE_WIDE);
        assert_eq!(select_camera(MODE_TELE5, &dual).unwrap().0, OC_ROLE_WIDE);

        // Phone with Tele3 but no Tele5 falls back Tele5 -> Tele3.
        let with_tele3 = [cam(OC_ROLE_WIDE, OC_FACING_BACK, 90), cam(OC_ROLE_TELE3, OC_FACING_BACK, 90)];
        assert_eq!(select_camera_for_role(OC_ROLE_TELE5, &with_tele3).unwrap().0, OC_ROLE_TELE3);
        assert_eq!(select_camera(MODE_FRONT, &with_tele3), None);
        assert_eq!(select_camera(MODE_BACK, &dual[1..]), None);
        let with_tele5 = [cam(OC_ROLE_TELE5, OC_FACING_BACK, 90), cam(OC_ROLE_WIDE, OC_FACING_BACK, 90)];
        assert_eq!(select_camera(MODE_TELE3, &with_tele5).unwrap().0, OC_ROLE_WIDE);
    }

    #[test]
    fn missing_lens_preserves_zoom_across_the_role_boundary() {
        use CameraControl::ZoomRatio;
        let routed_control = |ctrl, requested, actual| routed_control(ctrl, zoom_scale(requested, actual, &[]));
        assert_eq!(routed_control(ZoomRatio(1.0), OC_ROLE_TELE5, OC_ROLE_TELE3), ZoomRatio(5.0 / 3.0));
        assert_eq!(routed_control(ZoomRatio(1.5), OC_ROLE_TELE3, OC_ROLE_WIDE), ZoomRatio(4.5));
        assert_eq!(routed_control(ZoomRatio(1.0), OC_ROLE_ULTRAWIDE, OC_ROLE_WIDE), ZoomRatio(0.5));
        assert_eq!(routed_control(ZoomRatio(1.0), OC_ROLE_WIDE, OC_ROLE_WIDE), ZoomRatio(1.0));
        assert_eq!(routed_control(ZoomRatio(1.585), OC_ROLE_FRONT, OC_ROLE_FRONT), ZoomRatio(1.585));
        assert_eq!(routed_control(CameraControl::AfMode(4), OC_ROLE_TELE5, OC_ROLE_WIDE), CameraControl::AfMode(4));
    }

    #[test]
    fn physical_ultrawide_zoom_uses_inventory_focal_ratio() {
        use CameraControl::ZoomRatio;
        let cam = |role, equiv35_mm| OcCamera { role, facing: OC_FACING_BACK as u32, equiv35_mm, ..Default::default() };
        let s26 = [cam(OC_ROLE_WIDE, 23), cam(OC_ROLE_ULTRAWIDE, 13)];

        let ratio = zoom_scale(OC_ROLE_ULTRAWIDE, OC_ROLE_ULTRAWIDE, &s26);
        assert!((ratio - (0.5 / (13.0 / 23.0))).abs() < 1e-6);
        let lens_zoom = routed_control(ZoomRatio(1.2), ratio);
        assert!(matches!(lens_zoom, ZoomRatio(z) if (z - (0.6 / (13.0 / 23.0))).abs() < 1e-6));
        assert_eq!(zoom_scale(OC_ROLE_ULTRAWIDE, OC_ROLE_ULTRAWIDE, &[]), 1.0);
    }

    #[test]
    fn physical_tele_crops_are_relative_to_the_reported_wide_lens() {
        let cam = |role, equiv35_mm| OcCamera { role, facing: OC_FACING_BACK as u32, equiv35_mm, ..Default::default() };
        let s24 = [cam(OC_ROLE_WIDE, 22), cam(OC_ROLE_TELE3, 61), cam(OC_ROLE_TELE5, 113)];
        assert_eq!(zoom_scale(OC_ROLE_TELE3, OC_ROLE_TELE3, &s24), 1.0);
        assert_eq!(zoom_scale(OC_ROLE_TELE5, OC_ROLE_TELE5, &s24), 1.0);
        let other = [cam(OC_ROLE_WIDE, 24), cam(OC_ROLE_TELE3, 48), cam(OC_ROLE_TELE5, 96)];
        assert_eq!(zoom_scale(OC_ROLE_TELE3, OC_ROLE_TELE3, &other), 1.5);
        assert_eq!(zoom_scale(OC_ROLE_TELE5, OC_ROLE_TELE5, &other), 1.25);
        assert_eq!(zoom_scale(OC_ROLE_TELE5, OC_ROLE_TELE3, &other), 2.5);
        let long = [cam(OC_ROLE_WIDE, 24), cam(OC_ROLE_TELE5, 144)];
        let factor = zoom_scale(OC_ROLE_TELE5, OC_ROLE_TELE5, &long);
        assert_eq!(routed_control(CameraControl::ZoomRatio(1.2), factor), CameraControl::ZoomRatio(1.0));
        assert_eq!(routed_control(CameraControl::ZoomRatio(1.5), factor), CameraControl::ZoomRatio(1.25));
    }

    #[test]
    fn camera_server_forwards_extended_controls_and_multi_lens_switches() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-controls.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let controls_log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let torch_log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f, ctrl_f, torch_f) =
            (spawns.clone(), live.clone(), joins.clone(), controls_log.clone(), torch_log.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                spawn_inproc_helper_with_log(
                    false,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    Some(ctrl_f.clone()),
                    Some(torch_f.clone()),
                )
            }),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        // Warming the flashlight enumerates cameras without opening a lens. Camera must
        // reuse this helper and its capture listener must receive only stream events.
        let flashlight = server.helper.acquire().unwrap();
        assert!(!flashlight.list(8, Duration::from_secs(2)).is_empty());
        assert!(!flashlight.is_running());
        flashlight.set_torch(0, 750).unwrap();
        flashlight.set_torch(0, 0).unwrap();
        // Send MODE_BACK followed immediately by OP_SELECT_ROLE(ULTRAWIDE) + initial controls + torch.
        let mut init = vec![MODE_BACK];
        push_ext(&mut init, OP_ZOOM, &1500u32.to_le_bytes());
        push_ext(&mut init, OP_SELECT_ROLE, &[OC_ROLE_ULTRAWIDE as u8]);
        push_ext(&mut init, OP_ZOOM, &2000u32.to_le_bytes());
        push_ext(&mut init, OP_ZOOM, &2000u32.to_le_bytes());
        push_ext(&mut init, OP_AF_MODE, &[1]);
        push_ext(&mut init, OP_TORCH_LEVEL, &500u32.to_le_bytes());
        client.write_all(&init).unwrap();

        let mut hdr = [0u8; 16];
        client.read_exact(&mut hdr).unwrap();
        let w = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let h = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let sw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let sh = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        assert_eq!((w, h, sw, sh), (1920, 1080, 4000, 3000));
        let mut fh = [0u8; HEADER_LEN];
        client.read_exact(&mut fh).unwrap();
        assert_eq!(fh[0], 0);
        let mut prev_payload = vec![0u8; (w as usize) * (h as usize) * 3 / 2];
        client.read_exact(&mut prev_payload).unwrap();

        // A rapid intermediate Wide -> Tele3 switch must reach Tele3 directly.
        // The following shutter still has to capture on the final selected lens.
        let mut live_cmds = Vec::new();
        push_ext(&mut live_cmds, OP_ZOOM, &2000u32.to_le_bytes());
        push_ext(&mut live_cmds, OP_SELECT_ROLE, &[OC_ROLE_WIDE as u8]);
        push_ext(&mut live_cmds, OP_ZOOM, &1200u32.to_le_bytes());
        push_ext(&mut live_cmds, OP_SELECT_ROLE, &[OC_ROLE_TELE3 as u8]);
        push_ext(&mut live_cmds, OP_ZOOM, &2000u32.to_le_bytes());
        push_ext(&mut live_cmds, OP_AF_TRIGGER, &[1]);
        push_ext(&mut live_cmds, OP_AF_TRIGGER, &[1]);
        push_ext(&mut live_cmds, OP_ISO, &400i32.to_le_bytes());
        push_ext(&mut live_cmds, OP_FLASH_MODE, &[2]);
        push_ext(&mut live_cmds, OP_RESET_CONTROLS, &[]);
        live_cmds.push(1u8);
        client.write_all(&live_cmds).unwrap();

        let mut saw_still = false;
        for _ in 0..16 {
            client.read_exact(&mut fh).unwrap();
            let (fw, fht) = if fh[0] == 1 { (sw, sh) } else { (w, h) };
            let mut payload = vec![0u8; (fw as usize) * (fht as usize) * 3 / 2];
            client.read_exact(&mut payload).unwrap();
            if fh[0] == 1 {
                assert_eq!(payload.len(), 4000 * 3000 * 3 / 2);
                saw_still = true;
                break;
            }
        }
        assert!(saw_still, "still shutter must work alongside extended controls and lens switch");
        assert_eq!(spawns.load(Ordering::Acquire), 1, "controls and lens switch must reuse single helper");

        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);

        let controls = controls_log.lock().unwrap();
        let zooms: Vec<_> =
            controls.iter().copied().filter(|(_, ctrl)| matches!(ctrl, CameraControl::ZoomRatio(_))).collect();
        assert_eq!(
            zooms,
            [
                (OC_ROLE_ULTRAWIDE, CameraControl::ZoomRatio(22.0 / 13.0)),
                (OC_ROLE_TELE3, CameraControl::ZoomRatio(2.0))
            ]
        );
        let got_controls: Vec<_> = controls.iter().map(|&(_, ctrl)| ctrl).collect();
        assert_eq!(got_controls.iter().filter(|&&c| c == CameraControl::AfTrigger(1)).count(), 2);
        assert!(got_controls.contains(&CameraControl::AfMode(1)));
        assert!(got_controls.contains(&CameraControl::Iso(400)));
        assert!(got_controls.contains(&CameraControl::FlashMode(2)));
        assert!(got_controls.contains(&CameraControl::Reset));
        let got_torch = torch_log.lock().unwrap();
        assert_eq!(&*got_torch, &[(0, 750), (0, 0), (OC_ROLE_ULTRAWIDE, 500)]);
    }

    #[test]
    fn camera_server_explicit_preview_fallback_when_still_stream_refused() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-still-fallback.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // Simulate a HAL that refused the second still stream (negotiated_still == None).
                spawn_inproc_helper_opts(
                    false,
                    |_| false,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    None,
                    None,
                    None,
                )
            }),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        client.write_all(&[MODE_BACK, CMD_RAW_STILL]).unwrap();
        let mut hdr = [0u8; 16];
        client.read_exact(&mut hdr).unwrap();
        let pw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let ph = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let sw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let sh = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        assert_eq!((pw, ph, sw, sh), (1920, 1080, 1920, 1080));

        let mut pkt = vec![0u8; HEADER_LEN + 1920 * 1080 * 3 / 2];
        client.read_exact(&mut pkt).unwrap();
        assert_eq!(pkt[0], 0);

        client.write_all(&[CMD_STILL]).unwrap();
        let mut saw_fallback_still = false;
        for _ in 0..8 {
            client.read_exact(&mut pkt).unwrap();
            if pkt[0] == 1 {
                saw_fallback_still = true;
                break;
            }
        }
        assert!(saw_fallback_still, "preview fallback must still deliver tag-1 frame when HAL refuses still stream");

        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    #[test]
    fn camera_server_survives_video_encoder_backpressure_and_keeps_controls_responsive() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-backpressure.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let controls_log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f, ctrl_f) = (spawns.clone(), live.clone(), joins.clone(), controls_log.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                spawn_inproc_helper_with_log(
                    false,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    Some(ctrl_f.clone()),
                    None,
                )
            }),
            ServerTimeouts { start_ack_ms: 5_000, stop_ack_ms: 2_000, write_stall_ms: 3_000 },
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        // Clamp client receive buffer so 1.38 MiB frames hit socket backpressure immediately when reads pause.
        let small_rcv: libc::c_int = 64 * 1024;
        // SAFETY: best-effort SO_RCVBUF on our open test socket.
        unsafe {
            libc::setsockopt(
                client.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw const small_rcv).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        client.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        client.read_exact(&mut hdr).unwrap();
        let pw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let ph = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        assert_eq!((pw, ph), (1920, 1080));
        let frame_bytes = HEADER_LEN + (pw as usize) * (ph as usize) * 3 / 2;
        let mut pkt = vec![0u8; frame_bytes];
        client.read_exact(&mut pkt).unwrap();
        let first_ts = u64::from_le_bytes(pkt[1..HEADER_LEN].try_into().unwrap());
        assert_eq!(pkt[0], 0);

        // Pause guest reads while 30 fps frames fill the socket send buffer, simulating software H.264 encoder stalls.
        // Wait until the next frame has begun queueing on the socket, then verify controls still process immediately.
        let events = poll_one(client.as_fd(), libc::POLLIN, 2_000, false).unwrap();
        assert_ne!(events & libc::POLLIN, 0);
        let mut ctrl = Vec::new();
        push_ext(&mut ctrl, OP_ZOOM, &2500u32.to_le_bytes());
        client.write_all(&ctrl).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !controls_log.lock().unwrap().contains(&(OC_ROLE_WIDE, CameraControl::ZoomRatio(2.5))) {
            assert!(Instant::now() < deadline, "controls must stay responsive while frame writes are backpressured");
            std::thread::yield_now();
        }

        // Resume reading: stream must stay alive, wire framing intact, and timestamps strictly monotonic.
        let mut prev_ts = first_ts;
        for _ in 0..4 {
            client.read_exact(&mut pkt).unwrap();
            assert_eq!(pkt[0], 0);
            let ts = u64::from_le_bytes(pkt[1..HEADER_LEN].try_into().unwrap());
            assert!(ts > prev_ts, "timestamps must stay strictly monotonic across backpressure ({ts} <= {prev_ts})");
            prev_ts = ts;
        }

        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    #[test]
    fn camera_server_closes_permanently_wedged_peer_after_write_stall_timeout() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-stall-timeout.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f) = (spawns.clone(), live.clone(), joins.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || spawn_inproc_helper(false, spawns_f.clone(), live_f.clone(), joins_f.clone())),
            ServerTimeouts { start_ack_ms: 5_000, stop_ack_ms: 2_000, write_stall_ms: 150 },
        )
        .expect("start CameraServer");

        let mut wedged = connect_unix_client(&sock_path);
        let small_rcv: libc::c_int = 64 * 1024;
        // SAFETY: small receive buffer ensures server hits WouldBlock and starts write_stall_ms timer.
        unsafe {
            libc::setsockopt(
                wedged.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&raw const small_rcv).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        wedged.write_all(&[MODE_BACK]).unwrap();
        let mut hdr = [0u8; 16];
        wedged.read_exact(&mut hdr).unwrap();

        // Wait on POLLHUP without reading or preempting: the server must close `wedged` on write_stall_ms alone.
        let events = poll_one(wedged.as_fd(), libc::POLLHUP, 3_000, false).unwrap();
        assert_ne!(events & libc::POLLHUP, 0, "server must close permanently wedged peer on write stall");

        // Next client connects cleanly and reuses the healthy persistent helper.
        let mut second = connect_unix_client(&sock_path);
        second.write_all(&[MODE_BACK]).unwrap();
        second.read_exact(&mut hdr).unwrap();
        assert_eq!(spawns.load(Ordering::Acquire), 1, "stalled peer teardown must reuse healthy helper");

        drop(wedged);
        drop(second);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    #[test]
    fn orient_control_flips_front_camera_180_and_preserves_rear() {
        let tap = MeteringRegion { x0: 1000, y0: 2000, x1: 3000, y1: 4000, weight: 1000 };
        assert_eq!(orient_control(CameraControl::AfRegion(tap), 0), CameraControl::AfRegion(tap));
        assert_eq!(
            orient_control(CameraControl::AfRegion(tap), 180),
            CameraControl::AfRegion(MeteringRegion { x0: 7000, y0: 6000, x1: 9000, y1: 8000, weight: 1000 })
        );
        assert_eq!(
            orient_control(CameraControl::AeRegion(tap), 90),
            CameraControl::AeRegion(MeteringRegion { x0: 2000, y0: 7000, x1: 4000, y1: 9000, weight: 1000 })
        );
        assert_eq!(
            orient_control(CameraControl::AeRegion(tap), 270),
            CameraControl::AeRegion(MeteringRegion { x0: 6000, y0: 1000, x1: 8000, y1: 3000, weight: 1000 })
        );
    }

    #[test]
    fn resized_photo_crops_to_aspect_and_interpolates_luma_and_chroma() {
        let mut out = Vec::new();
        // 4x2 with two padding bytes on each row. Centre-crop to 2x2 at unit scale.
        let src = [0, 20, 40, 60, 255, 255, 80, 100, 120, 140, 255, 255, 0, 200, 40, 120, 255, 255];
        for (rot, expected) in
            [(0, [20, 40, 100, 120]), (90, [100, 20, 120, 40]), (180, [120, 100, 40, 20]), (270, [40, 120, 20, 100])]
        {
            assert!(pack_nv12_rotated_resized(1, 1, 4, 2, 6, rot, 2, 2, &src, &mut out));
            assert_eq!(&out[HEADER_LEN..HEADER_LEN + 4], &expected);
            assert_eq!(&out[HEADER_LEN + 4..], &[20, 160]);
        }
        // 2x enlargement interpolates between samples rather than duplicating pairs.
        assert!(pack_nv12_rotated_resized(1, 1, 4, 2, 6, 0, 8, 4, &src, &mut out));
        assert_eq!(&out[HEADER_LEN..HEADER_LEN + 8], &[0, 5, 15, 25, 35, 45, 55, 60]);
        assert_eq!(&out[HEADER_LEN + 32..HEADER_LEN + 40], &[0, 200, 10, 180, 30, 140, 40, 120]);
    }

    #[test]
    fn pack_nv12_rotated_resized_scales_parallel_without_dropping() {
        let (sw, sh) = (64u32, 64u32);
        let (dw, dh) = (96u32, 72u32);
        let mut src = vec![0u8; (sw as usize) * (sh as usize) * 3 / 2];
        src[..(sw as usize) * (sh as usize)].fill(0x42);
        src[(sw as usize) * (sh as usize)..].as_chunks_mut::<2>().0.fill([0x55, 0xaa]);
        let mut out = Vec::new();
        assert!(pack_nv12_rotated_resized(1, 777, sw, sh, sw, 180, dw, dh, &src, &mut out));
        assert_eq!(out.len(), HEADER_LEN + (dw as usize) * (dh as usize) * 3 / 2);
        assert_eq!(out[0], 1);
        assert_eq!(u64::from_le_bytes(out[1..HEADER_LEN].try_into().unwrap()), 777);
        let y_end = HEADER_LEN + (dw as usize) * (dh as usize);
        assert!(out[HEADER_LEN..y_end].iter().all(|&v| v == 0x42));
        assert!(out[y_end..].as_chunks::<2>().0.iter().all(|&p| p == [0x55, 0xaa]));
    }

    #[test]
    fn late_size_and_fps_options_restart_before_committing_header() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-late-options.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let frame_gate = Arc::new(AtomicBool::new(false));
        let (spawns_f, live_f, joins_f, gate_f) = (spawns.clone(), live.clone(), joins.clone(), frame_gate.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                spawn_inproc_helper_opts(
                    false,
                    |_| true,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    None,
                    None,
                    Some(gate_f.clone()),
                )
            }),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");
        let camera = server.helper.acquire().expect("start in-process helper");
        assert!(!camera.list(8, Duration::from_secs(2)).is_empty());

        let mut client = connect_unix_client(&sock_path);
        client.write_all(&[MODE_BACK]).unwrap();

        let initial_deadline = Instant::now() + Duration::from_secs(3);
        while camera.active_mode() != (1920, 1080, 30) {
            assert!(Instant::now() < initial_deadline, "initial camera start must complete");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Deliver the options in separate writes only after initial_batch and initial Start completed.
        let mut size_option = Vec::new();
        push_ext(&mut size_option, OP_SET_SIZE, &[3840u32.to_le_bytes(), 2160u32.to_le_bytes()].concat());
        client.write_all(&size_option).unwrap();

        let size_deadline = Instant::now() + Duration::from_secs(3);
        while camera.active_mode() != (3840, 2160, 30) {
            assert!(Instant::now() < size_deadline, "late size must restart capture before the header");
            std::thread::sleep(Duration::from_millis(1));
        }

        let mut fps_option = Vec::new();
        push_ext(&mut fps_option, OP_SET_FPS, &60u32.to_le_bytes());
        client.write_all(&fps_option).unwrap();

        let requested_deadline = Instant::now() + Duration::from_secs(3);
        while camera.active_mode() != (3840, 2160, 60) {
            assert!(Instant::now() < requested_deadline, "late FPS must restart capture before the header");
            std::thread::sleep(Duration::from_millis(1));
        }
        frame_gate.store(true, Ordering::Release);

        let mut dimensions = [0u8; 16];
        client.read_exact(&mut dimensions).unwrap();
        assert_eq!(
            (
                u32::from_le_bytes(dimensions[..4].try_into().unwrap()),
                u32::from_le_bytes(dimensions[4..8].try_into().unwrap())
            ),
            (3840, 2160)
        );

        drop(client);
        server.stop();
        for thread in joins.lock().unwrap().drain(..) {
            thread.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);
    }

    #[test]
    fn camera_server_supports_set_size_and_replays_controls_across_lens_switches() {
        use std::io::{Read, Write};

        let sock_path = format!("/tmp/oneios-cam-link-test-{}-setsize-replay.sock", std::process::id());
        let spawns = Arc::new(AtomicU64::new(0));
        let live = Arc::new(AtomicU64::new(0));
        let joins = Arc::new(std::sync::Mutex::new(Vec::new()));
        let controls_log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (spawns_f, live_f, joins_f, ctrl_f) = (spawns.clone(), live.clone(), joins.clone(), controls_log.clone());

        let mut server = CameraServer::start_with_factory(
            sock_path.clone(),
            Box::new(move || {
                // Only the intermediate lens lacks a dedicated still output.
                spawn_inproc_helper_opts(
                    false,
                    |role| role != OC_ROLE_ULTRAWIDE,
                    spawns_f.clone(),
                    live_f.clone(),
                    joins_f.clone(),
                    Some(ctrl_f.clone()),
                    None,
                    None,
                )
            }),
            ServerTimeouts::default(),
        )
        .expect("start CameraServer");

        let mut client = connect_unix_client(&sock_path);
        let mut init = vec![MODE_BACK];
        let mut size_payload = [0u8; 8];
        size_payload[0..4].copy_from_slice(&1280u32.to_le_bytes());
        size_payload[4..8].copy_from_slice(&720u32.to_le_bytes());
        push_ext(&mut init, OP_SET_SIZE, &size_payload);
        push_ext(&mut init, OP_AE_BIAS, &1500i32.to_le_bytes());
        push_ext(&mut init, OP_AE_LOCK, &[1]);
        push_ext(&mut init, OP_FOCUS_POSITION, &0.6f32.to_le_bytes());
        client.write_all(&init).unwrap();

        let mut hdr = [0u8; 16];
        client.read_exact(&mut hdr).unwrap();
        let pw = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
        let ph = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
        let sw = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
        let sh = u32::from_le_bytes(hdr[12..16].try_into().unwrap());
        assert_eq!((pw, ph, sw, sh), (1280, 720, 4000, 3000));

        let mut pkt = vec![0u8; HEADER_LEN + 1280 * 720 * 3 / 2];
        client.read_exact(&mut pkt).unwrap();
        assert_eq!(pkt[0], 0);

        // Switch 1x -> 0.6x Ultrawide -> 5x Telephoto and confirm EV bias & AE lock replay onto the new lens.
        controls_log.lock().unwrap().clear();
        let mut sw_cmds = Vec::new();
        push_ext(&mut sw_cmds, OP_SELECT_ROLE, &[OC_ROLE_ULTRAWIDE as u8]);
        push_ext(&mut sw_cmds, OP_SELECT_ROLE, &[OC_ROLE_TELE5 as u8]);
        sw_cmds.push(CMD_STILL);
        client.write_all(&sw_cmds).unwrap();

        // The final lens must answer the shutter with its dedicated 12 MP
        // stream. A stale ultrawide Start ack would upscale a preview instead.
        let mut header = [0u8; HEADER_LEN];
        let mut photo = vec![0u8; sw as usize * sh as usize * 3 / 2];
        let mut saw_photo = false;
        for _ in 0..16 {
            client.read_exact(&mut header).unwrap();
            if header[0] == 1 {
                client.read_exact(&mut photo).unwrap();
                // The test camera stamps an eight-pixel marker at native resolution.
                assert_eq!(photo[..sw as usize].iter().filter(|&&y| y == 255).count(), 8);
                saw_photo = true;
                break;
            }
            client.read_exact(&mut pkt[HEADER_LEN..]).unwrap();
        }
        assert!(saw_photo, "missing shutter after overlapping Start requests");

        drop(client);
        server.stop();
        for h in joins.lock().unwrap().drain(..) {
            h.join().unwrap();
        }
        assert_eq!(live.load(Ordering::Acquire), 0);

        let replayed = controls_log.lock().unwrap();
        for role in [OC_ROLE_ULTRAWIDE, OC_ROLE_TELE5] {
            for ctrl in
                [CameraControl::AeBiasMilliEv(1500), CameraControl::AeLock(true), CameraControl::FocusPosition(0.6)]
            {
                assert!(replayed.contains(&(role, ctrl)), "{ctrl:?} missing on lens {role}: {replayed:?}");
            }
        }
    }
}
