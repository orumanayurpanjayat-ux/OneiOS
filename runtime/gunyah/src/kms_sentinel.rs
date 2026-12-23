// SPDX-License-Identifier: Apache-2.0
//! `oneios-gunyah kms-sentinel`: the display guard of the Galaxy S25 Gunyah session. A Rust port of the
//! `--kms-sentinel` mode of `oneos-ios-drm.c` from Cris's OneOS `ios/display` (crisazas/OneOS branch ios). Its VNC
//! viewer mode is not ported: the KMS session (`crosvm --kms-display`) scans out directly.
//!
//! 1. Holds an exclusive `flock` on the lock file, so only one KMS session owns `/dev/dri/card0`.
//! 2. One UI's composer turns the panel's CRTC off when it stops. The sentinel lights the CRTC again with a black dumb
//!    buffer (`SETCRTC`), corrects a Samsung LTPO panel that stays at a low refresh rate, and drops DRM master but keeps
//!    the descriptor, so crosvm's `DisplayKms` gets an active CRTC.
//! 3. Ends when Vol+ and Vol- are held together for 1.5 s (it runs `--stop-cmd` first), when the VM's process in
//!    `--pid-file` exits, or on SIGTERM/SIGINT. The session's way back then returns to One UI.

use onebridges::hw::keys::discover_key_devices;
use std::ffi::CString;
use std::fs;
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

const CHORD_HOLD: Duration = Duration::from_millis(1500);
const PID_CHECK: Duration = Duration::from_millis(500);
const EV_KEY: u16 = 1;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;

// The DRM uapi (include/uapi/drm/drm.h, drm_mode.h): the same layout on aarch64 and x86_64.
const DRM_MODE_CONNECTOR_DISPLAYPORT: u32 = 10;
const DRM_MODE_CONNECTOR_HDMIA: u32 = 11;
const DRM_MODE_CONNECTOR_HDMIB: u32 = 12;
const DRM_MODE_CONNECTOR_EDP: u32 = 14;
const DRM_MODE_CONNECTOR_VIRTUAL: u32 = 15;
const DRM_MODE_CONNECTOR_DSI: u32 = 16;
const DRM_MODE_CONNECTOR_WRITEBACK: u32 = 18;
const DRM_MODE_TYPE_PREFERRED: u32 = 1 << 3;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    type_: u32,
    name: [u8; 32],
}

impl ModeInfo {
    fn name(&self) -> String {
        let end = self.name.iter().position(|&b| b == 0).unwrap_or(self.name.len());
        String::from_utf8_lossy(&self.name[..end]).into_owned()
    }
}

#[repr(C)]
#[derive(Default)]
struct CardRes {
    fb_id_ptr: u64,
    crtc_id_ptr: u64,
    connector_id_ptr: u64,
    encoder_id_ptr: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

#[repr(C)]
#[derive(Default)]
struct GetConnector {
    encoders_ptr: u64,
    modes_ptr: u64,
    props_ptr: u64,
    prop_values_ptr: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Default)]
struct GetEncoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

#[repr(C)]
#[derive(Default)]
struct CreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

#[repr(C)]
#[derive(Default)]
struct FbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

#[repr(C)]
#[derive(Default)]
struct Crtc {
    set_connectors_ptr: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | ((b'd' as u32) << 8) | nr) as libc::c_ulong
}
const fn iowr(nr: u32, size: usize) -> libc::c_ulong {
    ioc(3, nr, size)
}
const SET_MASTER: libc::c_ulong = ioc(0, 0x1e, 0);
const DROP_MASTER: libc::c_ulong = ioc(0, 0x1f, 0);
const GETRESOURCES: libc::c_ulong = iowr(0xa0, mem::size_of::<CardRes>());
const SETCRTC: libc::c_ulong = iowr(0xa2, mem::size_of::<Crtc>());
const GETENCODER: libc::c_ulong = iowr(0xa6, mem::size_of::<GetEncoder>());
const GETCONNECTOR: libc::c_ulong = iowr(0xa7, mem::size_of::<GetConnector>());
const ADDFB: libc::c_ulong = iowr(0xae, mem::size_of::<FbCmd>());
const RMFB: libc::c_ulong = iowr(0xaf, mem::size_of::<u32>());
const CREATE_DUMB: libc::c_ulong = iowr(0xb2, mem::size_of::<CreateDumb>());
const DESTROY_DUMB: libc::c_ulong = iowr(0xb4, mem::size_of::<u32>());

