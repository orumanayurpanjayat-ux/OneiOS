// SPDX-License-Identifier: MIT
//! External USB and Bluetooth HID keyboard + relative mouse forwarding for macOS `ikernel` sessions.
//!
//! Discovers keyboards and relative mice under `/dev/input/event*` and watches `/dev/input` for hotplug events via
//! `inotify` inside a single blocking `poll(2)` loop (zero polling timers, zero sleeps).
//!
//! SAFE-RETURN INVARIANT (`AGENTS.md`, `oneos/interface.md`):
//! - NEVER open `/dev/input/event0`, `/dev/input/event2`, or `/dev/input/event4`.
//! - NEVER open devices named `gpio-keys`, `pmic_pwrkey`, `sec_key`, `sec_touchscreen`, or `sec_e-pen`.
//! - NEVER open any device advertising `KEY_POWER`, `KEY_VOLUMEUP`, or `KEY_VOLUMEDOWN` unless it is a genuine full
//!   QWERTY keyboard (`KEY_A`..`KEY_Z` + `KEY_ENTER`).
//! - NEVER call `EVIOCGRAB` on any device here so One UI's Volume Up + Volume Down return readers always see side keys.

use std::collections::{BTreeSet, HashSet};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

use xh_core::evdev::{self, codes::*, InputEvent};
use xh_core::{loge, logi};

use super::panel::Panel;
use super::wire;

const REL_Y: u16 = 1;
const REL_HWHEEL: u16 = 6;
const REL_WHEEL: u16 = 8;

const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SIDE: u16 = 0x113;
const BTN_EXTRA: u16 = 0x114;

const KEY_ENTER: u16 = 28;

/// All 26 Linux QWERTY letter keycodes required to classify an external keyboard.
const QWERTY_LETTERS: [u16; 26] = [
    16, 17, 18, 19, 20, 21, 22, 23, 24, 25, // Q..P
    30, 31, 32, 33, 34, 35, 36, 37, 38, // A..L
    44, 45, 46, 47, 48, 49, 50, // Z..M
];

const EXCLUDED_NAMES: &[&str] = &[
    "gpio-keys",
    "gpio_keys",
    "pmic_pwrkey",
    "pmic_resin",
    "qpnp_pon",
    "sec_key",
    "sec_touchscreen",
    "sec_e-pen",
    "hall_ic",
    "s2dos",
];

/// Classified external HID capabilities for one `/dev/input/eventN` node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HidCaps {
    pub keyboard: bool,
    pub mouse: bool,
}

/// Hard-excluded phone side-key event indices (`event0`, `event2`, `event4` on Galaxy S24 Ultra).
pub fn is_excluded_event_node(event_num: u32) -> bool {
    matches!(event_num, 0 | 2 | 4)
}

/// Built-in phone button, touchscreen, and stylus device names that external HID forwarding must never touch.
pub fn is_excluded_device_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    EXCLUDED_NAMES.iter().any(|bad| lower.contains(bad))
}

/// True when `key_bits` advertises every letter `KEY_A..KEY_Z` plus `KEY_ENTER`.
pub fn has_full_qwerty(key_bits: &[u8]) -> bool {
    evdev::bit(key_bits, KEY_ENTER as usize) && QWERTY_LETTERS.iter().all(|&k| evdev::bit(key_bits, k as usize))
}

/// True when `key_bits` advertises any phone side key (`KEY_POWER`, `KEY_VOLUMEUP`, `KEY_VOLUMEDOWN`).
pub fn has_side_keys(key_bits: &[u8]) -> bool {
    [KEY_POWER, KEY_VOLUMEUP, KEY_VOLUMEDOWN].iter().any(|&k| evdev::bit(key_bits, k as usize))
}

/// Classifies an evdev device for macOS external HID forwarding, enforcing all side-key safety exclusions.
pub fn classify_device(event_num: u32, name: &str, key_bits: &[u8], rel_bits: &[u8]) -> Option<HidCaps> {
    if is_excluded_event_node(event_num) || is_excluded_device_name(name) {
        return None;
    }
    let keyboard = has_full_qwerty(key_bits);
    if has_side_keys(key_bits) && !keyboard {
        return None;
    }
    let mouse = evdev::bit(rel_bits, REL_X as usize)
        && evdev::bit(rel_bits, REL_Y as usize)
        && evdev::bit(key_bits, BTN_LEFT as usize);
    (keyboard || mouse).then_some(HidCaps { keyboard, mouse })
}

