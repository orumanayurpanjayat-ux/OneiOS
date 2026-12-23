// SPDX-License-Identifier: MIT
//! The panel link's client (wire.rs): ikernel's frames onto the panel, and the touches, keys and sensor samples to
//! ikernel.
//!
//! ikernel says `ikernel: panel link on ADDR` when backboardd opens the framebuffer (childlog.rs); xnuhost connects
//! then, once (no retry on a timer: a server that restarts says the line again). One thread reads the link:
//! - 'IDFB': the RGBA pixels are read into one buffer kept for the session, then written into the panel's next DRM
//!   buffer by `display::scanout_write`, converted to the panel's B,G,R,X on every thread of the strip pool (never one
//!   thread per frame). A frame of another size than the panel is drawn at the top left, cut to the panel.
//! - 'IDPW': the panel's power as iOS sets it; logged (`ikernel: panel power on|off, refresh N Hz`) and forwarded to
//!   `onebridges::brightness` (backlight + touch IC power).
//! - 'IDSR': a sensor's rate, to the sensors adapter.
//!
//! The writers (touch, keys, sensors) share the socket's write half under a lock; a write that cannot finish in
//! [`SEND_TIMEOUT_MS`] (ikernel stopped reading) ends the link rather than holding the input thread.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use xh_core::{loge, logi, pixels};

use super::color_transform::{self, ColorLuts};
use super::strips::Strips;
use super::wire::{self, PanelMsg, Sensor};
use crate::display;

/// A write to the link that takes longer ends it.
pub const SEND_TIMEOUT_MS: u64 = 100;

/// RGBA8 (bytes R, G, B, A) to B,G,R,X 8-bit, one pixel in a little-endian word.
#[inline(always)]
pub fn rgba_to_bgrx(px: u32) -> u32 {
    (px & 0x0000_ff00) | ((px >> 16) & 0xff) | ((px & 0xff) << 16) | 0xff00_0000
}

/// Converts the rows `rows` of `src` (RGBA, `sw` x `sh`, packed) into `dst` (B,G,R,X rows of `dst_stride` bytes, at
/// least `dw` x `dh`), within the rectangle `rect` (x, y, w, h) of the destination, cut to both sizes.
///
/// # Safety
/// `dst` must hold `dh` rows of `dst_stride` bytes; rows in `rows` are written by this call only.
#[allow(clippy::too_many_arguments)]
pub unsafe fn convert_rows(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: *mut u8,
    dst_stride: usize,
    (dw, dh): (usize, usize),
    rect: (usize, usize, usize, usize),
    rows: std::ops::Range<usize>,
) {
    let (rx, ry, rw, rh) = rect;
    let x1 = (rx + rw).min(sw).min(dw);
    let y1 = (ry + rh).min(sh).min(dh);
    if rx >= x1 {
        return;
    }
    for y in rows.start.max(ry)..rows.end.min(y1) {
        let s = &src[(y * sw + rx) * 4..(y * sw + x1) * 4];
        // SAFETY: row y < dh of the destination, columns rx..x1 < dw (the caller's contract).
        let d = unsafe { std::slice::from_raw_parts_mut(dst.add(y * dst_stride + rx * 4), (x1 - rx) * 4) };
        for (o, i) in d.as_chunks_mut::<4>().0.iter_mut().zip(s.as_chunks::<4>().0) {
            let px = rgba_to_bgrx(u32::from_le_bytes(*i));
            o.copy_from_slice(&px.to_le_bytes());
        }
    }
}

/// Converts the rows `rows` of `src` (RGBA, `sw` x `sh`, packed) into `dst` (B,G,R,X rows of `dst_stride` bytes, at
/// least `dw` x `dh`), applying row-major 3x3 linear-RGB `matrix` (Night Shift / True Tone), within `rect`.
///
/// # Safety
/// `dst` must hold `dh` rows of `dst_stride` bytes; rows in `rows` are written by this call only.
#[allow(clippy::too_many_arguments)]
pub unsafe fn convert_rows_color(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: *mut u8,
    dst_stride: usize,
    (dw, dh): (usize, usize),
    rect: (usize, usize, usize, usize),
    rows: std::ops::Range<usize>,
    matrix: &[f32; 9],
) {
    let (rx, ry, rw, rh) = rect;
    let x1 = (rx + rw).min(sw).min(dw);
    let y1 = (ry + rh).min(sh).min(dh);
    if rx >= x1 {
        return;
    }
    let luts = ColorLuts::global();
    for y in rows.start.max(ry)..rows.end.min(y1) {
        let s = &src[(y * sw + rx) * 4..(y * sw + x1) * 4];
        // SAFETY: row y < dh of the destination, columns rx..x1 < dw (the caller's contract).
        let d = unsafe { std::slice::from_raw_parts_mut(dst.add(y * dst_stride + rx * 4), (x1 - rx) * 4) };
        for (o, i) in d.as_chunks_mut::<4>().0.iter_mut().zip(s.as_chunks::<4>().0) {
            *o = color_transform::transform_rgba_to_bgrx(*i, matrix, luts);
        }
    }
}