fn xioctl<T>(fd: RawFd, req: libc::c_ulong, arg: *mut T) -> io::Result<()> {
    loop {
        // SAFETY: every caller passes the uapi struct that REQ encodes, or null for a request without one.
        let r = unsafe { libc::ioctl(fd, req as _, arg) };
        if r == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::EINTR) {
            return Err(e);
        }
    }
}

fn connector_priority(kind: u32) -> i32 {
    match kind {
        DRM_MODE_CONNECTOR_DISPLAYPORT => 100,
        DRM_MODE_CONNECTOR_HDMIA => 95,
        DRM_MODE_CONNECTOR_HDMIB => 90,
        DRM_MODE_CONNECTOR_EDP => 80,
        DRM_MODE_CONNECTOR_DSI => 50,
        _ => 10,
    }
}

/// One black dumb buffer and its framebuffer.
struct Buffer {
    handle: u32,
    fb_id: u32,
}

/// The card, held without DRM master after [`Card::light`], until drop.
struct Card {
    fd: OwnedFd,
    buffers: Vec<Buffer>,
}

impl Drop for Card {
    fn drop(&mut self) {
        let fd = self.fd.as_raw_fd();
        for b in &mut self.buffers {
            let _ = xioctl(fd, RMFB, &mut b.fb_id);
            let _ = xioctl(fd, DESTROY_DUMB, &mut b.handle);
        }
        let _ = xioctl(fd, DROP_MASTER, std::ptr::null_mut::<u8>());
    }
}