/// Pure-Rust Linux `KEY_*` (evdev) -> USB HID Usage Page `0x07` (Keyboard/Keypad) lookup table.
pub fn linux_key_to_hid_usage(code: u16) -> Option<u32> {
    let u = match code {
        // Letters A-Z -> 0x04..=0x1d
        30 => 0x04, // A
        48 => 0x05, // B
        46 => 0x06, // C
        32 => 0x07, // D
        18 => 0x08, // E
        33 => 0x09, // F
        34 => 0x0a, // G
        35 => 0x0b, // H
        23 => 0x0c, // I
        36 => 0x0d, // J
        37 => 0x0e, // K
        38 => 0x0f, // L
        50 => 0x10, // M
        49 => 0x11, // N
        24 => 0x12, // O
        25 => 0x13, // P
        16 => 0x14, // Q
        19 => 0x15, // R
        31 => 0x16, // S
        20 => 0x17, // T
        22 => 0x18, // U
        47 => 0x19, // V
        17 => 0x1a, // W
        45 => 0x1b, // X
        21 => 0x1c, // Y
        44 => 0x1d, // Z
        // Digits 1-9, 0 -> 0x1e..=0x27
        2..=10 => 0x1e + u32::from(code - 2),
        11 => 0x27,
        // Control & whitespace
        28 => 0x28, // KEY_ENTER
        1 => 0x29,  // KEY_ESC
        14 => 0x2a, // KEY_BACKSPACE
        15 => 0x2b, // KEY_TAB
        57 => 0x2c, // KEY_SPACE
        // Punctuation
        12 => 0x2d, // KEY_MINUS
        13 => 0x2e, // KEY_EQUAL
        26 => 0x2f, // KEY_LEFTBRACE
        27 => 0x30, // KEY_RIGHTBRACE
        43 => 0x31, // KEY_BACKSLASH
        39 => 0x33, // KEY_SEMICOLON
        40 => 0x34, // KEY_APOSTROPHE
        41 => 0x35, // KEY_GRAVE
        51 => 0x36, // KEY_COMMA
        52 => 0x37, // KEY_DOT
        53 => 0x38, // KEY_SLASH
        58 => 0x39, // KEY_CAPSLOCK
        // Function keys F1-F12
        59..=68 => 0x3a + u32::from(code - 59),
        87 => 0x44, // KEY_F11
        88 => 0x45, // KEY_F12
        // System / navigation
        99 => 0x46,  // KEY_SYSRQ (PrintScreen)
        70 => 0x47,  // KEY_SCROLLLOCK
        119 => 0x48, // KEY_PAUSE
        110 => 0x49, // KEY_INSERT
        102 => 0x4a, // KEY_HOME
        104 => 0x4b, // KEY_PAGEUP
        111 => 0x4c, // KEY_DELETE
        107 => 0x4d, // KEY_END
        109 => 0x4e, // KEY_PAGEDOWN
        // Arrows
        106 => 0x4f, // KEY_RIGHT
        105 => 0x50, // KEY_LEFT
        108 => 0x51, // KEY_DOWN
        103 => 0x52, // KEY_UP
        // Keypad
        69 => 0x53,  // KEY_NUMLOCK
        98 => 0x54,  // KEY_KPSLASH
        55 => 0x55,  // KEY_KPASTERISK
        74 => 0x56,  // KEY_KPMINUS
        78 => 0x57,  // KEY_KPPLUS
        96 => 0x58,  // KEY_KPENTER
        79 => 0x59,  // KEY_KP1
        80 => 0x5a,  // KEY_KP2
        81 => 0x5b,  // KEY_KP3
        75 => 0x5c,  // KEY_KP4
        76 => 0x5d,  // KEY_KP5
        77 => 0x5e,  // KEY_KP6
        71 => 0x5f,  // KEY_KP7
        72 => 0x60,  // KEY_KP8
        73 => 0x61,  // KEY_KP9
        82 => 0x62,  // KEY_KP0
        83 => 0x63,  // KEY_KPDOT
        86 => 0x64,  // KEY_102ND
        127 => 0x65, // KEY_COMPOSE
        // Modifiers (Left/Right Ctrl, Shift, Alt/Option, Meta/Command)
        29 => 0xe0,  // KEY_LEFTCTRL
        42 => 0xe1,  // KEY_LEFTSHIFT
        56 => 0xe2,  // KEY_LEFTALT
        125 => 0xe3, // KEY_LEFTMETA (Command)
        97 => 0xe4,  // KEY_RIGHTCTRL
        54 => 0xe5,  // KEY_RIGHTSHIFT
        100 => 0xe6, // KEY_RIGHTALT
        126 => 0xe7, // KEY_RIGHTMETA (Right Command)
        _ => return None,
    };
    Some(u)
}