/// The rows a frame's conversion splits into: the destination rows it touches.
fn rows_of(sh: usize, dh: usize) -> usize {
    sh.min(dh)
}

/// Display power mode reported by `ikernel`'s `IDPW` record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerMode {
    /// Display fully off (`on == false`): panel blanked, touch IC enters LPM (`aot_enable,1`) for DT2W.
    Off,
    /// Always-On Display (`on == true`, low refresh `1..=10` Hz): dimmed live display, touch IC stays awake.
    Aod,
    /// Normal active display (`on == true`, normal refresh or unspecified `0`).
    On,
}

/// Classifies an `IDPW` `(on, refresh_hz)` pair into [`PowerMode::Off`], [`PowerMode::Aod`], or [`PowerMode::On`].
pub fn classify_power(on: bool, refresh_hz: u32) -> PowerMode {
    if !on {
        PowerMode::Off
    } else if (1..=10).contains(&refresh_hz) {
        PowerMode::Aod
    } else {
        PowerMode::On
    }
}

/// Share one socket across the reader and serialized writers. The Arc identifies
/// this connection even after a TCP reset makes peer_addr() return ENOTCONN.
struct Link {
    stream: TcpStream,
    live: AtomicBool,
}

#[derive(Default)]
struct Writer {
    link: Option<Arc<Link>>,
    scanout_active: bool,
}

impl Writer {
    fn close(&mut self) {
        if let Some(link) = self.link.take() {
            link.live.store(false, Ordering::Release);
            let _ = link.stream.shutdown(std::net::Shutdown::Both);
        }
    }

    fn send(&mut self, bytes: &[u8]) -> bool {
        let Some(link) = &self.link else { return false };
        if let Err(e) = (&link.stream).write_all(bytes) {
            logi!("ikernel: panel link: a write failed ({}): link closed", e);
            self.close();
            return false;
        }
        true
    }
}

/// The panel link.
pub struct Panel {
    out: Mutex<Writer>,
    /// Serialize replacement and cleanup with control messages. Callbacks can
    /// write back on the link, so they must run without the writer lock.
    control: Mutex<()>,
    /// Links that ended, and its condvar (a test waits for an end without polling).
    ended: (Mutex<u64>, std::sync::Condvar),
    strips: Strips,
    on_rate: Box<dyn Fn(Sensor, u32) + Send + Sync>,
    on_power: Box<dyn Fn(bool, u32) + Send + Sync>,
    /// True while `ikernel` reports display power on (active or AOD), false when display is fully off (`IDPW(0)`).
    panel_on: AtomicBool,
    /// True while `ikernel` reports dimmed low-refresh Always-On Display (`IDPW(1, 1..=10 Hz)`).
    panel_aod: AtomicBool,
    /// Shared flag owned by `scanout_link`: true while a DMA-BUF scanout frame is currently on KMS planes.
    scanout_owns_kms: Mutex<Arc<AtomicBool>>,
    /// Active non-neutral 3x3 row-major linear-RGB display matrix from `IDCX` (`None` when neutral).
    color_matrix: Mutex<Option<[f32; 9]>>,
    /// Optional observer notified whenever the sanitized colour matrix changes (`None` = neutral/identity).
    on_color: Mutex<Option<ColorCallback>>,
}

/// Observer invoked whenever `IDCX` changes the active display colour matrix (`None` = neutral/identity).
pub type ColorCallback = Box<dyn Fn(Option<[f32; 9]>) + Send + Sync>;

impl Panel {
    pub fn new(
        cpus: usize,
        on_rate: Box<dyn Fn(Sensor, u32) + Send + Sync>,
        on_power: Box<dyn Fn(bool, u32) + Send + Sync>,
    ) -> Arc<Panel> {
        Arc::new(Panel {
            out: Mutex::new(Writer::default()),
            control: Mutex::new(()),
            ended: (Mutex::new(0), std::sync::Condvar::new()),
            strips: Strips::for_cpus("xh-ik-px", cpus),
            on_rate,
            on_power,
            panel_on: AtomicBool::new(true),
            panel_aod: AtomicBool::new(false),
            scanout_owns_kms: Mutex::new(Arc::new(AtomicBool::new(false))),
            color_matrix: Mutex::new(None),
            on_color: Mutex::new(None),
        })
    }