/// The best connected output: (connector, CRTC, preferred mode, another rate of the same size).
fn pick_output(fd: RawFd) -> io::Result<(u32, u32, ModeInfo, Option<ModeInfo>)> {
    let mut res = CardRes::default();
    xioctl(fd, GETRESOURCES, &mut res)?;
    let mut conns = vec![0u32; res.count_connectors.max(1) as usize];
    let mut crtcs = vec![0u32; res.count_crtcs.max(1) as usize];
    let mut encs = vec![0u32; res.count_encoders.max(1) as usize];
    let mut fbs = vec![0u32; res.count_fbs.max(1) as usize];
    res.connector_id_ptr = conns.as_mut_ptr() as u64;
    res.crtc_id_ptr = crtcs.as_mut_ptr() as u64;
    res.encoder_id_ptr = encs.as_mut_ptr() as u64;
    res.fb_id_ptr = fbs.as_mut_ptr() as u64;
    res.count_connectors = res.count_connectors.min(conns.len() as u32);
    res.count_crtcs = res.count_crtcs.min(crtcs.len() as u32);
    res.count_encoders = res.count_encoders.min(encs.len() as u32);
    res.count_fbs = res.count_fbs.min(fbs.len() as u32);
    xioctl(fd, GETRESOURCES, &mut res)?;

    let mut best: Option<(i32, u32, u32, ModeInfo, Option<ModeInfo>)> = None;
    for &conn in conns.iter().take(res.count_connectors as usize) {
        let mut c = GetConnector { connector_id: conn, ..Default::default() };
        if xioctl(fd, GETCONNECTOR, &mut c).is_err() || c.connection != 1 || c.count_modes == 0 {
            continue;
        }
        if c.connector_type == DRM_MODE_CONNECTOR_VIRTUAL || c.connector_type == DRM_MODE_CONNECTOR_WRITEBACK {
            continue;
        }
        let mut modes = vec![ModeInfo::default(); c.count_modes as usize];
        let mut cencs = vec![0u32; c.count_encoders.max(1) as usize];
        let mut props = vec![0u32; c.count_props.max(1) as usize];
        let mut pvals = vec![0u64; c.count_props.max(1) as usize];
        c.modes_ptr = modes.as_mut_ptr() as u64;
        c.encoders_ptr = cencs.as_mut_ptr() as u64;
        c.props_ptr = props.as_mut_ptr() as u64;
        c.prop_values_ptr = pvals.as_mut_ptr() as u64;
        c.count_encoders = c.count_encoders.min(cencs.len() as u32);
        c.count_props = c.count_props.min(props.len() as u32);
        if xioctl(fd, GETCONNECTOR, &mut c).is_err() {
            continue;
        }
        modes.truncate(c.count_modes as usize);
        if modes.is_empty() {
            continue;
        }
        let mut crtc = 0;
        if c.encoder_id != 0 {
            let mut e = GetEncoder { encoder_id: c.encoder_id, ..Default::default() };
            if xioctl(fd, GETENCODER, &mut e).is_ok() {
                crtc = e.crtc_id;
            }
        }
        for &enc in cencs.iter().take(c.count_encoders as usize) {
            if crtc != 0 {
                break;
            }
            let mut e = GetEncoder { encoder_id: enc, ..Default::default() };
            if xioctl(fd, GETENCODER, &mut e).is_ok() {
                crtc = crtcs
                    .iter()
                    .take(res.count_crtcs as usize)
                    .enumerate()
                    .find(|(i, _)| *i < 32 && e.possible_crtcs & (1 << i) != 0)
                    .map_or(0, |(_, id)| *id);
            }
        }
        let prio = connector_priority(c.connector_type);
        if crtc == 0 || best.as_ref().is_some_and(|b| b.0 >= prio) {
            continue;
        }
        let mode = modes.iter().find(|m| m.type_ & DRM_MODE_TYPE_PREFERRED != 0).copied().unwrap_or(modes[0]);
        // Another refresh rate at the same size (60 Hz first), to bounce a Samsung LTPO panel's rate.
        let same_size =
            |m: &&ModeInfo| m.hdisplay == mode.hdisplay && m.vdisplay == mode.vdisplay && m.vrefresh != mode.vrefresh;
        let alt = modes.iter().filter(same_size).find(|m| m.vrefresh == 60).or_else(|| modes.iter().find(same_size));
        best = Some((prio, conn, crtc, mode, alt.copied()));
    }
    best.map(|(_, conn, crtc, mode, alt)| (conn, crtc, mode, alt))
        .ok_or_else(|| io::Error::other("no connected DRM connector with a CRTC"))
}

fn samsung_panel_vrr() -> Option<(i32, i32)> {
    let text = fs::read_to_string("/sys/class/lcd/panel/vrr").ok()?;
    let mut it = text.split_whitespace().map(|w| w.parse::<i32>().ok());
    let hz = it.next()??;
    Some((hz, it.next().flatten().unwrap_or(-1)))
}