/// Bitmask bit for mouse button evdev codes (`BTN_LEFT`..`BTN_EXTRA`), matching `IDPT`'s 5-bit button mask.
pub fn mouse_button_bit(code: u16) -> Option<u32> {
    match code {
        BTN_LEFT => Some(1 << 0),
        BTN_RIGHT => Some(1 << 1),
        BTN_MIDDLE => Some(1 << 2),
        BTN_SIDE => Some(1 << 3),
        BTN_EXTRA => Some(1 << 4),
        _ => None,
    }
}

/// Pure evdev -> panel-link wire translator for one external USB/BT HID device.
#[derive(Default)]
pub struct HidTranslator {
    caps: Option<HidCaps>,
    buttons: u32,
    buttons_dirty: bool,
    dx: i32,
    dy: i32,
    wheel_y: i32,
    wheel_x: i32,
    held_keys: BTreeSet<u32>,
    out: Vec<u8>,
}

impl HidTranslator {
    pub fn new(caps: HidCaps) -> Self {
        Self { caps: Some(caps), ..Self::default() }
    }

    /// Processes one evdev event and returns any wire records to send on the panel link.
    pub fn event(&mut self, e: &InputEvent) -> &[u8] {
        self.out.clear();
        let Some(caps) = self.caps else { return &[] };
        match e.kind {
            EV_KEY => {
                if e.value == 2 {
                    return &[];
                }
                let down = e.value != 0;
                if caps.mouse {
                    if let Some(bit) = mouse_button_bit(e.code) {
                        let next = if down { self.buttons | bit } else { self.buttons & !bit };
                        if next != self.buttons {
                            self.buttons = next;
                            self.buttons_dirty = true;
                        }
                        return &[];
                    }
                }
                if caps.keyboard {
                    if let Some(usage) = linux_key_to_hid_usage(e.code) {
                        if down {
                            self.held_keys.insert(usage);
                        } else {
                            self.held_keys.remove(&usage);
                        }
                        self.out.extend_from_slice(&wire::key(u32::from(wire::PAGE_KEYBOARD), usage, down));
                    }
                }
            }
            EV_REL if caps.mouse => match e.code {
                REL_X => self.dx = self.dx.saturating_add(e.value),
                REL_Y => self.dy = self.dy.saturating_add(e.value),
                REL_WHEEL => self.wheel_y = self.wheel_y.saturating_add(e.value),
                REL_HWHEEL => self.wheel_x = self.wheel_x.saturating_add(e.value),
                _ => {}
            },
            EV_SYN if e.code == SYN_REPORT && caps.mouse => {
                let ts_ns = e.sec as u64 * 1_000_000_000 + e.usec as u64 * 1000;
                if self.dx != 0 || self.dy != 0 || self.buttons_dirty {
                    self.out.extend_from_slice(&wire::time(ts_ns));
                    self.out.extend_from_slice(&wire::pointer(self.buttons, false, self.dx as f32, self.dy as f32));
                    self.dx = 0;
                    self.dy = 0;
                    self.buttons_dirty = false;
                }
                if self.wheel_y != 0 || self.wheel_x != 0 {
                    self.out.extend_from_slice(&wire::wheel_xy(self.wheel_y as f32, self.wheel_x as f32));
                    self.wheel_y = 0;
                    self.wheel_x = 0;
                }
            }
            _ => {}
        }
        &self.out
    }

