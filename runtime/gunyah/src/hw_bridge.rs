// SPDX-License-Identifier: Apache-2.0
//! HAL-free host hardware bridge daemon for OneOS iOS on Qualcomm Gunyah
//! (`crosvm --virtio-mmio-bridge PATH`, `/arm-io/bridge`, `device_id = 0x4f42`).
//!
//! Talks directly to Linux kernel sysfs/evdev interfaces (zero Android HALs / Binder):
//!   - Backlight & display power: `/sys/class/backlight/*` (+ Samsung touch IC sleep)
//!   - Ambient Light Sensor:      `/dev/input/event*` (`als_rear`, non-grabbing)
//!   - Battery:                   `/sys/class/power_supply/battery/*`
//!   - Thermal:                   `/sys/class/thermal/thermal_zone*` (read-only reporting)
//!   - Haptics / Taptic Engine:   `/dev/input/event*` (`sec_vibrator_inputff`, `EVIOCSFF`)

use onebridges::audio::agm as audio;
use onebridges::hw::keys as buttons;
use onebridges::sensors::virtio_motion as motion;

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io;
use std::mem;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use onebridges::battery::{self, Battery};
use onebridges::brightness::{self, AlsSample, Bright};
use onebridges::bt::hci::{self, Hci, HciState, RxFn, StateFn};
use onebridges::bt::hci_hidl;
use onebridges::haptics::Haptic;
use onebridges::hw::Backend;
use onebridges::proto::*;
use onebridges::sensors::{self, Kind as SensorKind};
use onebridges::thermal::{self, Thermal};

const BT_ADDRESS_PATH: &str = "/mnt/vendor/efs/bluetooth/bt_addr";

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

struct Sender {
    fd: Mutex<Option<RawFd>>,
}

impl Sender {
    fn new() -> Self {
        Self { fd: Mutex::new(None) }
    }

    fn set(&self, fd: Option<RawFd>) {
        if let Ok(mut g) = self.fd.lock() {
            *g = fd;
        }
    }

    fn send(&self, channel: u16, kind: u16, payload: &[u8]) {
        self.send_inner(channel, kind, payload, false);
    }

    fn send_reliable(&self, channel: u16, kind: u16, payload: &[u8]) {
        self.send_inner(channel, kind, payload, true);
    }

    fn send_inner(&self, channel: u16, kind: u16, payload: &[u8], reliable: bool) {
        if payload.len() > OB_MAX_PAYLOAD as usize {
            return;
        }
        let header = ObHeader { channel, kind, length: payload.len() as u32 };
        let mut pkt = Vec::with_capacity(ObHeader::SIZE + payload.len());
        pkt.extend_from_slice(&header.to_bytes());
        pkt.extend_from_slice(payload);

        let fd = match self.fd.lock() {
            Ok(g) => *g,
            Err(_) => None,
        };
        let Some(fd) = fd else { return };
        let max_tries = if reliable { 8 } else { 1 };
        for attempt in 0..max_tries {
            // SAFETY: the descriptor is open, and the packet is live and its length is passed.
            let ret = unsafe {
                libc::send(fd, pkt.as_ptr() as *const libc::c_void, pkt.len(), libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT)
            };
            if ret >= 0 {
                return;
            }
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::WouldBlock && reliable && attempt + 1 < max_tries {
                let mut pfd = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
                // SAFETY: the pollfd memory is live and the count passed matches it.
                let _ = unsafe { libc::poll(&mut pfd, 1, 25) };
                continue;
            }
            if err.kind() != io::ErrorKind::WouldBlock && err.kind() != io::ErrorKind::BrokenPipe {
                eprintln!("[hw-bridge] send ch={channel} kind={kind} failed: {err}");
            }
            return;
        }
        eprintln!("[hw-bridge] send_reliable ch={channel} kind={kind} dropped after EAGAIN retries");
    }
}

fn hci_state_message(state: HciState) -> Vec<u8> {
    let mut m = ObHciState { state: state as u32, ..Default::default() };
    if let Some(a) = hci::bt_address(BT_ADDRESS_PATH) {
        m.bd_addr = a;
    }
    m.to_bytes()
}

/// Software filter accompanying our Apple Continuity `Filter_Duplicates = 0` bypass on WCN7851:
/// iOS `bluetoothd` in VM mode (`chipset=6000`) lacks Broadcom's hardware `0xfce2` Apple Continuity
/// filter, so WCN7851's hardware duplicate filter suppresses updated AirPods lid-open / close-RSSI
/// Proximity Pairing (`0x004C` type `0x07`) adverts. We clear `Filter_Duplicates` at the controller
/// so all Apple `0x004C` adverts arrive live, while software-deduplicating unchanged non-Apple BLE
/// beacons for 1.5 s so idle CPU stays flat.
struct BleContinuityFilter {
    seen_non_apple: HashMap<[u8; 6], (u64, Instant)>,
    last_prox_log: Option<Instant>,
    last_scan_log: Option<Instant>,
}

impl BleContinuityFilter {
    fn new() -> Self {
        Self { seen_non_apple: HashMap::new(), last_prox_log: None, last_scan_log: None }
    }

