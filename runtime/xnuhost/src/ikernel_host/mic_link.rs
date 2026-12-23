// SPDX-License-Identifier: MIT
//! The microphone link for `ikernel` (two FIFOs beside `ikernel-root`, the protocol of iDroid's `MicLink.java`).
//!
//! iOS's input device is iDroidAudio.driver's `DigitalMic`. The driver opens `/dev/idroid-mic-pcm` (read-only) and
//! `/dev/idroid-mic-demand` (read-write) once, at its Initialize, and publishes the input only when both opened.
//! ikernel maps them onto `mic-pcm.fifo` and `mic-demand.fifo` beside the root (`runtime/ikernel/src/bsd.rs`,
//! `open_microphone`), which this link makes (0600, our uid) before ikernel starts: without them iOS has no
//! microphone at all (every iKernel boot before 2026-12-18, the S24 Ultra included).
//!
//! On each input cycle the driver writes one byte to the demand FIFO and reads, without waiting, what the PCM FIFO
//! holds: 48 kHz stereo S16LE; missing frames stay silent. This link:
//! - asks a dedicated `bin/oneios-audio` helper to prepare a stopped shared VOICE_RECOGNITION input during boot.
//!   The worker waits on demand or shutdown with no idle timer, START or microphone read. Capture starts at the
//!   first request and stops 200 ms after the last one. Unread PCM is discarded as the recording ends;
//! - writes each period at once, mono doubled to stereo, with the driver's headroom (iDroid's 1/8: the guest adds its
//!   own input gain) and a 1 ms fade-in; a 10 ms lead of silence goes ahead of the first period, so the first cycles
//!   are whole;
//! - keeps the latency bounded: the FIFO never holds more than two of iOS's input cycles (measured from the demand
//!   rate, 10..100 ms); older frames are read away first. A slow reader in iOS costs dropped frames, never delay.

use std::ffi::CString;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use onebridges::audio::AudioBackend;
use xh_core::{loge, logi};

pub const PCM_FIFO: &str = "mic-pcm.fifo";
pub const DEMAND_FIFO: &str = "mic-demand.fifo";

const RATE: u32 = 48_000;
/// One helper period (aaudio_helper.rs IN_PERIOD): 5 ms.
const PERIOD: usize = 240;
/// Bytes per stereo S16 frame in the PCM FIFO.
const FRAME_BYTES: usize = 4;
/// Silence ahead of the first period of a recording.
const LEAD_FRAMES: usize = 480;
/// Fade-in at the start of a recording (iDroid: 48 frames).
const FADE_FRAMES: u32 = 48;
/// No request for this long: iOS stopped its input. iDroid's 200 ms.
const IDLE: Duration = Duration::from_millis(200);
/// The latency bound: two input cycles, at least 10 ms, at most 100 ms.
const MIN_BACKLOG_FRAMES: usize = 480;
const MAX_BACKLOG_FRAMES: usize = 4800;
/// A capture that failed to start is retried on a request this long after.
const RETRY: Duration = Duration::from_secs(1);

/// The default headroom: iDroid's MicLink divides by 8 (-18 dB) because the guest applies its own input gain.
pub const DEFAULT_HEADROOM_DB: f32 = 18.0;

/// Spawn a helper and request preparation of a stopped input. The helper opens the device asynchronously.
pub type OpenBackend = Box<dyn FnMut() -> Option<Arc<dyn AudioBackend>> + Send>;

fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_encoded_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

/// Ours, a FIFO, 0600, one link: what ikernel's `open_microphone` checks too.
fn private_fifo(st: &libc::stat) -> bool {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    st.st_mode & libc::S_IFMT == libc::S_IFIFO && st.st_uid == uid && st.st_mode & 0o7777 == 0o600 && st.st_nlink == 1
}

/// Makes both FIFOs in `dir` (the parent of `ikernel-root`). Before ikernel starts: the driver looks once.
pub fn prepare(dir: &Path) -> io::Result<()> {
    for name in [PCM_FIFO, DEMAND_FIFO] {
        let p = cpath(&dir.join(name))?;
        // SAFETY: a valid path.
        if unsafe { libc::mkfifo(p.as_ptr(), 0o600) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EEXIST) {
                remove(dir);
                return Err(e);
            }
        }
        // mkfifo honours the umask; set the mode the kernel checks.
        // SAFETY: a valid path.
        unsafe { libc::chmod(p.as_ptr(), 0o600) };
        // SAFETY: zeroed stat filled by lstat.
        let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
        // SAFETY: a valid path and stat buffer.
        if unsafe { libc::lstat(p.as_ptr(), &mut st) } != 0 || !private_fifo(&st) {
            remove(dir);
            return Err(io::Error::from_raw_os_error(libc::EACCES));
        }
    }
    Ok(())
}