    /// Emits release records for any held keys or mouse buttons when a hotplugged device disconnects.
    pub fn release_all(&mut self) -> &[u8] {
        self.out.clear();
        if self.buttons != 0 {
            self.buttons = 0;
            self.buttons_dirty = false;
            self.out.extend_from_slice(&wire::pointer(0, false, 0.0, 0.0));
        }
        for usage in std::mem::take(&mut self.held_keys) {
            self.out.extend_from_slice(&wire::key(u32::from(wire::PAGE_KEYBOARD), usage, false));
        }
        &self.out
    }
}

struct HidDevice {
    event_num: u32,
    path: String,
    fd: OwnedFd,
    translator: HidTranslator,
}

fn parse_event_num(name: &str) -> Option<u32> {
    name.strip_prefix("event")?.parse::<u32>().ok()
}

fn try_open_hid(event_num: u32) -> Option<HidDevice> {
    if is_excluded_event_node(event_num) {
        return None;
    }
    let (path, fd) = evdev::open(event_num)?;
    let raw = fd.as_raw_fd();
    let name = evdev::name(raw, 63).unwrap_or_default();
    let (mut key_bits, mut rel_bits) = ([0u8; 96], [0u8; 8]);
    evdev::bits(raw, EV_KEY, &mut key_bits);
    evdev::bits(raw, EV_REL, &mut rel_bits);
    let caps = classify_device(event_num, &name, &key_bits, &rel_bits)?;
    evdev::clock_monotonic(raw);
    logi!("ikernel: hid {} \"{}\" (keyboard={}, mouse={}), not grabbed", path, name, caps.keyboard, caps.mouse);
    Some(HidDevice { event_num, path, fd, translator: HidTranslator::new(caps) })
}

fn scan_input_dir(devices: &mut Vec<HidDevice>, open_nums: &mut HashSet<u32>) {
    let Ok(entries) = std::fs::read_dir("/dev/input") else { return };
    let mut nums: Vec<u32> =
        entries.filter_map(|e| e.ok()).filter_map(|e| e.file_name().to_str().and_then(parse_event_num)).collect();
    nums.sort_unstable();
    for num in nums {
        if open_nums.contains(&num) || is_excluded_event_node(num) {
            continue;
        }
        if let Some(dev) = try_open_hid(num) {
            open_nums.insert(num);
            devices.push(dev);
        }
    }
}

fn drain_inotify(ifd: RawFd, devices: &mut Vec<HidDevice>, open_nums: &mut HashSet<u32>) -> bool {
    let mut buf = [0u8; 4096];
    let mut added = false;
    loop {
        // SAFETY: reading inotify_event structs into our local stack buffer from a nonblocking inotify fd.
        let n = unsafe { libc::read(ifd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        let mut off = 0usize;
        let hdr = std::mem::size_of::<libc::inotify_event>();
        while off + hdr <= n as usize {
            // SAFETY: unaligned read of POD inotify_event header within bounds `off + hdr <= n`.
            let ev = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(off).cast::<libc::inotify_event>()) };
            let name_start = off + hdr;
            let name_end = (name_start + ev.len as usize).min(n as usize);
            if ev.len > 0 && name_end > name_start {
                let raw_name = &buf[name_start..name_end];
                let nul = raw_name.iter().position(|&b| b == 0).unwrap_or(raw_name.len());
                if let Ok(name) = std::str::from_utf8(&raw_name[..nul]) {
                    if let Some(num) = parse_event_num(name) {
                        if !open_nums.contains(&num) && !is_excluded_event_node(num) {
                            if let Some(dev) = try_open_hid(num) {
                                open_nums.insert(num);
                                devices.push(dev);
                                added = true;
                            }
                        }
                    }
                }
            }
            off = name_end;
        }
    }
    added
}

fn rebuild_pollfds(devices: &[HidDevice], inotify_fd: Option<RawFd>, stop: RawFd, fds: &mut Vec<libc::pollfd>) {
    fds.clear();
    for d in devices {
        fds.push(libc::pollfd { fd: d.fd.as_raw_fd(), events: libc::POLLIN, revents: 0 });
    }
    if let Some(ifd) = inotify_fd {
        fds.push(libc::pollfd { fd: ifd, events: libc::POLLIN, revents: 0 });
    }
    fds.push(libc::pollfd { fd: stop, events: libc::POLLIN, revents: 0 });
}