    fn ad_find_apple_continuity(ad: &[u8]) -> (bool, Option<(u8, u16, u8)>) {
        let mut is_apple = false;
        let mut prox: Option<(u8, u16, u8)> = None;
        let mut i = 0usize;
        while i < ad.len() {
            let l = ad[i] as usize;
            if l == 0 || i + 1 + l > ad.len() {
                break;
            }
            let ad_type = ad[i + 1];
            let body = &ad[i + 2..i + 1 + l];
            if ad_type == 0xff && body.len() >= 3 && body[0] == 0x4c && body[1] == 0x00 {
                is_apple = true;
                // Walk Apple Continuity TLVs inside 0x004C manufacturer data
                let mut j = 2usize;
                while j + 2 <= body.len() {
                    let ctype = body[j];
                    let clen = body[j + 1] as usize;
                    if j + 2 + clen > body.len() {
                        break;
                    }
                    let cval = &body[j + 2..j + 2 + clen];
                    if ctype == 0x07 && cval.len() >= 4 {
                        // Proximity Pairing (AirPods / Beats): [prefix, model_hi, model_lo, status, ...]
                        let model = u16::from_be_bytes([cval[1], cval[2]]);
                        prox = Some((cval[0], model, cval[3]));
                    }
                    j += 2 + clen;
                }
            }
            i += 1 + l;
        }
        (is_apple, prox)
    }

    /// Returns `true` if this HCI event packet should be forwarded to iOS.
    fn filter_rx_event(&mut self, kind: u8, pkt: &[u8]) -> bool {
        if kind != hci::H4_EVENT || pkt.len() < 4 || pkt[0] != 0x3e {
            return true;
        }
        let sub = pkt[2];
        let num = pkt[3] as usize;
        if num != 1 {
            return true;
        }
        let (addr, rssi, ad) = if sub == 0x0d {
            // LE Extended Advertising Report: 24-byte fixed header per report
            if pkt.len() < 4 + 24 {
                return true;
            }
            let r = &pkt[4..];
            let dlen = r[23] as usize;
            if 24 + dlen > r.len() {
                return true;
            }
            let mut a = [0u8; 6];
            a.copy_from_slice(&r[3..9]);
            (a, r[13] as i8, &r[24..24 + dlen])
        } else if sub == 0x02 {
            // Legacy LE Advertising Report
            if pkt.len() < 4 + 10 {
                return true;
            }
            let r = &pkt[4..];
            let dlen = r[9] as usize;
            if 10 + dlen + 1 > r.len() {
                return true;
            }
            let mut a = [0u8; 6];
            a.copy_from_slice(&r[2..8]);
            (a, r[10 + dlen] as i8, &r[10..10 + dlen])
        } else {
            return true;
        };

        let (is_apple, prox) = Self::ad_find_apple_continuity(ad);
        if let Some((prefix, model, status)) = prox {
            let now = Instant::now();
            if self.last_prox_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(2)) {
                self.last_prox_log = Some(now);
                eprintln!(
                    "[hw-bt] Apple Proximity Pairing (0x07): addr={:02x}:{:02x}:.. rssi={} dBm prefix={:#04x} model={:#06x} status={:#04x} ad_len={}",
                    addr[5], addr[4], rssi, prefix, model, status, ad.len()
                );
            }
            return true;
        }
        if is_apple {
            return true;
        }

        // Software-deduplicate unchanged non-Apple beacons for 1.5 s to avoid waking bluetoothd
        // when we clear Filter_Duplicates at WCN7851.
        let mut h: u64 = 0xcbf29ce484222325;
        for &b in ad {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        let now = Instant::now();
        if self.seen_non_apple.len() > 256 {
            self.seen_non_apple.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(5));
        }
        if let Some((prev_h, prev_t)) = self.seen_non_apple.get_mut(&addr) {
            if *prev_h == h && now.duration_since(*prev_t) < Duration::from_millis(1500) {
                return false;
            }
            *prev_h = h;
            *prev_t = now;
        } else {
            self.seen_non_apple.insert(addr, (h, now));
        }
        true
    }

    fn rewrite_scan_enable(&mut self, payload: &[u8]) -> Option<Vec<u8>> {
        if payload.len() < 5 {
            return None;
        }
        let op = u16::from_le_bytes([payload[0], payload[1]]);
        let is_ext = op == 0x2042 && payload[2] == 6;
        let is_leg = op == 0x200c && payload[2] == 2;
        if !is_ext && !is_leg {
            return None;
        }
        let enable = payload[3];
        let dup = payload[4];
        let now = Instant::now();
        if self.last_scan_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(5)) {
            self.last_scan_log = Some(now);
            eprintln!(
                "[hw-bt] LE Scan Enable op={:#06x} enable={enable} filter_dup={dup}{}",
                op,
                if enable == 1 && dup != 0 { " -> 0 (Apple Continuity bypass)" } else { "" }
            );
        }
        if enable == 1 && dup != 0 {
            let mut out = payload.to_vec();
            out[4] = 0;
            return Some(out);
        }
        None
    }
}

fn battery_message(b: &battery::Sample) -> Vec<u8> {
    let flag = |on: bool, f: u32| if on { f } else { 0 };
    ObBatteryState {
        flags: flag(b.present, OB_BATTERY_PRESENT)
            | flag(b.plugged, OB_BATTERY_PLUGGED)
            | flag(b.charging, OB_BATTERY_CHARGING)
            | flag(b.full, OB_BATTERY_FULL),
        percent: b.percent,
        temp_deci_c: b.temp_deci_c,
        voltage_mv: b.voltage_mv,
        current_ma: b.current_ma,
        full_mah: b.full_mah,
        design_mah: b.design_mah,
        cycles: b.cycles,
        minutes: b.minutes,
    }
    .to_bytes()
}

