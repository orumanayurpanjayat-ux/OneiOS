// SPDX-License-Identifier: Apache-2.0
//! Non-grabbing Linux evdev side-button forwarder (`Vol+`, `Vol-`, `Power/Side`) for
//! `crosvm --input custom[path=...,config-path=...]`.
//!
//! Opens physical key evdev nodes strictly `O_RDONLY | O_NONBLOCK` without `EVIOCGRAB` so
//! `oneos-ios-drm --kms-sentinel` keeps seeing the `Vol+ + Vol- (1.5 s)` One UI escape chord.
//! Filters simultaneous `Vol+ + Vol-` chords (45 ms disambiguation window) so the escape chord
//! never spams iOS with volume changes, and invokes `on_power_key` (waking the Samsung touch IC)
//! immediately on `KEY_POWER` press.

use std::ffi::CString;
use std::fs;
use std::io::{self, Write};
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const SYN_REPORT: u16 = 0;

const KEY_MUTE: u16 = 113;
const KEY_VOLUMEDOWN: u16 = 114;
const KEY_VOLUMEUP: u16 = 115;
const KEY_POWER: u16 = 116;
const KEY_HOMEPAGE: u16 = 172;

const ABS_MT_POSITION_X: usize = 0x35;
const CHORD_WINDOW: Duration = Duration::from_millis(45);

#[repr(C)]
#[derive(Clone, Copy)]
struct LinuxInputEvent {
    tv_sec: libc::c_long,
    tv_usec: libc::c_long,
    type_: u16,
    code: u16,
    value: i32,
}

fn cap_has_bit(hex_words: &str, bit: usize) -> bool {
    let words: Vec<&str> = hex_words.split_whitespace().collect();
    let word_bits = mem::size_of::<libc::c_ulong>() * 8;
    let word_idx = bit / word_bits;
    let bit_in_word = bit % word_bits;
    if word_idx >= words.len() {
        return false;
    }
    // Linux sysfs prints bitmasks most-significant word first.
    let word_str = words[words.len() - 1 - word_idx];
    let Ok(val) = u64::from_str_radix(word_str, 16) else {
        return false;
    };
    (val & (1u64 << bit_in_word)) != 0
}

/// A side-key evdev node, opened read-only and never grabbed.
pub struct KeyDevice {
    pub name: String,
    pub path: PathBuf,
    pub fd: OwnedFd,
}