impl Card {
    /// Opens DEV, lights the best output's CRTC with a black buffer, and drops DRM master.
    fn light(dev: &str) -> io::Result<Card> {
        let path = CString::new(dev).map_err(io::Error::other)?;
        // SAFETY: path ends with a NUL; the descriptor is owned below.
        let raw = unsafe { libc::open(path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
        if raw < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: raw is a new descriptor that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if let Err(e) = xioctl(raw, SET_MASTER, std::ptr::null_mut::<u8>()) {
            eprintln!("[kms-sentinel] SET_MASTER failed ({e}), continuing");
        }
        let (mut conn, crtc_id, mode, alt) = pick_output(raw)?;
        let mut card = Card { fd, buffers: Vec::new() };
        for _ in 0..2 {
            let mut dumb =
                CreateDumb { width: mode.hdisplay.into(), height: mode.vdisplay.into(), bpp: 32, ..Default::default() };
            xioctl(raw, CREATE_DUMB, &mut dumb)?;
            let mut fb = FbCmd {
                width: dumb.width,
                height: dumb.height,
                pitch: dumb.pitch,
                bpp: 32,
                depth: 24,
                handle: dumb.handle,
                ..Default::default()
            };
            if let Err(e) = xioctl(raw, ADDFB, &mut fb) {
                let mut h = dumb.handle;
                let _ = xioctl(raw, DESTROY_DUMB, &mut h);
                return Err(e);
            }
            // A new dumb buffer is zero-filled by the kernel: black.
            card.buffers.push(Buffer { handle: dumb.handle, fb_id: fb.fb_id });
        }
        let mut set = |fb_id: u32, m: ModeInfo| {
            let mut c = Crtc {
                set_connectors_ptr: &mut conn as *mut u32 as u64,
                count_connectors: 1,
                crtc_id,
                fb_id,
                mode_valid: 1,
                mode: m,
                ..Default::default()
            };
            xioctl(raw, SETCRTC, &mut c)
        };
        set(card.buffers[0].fb_id, mode)?;
        // A Samsung SM8750 LTPO panel skips its rate switch on the first SETCRTC after off, so it can stay at One
        // UI's last idle rate (often 30 Hz). Bounce through the other rate, then pin LFD so it stays at full rate.
        let mut vrr = samsung_panel_vrr();
        if let (Some((hz, hs)), Some(alt)) = (vrr, alt) {
            if hz > 0 && hz as u32 != mode.vrefresh {
                eprintln!(
                    "[kms-sentinel] panel at {hz} Hz (hs={hs}), want {} Hz: bouncing {} -> {}",
                    mode.vrefresh,
                    alt.name(),
                    mode.name()
                );
                let _ = set(card.buffers[1].fb_id, alt);
                std::thread::sleep(Duration::from_millis(50));
                let _ = set(card.buffers[0].fb_id, mode);
                std::thread::sleep(Duration::from_millis(50));
                vrr = samsung_panel_vrr();
            }
        }
        if let Some((hz, hs)) = vrr.filter(|v| v.0 > 0) {
            let _ = fs::write("/sys/class/lcd/panel/vrr_lfd", "client=disp scope=normal fix=1\n");
            eprintln!("[kms-sentinel] panel at {hz} Hz (hs={hs}), LFD fix=1");
        }
        xioctl(raw, DROP_MASTER, std::ptr::null_mut::<u8>())?;
        eprintln!(
            "[kms-sentinel] CRTC {crtc_id} lit on connector {conn} ({}x{}@{} Hz), DRM master released for crosvm",
            mode.hdisplay, mode.vdisplay, mode.vrefresh
        );
        Ok(card)
    }
}

fn usage() {
    eprintln!(
        "usage: oneios-gunyah kms-sentinel [--drm DEV] [--lock FILE] [--ready-file FILE] [--pid-file FILE] [--stop-cmd CMD]"
    );
}

fn pid_alive(pid: libc::pid_t) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    let r = unsafe { libc::kill(pid, 0) };
    r == 0 || io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

/// The subcommand: ARGS are the words after its name.
pub fn run(args: Vec<String>) -> i32 {
    let mut drm = "/dev/dri/card0".to_owned();
    let mut lock = "/data/local/tmp/crosvm-kms.lock".to_owned();
    let (mut ready, mut pid_file, mut stop_cmd) = (None, None, None);
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().filter(|v| !v.is_empty());
        match a.as_str() {
            "--drm" => drm = value().unwrap_or(drm),
            "--lock" => lock = value().unwrap_or(lock),
            "--ready-file" => ready = value(),
            "--pid-file" => pid_file = value(),
            "--stop-cmd" => stop_cmd = value(),
            "-h" | "--help" => {
                usage();
                return 0;
            }
            other => {
                eprintln!("[kms-sentinel] unknown argument: {other}");
                usage();
                return 2;
            }
        }
    }
    // SAFETY: the handlers only store to an atomic.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
    }