fn thermal_message(t: &thermal::State) -> Vec<u8> {
    let r = &t.raw;
    ObThermalState {
        level: t.level,
        reason: t.reason,
        host_step: t.cap,
        case_temp: r.skin,
        soc: r.soc,
        cpu: r.cpu,
        gpu: r.gpu,
        ddr: r.ddr,
        xo: r.xo,
        board: r.ap,
        battery: r.battery,
    }
    .to_bytes()
}

/// Hardware digital dimming bridge to `crosvm` Qualcomm SDE KMS (`ONEOS_KMS_DIM_SOCK`).
/// Below Samsung S25's 1CD (1.0 nit) OLED backlight floor, smoothly modulates SDE plane `alpha`
/// (`0..=65535`) with `blend_op = coverage` over the black CRTC background, matching Apple's DCP
/// digital dimming so iOS lock-off and wake-on fades dissolve smoothly all the way to 0.000 nits.
struct KmsDimmer {
    sock: UnixDatagram,
    path: PathBuf,
    last_alpha: AtomicU32,
}

impl KmsDimmer {
    fn from_env() -> Option<Arc<Self>> {
        let path = PathBuf::from(std::env::var_os("ONEOS_KMS_DIM_SOCK")?);
        if path.as_os_str().is_empty() {
            return None;
        }
        let sock = UnixDatagram::unbound().ok()?;
        let _ = sock.set_nonblocking(true);
        eprintln!("[hw-bridge] Qualcomm SDE hardware digital dimming enabled -> {}", path.display());
        Some(Arc::new(Self { sock, path, last_alpha: AtomicU32::new(65535) }))
    }

    fn current_alpha(&self) -> u32 {
        self.last_alpha.load(Ordering::Acquire)
    }

    fn send_alpha(&self, alpha: u32) {
        let a = alpha.min(65535);
        if self.last_alpha.swap(a, Ordering::AcqRel) != a {
            let _ = self.sock.send_to(&a.to_le_bytes(), &self.path);
        }
    }

    fn alpha_for_level(level: u32, linear: bool, max_nits: u32) -> u32 {
        let lin = if linear {
            level.min(65535)
        } else {
            let l = u64::from(level.min(65535));
            ((l * l + 32767) / 65535) as u32
        };
        if lin == 0 {
            return 0;
        }
        // Samsung SM-S931B SDE_0 panel bottoms out at 1CD (1.0 nit ≈ 65535 / max_nits).
        let floor_lin = (65535u32 / max_nits.max(1)).max(115);
        if lin >= floor_lin {
            return 65535;
        }
        let frac = f64::from(lin) / f64::from(floor_lin);
        // Convert linear light fraction into sRGB-encoded plane alpha (L ∝ V^2.2).
        let srgb = frac.powf(1.0 / 2.2);
        (srgb * 65535.0).round().clamp(1.0, 65535.0) as u32
    }
}

fn send_bright_state(tx: &Sender, b: &Bright, has_dimmer: bool) {
    let info = b.info();
    let mut min_millinits = if info.ceiling != 0 {
        u64::from(info.max_nits) * 1000 * u64::from(info.floor) / u64::from(info.ceiling)
    } else {
        0
    };
    if has_dimmer && min_millinits < 200 {
        // 0.2 nit (~48% sRGB over 1CD): keeps Control Center slider 0% readable while giving
        // CoreBrightness smooth sub-1-nit steps into SDE hardware digital dimming.
        min_millinits = 200;
    }
    let flags = if info.panel { OB_BRIGHT_HAS_PANEL } else { 0 } | if info.als { OB_BRIGHT_HAS_ALS } else { 0 };
    let state = ObBrightState { flags, max_nits: info.max_nits, min_millinits: min_millinits as u32, level: b.level() };
    tx.send(OB_CH_BRIGHTNESS, OB_BRIGHT_STATE, &state.to_bytes());
}

struct Bridges {
    bright: Option<Bright>,
    dimmer: Option<Arc<KmsDimmer>>,
    bright_gen: Arc<AtomicU64>,
    panel_blanked: Arc<AtomicBool>,
    last_lit: Mutex<(u32, bool)>,
    battery: Option<Battery>,
    thermal: Option<Thermal>,
    haptic: Option<Haptic>,
    bt_available: bool,
    hci: Mutex<Option<Arc<Hci>>>,
    ble_filter: Arc<Mutex<BleContinuityFilter>>,
    guest_ready: Arc<AtomicBool>,
}

impl Bridges {
    fn channel_mask(&self) -> u32 {
        let bit = |on: bool, ch: u16| if on { 1u32 << ch } else { 0 };
        (1u32 << OB_CH_CONTROL)
            | bit(self.haptic.is_some(), OB_CH_HAPTIC)
            | bit(self.bt_available, OB_CH_HCI)
            | bit(self.bright.is_some(), OB_CH_BRIGHTNESS)
            | bit(self.battery.is_some(), OB_CH_BATTERY)
            | bit(self.thermal.is_some(), OB_CH_THERMAL)
    }