fn hid_main(stop: RawFd, inotify: Option<OwnedFd>, panel: Arc<Panel>) {
    super::touch::boost_input_thread();
    let mut devices = Vec::new();
    let mut open_nums = HashSet::new();
    scan_input_dir(&mut devices, &mut open_nums);
    let inotify_raw = inotify.as_ref().map(AsRawFd::as_raw_fd);
    let mut events = [InputEvent::default(); 64];
    let mut fds = Vec::new();
    rebuild_pollfds(&devices, inotify_raw, stop, &mut fds);
    loop {
        for p in &mut fds {
            p.revents = 0;
        }
        // SAFETY: valid pollfds; blocks until an evdev event, inotify hotplug event, or stop signal arrives.
        let r = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            loge!("ikernel: hid: poll: {}", std::io::Error::last_os_error());
            break;
        }
        if fds.last().is_some_and(|p| p.revents != 0) {
            break;
        }
        let dev_count = devices.len();
        let mut dirty = false;
        let mut gone = Vec::new();
        for (i, p) in fds[..dev_count].iter().enumerate() {
            if p.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                gone.push(i);
                continue;
            }
            if p.revents & libc::POLLIN == 0 {
                continue;
            }
            let d = &mut devices[i];
            let raw = d.fd.as_raw_fd();
            while let Some(n) = evdev::read(raw, &mut events) {
                for e in &events[..n] {
                    let wire = d.translator.event(e);
                    if !wire.is_empty() {
                        panel.send(wire);
                    }
                }
            }
        }
        if !gone.is_empty() {
            for i in gone.into_iter().rev() {
                let mut dev = devices.remove(i);
                open_nums.remove(&dev.event_num);
                let rel = dev.translator.release_all();
                if !rel.is_empty() {
                    panel.send(rel);
                }
                logi!("ikernel: hid {} disconnected", dev.path);
            }
            dirty = true;
        }
        if let Some(ifd) = inotify_raw {
            let inotify_idx = dev_count;
            if fds.get(inotify_idx).is_some_and(|p| p.revents & libc::POLLIN != 0)
                && drain_inotify(ifd, &mut devices, &mut open_nums)
            {
                dirty = true;
            }
        }
        if dirty {
            rebuild_pollfds(&devices, inotify_raw, stop, &mut fds);
        }
    }
    for dev in &mut devices {
        let rel = dev.translator.release_all();
        if !rel.is_empty() {
            panel.send(rel);
        }
    }
}