    /// Active non-neutral 3x3 row-major linear-RGB matrix (Night Shift / True Tone), or `None` when neutral.
    pub fn color_matrix(&self) -> Option<[f32; 9]> {
        *self.color_matrix.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Registers an optional observer invoked whenever `IDCX` changes the active display colour matrix.
    pub fn set_on_color(&self, cb: Option<ColorCallback>) {
        *self.on_color.lock().unwrap_or_else(|e| e.into_inner()) = cb;
    }

    fn update_color_matrix(&self, next: Option<[f32; 9]>, seq: Option<u32>) {
        let prev = {
            let mut slot = self.color_matrix.lock().unwrap_or_else(|e| e.into_inner());
            let prev = *slot;
            *slot = next;
            prev
        };
        if prev.is_some() != next.is_some() {
            match (next, seq) {
                (Some(m), Some(seq)) => logi!(
                    "ikernel: display colour matrix active (seq {}, diag {:.3}/{:.3}/{:.3})",
                    seq,
                    m[0],
                    m[4],
                    m[8]
                ),
                (Some(m), None) => {
                    logi!("ikernel: display colour matrix active (diag {:.3}/{:.3}/{:.3})", m[0], m[4], m[8])
                }
                (None, Some(seq)) => logi!("ikernel: display colour matrix neutral (seq {})", seq),
                (None, None) => logi!("ikernel: display colour matrix neutral"),
            }
        }
        if prev != next {
            if let Some(cb) = self.on_color.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                cb(next);
            }
        }
    }

    /// True while `ikernel`'s panel power is on (normal active or AOD dimmed); false when fully off.
    pub fn is_on(&self) -> bool {
        self.panel_on.load(Ordering::Acquire)
    }

    /// True while `ikernel`'s panel is in low-refresh Always-On Display mode (`IDPW(on=true, 1..=10 Hz)`).
    pub fn is_aod(&self) -> bool {
        self.panel_aod.load(Ordering::Acquire)
    }

    /// Binds the shared atomic scanout-owner flag from `scanout_link` so `present()` never competes for KMS planes
    /// while zero-copy DMA-BUF scanout owns them.
    pub fn set_scanout_owner(&self, owner: Arc<AtomicBool>) {
        *self.scanout_owns_kms.lock().unwrap_or_else(|e| e.into_inner()) = owner;
    }

    /// True while zero-copy DMA-BUF scanout currently holds KMS planes.
    pub fn scanout_owns_kms(&self) -> bool {
        self.scanout_owns_kms.lock().unwrap_or_else(|e| e.into_inner()).load(Ordering::Acquire)
    }

    /// Sets whether `@oneios-scanout` is active. When a link is already connected and the state changes, sends
    /// `IDNP(1)` (suppress GPU-shown `IDFB` readbacks) or `IDNP(0)` (re-enable all `IDFB` frames).
    pub fn set_scanout_active(&self, active: bool) {
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        if out.scanout_active != active {
            out.scanout_active = active;
            out.send(&wire::no_pictures(active));
        }
    }

    /// Whether a link is up.
    pub fn connected(&self) -> bool {
        self.out.lock().unwrap_or_else(|e| e.into_inner()).link.is_some()
    }

    /// One record to ikernel; false when no link is up or the write failed (the link then ends).
    pub fn send(&self, bytes: &[u8]) -> bool {
        self.out.lock().unwrap_or_else(|e| e.into_inner()).send(bytes)
    }

    /// The link closed (the end): its reader thread sees the socket end and exits.
    pub fn close(&self) {
        self.out.lock().unwrap_or_else(|e| e.into_inner()).close();
    }

    /// Several records in one write (a touch frame: its time, then each finger).
    pub fn send_all(&self, records: &[&[u8]]) -> bool {
        let mut buf = Vec::with_capacity(records.iter().map(|r| r.len()).sum());
        for r in records {
            buf.extend_from_slice(r);
        }
        self.send(&buf)
    }

    /// Connects to `addr` and reads the link on its own thread until it ends. A link already up is replaced (the
    /// server said its line again: it restarted).
    pub fn connect(self: &Arc<Panel>, addr: SocketAddr) {
        self.connect_with(addr, |me, link| {
            std::thread::Builder::new().name("xh-ik-panel".into()).spawn(move || me.read_main(link)).map(drop)
        });
    }