    fn dispatch(&self, tx: &Arc<Sender>, raw: &[u8]) {
        let Some(h) = ObHeader::parse(raw) else {
            return;
        };
        let end = ObHeader::SIZE.saturating_add(h.length as usize);
        if end > raw.len() {
            return;
        }
        let payload = &raw[ObHeader::SIZE..end];

        match h.channel {
            OB_CH_CONTROL if h.kind == OB_CTL_HELLO => {
                let channels = self.channel_mask();
                let reply = if self.haptic.as_ref().is_some_and(|hp| hp.impacts_available()) {
                    ObCtlHelloExt { version: OB_PROTO_VERSION, channels, features: OB_FEAT_HAPTIC_IMPACT }.to_bytes()
                } else {
                    ObCtlHello { version: OB_PROTO_VERSION, channels }.to_bytes()
                };
                eprintln!("[hw-bridge] HELLO answered: channels={channels:#x}");
                tx.send_reliable(OB_CH_CONTROL, OB_CTL_HELLO, &reply);
                self.guest_ready.store(true, Ordering::Release);
            }
            OB_CH_HCI => {
                if !self.bt_available {
                    return;
                }
                match h.kind {
                    OB_HCI_OPEN => {
                        let existing = self.hci.lock().ok().and_then(|g| g.clone());
                        let hci = match existing {
                            None => {
                                let tx_rx = Arc::clone(tx);
                                let flt_rx = Arc::clone(&self.ble_filter);
                                let rx: RxFn = Box::new(move |kind, packet: &[u8]| {
                                    if kind == hci::H4_EVENT {
                                        if let Ok(mut f) = flt_rx.lock() {
                                            if !f.filter_rx_event(kind, packet) {
                                                return;
                                            }
                                        }
                                    }
                                    tx_rx.send_reliable(OB_CH_HCI, u16::from(kind), packet);
                                });
                                let tx_st = Arc::clone(tx);
                                let state: StateFn = Box::new(move |s| {
                                    eprintln!("[hw-bt] HCI state -> {:?}", s);
                                    tx_st.send_reliable(OB_CH_HCI, OB_HCI_STATE, &hci_state_message(s));
                                });
                                let made = hci_hidl::open_hidl(rx, state);
                                if let Ok(mut g) = self.hci.lock() {
                                    *g = made.clone();
                                }
                                made
                            }
                            Some(hci) => {
                                if hci.state() == HciState::Failed {
                                    hci.close();
                                }
                                Some(hci)
                            }
                        };
                        match hci {
                            Some(hci) if hci.open().is_ok() => {
                                eprintln!("[hw-bt] HCI open requested (cur state={:?})", hci.state());
                                if hci.state() == HciState::On {
                                    tx.send_reliable(OB_CH_HCI, OB_HCI_STATE, &hci_state_message(HciState::On));
                                }
                            }
                            _ => {
                                eprintln!("[hw-bt] HCI open failed");
                                tx.send_reliable(OB_CH_HCI, OB_HCI_STATE, &hci_state_message(HciState::Failed));
                            }
                        }
                    }
                    OB_HCI_CLOSE => {
                        if let Some(hci) = self.hci.lock().ok().and_then(|g| g.clone()) {
                            eprintln!("[hw-bt] HCI close requested");
                            hci.close();
                        }
                    }
                    OB_HCI_STATE => {
                        let cur =
                            self.hci.lock().ok().and_then(|g| g.as_ref().map(|h| h.state())).unwrap_or(HciState::Off);
                        let msg = hci_state_message(cur);
                        eprintln!("[hw-bt] BD_ADDR state query answered (state={cur:?})");
                        tx.send_reliable(OB_CH_HCI, OB_HCI_STATE, &msg);
                    }
                    OB_HCI_COMMAND..=OB_HCI_ISO => {
                        if let Some(hci) = self.hci.lock().ok().and_then(|g| g.clone()) {
                            let rewritten = if h.kind == OB_HCI_COMMAND {
                                self.ble_filter.lock().ok().and_then(|mut f| f.rewrite_scan_enable(payload))
                            } else {
                                None
                            };
                            let pkt = rewritten.as_deref().unwrap_or(payload);
                            let _ = hci.send(h.kind as u8, pkt);
                        }
                    }
                    _ => {}
                }
            }
            OB_CH_HAPTIC => {
                let Some(haptic) = &self.haptic else { return };
                match h.kind {
                    OB_HAPTIC_VIB => {
                        if let Some(v) = ObHapticVib::parse(payload) {
                            haptic.vib(v.on_ms, v.intensity.into(), v.frequency_hz.into());
                        }
                    }
                    OB_HAPTIC_STOP => haptic.stop(),
                    OB_HAPTIC_IMPACT if payload.len() == ObHapticImpact::SIZE && haptic.impacts_available() => {
                        let impact = ObHapticImpact::read_from(payload);
                        if (OB_IMPACT_LIGHT..=OB_IMPACT_HEAVY).contains(&impact.kind) {
                            let _ = haptic.impact(impact.kind);
                        }
                    }
                    _ => {}
                }
            }
            OB_CH_BRIGHTNESS => {
                let Some(b) = &self.bright else { return };
                match h.kind {
                    OB_BRIGHT_SET => {
                        if let Some(set) = ObBrightSet::parse(payload) {
                            let linear = set.flags & OB_BRIGHT_LINEAR != 0;
                            let gen = self.bright_gen.fetch_add(1, Ordering::SeqCst) + 1;
                            if set.level > 0 {
                                if let Ok(mut last) = self.last_lit.lock() {
                                    *last = (set.level, linear);
                                }
                                let was_blanked = self.panel_blanked.swap(false, Ordering::AcqRel);
                                if let Some(dim) = &self.dimmer {
                                    let alpha = KmsDimmer::alpha_for_level(set.level, linear, b.info().max_nits);
                                    dim.send_alpha(alpha);
                                }
                                b.set(set.level, linear, set.fade_ms);
                                if was_blanked && b.info().panel && !b.info().node.is_empty() {
                                    let mapped = brightness::map(set.level, linear, b.info().floor, b.info().ceiling);
                                    if mapped == b.current() {
                                        let _ = fs::write(&b.info().node, format!("{mapped}\n"));
                                    }
                                }
                            } else {
                                b.set(0, linear, set.fade_ms);
                                if let Some(dim) = &self.dimmer {
                                    // Smoothly finish the final sub-0.2-nit tail into pure 0.000-nit
                                    // OLED black (#000000) over 4 hardware frames (~64 ms) while
                                    // staying cancellable if the display wakes.
                                    let dim_ref = Arc::clone(dim);
                                    let gen_ref = Arc::clone(&self.bright_gen);
                                    let start = dim_ref.current_alpha();
                                    let wait_ms = u64::from(set.fade_ms.min(500));
                                    std::thread::spawn(move || {
                                        if wait_ms > 0 {
                                            std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                                        }
                                        for num in [70u32, 42, 18, 0] {
                                            if gen_ref.load(Ordering::SeqCst) != gen {
                                                return;
                                            }
                                            let a = (u64::from(start) * u64::from(num) / 100) as u32;
                                            dim_ref.send_alpha(a);
                                            if num > 0 {
                                                std::thread::sleep(std::time::Duration::from_millis(16));
                                            }
                                        }
                                    });
                                } else if linear && b.info().panel && !b.info().node.is_empty() {
                                    let node = b.info().node.clone();
                                    let gen_ref = Arc::clone(&self.bright_gen);
                                    let blanked = Arc::clone(&self.panel_blanked);
                                    let wait_ms = u64::from(set.fade_ms.min(500)) + 25;
                                    std::thread::spawn(move || {
                                        std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                                        if gen_ref.load(Ordering::SeqCst) == gen && fs::write(&node, b"0\n").is_ok() {
                                            blanked.store(true, Ordering::Release);
                                        }
                                    });
                                }
                            }
                        }
                    }
                    OB_BRIGHT_POWER => {
                        if let Some(p) = ObBrightPower::parse(payload) {
                            let on = p.on != 0;
                            let gen = self.bright_gen.fetch_add(1, Ordering::SeqCst) + 1;
                            let why = if p.source == OB_POWER_FRAMEBUFFER {
                                "the framebuffer's power request"
                            } else {
                                "the guest"
                            };
                            b.display(on, Some(why));
                            sensors::display(on);
                            if on {
                                let (lvl, lin) = self.last_lit.lock().map(|g| *g).unwrap_or((32768, false));
                                if self.panel_blanked.swap(false, Ordering::AcqRel) && b.level() == 0 && lvl > 0 {
                                    b.set(lvl, lin, 0);
                                }
                                if let Some(dim) = &self.dimmer {
                                    // Let CoreBrightness's wake fade-in drive alpha smoothly from 0;
                                    // if no OB_BRIGHT_SET arrives within 50 ms (instant wake), restore
                                    // alpha to match the lit level so the screen never stays dark.
                                    let dim_ref = Arc::clone(dim);
                                    let gen_ref = Arc::clone(&self.bright_gen);
                                    let target = KmsDimmer::alpha_for_level(lvl, lin, b.info().max_nits);
                                    std::thread::spawn(move || {
                                        std::thread::sleep(std::time::Duration::from_millis(50));
                                        if gen_ref.load(Ordering::SeqCst) == gen && brightness::display_on() {
                                            dim_ref.send_alpha(target);
                                        }
                                    });
                                }
                            } else {
                                if let Some(dim) = &self.dimmer {
                                    dim.send_alpha(0);
                                }
                                if b.info().panel && !b.info().node.is_empty() {
                                    let node = b.info().node.clone();
                                    let gen_ref = Arc::clone(&self.bright_gen);
                                    let blanked = Arc::clone(&self.panel_blanked);
                                    std::thread::spawn(move || {
                                        std::thread::sleep(std::time::Duration::from_millis(25));
                                        if gen_ref.load(Ordering::SeqCst) == gen
                                            && !brightness::display_on()
                                            && fs::write(&node, b"0\n").is_ok()
                                        {
                                            blanked.store(true, Ordering::Release);
                                        }
                                    });
                                }
                            }
                        }
                    }
                    OB_BRIGHT_QUERY => {
                        send_bright_state(tx, b, self.dimmer.is_some());
                        let tx_cb = Arc::clone(tx);
                        b.listen(Some(Arc::new(move |s: &AlsSample| {
                            let als = ObBrightAls { millilux: s.millilux, clear: s.clear, ir: s.ir, uv: s.uv };
                            tx_cb.send(OB_CH_BRIGHTNESS, OB_BRIGHT_ALS, &als.to_bytes());
                        })));
                    }
                    _ => {}
                }
            }
            OB_CH_BATTERY if h.kind == OB_BATTERY_QUERY => {
                let Some(bat) = &self.battery else { return };
                let sample = bat.query().unwrap_or_else(|last| last);
                tx.send(OB_CH_BATTERY, OB_BATTERY_STATE, &battery_message(&sample));
                let tx_cb = Arc::clone(tx);
                bat.listen(Some(Arc::new(move |b: &battery::Sample| {
                    tx_cb.send(OB_CH_BATTERY, OB_BATTERY_STATE, &battery_message(b));
                })));
            }
            OB_CH_THERMAL if h.kind == OB_THERMAL_QUERY => {
                let Some(t) = &self.thermal else { return };
                let state = t.get();
                let tx_cb = Arc::clone(tx);
                t.on_report(Some(Arc::new(move |s: &thermal::State| {
                    tx_cb.send(OB_CH_THERMAL, OB_THERMAL_STATE, &thermal_message(s));
                })));
                tx.send(OB_CH_THERMAL, OB_THERMAL_STATE, &thermal_message(&state));
            }
            _ => {}
        }
    }