/// Running external USB/Bluetooth HID forwarder; stops cleanly on `Drop`.
pub struct HidReader {
    stop: OwnedFd,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HidReader {
    pub fn stop(&mut self) {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes to our stop eventfd.
        unsafe { libc::write(self.stop.as_raw_fd(), (&one as *const u64).cast(), 8) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for HidReader {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Spawns the external USB/Bluetooth keyboard & relative mouse forwarder for macOS sessions.
pub fn spawn(panel: Arc<Panel>) -> Option<HidReader> {
    // SAFETY: creates a nonblocking close-on-exec eventfd owned by HidReader.
    let efd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
    if efd < 0 {
        loge!("ikernel: hid: eventfd: {}", std::io::Error::last_os_error());
        return None;
    }
    // SAFETY: valid fresh fd.
    let stop = unsafe { OwnedFd::from_raw_fd(efd) };
    let stop_raw = stop.as_raw_fd();

    // SAFETY: inotify watch on /dev/input for hotplug without polling.
    let inotify = unsafe {
        let ifd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
        if ifd >= 0 {
            let wd = libc::inotify_add_watch(ifd, c"/dev/input".as_ptr(), libc::IN_CREATE | libc::IN_ATTRIB);
            if wd >= 0 {
                Some(OwnedFd::from_raw_fd(ifd))
            } else {
                libc::close(ifd);
                None
            }
        } else {
            None
        }
    };

    let thread = std::thread::Builder::new()
        .name("xh-ik-hid".into())
        .spawn(move || hid_main(stop_raw, inotify, panel))
        .map_err(|e| loge!("ikernel: hid thread: {}", e))
        .ok()?;
    Some(HidReader { stop, thread: Some(thread) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_bit(bits: &mut [u8], code: u16) {
        let idx = usize::from(code);
        bits[idx / 8] |= 1 << (idx % 8);
    }

    fn full_qwerty_bits() -> [u8; 96] {
        let mut bits = [0u8; 96];
        for &k in &QWERTY_LETTERS {
            set_bit(&mut bits, k);
        }
        set_bit(&mut bits, KEY_ENTER);
        bits
    }

    fn mouse_bits() -> ([u8; 96], [u8; 8]) {
        let (mut key, mut rel) = ([0u8; 96], [0u8; 8]);
        set_bit(&mut key, BTN_LEFT);
        set_bit(&mut rel, REL_X);
        set_bit(&mut rel, REL_Y);
        (key, rel)
    }

    fn decode_all(bytes: &[u8]) -> Vec<wire::ClientMsg> {
        let mut out = Vec::new();
        let mut i = 0;
        while let Some((m, n)) = wire::ClientMsg::decode(&bytes[i..]).unwrap() {
            out.push(m);
            i += n;
        }
        out
    }

    #[test]
    fn side_key_nodes_and_builtin_names_are_strictly_excluded() {
        let qwerty = full_qwerty_bits();
        let (mkey, mrel) = mouse_bits();

        // event0, event2, event4 must NEVER be classified even if they look like a keyboard or mouse.
        for excluded in [0, 2, 4] {
            assert_eq!(classify_device(excluded, "USB Keyboard", &qwerty, &[0; 8]), None);
            assert_eq!(classify_device(excluded, "USB Mouse", &mkey, &mrel), None);
        }

        // Built-in Samsung/Qualcomm key, touch, and stylus names are always excluded.
        for bad_name in ["gpio-keys", "pmic_pwrkey", "sec_key", "sec_touchscreen", "sec_e-pen", "QPNP_PON"] {
            assert_eq!(classify_device(7, bad_name, &qwerty, &[0; 8]), None, "{bad_name}");
        }

        // A device with KEY_POWER/KEY_VOLUMEUP/KEY_VOLUMEDOWN without full QWERTY is rejected, even if it has mouse bits.
        for side_key in [KEY_POWER, KEY_VOLUMEUP, KEY_VOLUMEDOWN] {
            let mut k = mkey;
            set_bit(&mut k, side_key);
            assert_eq!(classify_device(8, "Headset Buttons", &k, &mrel), None, "side key {side_key}");
        }

        // Genuine external USB/BT keyboards and relative mice on non-excluded nodes are accepted.
        assert_eq!(classify_device(9, "Keychron K2", &qwerty, &[0; 8]), Some(HidCaps { keyboard: true, mouse: false }));
        // Full QWERTY keyboard with media/power keys is accepted as keyboard (never grabbed).
        let mut media_kbd = qwerty;
        set_bit(&mut media_kbd, KEY_VOLUMEUP);
        assert_eq!(
            classify_device(10, "Logitech MX Keys", &media_kbd, &[0; 8]),
            Some(HidCaps { keyboard: true, mouse: false })
        );
        assert_eq!(
            classify_device(11, "Logitech MX Master", &mkey, &mrel),
            Some(HidCaps { keyboard: false, mouse: true })
        );
        // Combo keyboard+mouse dongle gets both capabilities.
        let mut combo_key = qwerty;
        set_bit(&mut combo_key, BTN_LEFT);
        assert_eq!(
            classify_device(12, "Logitech Receiver", &combo_key, &mrel),
            Some(HidCaps { keyboard: true, mouse: true })
        );
    }

    #[test]
    fn hid_module_never_calls_eviocgrab() {
        let src = include_str!("hid.rs");
        let prod = src.split("#[cfg(test)]").next().unwrap_or(src);
        let has_grab = prod.lines().any(|line| {
            let code = line.split("//").next().unwrap_or("");
            code.contains("evdev::grab") || code.contains("EVIOCGRAB")
        });
        assert!(!has_grab, "ikernel hid forwarder must never grab any evdev device");
    }

    #[test]
    fn keymap_covers_letters_digits_modifiers_navigation_and_function_keys() {
        assert_eq!(linux_key_to_hid_usage(30), Some(0x04)); // A
        assert_eq!(linux_key_to_hid_usage(44), Some(0x1d)); // Z
        assert_eq!(linux_key_to_hid_usage(2), Some(0x1e)); // 1
        assert_eq!(linux_key_to_hid_usage(11), Some(0x27)); // 0
        assert_eq!(linux_key_to_hid_usage(28), Some(0x28)); // Enter
        assert_eq!(linux_key_to_hid_usage(1), Some(0x29)); // Esc
        assert_eq!(linux_key_to_hid_usage(14), Some(0x2a)); // Backspace
        assert_eq!(linux_key_to_hid_usage(15), Some(0x2b)); // Tab
        assert_eq!(linux_key_to_hid_usage(57), Some(0x2c)); // Space
        assert_eq!(linux_key_to_hid_usage(58), Some(0x39)); // CapsLock
        assert_eq!(linux_key_to_hid_usage(59), Some(0x3a)); // F1
        assert_eq!(linux_key_to_hid_usage(88), Some(0x45)); // F12
        assert_eq!(linux_key_to_hid_usage(106), Some(0x4f)); // Right
        assert_eq!(linux_key_to_hid_usage(105), Some(0x50)); // Left
        assert_eq!(linux_key_to_hid_usage(108), Some(0x51)); // Down
        assert_eq!(linux_key_to_hid_usage(103), Some(0x52)); // Up
        assert_eq!(linux_key_to_hid_usage(29), Some(0xe0)); // Left Ctrl
        assert_eq!(linux_key_to_hid_usage(42), Some(0xe1)); // Left Shift
        assert_eq!(linux_key_to_hid_usage(56), Some(0xe2)); // Left Alt
        assert_eq!(linux_key_to_hid_usage(125), Some(0xe3)); // Left Meta / Command
        assert_eq!(linux_key_to_hid_usage(126), Some(0xe7)); // Right Meta / Command
                                                             // Side keys are never translated onto Keyboard Usage Page 0x07.
        assert_eq!(linux_key_to_hid_usage(KEY_POWER), None);
        assert_eq!(linux_key_to_hid_usage(KEY_VOLUMEUP), None);
        assert_eq!(linux_key_to_hid_usage(KEY_VOLUMEDOWN), None);
    }

    #[test]
    fn translator_emits_keyboard_mouse_wheel_and_releases_on_disconnect() {
        let mut tr = HidTranslator::new(HidCaps { keyboard: true, mouse: true });
        let ev = |kind, code, value| InputEvent { sec: 2, usec: 500, kind, code, value };

        // Keyboard press, autorepeat ignored, release.
        let down = decode_all(tr.event(&ev(EV_KEY, 30, 1)));
        assert_eq!(down, [wire::ClientMsg::Key { page: 0x07, usage: 0x04, down: true }]);
        assert!(tr.event(&ev(EV_KEY, 30, 2)).is_empty());

        // Relative mouse move + left button + vertical & horizontal wheel on SYN_REPORT.
        assert!(tr.event(&ev(EV_KEY, BTN_LEFT, 1)).is_empty());
        assert!(tr.event(&ev(EV_REL, REL_X, 12)).is_empty());
        assert!(tr.event(&ev(EV_REL, REL_Y, -5)).is_empty());
        assert!(tr.event(&ev(EV_REL, REL_WHEEL, 1)).is_empty());
        assert!(tr.event(&ev(EV_REL, REL_HWHEEL, -2)).is_empty());
        let syn = decode_all(tr.event(&ev(EV_SYN, SYN_REPORT, 0)));
        assert_eq!(
            syn,
            [
                wire::ClientMsg::Time(2_000_500_000),
                wire::ClientMsg::Pointer { buttons: 1, absolute: false, x: 12.0, y: -5.0 },
                wire::ClientMsg::WheelXy { dy: 1.0, dx: -2.0 },
            ]
        );

        // Disconnect releases both held mouse buttons and held keys.
        let rel = decode_all(tr.release_all());
        assert_eq!(
            rel,
            [
                wire::ClientMsg::Pointer { buttons: 0, absolute: false, x: 0.0, y: 0.0 },
                wire::ClientMsg::Key { page: 0x07, usage: 0x04, down: false },
            ]
        );
    }
}