/// The evdev nodes with Vol+, Vol-, Power or Mute and no touch axes, opened `O_RDONLY | O_NONBLOCK` without a grab, so
/// One UI and the KMS sentinel (`oneios-gunyah kms-sentinel`) keep seeing the keys.
pub fn discover_key_devices() -> Vec<KeyDevice> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/input") else {
        return out;
    };
    let mut names: Vec<String> =
        entries.flatten().filter_map(|e| e.file_name().into_string().ok()).filter(|n| n.starts_with("event")).collect();
    names.sort();

    for ev_name in names {
        let base = Path::new("/sys/class/input").join(&ev_name).join("device");
        let Ok(key_caps) = fs::read_to_string(base.join("capabilities/key")) else {
            continue;
        };
        let has_side = cap_has_bit(&key_caps, KEY_VOLUMEUP as usize)
            || cap_has_bit(&key_caps, KEY_VOLUMEDOWN as usize)
            || cap_has_bit(&key_caps, KEY_POWER as usize)
            || cap_has_bit(&key_caps, KEY_MUTE as usize);
        if !has_side {
            continue;
        }
        // Skip touchscreens/touchpads even if they expose a stray key bit.
        if let Ok(abs_caps) = fs::read_to_string(base.join("capabilities/abs")) {
            if cap_has_bit(&abs_caps, ABS_MT_POSITION_X) {
                continue;
            }
        }
        let dev_path = PathBuf::from("/dev/input").join(&ev_name);
        let Ok(cpath) = CString::new(dev_path.as_os_str().as_encoded_bytes()) else {
            continue;
        };
        // SAFETY: the path is a NUL-terminated CString that lives for the call.
        let fd = unsafe { libc::open(cpath.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
        if fd < 0 {
            eprintln!("[hw-buttons] open {} failed: {}", dev_path.display(), io::Error::last_os_error());
            continue;
        }
        let dev_name = fs::read_to_string(base.join("name")).unwrap_or_default().trim().to_string();
        // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
        out.push(KeyDevice { name: dev_name, path: dev_path, fd: unsafe { OwnedFd::from_raw_fd(fd) } });
    }
    out
}

fn encode_virtio_ev(type_: u16, code: u16, value: i32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[0..2].copy_from_slice(&type_.to_le_bytes());
    b[2..4].copy_from_slice(&code.to_le_bytes());
    b[4..8].copy_from_slice(&value.to_le_bytes());
    b
}

fn send_key(client: &mut Option<UnixStream>, code: u16, value: i32) {
    let Some(stream) = client.as_mut() else {
        return;
    };
    let mut pkt = [0u8; 16];
    pkt[0..8].copy_from_slice(&encode_virtio_ev(EV_KEY, code, value));
    pkt[8..16].copy_from_slice(&encode_virtio_ev(EV_SYN, SYN_REPORT, 0));
    if let Err(e) = stream.write_all(&pkt) {
        if e.kind() != io::ErrorKind::WouldBlock {
            eprintln!("[hw-buttons] crosvm input client disconnected: {e}");
            *client = None;
        }
    }
}

struct ChordState {
    phys_up: bool,
    phys_down: bool,
    sent_up: bool,
    sent_down: bool,
    chord_active: bool,
    pending: Option<(u16, Instant)>,
}

impl ChordState {
    fn new() -> Self {
        Self { phys_up: false, phys_down: false, sent_up: false, sent_down: false, chord_active: false, pending: None }
    }

    fn on_volume(&mut self, client: &mut Option<UnixStream>, code: u16, pressed: bool) {
        if code == KEY_VOLUMEUP {
            self.phys_up = pressed;
        } else {
            self.phys_down = pressed;
        }

        if self.phys_up && self.phys_down {
            if !self.chord_active {
                eprintln!("[hw-buttons] Vol+ + Vol- chord suppressed (preserving One UI escape)");
            }
            self.chord_active = true;
            self.pending = None;
            if self.sent_up {
                send_key(client, KEY_VOLUMEUP, 0);
                self.sent_up = false;
            }
            if self.sent_down {
                send_key(client, KEY_VOLUMEDOWN, 0);
                self.sent_down = false;
            }
            return;
        }

        if self.chord_active {
            if !self.phys_up && !self.phys_down {
                self.chord_active = false;
            }
            return;
        }

        if pressed {
            self.pending = Some((code, Instant::now()));
        } else {
            if let Some((pcode, _)) = self.pending {
                if pcode == code {
                    // Quick tap released inside the 45 ms window without the other volume key.
                    self.pending = None;
                    send_key(client, code, 1);
                    send_key(client, code, 0);
                    return;
                }
            }
            if code == KEY_VOLUMEUP && self.sent_up {
                send_key(client, KEY_VOLUMEUP, 0);
                self.sent_up = false;
            } else if code == KEY_VOLUMEDOWN && self.sent_down {
                send_key(client, KEY_VOLUMEDOWN, 0);
                self.sent_down = false;
            }
        }
    }

    fn flush_pending(&mut self, client: &mut Option<UnixStream>) {
        let Some((code, since)) = self.pending else {
            return;
        };
        if since.elapsed() >= CHORD_WINDOW {
            self.pending = None;
            send_key(client, code, 1);
            if code == KEY_VOLUMEUP {
                self.sent_up = true;
            } else if code == KEY_VOLUMEDOWN {
                self.sent_down = true;
            }
        }
    }

    fn next_timeout_ms(&self) -> i32 {
        match self.pending {
            Some((_, since)) => {
                let rem = CHORD_WINDOW.saturating_sub(since.elapsed());
                rem.as_millis().clamp(1, 50) as i32
            }
            None => 250,
        }
    }
}

pub fn spawn(
    socket_path: PathBuf,
    stop: Arc<AtomicBool>,
    on_power_key: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<JoinHandle<()>> {
    let _ = fs::remove_file(&socket_path);
    let listener = UnixListener::bind(&socket_path)?;
    listener.set_nonblocking(true)?;

    let devices = discover_key_devices();
    let desc: Vec<String> = devices.iter().map(|d| format!("{} ({})", d.path.display(), d.name)).collect();
    eprintln!(
        "[hw-buttons] listening on {} with {} non-grabbed key device(s): [{}]",
        socket_path.display(),
        devices.len(),
        desc.join(", ")
    );

    let handle = thread::Builder::new().name("hw-buttons".to_string()).spawn(move || {
        let mut client: Option<UnixStream> = None;
        let mut chord = ChordState::new();
        let mut ev_buf = [LinuxInputEvent { tv_sec: 0, tv_usec: 0, type_: 0, code: 0, value: 0 }; 32];

        while !stop.load(Ordering::Relaxed) {
            let mut pfds = Vec::with_capacity(1 + devices.len());
            pfds.push(libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            for d in &devices {
                pfds.push(libc::pollfd { fd: d.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
            }

            let timeout = chord.next_timeout_ms();
            // SAFETY: the pollfd memory is live and the count passed matches it.
            let ret = unsafe { libc::poll(pfds.as_mut_ptr(), pfds.len() as libc::nfds_t, timeout) };
            if ret < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("[hw-buttons] poll error: {err}");
                break;
            }

            if (pfds[0].revents & libc::POLLIN) != 0 {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(true);
                        eprintln!("[hw-buttons] crosvm virtio-input connected");
                        client = Some(stream);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    Err(e) => eprintln!("[hw-buttons] accept error: {e}"),
                }
            }

            for (idx, dev) in devices.iter().enumerate() {
                if (pfds[1 + idx].revents & libc::POLLIN) == 0 {
                    continue;
                }
                loop {
                    // SAFETY: the descriptor is open, and the buffer is live and at least the length passed.
                    let n = unsafe {
                        libc::read(
                            dev.fd.as_raw_fd(),
                            ev_buf.as_mut_ptr() as *mut libc::c_void,
                            mem::size_of_val(&ev_buf),
                        )
                    };
                    if n <= 0 {
                        break;
                    }
                    let count = (n as usize) / mem::size_of::<LinuxInputEvent>();
                    for ev in &ev_buf[..count] {
                        if ev.type_ != EV_KEY || ev.value == 2 {
                            continue;
                        }
                        let pressed = ev.value != 0;
                        match ev.code {
                            KEY_VOLUMEUP | KEY_VOLUMEDOWN => {
                                chord.on_volume(&mut client, ev.code, pressed);
                            }
                            KEY_POWER => {
                                if pressed {
                                    on_power_key();
                                }
                                send_key(&mut client, KEY_POWER, if pressed { 1 } else { 0 });
                            }
                            KEY_MUTE | KEY_HOMEPAGE => {
                                send_key(&mut client, ev.code, if pressed { 1 } else { 0 });
                            }
                            _ => {}
                        }
                    }
                }
            }

            chord.flush_pending(&mut client);
        }

        let _ = fs::remove_file(&socket_path);
        eprintln!("[hw-buttons] stopped cleanly");
    })?;

    Ok(handle)
}