    fn connect_with(
        self: &Arc<Panel>,
        addr: SocketAddr,
        spawn: impl FnOnce(Arc<Panel>, Arc<Link>) -> std::io::Result<()>,
    ) {
        let stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(2000)) {
            Ok(s) => s,
            Err(e) => {
                loge!("ikernel: panel link: cannot connect to {}: {}", addr, e);
                return;
            }
        };
        let _ = stream.set_nodelay(true);
        if let Err(e) = stream.set_write_timeout(Some(Duration::from_millis(SEND_TIMEOUT_MS))) {
            loge!("ikernel: panel link: cannot bound writes: {}", e);
            return;
        }
        // Publish only after subscription and reader startup both succeeded.
        // A failed replacement leaves the current socket and colour state intact.
        let _control = self.control.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        // Keep the initial records ordered and under a single write timeout.
        let hello = [wire::color_opt_in(true), wire::no_pictures(true)];
        let count = if out.scanout_active { 2 } else { 1 };
        if let Err(e) = (&stream).write_all(hello[..count].as_flattened()) {
            loge!("ikernel: panel link: subscription failed: {}", e);
            return;
        }
        let link = Arc::new(Link { stream, live: AtomicBool::new(true) });
        if let Err(e) = spawn(self.clone(), link.clone()) {
            loge!("ikernel: panel link thread: {}", e);
            return;
        }
        out.close();
        out.link = Some(link);
        drop(out);
        self.update_color_matrix(None, None);
        logi!("ikernel: panel link: connected to {}", addr);
    }

    fn current_control(&self, link: &Link) -> Option<std::sync::MutexGuard<'_, ()>> {
        let guard = self.control.lock().unwrap_or_else(|e| e.into_inner());
        link.live.load(Ordering::Acquire).then_some(guard)
    }

    fn read_main(&self, link: Arc<Link>) {
        // The spawner finishes publishing the writer before the first frame.
        drop(self.control.lock().unwrap_or_else(|e| e.into_inner()));
        let mut s = &link.stream;
        let mut pixels_buf: Vec<u8> = Vec::new();
        let mut stats = FrameStats::default();
        while link.live.load(Ordering::Acquire) {
            let mut h = [0u8; 16];
            if let Err(e) = s.read_exact(&mut h) {
                logi!("ikernel: panel link ended ({})", e);
                break;
            }
            let msg = match PanelMsg::decode(&h) {
                Ok(m) => m,
                Err(e) => {
                    loge!("ikernel: panel link: {}: closed", e);
                    break;
                }
            };
            match msg {
                PanelMsg::Frame { width, height, seq } => {
                    let n = msg.payload_len();
                    if pixels_buf.len() != n {
                        pixels_buf.resize(n, 0); // once per size: the same buffer every frame
                    }
                    if let Err(e) = s.read_exact(&mut pixels_buf) {
                        logi!("ikernel: panel link ended in a frame ({})", e);
                        break;
                    }
                    if !link.live.load(Ordering::Acquire) {
                        break;
                    }
                    let t0 = xh_core::time::monotonic_ns();
                    let shown = self.present(&pixels_buf, width as usize, height as usize);
                    stats.note(shown, xh_core::time::monotonic_ns() - t0, seq, self.strips.threads());
                }
                PanelMsg::Power { on, refresh_hz } => {
                    let Some(_current) = self.current_control(&link) else { break };
                    let mode = classify_power(on, refresh_hz);
                    self.panel_on.store(mode != PowerMode::Off, Ordering::Release);
                    self.panel_aod.store(mode == PowerMode::Aod, Ordering::Release);
                    let label = match mode {
                        PowerMode::Off => "off",
                        PowerMode::Aod => "aod (dimmed)",
                        PowerMode::On => "on",
                    };
                    logi!("ikernel: panel power {}, refresh {} Hz", label, refresh_hz);
                    (self.on_power)(on, refresh_hz);
                }
                PanelMsg::SensorRate { sensor, interval_us } => {
                    let Some(_current) = self.current_control(&link) else { break };
                    (self.on_rate)(sensor, interval_us);
                }
                PanelMsg::ColorMatrix { seq } => {
                    let mut payload = [0u8; 36];
                    if let Err(e) = s.read_exact(&mut payload) {
                        logi!("ikernel: panel link ended in a colour matrix ({})", e);
                        break;
                    }
                    let Some(_current) = self.current_control(&link) else { break };
                    let raw = wire::decode_color_matrix(&payload);
                    self.update_color_matrix(color_transform::sanitize_matrix(&raw), Some(seq));
                }
            }
        }
        {
            let _control = self.control.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
            // A local close or failed send may already have removed this writer.
            // No old reader can neutralize the colour of a replacement link.
            if out.link.as_ref().is_none_or(|active| Arc::ptr_eq(active, &link)) {
                out.close();
                drop(out);
                self.update_color_matrix(None, None);
            }
        }
        drop(link);
        *self.ended.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.ended.1.notify_all();
    }

    /// One RGBA frame onto the panel. False: no panel frame (headless), scanout owns KMS, or a format it cannot take.
    fn present(&self, src: &[u8], sw: usize, sh: usize) -> bool {
        if self.scanout_owns_kms() {
            return false;
        }
        let Some(frame) = display::get() else { return false };
        let full = (0, 0, frame.width, frame.height);
        let strips = &self.strips;
        // Avoid double-tinting when hardware CRTC CTM is already applying the colour matrix.
        let color = if display::color_matrix_supported() { None } else { self.color_matrix() };
        let mut write = |view: &display::Frame, rect: (u32, u32, u32, u32)| -> bool {
            if view.format != pixels::BGRX8 {
                return false;
            }
            let (dst, stride, dw, dh) = (view.as_ptr() as usize, view.stride as usize, view.width, view.height);
            let rect = (rect.0 as usize, rect.1 as usize, rect.2 as usize, rect.3 as usize);
            strips.run(rows_of(sh, dh as usize), &|rows| {
                // SAFETY: `view` is the panel buffer of `dh` rows of `stride` bytes, held by scanout_write for this
                // call; each strip writes its own rows.
                unsafe {
                    if let Some(m) = &color {
                        convert_rows_color(
                            src,
                            sw,
                            sh,
                            dst as *mut u8,
                            stride,
                            (dw as usize, dh as usize),
                            rect,
                            rows,
                            m,
                        )
                    } else {
                        convert_rows(src, sw, sh, dst as *mut u8, stride, (dw as usize, dh as usize), rect, rows)
                    }
                }
            });
            true
        };
        match display::scanout_write(full, &mut write) {
            Some(ok) => ok,
            None => {
                // A panel that needs fitting: the frame into xnuhost's shadow, then its flush scales it.
                if !write(&frame, full) {
                    return false;
                }
                display::flush(0, 0, frame.width, frame.height);
                true
            }
        }
    }
}