    let lock_fd = match fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("[kms-sentinel] open {lock}: {e}");
            return 1;
        }
    };
    // SAFETY: lock_fd is open for the whole function.
    if unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        eprintln!("[kms-sentinel] {lock} is held by another session: {}", io::Error::last_os_error());
        return 1;
    }

    let card = match Card::light(&drm) {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("[kms-sentinel] could not light the CRTC on {drm}: {e}");
            None
        }
    };
    if let Some(r) = &ready {
        let _ = fs::write(r, b"");
    }

    let keys = discover_key_devices();
    eprintln!(
        "[kms-sentinel] holding {lock} ({} key devices); hold Vol+ and Vol- 1.5 s to return to One UI",
        keys.len()
    );
    let (mut up, mut down) = (false, false);
    let mut chord: Option<Instant> = None;
    let mut last_pid_check = Instant::now() - PID_CHECK;
    let mut watched: libc::pid_t = 0;
    while !STOP.load(Ordering::SeqCst) {
        let mut fds: Vec<libc::pollfd> =
            keys.iter().map(|k| libc::pollfd { fd: k.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }).collect();
        // SAFETY: fds is a valid array of fds.len() entries.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, 100) };
        if rc < 0 && io::Error::last_os_error().raw_os_error() != Some(libc::EINTR) {
            break;
        }
        for p in fds.iter().filter(|p| p.revents & libc::POLLIN != 0) {
            let mut ev = [0u8; mem::size_of::<libc::input_event>()];
            // SAFETY: ev is a buffer of exactly one input_event.
            while unsafe { libc::read(p.fd, ev.as_mut_ptr().cast(), ev.len()) } == ev.len() as isize {
                // SAFETY: the kernel wrote a whole input_event; read_unaligned copies it out of the byte buffer.
                let e: libc::input_event = unsafe { std::ptr::read_unaligned(ev.as_ptr().cast()) };
                if e.type_ == EV_KEY && (e.code == KEY_VOLUMEUP || e.code == KEY_VOLUMEDOWN) {
                    if e.code == KEY_VOLUMEUP {
                        up = e.value != 0;
                    } else {
                        down = e.value != 0;
                    }
                    chord = (up && down).then(Instant::now);
                }
            }
        }
        if chord.is_some_and(|t| t.elapsed() >= CHORD_HOLD) {
            eprintln!("[kms-sentinel] Vol+ and Vol- held: stopping the VM and returning to One UI");
            if let Some(cmd) = &stop_cmd {
                let _ = std::process::Command::new("/system/bin/sh").arg("-c").arg(cmd).status();
            }
            for _ in 0..40 {
                if watched <= 0 || !pid_alive(watched) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            break;
        }
        if let Some(pf) = pid_file.as_ref().filter(|_| last_pid_check.elapsed() >= PID_CHECK) {
            last_pid_check = Instant::now();
            if watched <= 0 {
                watched =
                    fs::read_to_string(pf).ok().and_then(|s| s.trim().parse().ok()).filter(|p| *p > 1).unwrap_or(0);
            } else if !pid_alive(watched) {
                eprintln!("[kms-sentinel] the VM (pid {watched}) exited: returning to One UI");
                break;
            }
        }
    }
    drop(keys);
    drop(card);
    // SAFETY: lock_fd is still open.
    unsafe { libc::flock(lock_fd.as_raw_fd(), libc::LOCK_UN) };
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uapi_layouts_match_the_kernel() {
        assert_eq!(mem::size_of::<ModeInfo>(), 68);
        assert_eq!(mem::size_of::<CardRes>(), 64);
        assert_eq!(mem::size_of::<GetConnector>(), 80);
        assert_eq!(mem::size_of::<GetEncoder>(), 20);
        assert_eq!(mem::size_of::<CreateDumb>(), 32);
        assert_eq!(mem::size_of::<FbCmd>(), 28);
        assert_eq!(mem::size_of::<Crtc>(), 104);
        assert_eq!(SETCRTC, 0xc068_64a2);
        assert_eq!(GETCONNECTOR, 0xc050_64a7);
        assert_eq!(CREATE_DUMB, 0xc020_64b2);
        assert_eq!(DROP_MASTER, 0x641f);
    }

    #[test]
    fn external_outputs_win_over_the_panel() {
        assert!(connector_priority(DRM_MODE_CONNECTOR_DISPLAYPORT) > connector_priority(DRM_MODE_CONNECTOR_DSI));
        assert!(connector_priority(DRM_MODE_CONNECTOR_HDMIA) > connector_priority(DRM_MODE_CONNECTOR_EDP));
    }
}