/// Removes our FIFOs from `dir` (only FIFOs we own).
pub fn remove(dir: &Path) {
    for name in [PCM_FIFO, DEMAND_FIFO] {
        let Ok(p) = cpath(&dir.join(name)) else { continue };
        // SAFETY: zeroed stat filled by lstat.
        let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
        // SAFETY: a valid path and stat buffer.
        if unsafe { libc::lstat(p.as_ptr(), &mut st) } == 0 && st.st_mode & libc::S_IFMT == libc::S_IFIFO {
            // SAFETY: a valid path.
            unsafe { libc::unlink(p.as_ptr()) };
        }
    }
}

/// Opens one FIFO read-write (we stay its reader and writer, so neither end ever sees EOF), non-blocking.
fn open_fifo(p: &Path) -> io::Result<OwnedFd> {
    let c = cpath(p)?;
    // SAFETY: a valid path.
    let fd = unsafe { libc::open(c.as_ptr(), libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh descriptor.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: zeroed stat filled by fstat.
    let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
    // SAFETY: an open descriptor and a stat buffer.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 || !private_fifo(&st) {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }
    Ok(fd)
}

/// Drain a nonblocking FIFO. New requests must not keep this worker from handling STOP.
fn drain(fd: RawFd, buf: &mut [u8]) -> usize {
    let mut pending = buf.len();
    let mut total = 0;
    while total < pending {
        let take = (pending - total).min(buf.len());
        // SAFETY: a valid buffer of at least `take` bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), take) };
        if n <= 0 {
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        total += n as usize;
        if (n as usize) < take {
            break;
        }
        // Snapshot the remainder only for a full first read. Normal demand takes one syscall.
        if total == buf.len() {
            pending += queued(fd);
        }
    }
    total
}

/// Bytes queued in a FIFO.
fn queued(fd: RawFd) -> usize {
    let mut n: libc::c_int = 0;
    // SAFETY: FIONREAD writes one int.
    if unsafe { libc::ioctl(fd, libc::FIONREAD as _, &mut n) } != 0 {
        return 0;
    }
    n.max(0) as usize
}

/// The PCM writer: mono periods in, stereo S16LE out, with the lead, the fade and the latency bound.
pub struct Writer {
    gain: f32,
    faded: u32,
    lead: bool,
    stereo: Vec<u8>,
    /// Frames written to the FIFO, read away (older than the bound) and lost to a full FIFO.
    pub written: u64,
    pub trimmed: u64,
    pub lost: u64,
}

impl Writer {
    pub fn new(headroom_db: f32) -> Self {
        let gain = 10f32.powf(-headroom_db.clamp(0.0, 60.0) / 20.0);
        Self {
            gain,
            faded: 0,
            lead: true,
            stereo: Vec::with_capacity((LEAD_FRAMES + PERIOD) * FRAME_BYTES),
            written: 0,
            trimmed: 0,
            lost: 0,
        }
    }

    /// A new recording: lead and fade again.
    pub fn restart(&mut self) {
        self.faded = 0;
        self.lead = true;
    }

    /// Fills `self.stereo` from `mono`.
    fn convert(&mut self, mono: &[i16]) {
        self.stereo.clear();
        if self.lead {
            self.stereo.resize(LEAD_FRAMES * FRAME_BYTES, 0);
        }
        for &s in mono {
            let mut v = f32::from(s) * self.gain;
            if self.faded < FADE_FRAMES {
                v = v * self.faded as f32 / FADE_FRAMES as f32;
                self.faded += 1;
            }
            let b = (v.round().clamp(-32768.0, 32767.0) as i16).to_le_bytes();
            self.stereo.extend_from_slice(&[b[0], b[1], b[0], b[1]]);
        }
    }

    /// Writes `mono` into the FIFO (`fd`, which we also read), keeping at most `bound` frames queued.
    pub fn push(&mut self, fd: RawFd, mono: &[i16], bound: usize, scratch: &mut [u8]) {
        if mono.is_empty() {
            return;
        }
        self.convert(mono);
        let new = self.stereo.len();
        let have = queued(fd);
        let limit = bound.max(MIN_BACKLOG_FRAMES).max(new / FRAME_BYTES) * FRAME_BYTES;
        if have + new > limit {
            // Oldest first. Every write and every read is whole frames, so the FIFO stays frame-aligned.
            let mut away = (have + new - limit).min(have) / FRAME_BYTES * FRAME_BYTES;
            while away > 0 {
                let take = away.min(scratch.len() / FRAME_BYTES * FRAME_BYTES);
                // SAFETY: a valid buffer of at least `take` bytes.
                let n = unsafe { libc::read(fd, scratch.as_mut_ptr().cast(), take) };
                if n <= 0 {
                    break;
                }
                self.trimmed += n as u64 / FRAME_BYTES as u64;
                away -= (n as usize).min(away);
            }
        }
        // SAFETY: a valid buffer; non-blocking; at most 2880 bytes, below PIPE_BUF: whole or nothing.
        let n = unsafe { libc::write(fd, self.stereo.as_ptr().cast(), new) };
        if n == new as isize {
            self.written += (new / FRAME_BYTES) as u64;
            self.lead = false;
        } else {
            self.lost += (new / FRAME_BYTES) as u64;
        }
    }
}

/// iOS's input cycle, from the requests: frames per request over the recording so far.
#[derive(Default)]
struct Cycle {
    since: Option<Instant>,
    requests: u64,
}

impl Cycle {
    fn add(&mut self, now: Instant, n: usize) {
        if self.since.is_none() {
            self.since = Some(now);
            return; // the first batch marks the start
        }
        self.requests += n as u64;
    }

    fn frames(&self, now: Instant) -> Option<usize> {
        let since = self.since?;
        if self.requests < 4 {
            return None;
        }
        Some((now.duration_since(since).as_secs_f64() * f64::from(RATE) / self.requests as f64) as usize)
    }

    /// The latency bound: two cycles, 10..100 ms.
    fn bound(&self, now: Instant) -> usize {
        self.frames(now).map_or(2 * 1024, |f| 2 * f).clamp(MIN_BACKLOG_FRAMES, MAX_BACKLOG_FRAMES)
    }
}

/// The running link.
pub struct MicLink {
    dir: PathBuf,
    stop: std::fs::File,
    stopped: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MicLink {
    /// Make the FIFOs in `dir` and start the worker. Only the worker calls `open`.
    pub fn start(dir: PathBuf, headroom_db: f32, open: OpenBackend) -> Option<Self> {
        if let Err(e) = prepare(&dir) {
            loge!("ikernel: mic: off: cannot make the FIFOs in {}: {}", dir.display(), e);
            return None;
        }
        let pcm = open_fifo(&dir.join(PCM_FIFO));
        let demand = open_fifo(&dir.join(DEMAND_FIFO));
        let (pcm, demand) = match (pcm, demand) {
            (Ok(p), Ok(d)) => (p, d),
            (Err(e), _) | (_, Err(e)) => {
                loge!("ikernel: mic: off: {}: {}", dir.display(), e);
                remove(&dir);
                return None;
            }
        };
        // The guest can post its very first request the moment start returns. Flush any previous session
        // synchronously, before handing the descriptors to the worker, never after opening the helper.
        let mut stale = [0u8; 4096];
        drain(demand.as_raw_fd(), &mut stale);
        drain(pcm.as_raw_fd(), &mut stale);
        // SAFETY: a non-blocking eventfd for stop.
        let efd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if efd < 0 {
            remove(&dir);
            return None;
        }
        // SAFETY: a fresh descriptor.
        let stop = unsafe { OwnedFd::from_raw_fd(efd) };
        let Ok(stop_rx) = stop.try_clone() else {
            remove(&dir);
            return None;
        };
        let stopped = Arc::new(AtomicBool::new(false));
        let stopped_t = stopped.clone();
        logi!(
            "ikernel: mic: on: {} and {} in {} (headroom {:.0} dB)",
            PCM_FIFO,
            DEMAND_FIFO,
            dir.display(),
            headroom_db
        );
        let Ok(thread) = std::thread::Builder::new()
            .name("xh-ik-mic".into())
            .spawn(move || serve(pcm, demand, stop_rx, stopped_t, headroom_db, open))
        else {
            remove(&dir);
            return None;
        };
        Some(Self { dir, stop: stop.into(), stopped, thread: Some(thread) })
    }

    pub fn stop(&mut self) {
        let Some(thread) = self.thread.take() else { return };
        self.stopped.store(true, Ordering::Release);
        // Wake the idle poll, retrying an interrupted eventfd write.
        let _ = self.stop.write_all(&1u64.to_ne_bytes());
        let _ = thread.join();
        remove(&self.dir);
    }
}

impl Drop for MicLink {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wait_readable(fds: &mut [libc::pollfd], timeout_ms: i32) -> bool {
    // SAFETY: valid pollfds.
    let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
    r > 0
}

struct Recording {
    backend: Arc<dyn AudioBackend>,
    started: Instant,
    last: Instant,
    cycle: Cycle,
    empty: u64,
}

/// Consume the prepared helper for one recording. If it died while idle, retry this same demand
/// once on a fresh helper after dropping the old socket.
fn start_capture(
    prepared: Option<Arc<dyn AudioBackend>>,
    open: &mut OpenBackend,
    stopped: &AtomicBool,
) -> Result<Arc<dyn AudioBackend>, i32> {
    if let Some(b) = prepared {
        if stopped.load(Ordering::Acquire) {
            return Err(libc::ECANCELED);
        }
        match b.start(false, RATE, 1) {
            Ok(()) => return Ok(b),
            Err(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN) => {}
            Err(e) => return Err(e),
        }
    }
    if stopped.load(Ordering::Acquire) {
        return Err(libc::ECANCELED);
    }
    let b = open().ok_or(libc::ENODEV)?;
    if stopped.load(Ordering::Acquire) {
        return Err(libc::ECANCELED);
    }
    b.start(false, RATE, 1)?;
    Ok(b)
}

fn serve(
    pcm: OwnedFd,
    demand: OwnedFd,
    stop: OwnedFd,
    stopped: Arc<AtomicBool>,
    headroom_db: f32,
    mut open: OpenBackend,
) {
    let mut requests = vec![0u8; 4096];
    let mut scratch = vec![0u8; 16 * 1024];
    let mut mono = [0i16; PERIOD];
    let mut writer = Writer::new(headroom_db);
    // On the S24 Ultra the shared input took 5.0–5.2 s to open. A short memo can end before that.
    // Prepare once while iOS boots. The worker still sends START only in response to demand.
    let mut prepared = if stopped.load(Ordering::Acquire) { None } else { open() };
    let mut rec: Option<Recording> = None;
    let mut failed_at: Option<Instant> = None;
    while !stopped.load(Ordering::Acquire) {
        if rec.is_none() {
            // Idle: wait for a request or stop, no timer.
            let mut fds = [
                libc::pollfd { fd: demand.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: stop.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            if !wait_readable(&mut fds, -1) {
                continue;
            }
            if fds[1].revents != 0 || stopped.load(Ordering::Acquire) {
                break;
            }
            let n = drain(demand.as_raw_fd(), &mut requests);
            let now = Instant::now();
            if n == 0 || failed_at.is_some_and(|t| now.duration_since(t) < RETRY) {
                continue;
            }
            drain(pcm.as_raw_fd(), &mut scratch);
            let t0 = Instant::now();
            let b = match start_capture(prepared.take(), &mut open, &stopped) {
                Ok(b) => b,
                Err(_) if stopped.load(Ordering::Acquire) => break,
                Err(e) => {
                    loge!("ikernel: mic: cannot start the capture: errno {}", e);
                    failed_at = Some(now);
                    continue;
                }
            };
            failed_at = None;
            writer.restart();
            let mut cycle = Cycle::default();
            cycle.add(now, n);
            logi!("ikernel: mic: iOS started recording: capture asked in {} ms", t0.elapsed().as_millis());
            rec = Some(Recording { backend: b, started: now, last: now, cycle, empty: 0 });
            continue;
        }
        let r = rec.as_mut().expect("recording");
        let got = r.backend.read(&mut mono); // up to 100 ms
        let now = Instant::now();
        let stopping = stopped.load(Ordering::Acquire);
        // A failed read ends this helper. Let a pending request start its replacement.
        if got >= 0 && !stopping {
            let n = drain(demand.as_raw_fd(), &mut requests);
            if n > 0 {
                r.last = now;
                r.cycle.add(now, n);
            }
        }
        if got == 0 {
            r.empty += 1;
        } else if got < 0 {
            loge!("ikernel: mic: the capture helper is gone (errno {})", -got);
            // A rejected asynchronous START can surface as the first read error. Apply the
            // same backoff as a failed START instead of spawning a helper every input cycle.
            if writer.written == 0 {
                failed_at = Some(now);
            }
        }
        if got < 0 || stopping || now.duration_since(r.last) >= IDLE {
            let r = rec.take().expect("recording");
            // DigitalMic writes a request and immediately reads PCM. Waiting for the next request to
            // flush the queue leaks the tail of this memo into its successor's first input cycle.
            drain(pcm.as_raw_fd(), &mut scratch);
            if r.backend.stop(false).is_ok() && got >= 0 && !stopping {
                prepared = Some(r.backend);
            }
            logi!(
                "ikernel: mic: recording ended after {:.1} s: {} frames to iOS, {} read away (latency bound {} frames, \
                 iOS cycle {} frames), {} lost to a full FIFO, {} empty helper reads",
                now.duration_since(r.started).as_secs_f32(),
                writer.written,
                writer.trimmed,
                r.cycle.bound(now),
                r.cycle.frames(now).unwrap_or(0),
                writer.lost,
                r.empty
            );
            writer.written = 0;
            writer.trimmed = 0;
            writer.lost = 0;
            if stopping {
                break;
            }
        } else if got > 0 {
            writer.push(pcm.as_raw_fd(), &mono[..got as usize], r.cycle.bound(now), &mut scratch);
        }
    }
    drain(pcm.as_raw_fd(), &mut scratch);
    drain(demand.as_raw_fd(), &mut requests);
    if let Some(r) = rec.take() {
        let _ = r.backend.stop(false);
    }
    logi!("ikernel: mic: stopped");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;
    use std::sync::{mpsc, Mutex};

    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("oneios-ik-mic-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    const WAIT: Duration = Duration::from_secs(3);

    #[derive(Debug, PartialEq, Eq)]
    enum Event {
        Prepared,
        Start,
        Stop,
        Closed,
    }

    struct FakeMic {
        events: mpsc::Sender<Event>,
        input: Mutex<mpsc::Receiver<Result<i16, i32>>>,
        active: AtomicBool,
        start: Result<(), i32>,
        stop: Result<(), i32>,
    }

    struct Capture {
        events: mpsc::Receiver<Event>,
        input: mpsc::Sender<Result<i16, i32>>,
    }

    impl Capture {
        fn expect(&self, event: Event) {
            assert_eq!(self.events.recv_timeout(WAIT).unwrap(), event);
        }
    }

    fn fake_mic() -> (FakeMic, Capture) {
        let (events, rx) = mpsc::channel();
        let (tx, input) = mpsc::channel();
        (
            FakeMic { events, input: Mutex::new(input), active: AtomicBool::new(false), start: Ok(()), stop: Ok(()) },
            Capture { events: rx, input: tx },
        )
    }

    fn helpers<const N: usize>(mics: [FakeMic; N]) -> OpenBackend {
        let mut mics = mics.into_iter();
        Box::new(move || {
            assert_eq!(std::thread::current().name(), Some("xh-ik-mic"));
            let mic = mics.next().expect("unexpected helper spawn");
            let _ = mic.events.send(Event::Prepared);
            Some(Arc::new(mic))
        })
    }

    impl Drop for FakeMic {
        fn drop(&mut self) {
            let _ = self.events.send(Event::Closed);
        }
    }

    impl AudioBackend for FakeMic {
        fn start(&self, output: bool, rate: u32, channels: u32) -> Result<(), i32> {
            assert!(!output);
            assert_eq!((rate, channels), (48_000, 1));
            assert!(!self.active.swap(self.start.is_ok(), Ordering::SeqCst));
            let _ = self.events.send(Event::Start);
            self.start
        }
        fn stop(&self, output: bool) -> Result<(), i32> {
            assert!(!output);
            assert!(self.active.swap(false, Ordering::SeqCst));
            let _ = self.events.send(Event::Stop);
            self.stop
        }
        fn write(&self, _: &[i16]) -> usize {
            panic!("microphone only");
        }
        fn read(&self, pcm: &mut [i16]) -> i32 {
            assert!(self.active.load(Ordering::SeqCst), "capture without demand");
            match self.input.lock().unwrap().recv_timeout(Duration::from_millis(50)) {
                Ok(Ok(sample)) => {
                    pcm.fill(sample);
                    pcm.len() as i32
                }
                Ok(Err(errno)) => -errno,
                Err(mpsc::RecvTimeoutError::Timeout) => 0,
                Err(mpsc::RecvTimeoutError::Disconnected) => -libc::EPIPE,
            }
        }
    }

    fn request(demand: &OwnedFd) {
        // SAFETY: one byte, as written by DigitalMic.
        assert_eq!(unsafe { libc::write(demand.as_raw_fd(), b"R".as_ptr().cast(), 1) }, 1);
    }

    fn wait_for_pcm(pcm: &OwnedFd) {
        let mut fds = [libc::pollfd { fd: pcm.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        assert!(wait_readable(&mut fds, WAIT.as_millis() as i32));
        assert_ne!(fds[0].revents & libc::POLLIN, 0);
    }

    fn first_period(pcm: &OwnedFd, capture: &Capture, sample: i16) {
        capture.expect(Event::Start);
        capture.input.send(Ok(sample)).unwrap();
        wait_for_pcm(pcm);
        let mut data = [0u8; (LEAD_FRAMES + PERIOD) * FRAME_BYTES];
        assert_eq!(drain(pcm.as_raw_fd(), &mut data), data.len());
        assert!(data[..LEAD_FRAMES * FRAME_BYTES].iter().all(|&b| b == 0));
        assert_eq!(i16::from_le_bytes(data[data.len() - 2..].try_into().unwrap()), sample);
    }

    fn guest_open(dir: &Path, name: &str, flags: i32) -> OwnedFd {
        let c = cpath(&dir.join(name)).unwrap();
        // SAFETY: a valid path.
        let fd = unsafe { libc::open(c.as_ptr(), flags | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        assert!(fd >= 0, "{name}: {}", io::Error::last_os_error());
        // SAFETY: fresh.
        unsafe { OwnedFd::from_raw_fd(fd) }
    }

    #[test]
    fn prepare_makes_private_fifos_and_remove_takes_them() {
        let dir = temp_dir("prep");
        prepare(&dir).unwrap();
        for name in [PCM_FIFO, DEMAND_FIFO] {
            let c = cpath(&dir.join(name)).unwrap();
            // SAFETY: zeroed stat.
            let mut st = unsafe { std::mem::zeroed::<libc::stat>() };
            // SAFETY: valid path and buffer.
            assert_eq!(unsafe { libc::lstat(c.as_ptr(), &mut st) }, 0);
            assert!(private_fifo(&st), "{name}");
        }
        prepare(&dir).unwrap(); // again: they exist, still fine
        remove(&dir);
        assert!(!dir.join(PCM_FIFO).exists() && !dir.join(DEMAND_FIFO).exists());
        // A regular file in the FIFO's place is refused, not used.
        std::fs::write(dir.join(PCM_FIFO), b"x").unwrap();
        assert!(prepare(&dir).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writer_doubles_to_stereo_with_lead_fade_and_headroom() {
        let dir = temp_dir("writer");
        prepare(&dir).unwrap();
        let fd = open_fifo(&dir.join(PCM_FIFO)).unwrap();
        let mut w = Writer::new(DEFAULT_HEADROOM_DB);
        let mut scratch = vec![0u8; 4096];
        w.push(fd.as_raw_fd(), &[16000; PERIOD], MAX_BACKLOG_FRAMES, &mut scratch);
        let mut out = vec![0u8; 64 * 1024];
        let n = drain(fd.as_raw_fd(), &mut out);
        assert_eq!(n, (LEAD_FRAMES + PERIOD) * FRAME_BYTES);
        let frames: Vec<(i16, i16)> = out[..n]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| (i16::from_le_bytes([c[0], c[1]]), i16::from_le_bytes([c[2], c[3]])))
            .collect();
        assert!(frames[..LEAD_FRAMES].iter().all(|&f| f == (0, 0)), "10 ms lead of silence");
        assert!(frames.iter().all(|&(l, r)| l == r), "mono doubled");
        assert_eq!(frames[LEAD_FRAMES].0, 0, "fade starts at 0");
        let full = (16000.0 * 10f32.powf(-18.0 / 20.0)).round() as i16;
        assert_eq!(frames.last().unwrap().0, full, "-18 dB after the fade");
        // The next period has no lead.
        w.push(fd.as_raw_fd(), &[16000; PERIOD], MAX_BACKLOG_FRAMES, &mut scratch);
        assert_eq!(drain(fd.as_raw_fd(), &mut out), PERIOD * FRAME_BYTES);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn writer_bounds_latency_by_reading_the_oldest_away() {
        let dir = temp_dir("bound");
        prepare(&dir).unwrap();
        let fd = open_fifo(&dir.join(PCM_FIFO)).unwrap();
        let mut w = Writer::new(0.0);
        let mut scratch = vec![0u8; 4096];
        // Nobody reads for 1 s: 200 periods.
        for i in 0..200 {
            w.push(fd.as_raw_fd(), &[i as i16 + 1; PERIOD], 960, &mut scratch);
        }
        let q = queued(fd.as_raw_fd());
        assert!(q <= 960 * FRAME_BYTES, "queued {q} bytes, bound 960 frames");
        assert_eq!(q % FRAME_BYTES, 0);
        assert_eq!(w.lost, 0);
        assert!(w.trimmed > 0);
        // What is left is the newest: the last period's value at the end.
        let mut out = vec![0u8; 64 * 1024];
        let n = drain(fd.as_raw_fd(), &mut out);
        assert_eq!(i16::from_le_bytes([out[n - 2], out[n - 1]]), 200);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cycle_bound_follows_the_request_rate() {
        let t0 = Instant::now();
        let mut c = Cycle::default();
        assert_eq!(c.bound(t0), 2048);
        c.add(t0, 1);
        // 10 requests in 100 ms: a 10 ms cycle (480 frames), bound 960.
        c.add(t0 + Duration::from_millis(100), 10);
        assert_eq!(c.frames(t0 + Duration::from_millis(100)), Some(480));
        assert_eq!(c.bound(t0 + Duration::from_millis(100)), 960);
        // A very slow reader is capped at 100 ms.
        let mut slow = Cycle::default();
        slow.add(t0, 1);
        slow.add(t0 + Duration::from_secs(4), 4);
        assert_eq!(slow.bound(t0 + Duration::from_secs(4)), MAX_BACKLOG_FRAMES);
    }

    #[test]
    fn prepare_is_early_and_stopped_and_a_single_request_during_startup_survives() {
        let dir = temp_dir("early");
        prepare(&dir).unwrap();
        // Stale descriptors held open by the previous session must not trigger capture.
        let demand = guest_open(&dir, DEMAND_FIFO, libc::O_RDWR);
        let pcm = open_fifo(&dir.join(PCM_FIFO)).unwrap();
        request(&demand);
        // SAFETY: an older stereo frame waiting in the PCM FIFO.
        assert_eq!(unsafe { libc::write(pcm.as_raw_fd(), [7u8; 4].as_ptr().cast(), 4) }, 4);
        let (mic, capture) = fake_mic();
        let mut open = helpers([mic]);
        let (resume, gate) = mpsc::channel();
        let mut link = MicLink::start(
            dir.clone(),
            0.0,
            Box::new(move || {
                let backend = open();
                gate.recv_timeout(WAIT).unwrap();
                backend
            }),
        )
        .unwrap();
        capture.expect(Event::Prepared);
        assert_eq!(queued(demand.as_raw_fd()), 0);
        assert_eq!(queued(pcm.as_raw_fd()), 0);
        request(&demand);
        resume.send(()).unwrap();
        first_period(&pcm, &capture, 8000);
        link.stop();
        capture.expect(Event::Stop);
        capture.expect(Event::Closed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn short_memos_reuse_one_helper_and_leave_no_audio_for_the_next_read() {
        let dir = temp_dir("memo");
        let (mic, capture) = fake_mic();
        let mut link = MicLink::start(dir.clone(), 0.0, helpers([mic])).unwrap();
        let pcm = guest_open(&dir, PCM_FIFO, libc::O_RDONLY);
        let demand = guest_open(&dir, DEMAND_FIFO, libc::O_RDWR);
        capture.expect(Event::Prepared);
        request(&demand);
        first_period(&pcm, &capture, 8000);
        // A second input cycle renews demand. Leave its tail unread until the idle cutoff.
        request(&demand);
        capture.input.send(Ok(7000)).unwrap();
        wait_for_pcm(&pcm);
        capture.expect(Event::Stop);
        assert_eq!(queued(pcm.as_raw_fd()), 0, "no stale PCM even before the next demand");
        request(&demand);
        first_period(&pcm, &capture, -8000);
        capture.input.send(Ok(3000)).unwrap();
        wait_for_pcm(&pcm);
        link.stop();
        capture.expect(Event::Stop);
        capture.expect(Event::Closed);
        assert_eq!(queued(pcm.as_raw_fd()), 0, "shutdown also discards queued audio");
        assert!(!dir.join(PCM_FIFO).exists() && !dir.join(DEMAND_FIFO).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn failed_start_read_or_stop_drops_the_helper_and_fresh_demand_can_recover() {
        let dir = temp_dir("recover");
        let (mut stale, a) = fake_mic();
        stale.start = Err(libc::EPIPE);
        let (dead, b) = fake_mic();
        let (mut broken_stop, c) = fake_mic();
        broken_stop.stop = Err(libc::EPIPE);
        let (healthy, d) = fake_mic();
        let mut link = MicLink::start(dir.clone(), 0.0, helpers([stale, dead, broken_stop, healthy])).unwrap();
        let pcm = guest_open(&dir, PCM_FIFO, libc::O_RDONLY);
        let demand = guest_open(&dir, DEMAND_FIFO, libc::O_RDWR);
        a.expect(Event::Prepared);
        request(&demand);
        a.expect(Event::Start);
        a.expect(Event::Closed);
        // No second demand is needed if the prepared helper exited while idle.
        b.expect(Event::Prepared);
        first_period(&pcm, &b, 2000);
        b.input.send(Err(libc::EPIPE)).unwrap();
        b.expect(Event::Stop);
        b.expect(Event::Closed);
        request(&demand);
        c.expect(Event::Prepared);
        first_period(&pcm, &c, 4000);
        c.expect(Event::Stop);
        c.expect(Event::Closed);
        request(&demand);
        d.expect(Event::Prepared);
        first_period(&pcm, &d, 6000);
        link.stop();
        d.expect(Event::Stop);
        d.expect(Event::Closed);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancellation_before_start_or_during_reopen_drops_the_stopped_input() {
        let (prepared, first) = fake_mic();
        let mut unexpected: OpenBackend = Box::new(|| panic!("should not reopen after shutdown"));
        let cancelled = AtomicBool::new(true);
        let result = start_capture(Some(Arc::new(prepared)), &mut unexpected, &cancelled);
        assert!(matches!(result, Err(libc::ECANCELED)));
        first.expect(Event::Closed);

        let (replacement, second) = fake_mic();
        let mut replacement = Some(replacement);
        let cancelled = Arc::new(AtomicBool::new(false));
        let during_open = cancelled.clone();
        let mut reopen: OpenBackend = Box::new(move || {
            during_open.store(true, Ordering::Release);
            Some(Arc::new(replacement.take().unwrap()))
        });
        let result = start_capture(None, &mut reopen, &cancelled);
        assert!(matches!(result, Err(libc::ECANCELED)));
        second.expect(Event::Closed);
    }

    #[test]
    fn idle_shutdown_never_starts_capture_and_replacement_serves_the_first_request() {
        let dir = temp_dir("restart");
        let (mic, capture) = fake_mic();
        let mut old = MicLink::start(dir.clone(), 0.0, helpers([mic])).unwrap();
        capture.expect(Event::Prepared);
        // The worker is parked on demand. Only its cancellation event can wake it.
        let (done, rx) = mpsc::channel();
        let join = std::thread::spawn(move || {
            old.stop();
            done.send(old).unwrap();
        });
        let stopped_old = rx.recv_timeout(WAIT).expect("idle cancellation must wake the worker");
        join.join().unwrap();
        capture.expect(Event::Closed); // no START, read or STOP on a stopped helper
        assert!(!dir.join(PCM_FIFO).exists() && !dir.join(DEMAND_FIFO).exists());
        let (next, recording) = fake_mic();
        let mut current = MicLink::start(dir.clone(), 0.0, helpers([next])).unwrap();
        drop(stopped_old);
        let pcm = guest_open(&dir, PCM_FIFO, libc::O_RDONLY);
        let demand = guest_open(&dir, DEMAND_FIFO, libc::O_RDWR);
        request(&demand);
        recording.expect(Event::Prepared);
        first_period(&pcm, &recording, 9000);
        current.stop();
        recording.expect(Event::Stop);
        recording.expect(Event::Closed);
        assert!(!dir.join(PCM_FIFO).exists() && !dir.join(DEMAND_FIFO).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