/// The panel frames' line every 10 s: `ikernel: panel frames N in 10 s, convert avg/max X/Y ms on T threads`.
#[derive(Default)]
struct FrameStats {
    since_ns: u64,
    frames: u32,
    dropped: u32,
    sum_ns: u64,
    max_ns: u64,
    last_seq: u32,
}

impl FrameStats {
    fn note(&mut self, shown: bool, ns: u64, seq: u32, threads: usize) {
        let now = xh_core::time::monotonic_ns();
        if self.since_ns == 0 {
            self.since_ns = now;
        }
        if shown {
            self.frames += 1;
            self.sum_ns += ns;
            self.max_ns = self.max_ns.max(ns);
        } else {
            self.dropped += 1;
        }
        self.last_seq = seq;
        if now - self.since_ns >= 10_000_000_000 {
            logi!(
                "ikernel: panel frames {} in 10 s (seq {}, {} not shown), convert avg/max {:.2}/{:.2} ms on {} threads",
                self.frames,
                self.last_seq,
                self.dropped,
                self.sum_ns as f64 / self.frames.max(1) as f64 / 1e6,
                self.max_ns as f64 / 1e6,
                threads
            );
            *self = FrameStats { since_ns: now, ..FrameStats::default() };
        }
    }
}

/// The keys of the panel link for the phone's buttons (evdev code to HID usage); None: not a button iOS takes.
pub fn key_usage(code: u16) -> Option<u32> {
    use xh_core::evdev::codes::{KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP};
    match code {
        KEY_VOLUMEUP => Some(wire::USAGE_VOLUME_UP),
        KEY_VOLUMEDOWN => Some(wire::USAGE_VOLUME_DOWN),
        KEY_POWER => Some(wire::USAGE_POWER),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::os::fd::AsRawFd;

    const TIMEOUT: Duration = Duration::from_secs(5);
    const WARM: [f32; 9] = [1.0, 0.0, 0.0, 0.0, 0.83, 0.0, 0.0, 0.0, 0.52];

    fn accept_panel(listener: &TcpListener) -> TcpStream {
        let (mut server, _) = listener.accept().unwrap();
        server.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut opt_in = [0u8; 20];
        server.read_exact(&mut opt_in).unwrap();
        assert_eq!(wire::ClientMsg::decode(&opt_in), Ok(Some((wire::ClientMsg::ColorOptIn(true), 20))));
        server
    }

    fn wait_ended(panel: &Panel, count: u64) {
        let ended = panel.ended.0.lock().unwrap();
        let (ended, _) = panel.ended.1.wait_timeout_while(ended, TIMEOUT, |n| *n < count).unwrap();
        assert_eq!(*ended, count);
    }

    fn send_warm(server: &mut TcpStream) {
        server.write_all(&PanelMsg::ColorMatrix { seq: 1 }.encode()).unwrap();
        server.write_all(&wire::encode_color_matrix(&WARM)).unwrap();
    }

    fn check_active(panel: &Panel, server: &mut TcpStream) {
        assert!(panel.connected());
        assert!(panel.is_on() && panel.is_aod());
        assert_eq!(panel.color_matrix(), Some(WARM));
        assert!(panel.send(&wire::time(17)));
        let mut record = [0; 20];
        server.read_exact(&mut record).unwrap();
        assert_eq!(record, wire::time(17));
    }

    #[test]
    fn tcp_reset_releases_the_writer_without_another_input_event() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let panel = Panel::new(1, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        panel.set_on_color(Some(Box::new(move |m| tx.send(m).unwrap())));
        panel.connect(listener.local_addr().unwrap());
        let mut server = accept_panel(&listener);
        send_warm(&mut server);
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Some(WARM));
        // Force a reset even when the peer has consumed every byte of our handshake.
        let linger = libc::linger { l_onoff: 1, l_linger: 0 };
        // SAFETY: server is open and linger is a complete SO_LINGER argument.
        let rc = unsafe {
            libc::setsockopt(
                server.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&raw const linger).cast(),
                std::mem::size_of_val(&linger) as _,
            )
        };
        assert_eq!(rc, 0);
        drop(server);
        wait_ended(&panel, 1);
        assert!(!panel.connected(), "a reset must retire the writer before the next touch");
        assert_eq!(panel.color_matrix(), None);
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), None);
    }

    #[test]
    fn failed_send_wakes_reader_and_clears_color() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let panel = Panel::new(1, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let (tx, rx) = std::sync::mpsc::channel();
        panel.set_on_color(Some(Box::new(move |m| tx.send(m).unwrap())));
        panel.connect(listener.local_addr().unwrap());
        let mut server = accept_panel(&listener);
        send_warm(&mut server);
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), Some(WARM));
        // A local EPIPE while the peer is still open. Only the failed write can wake the reader.
        panel.out.lock().unwrap().link.as_ref().unwrap().stream.shutdown(std::net::Shutdown::Write).unwrap();
        assert!(!panel.send(&wire::time(5)));
        wait_ended(&panel, 1);
        assert!(!panel.connected());
        assert_eq!(panel.color_matrix(), None);
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), None);
    }

    #[test]
    fn failed_reader_spawn_closes_only_the_candidate() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let panel = Panel::new(1, Box::new(|_, _| {}), Box::new(move |on, hz| tx.send((on, hz)).unwrap()));
        let fail_connect = || {
            panel.connect_with(addr, |_, _| Err(std::io::Error::from_raw_os_error(libc::EAGAIN)));
            let mut failed = accept_panel(&listener);
            assert_eq!(failed.read(&mut [0; 1]).unwrap(), 0, "unserved socket must close");
        };
        fail_connect();
        assert!(!panel.connected());
        panel.connect(addr);
        let mut server = accept_panel(&listener);
        send_warm(&mut server);
        server.write_all(&PanelMsg::Power { on: true, refresh_hz: 1 }.encode()).unwrap();
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (true, 1));
        fail_connect();
        check_active(&panel, &mut server);
        panel.close();
        wait_ended(&panel, 1);
        assert_eq!(panel.color_matrix(), None);
    }

    #[test]
    fn delayed_reader_cannot_retire_or_reconfigure_its_replacement() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let panel =
            Panel::new(1, Box::new(|_, _| panic!("stale rate")), Box::new(move |on, hz| tx.send((on, hz)).unwrap()));
        // Hold the first reader until the replacement on the same address has set its colour and AOD.
        let mut delayed = None;
        panel.connect_with(addr, |_, link| {
            delayed = Some(link);
            Ok(())
        });
        let mut first = accept_panel(&listener);
        first.write_all(&PanelMsg::Power { on: false, refresh_hz: 0 }.encode()).unwrap();
        first.write_all(&PanelMsg::SensorRate { sensor: Sensor::Gyro, interval_us: 10_000 }.encode()).unwrap();
        panel.set_scanout_active(true);
        panel.connect(addr);
        let mut server = accept_panel(&listener);
        let mut suppress = [0; 20];
        server.read_exact(&mut suppress).unwrap();
        assert_eq!(suppress, wire::no_pictures(true));
        send_warm(&mut server);
        server.write_all(&PanelMsg::Power { on: true, refresh_hz: 1 }.encode()).unwrap();
        assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (true, 1));
        panel.read_main(delayed.unwrap());
        check_active(&panel, &mut server);
        assert_eq!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
        panel.close();
        wait_ended(&panel, 2);
        assert_eq!(panel.color_matrix(), None);
    }

    #[test]
    fn rgba_becomes_bgrx() {
        let px = u32::from_le_bytes([0x11, 0x22, 0x33, 0x44]); // R G B A
        assert_eq!(rgba_to_bgrx(px).to_le_bytes(), [0x33, 0x22, 0x11, 0xff]);
    }

    #[test]
    fn parallel_conversion_matches_one_thread_and_cuts_to_the_panel() {
        let (sw, sh) = (37usize, 29usize);
        let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i * 7 % 251) as u8).collect();
        let (dw, dh, stride) = (31usize, 33usize, 31 * 4 + 12);
        let mut one = vec![0u8; stride * dh];
        let mut many = vec![0u8; stride * dh];
        let rect = (0, 0, dw, dh);
        // SAFETY: buffers of dh rows of `stride` bytes.
        unsafe { convert_rows(&src, sw, sh, one.as_mut_ptr(), stride, (dw, dh), rect, 0..dh) };
        let pool = Strips::new("t-px", 3);
        let dst = many.as_mut_ptr() as usize;
        pool.run(rows_of(sh, dh), &|rows| {
            // SAFETY: as above, disjoint rows per strip.
            unsafe { convert_rows(&src, sw, sh, dst as *mut u8, stride, (dw, dh), rect, rows) }
        });
        assert_eq!(one, many);
        // pixel (3, 2): from src (3, 2), swizzled
        let s = (2 * sw + 3) * 4;
        assert_eq!(&one[2 * stride + 12..2 * stride + 16], &[src[s + 2], src[s + 1], src[s], 0xff]);
        // the rows past the source (29..33) and the padding stay untouched
        assert!(one[29 * stride..].iter().all(|b| *b == 0));
        assert!(one[dw * 4..stride].iter().all(|b| *b == 0));
    }

    #[test]
    fn records_go_out_and_the_link_ends_cleanly() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let rates = Arc::new(Mutex::new(Vec::new()));
        let r2 = rates.clone();
        let powers = Arc::new(Mutex::new(Vec::new()));
        let p2 = powers.clone();
        let panel = Panel::new(
            2,
            Box::new(move |s, us| r2.lock().unwrap().push((s, us))),
            Box::new(move |on, hz| p2.lock().unwrap().push((on, hz))),
        );
        assert!(!panel.send(&wire::key(wire::PAGE_CONSUMER, wire::USAGE_POWER, true)), "no link yet");
        panel.connect(addr);
        let mut server = accept_panel(&l);
        assert!(panel.connected());
        assert!(panel.send_all(&[&wire::time(5), &wire::touch(0, wire::Phase::Down, 0.5, 0.25)]));
        let mut got = [0u8; 40];
        server.read_exact(&mut got).unwrap();
        let (m, n) = wire::ClientMsg::decode(&got).unwrap().unwrap();
        assert_eq!((m, n), (wire::ClientMsg::Time(5), 20));
        let (m, _) = wire::ClientMsg::decode(&got[20..]).unwrap().unwrap();
        assert_eq!(m, wire::ClientMsg::Touch { finger: 0, phase: 0, x: 0.5, y: 0.25 });
        // a sensor rate reaches the sensors adapter; then the server closes
        server.write_all(&PanelMsg::SensorRate { sensor: Sensor::Gyro, interval_us: 10_000 }.encode()).unwrap();
        server.write_all(&PanelMsg::Power { on: true, refresh_hz: 120 }.encode()).unwrap();
        drop(server);
        // the reader ends and drops the writer
        wait_ended(&panel, 1);
        assert!(!panel.connected());
        assert_eq!(rates.lock().unwrap().as_slice(), &[(Sensor::Gyro, 10_000)]);
        assert_eq!(powers.lock().unwrap().as_slice(), &[(true, 120)]);
    }

    #[test]
    fn buttons() {
        use xh_core::evdev::codes::*;
        assert_eq!(key_usage(KEY_VOLUMEUP), Some(0xe9));
        assert_eq!(key_usage(KEY_POWER), Some(0x30));
        assert_eq!(key_usage(KEY_MUTE), None);
    }

    #[test]
    fn scanout_active_sends_idnp_on_connect_and_on_stop() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        panel.set_scanout_active(true);
        panel.connect(addr);
        let mut server = accept_panel(&l);

        let mut got = [0u8; 20];
        server.read_exact(&mut got).unwrap();
        assert_eq!(wire::ClientMsg::decode(&got), Ok(Some((wire::ClientMsg::NoPictures(true), 20))));

        panel.set_scanout_active(false);
        server.read_exact(&mut got).unwrap();
        assert_eq!(wire::ClientMsg::decode(&got), Ok(Some((wire::ClientMsg::NoPictures(false), 20))));

        panel.close();
        drop(server);
        wait_ended(&panel, 1);
    }

    #[test]
    fn present_skips_when_scanout_owns_kms() {
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        let owner = Arc::new(AtomicBool::new(true));
        panel.set_scanout_owner(owner.clone());
        assert!(panel.scanout_owns_kms());
        assert!(!panel.present(&[0u8; 16], 2, 2));
        owner.store(false, Ordering::Release);
        assert!(!panel.scanout_owns_kms());
    }

    #[test]
    fn classify_power_distinguishes_off_aod_and_on() {
        assert_eq!(classify_power(false, 0), PowerMode::Off);
        assert_eq!(classify_power(false, 120), PowerMode::Off);
        assert_eq!(classify_power(true, 1), PowerMode::Aod);
        assert_eq!(classify_power(true, 10), PowerMode::Aod);
        assert_eq!(classify_power(true, 0), PowerMode::On);
        assert_eq!(classify_power(true, 60), PowerMode::On);
        assert_eq!(classify_power(true, 120), PowerMode::On);
    }

    #[test]
    fn power_messages_track_on_aod_and_off_transitions() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(move |on, hz| tx.send((on, hz)).unwrap()));
        assert!(panel.is_on());
        assert!(!panel.is_aod());
        panel.connect(addr);
        // Closing with the client's unread IDCO can reset TCP and discard the final wake.
        let mut server = accept_panel(&l);
        for (on, refresh_hz, aod) in [(true, 1, true), (false, 0, false), (true, 120, false)] {
            server.write_all(&PanelMsg::Power { on, refresh_hz }.encode()).unwrap();
            assert_eq!(rx.recv_timeout(TIMEOUT).unwrap(), (on, refresh_hz));
            assert_eq!((panel.is_on(), panel.is_aod()), (on, aod));
        }
        drop(server);

        wait_ended(&panel, 1);

        assert!(panel.is_on());
        assert!(!panel.is_aod());
        assert_eq!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty));
    }

    #[test]
    fn parallel_color_conversion_matches_one_thread_and_applies_matrix() {
        let (sw, sh) = (25usize, 19usize);
        let src: Vec<u8> = (0..sw * sh * 4).map(|i| (i * 13 % 256) as u8).collect();
        let (dw, dh, stride) = (21usize, 23usize, 21 * 4 + 8);
        let warm = [1.0f32, 0.0, 0.0, 0.0, 0.85, 0.0, 0.0, 0.0, 0.55];
        let mut one = vec![0u8; stride * dh];
        let mut many = vec![0u8; stride * dh];
        let rect = (0, 0, dw, dh);
        // SAFETY: buffers of dh rows of `stride` bytes.
        unsafe { convert_rows_color(&src, sw, sh, one.as_mut_ptr(), stride, (dw, dh), rect, 0..dh, &warm) };
        let pool = Strips::new("t-px-c", 3);
        let dst = many.as_mut_ptr() as usize;
        pool.run(rows_of(sh, dh), &|rows| {
            // SAFETY: disjoint rows per strip.
            unsafe { convert_rows_color(&src, sw, sh, dst as *mut u8, stride, (dw, dh), rect, rows, &warm) }
        });
        assert_eq!(one, many);
        // Check white pixel [255,255,255,255] -> warm BGRX (blue reduced, red 255).
        let white = [255u8; 16];
        let mut out = [0u8; 16];
        // SAFETY: 2x2 buffer of 16 bytes.
        unsafe { convert_rows_color(&white, 2, 2, out.as_mut_ptr(), 8, (2, 2), (0, 0, 2, 2), 0..2, &warm) };
        assert_eq!(out[2], 255, "red channel preserved");
        assert!(out[0] < out[1] && out[1] < out[2], "warm tint B < G < R: {:?}", &out[..4]);
        assert_eq!(out[3], 0xff);
    }

    #[test]
    fn color_matrix_idco_handshake_idcx_updates_neutral_reset_and_disconnect_cleanup() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_cb = seen.clone();
        let panel = Panel::new(2, Box::new(|_, _| {}), Box::new(|_, _| {}));
        panel.set_on_color(Some(Box::new(move |m| seen_cb.lock().unwrap().push(m))));
        assert_eq!(panel.color_matrix(), None);

        panel.connect(addr);
        let mut server = accept_panel(&l);

        // 1. Send warm Night Shift matrix.
        let warm = [1.0f32, 0.0, 0.0, 0.0, 0.88, 0.0, 0.0, 0.0, 0.62];
        server.write_all(&PanelMsg::ColorMatrix { seq: 1 }.encode()).unwrap();
        server.write_all(&wire::encode_color_matrix(&warm)).unwrap();

        // 2. Send near-identity panel calibration -> resets to None.
        let cal = [0.998f32, 0.0, 0.0, 0.0, 0.999, 0.0, 0.0, 0.0, 0.997];
        server.write_all(&PanelMsg::ColorMatrix { seq: 2 }.encode()).unwrap();
        server.write_all(&wire::encode_color_matrix(&cal)).unwrap();

        // 3. Send another warm matrix, then close link -> disconnect clears matrix back to None.
        let warmer = [1.0f32, 0.0, 0.0, 0.0, 0.80, 0.0, 0.0, 0.0, 0.50];
        server.write_all(&PanelMsg::ColorMatrix { seq: 3 }.encode()).unwrap();
        server.write_all(&wire::encode_color_matrix(&warmer)).unwrap();
        drop(server);

        wait_ended(&panel, 1);

        assert_eq!(panel.color_matrix(), None, "disconnect clears active colour matrix");
        assert_eq!(seen.lock().unwrap().as_slice(), &[Some(warm), None, Some(warmer), None]);
    }
}