    fn clear_listeners(&self) {
        if let Some(b) = &self.bright {
            b.listen(None);
        }
        if let Some(bat) = &self.battery {
            bat.listen(None);
        }
        if let Some(t) = &self.thermal {
            t.on_report(None);
        }
        if let Ok(mut g) = self.hci.lock() {
            if let Some(hci) = g.take() {
                hci.close();
            }
        }
    }

    fn shutdown(&self) {
        self.clear_listeners();
        if let Some(h) = &self.haptic {
            h.shutdown();
        }
        if let Some(b) = &self.bright {
            b.shutdown();
        }
    }
}

fn bind_seqpacket(path: &Path) -> io::Result<OwnedFd> {
    let _ = fs::remove_file(path);
    // SAFETY: socket() takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };

    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut addr: libc::sockaddr_un = unsafe { mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let cpath = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in socket path"))?;
    let bytes = cpath.as_bytes_with_nul();
    if bytes.len() > addr.sun_path.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "socket path too long"));
    }
    for (i, &b) in bytes.iter().enumerate() {
        addr.sun_path[i] = b as libc::c_char;
    }

    let addr_len = (mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len()) as libc::socklen_t;
    // SAFETY: the descriptor is open, and addr is a live sockaddr_un whose length is passed.
    if unsafe { libc::bind(owned.as_raw_fd(), &addr as *const _ as *const libc::sockaddr, addr_len) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: listen() takes no pointers.
    if unsafe { libc::listen(owned.as_raw_fd(), 4) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(owned)
}

fn poll_readable(fd: RawFd, timeout_ms: i32) -> io::Result<bool> {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: the pollfd memory is live and the count passed matches it.
    let ret = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
    if ret < 0 {
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(err);
    }
    Ok(ret > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0)
}

fn usage() {
    eprintln!(
        "usage: oneios-gunyah hw-bridge --socket PATH [--buttons-socket PATH] [--motion-socket PATH] [--audio-socket PATH] [--ready-file PATH] [--no-touch-off]"
    );
}

/// The subcommand: ARGS are the words after its name.
pub fn run(args: Vec<String>) -> i32 {
    let mut socket_path: Option<PathBuf> = None;
    let mut buttons_socket: Option<PathBuf> = None;
    let mut motion_socket: Option<PathBuf> = None;
    let mut audio_socket: Option<PathBuf> = None;
    let mut ready_file: Option<PathBuf> = None;
    let mut no_touch_off = false;
    let mut probe_sensors = false;

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => socket_path = args.next().map(PathBuf::from),
            "--buttons-socket" => buttons_socket = args.next().map(PathBuf::from),
            "--motion-socket" => motion_socket = args.next().map(PathBuf::from),
            "--audio-socket" => audio_socket = args.next().map(PathBuf::from),
            "--ready-file" => ready_file = args.next().map(PathBuf::from),
            "--no-touch-off" => no_touch_off = true,
            "--probe-sensors" => probe_sensors = true,
            "-h" | "--help" => {
                usage();
                return 0;
            }
            other => {
                eprintln!("[hw-bridge] unknown arg: {other}");
                usage();
                std::process::exit(2);
            }
        }
    }

    if probe_sensors {
        if let Ok((srv, list)) = sensors::list(&sensors::LIST_TYPES, std::time::Duration::from_millis(1500)) {
            eprintln!("[probe] QRTR service 400 at {srv:?}");
            for (dt, res) in list {
                match res {
                    Ok(v) => {
                        for (i, (suid, a)) in v.iter().enumerate() {
                            let desc = a.as_ref().map_or_else(
                                || "(no attrs)".to_string(),
                                |a| format!("{} placement={:?}", sensors::describe(a), a.placement),
                            );
                            eprintln!("[probe]   {dt}[{i}]: {suid} {desc}");
                        }
                    }
                    Err(e) => eprintln!("[probe]   {dt}: err {e}"),
                }
            }
        }
        let Some(hub) = motion::MotionBridge::open_hub() else {
            std::process::exit(1);
        };
        let last = Arc::new(Mutex::new(sensors::Motion::default()));
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let l2 = Arc::clone(&last);
        let c2 = Arc::clone(&count);
        hub.start_with(sensors::Listeners {
            motion: Some(Arc::new(move |m: &sensors::Motion| {
                if let Ok(mut g) = l2.lock() {
                    *g = *m;
                }
                c2.fetch_add(1, Ordering::Relaxed);
                true
            })),
            light: Some(Arc::new(|mlx| eprintln!("[probe] light={mlx} mlux"))),
            pressure: None,
            proximity: None,
        });
        for i in 0..4 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let m = *last.lock().unwrap();
            let ax = sensors::axes(&m);
            eprintln!(
                "[probe t={}] n={} accel=({:.2},{:.2},{:.2}) gyro=({:.2},{:.2},{:.2}) mag=({:.2},{:.2},{:.2}) have_g={} have_m={} axes={:?}",
                i,
                count.load(Ordering::Relaxed),
                m.accel[0], m.accel[1], m.accel[2],
                m.gyro[0], m.gyro[1], m.gyro[2],
                m.mag[0], m.mag[1], m.mag[2],
                m.have_gyro, m.have_mag, ax
            );
        }
        hub.close();
        return 0;
    }

    let Some(socket_path) = socket_path else {
        eprintln!("[hw-bridge] --socket is required");
        usage();
        std::process::exit(2);
    };

    // SAFETY: on_signal only stores to an atomic, which is async-signal-safe; SIG_IGN takes no handler.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    // Probe direct Qualcomm SSC QRTR sensor hub first so we know if the front light sensor is available.
    let ssc_hub = if motion_socket.is_some() { motion::MotionBridge::open_hub() } else { None };

    // Open all 4 bridges strictly with Backend::Samsung (direct Linux sysfs/evdev, zero Android HALs).
    let mut b_opts = brightness::Options::from_env();
    b_opts.backend = Backend::Samsung;
    b_opts.hold_off = true;
    if ssc_hub.as_ref().is_some_and(|h| h.has(SensorKind::Light)) {
        b_opts.als_external = Some("Qualcomm SSC front light sensor (QRTR)".to_string());
    }
    if no_touch_off {
        b_opts.no_touch_off = true;
    }
    let bright = Bright::open(&b_opts);

    let mut bat_opts = battery::Options::from_env();
    bat_opts.backend = Backend::Samsung;
    let battery = Battery::open(&bat_opts);

    let mut th_opts = thermal::Options::from_env();
    th_opts.backend = Backend::Samsung;
    th_opts.cap_off = true; // host thermal guard in oneos-ios-kms.sh owns CPU/GPU caps
    let thermal = Thermal::open(&th_opts);

    let haptic = Haptic::open_as(None, Backend::Samsung, None);

    let bt_probe = hci_hidl::probe();
    let bt_available = bt_probe > 0;
    let bt_addr_str = hci::bt_address(BT_ADDRESS_PATH)
        .map(|a| format!("{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}", a[0], a[1], a[2], a[3], a[4], a[5]))
        .unwrap_or_else(|| "none".to_string());
    eprintln!("[hw-bt] HAL probe={bt_probe} available={bt_available} bd_addr={bt_addr_str}");

    let dimmer = KmsDimmer::from_env();

    let guest_ready = Arc::new(AtomicBool::new(false));
    let bridges = Arc::new(Bridges {
        bright,
        dimmer,
        bright_gen: Arc::new(AtomicU64::new(0)),
        panel_blanked: Arc::new(AtomicBool::new(false)),
        last_lit: Mutex::new((32768, false)),
        battery,
        thermal,
        haptic,
        bt_available,
        hci: Mutex::new(None),
        ble_filter: Arc::new(Mutex::new(BleContinuityFilter::new())),
        guest_ready: Arc::clone(&guest_ready),
    });
    let mask = bridges.channel_mask();
    eprintln!(
        "[hw-bridge] initialized (HAL-free Samsung direct): channels={mask:#x} bright={} als={} battery={} thermal={} haptic={} bt={}",
        bridges.bright.as_ref().is_some_and(|b| b.info().panel),
        bridges.bright.as_ref().is_some_and(|b| b.info().als),
        bridges.battery.is_some(),
        bridges.thermal.is_some(),
        bridges.haptic.is_some(),
        bridges.bt_available,
    );

    let listener = match bind_seqpacket(&socket_path) {
        Ok(fd) => fd,
        Err(e) => {
            eprintln!("[hw-bridge] bind {} failed: {e}", socket_path.display());
            bridges.shutdown();
            std::process::exit(1);
        }
    };

    let tx = Arc::new(Sender::new());

    let btn_stop = Arc::new(AtomicBool::new(false));
    let btn_handle = if let Some(bpath) = buttons_socket {
        let br_wake = Arc::clone(&bridges);
        let on_power = Arc::new(move || {
            if let Some(b) = &br_wake.bright {
                b.key();
            }
        });
        match buttons::spawn(bpath, Arc::clone(&btn_stop), on_power) {
            Ok(h) => Some(h),
            Err(e) => {
                eprintln!("[hw-bridge] failed starting button forwarder: {e}");
                None
            }
        }
    } else {
        None
    };

    let motion_bridge = match (ssc_hub, motion_socket) {
        (Some(hub), Some(mpath)) => {
            let light_cb = if hub.has(SensorKind::Light) && bridges.bright.is_some() {
                let br_als = Arc::clone(&bridges);
                Some(Arc::new(move |millilux: u32| {
                    if let Some(b) = &br_als.bright {
                        b.als_feed(millilux);
                    }
                }) as sensors::LightFn)
            } else {
                None
            };
            let pressure_cb = if hub.has(SensorKind::Pressure) && bridges.bright.is_some() {
                let tx_baro = Arc::clone(&tx);
                let logged = Arc::new(AtomicBool::new(false));
                Some(Arc::new(move |pa: u32| {
                    if !logged.swap(true, Ordering::Relaxed) {
                        eprintln!(
                            "[hw-motion] barometer active: first reading {:.2} hPa ({pa} Pa)",
                            f64::from(pa) / 100.0
                        );
                    }
                    let mut payload = [0u8; 16];
                    payload[..4].copy_from_slice(&pa.to_le_bytes());
                    tx_baro.send(OB_CH_BRIGHTNESS, OB_BRIGHT_PRESSURE, &payload);
                }) as sensors::PressureFn)
            } else {
                None
            };
            let proximity_cb = if bridges.bright.is_some() {
                let tx_prox = Arc::clone(&tx);
                let last_near = Arc::new(AtomicU32::new(u32::MAX));
                Some(Arc::new(move |near: bool, raw: u32| {
                    let nv = u32::from(near);
                    if last_near.swap(nv, Ordering::Relaxed) != nv {
                        eprintln!("[hw-motion] proximity -> near={near} raw={raw}");
                    }
                    let mut payload = [0u8; 16];
                    payload[..4].copy_from_slice(&nv.to_le_bytes());
                    payload[4..8].copy_from_slice(&raw.to_le_bytes());
                    tx_prox.send_reliable(OB_CH_BRIGHTNESS, OB_BRIGHT_PROXIMITY, &payload);
                }) as sensors::ProximityFn)
            } else {
                None
            };
            match motion::MotionBridge::start(hub, mpath, light_cb, pressure_cb, proximity_cb, Arc::clone(&guest_ready))
            {
                Ok(mb) => Some(mb),
                Err(e) => {
                    eprintln!("[hw-bridge] failed starting motion forwarder: {e}");
                    None
                }
            }
        }
        _ => None,
    };

    let audio_bridge = if let Some(apath) = audio_socket {
        match audio::AudioBridge::start(apath) {
            Ok(ab) => Some(ab),
            Err(e) => {
                eprintln!("[hw-bridge] failed starting HAL-free audio bridge: {e}");
                None
            }
        }
    } else {
        None
    };

    if let Some(rf) = &ready_file {
        let _ = fs::write(
            rf,
            format!(
                "channels={mask:#x} motion={} audio={} bt={}\n",
                if motion_bridge.is_some() { 1 } else { 0 },
                if audio_bridge.is_some() { 1 } else { 0 },
                if bridges.bt_available { 1 } else { 0 },
            ),
        );
    }
    eprintln!("[hw-bridge] listening on {}", socket_path.display());

    let mut buf = [0u8; OB_MAX_MESSAGE as usize];

    while !STOP.load(Ordering::Relaxed) {
        match poll_readable(listener.as_raw_fd(), 250) {
            Ok(false) => continue,
            Err(e) => {
                eprintln!("[hw-bridge] listener poll error: {e}");
                break;
            }
            Ok(true) => {}
        }

        // SAFETY: the listener is open, and null address pointers ask for no peer address.
        let client_fd = unsafe {
            libc::accept4(listener.as_raw_fd(), std::ptr::null_mut(), std::ptr::null_mut(), libc::SOCK_CLOEXEC)
        };
        if client_fd < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted && err.kind() != io::ErrorKind::WouldBlock {
                eprintln!("[hw-bridge] accept4 failed: {err}");
            }
            continue;
        }
        // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
        let client = unsafe { OwnedFd::from_raw_fd(client_fd) };
        let sockbuf: libc::c_int = 256 * 1024;
        // SAFETY: the descriptor is open, and the option value is a live c_int whose size is passed.
        unsafe {
            libc::setsockopt(
                client.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                &sockbuf as *const _ as *const libc::c_void,
                mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            libc::setsockopt(
                client.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                &sockbuf as *const _ as *const libc::c_void,
                mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
        eprintln!("[hw-bridge] crosvm connected (fd={})", client.as_raw_fd());
        tx.set(Some(client.as_raw_fd()));

        while !STOP.load(Ordering::Relaxed) {
            match poll_readable(client.as_raw_fd(), 250) {
                Ok(false) => continue,
                Err(e) => {
                    eprintln!("[hw-bridge] client poll error: {e}");
                    break;
                }
                Ok(true) => {}
            }
            // SAFETY: the descriptor is open, and the buffer is live and its length is passed.
            let n = unsafe { libc::recv(client.as_raw_fd(), buf.as_mut_ptr() as *mut libc::c_void, buf.len(), 0) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                eprintln!("[hw-bridge] recv error: {err}");
                break;
            }
            if n == 0 {
                eprintln!("[hw-bridge] crosvm disconnected");
                break;
            }
            bridges.dispatch(&tx, &buf[..n as usize]);
        }

        tx.set(None);
        bridges.clear_listeners();
    }

    eprintln!("[hw-bridge] shutting down cleanly...");
    if let Some(ab) = audio_bridge {
        ab.shutdown();
    }
    if let Some(mb) = motion_bridge {
        mb.shutdown();
    }
    btn_stop.store(true, Ordering::SeqCst);
    if let Some(h) = btn_handle {
        let _ = h.join();
    }
    bridges.shutdown();
    let _ = fs::remove_file(&socket_path);
    if let Some(rf) = &ready_file {
        let _ = fs::remove_file(rf);
    }
    0
}
