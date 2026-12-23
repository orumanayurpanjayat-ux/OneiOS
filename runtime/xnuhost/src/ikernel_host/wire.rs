// SPDX-License-Identifier: MIT
//! The wire formats of ikernel's host links, implemented from their published description (iDroid's
//! `kernel/hostlink.h` and `kernel/display_link.h`; no code of that GPL project is in this file). Every word is
//! little-endian. ikernel serves the panel, audio, battery, torch and volume links; xnuhost is their client. The GPU host's
//! frames use OneiOS's own scanout link (scanout_link.rs), not iDroid's AHardwareBuffer display link.
//!
//! | Link | Transport | Server -> client | Client -> server |
//! |---|---|---|---|
//! | panel | TCP 127.0.0.1:port | 16-byte 'IDFB' (+ RGBA), 'IDPW', 'IDSR', 'IDCX' (+ 36 B f32x9) | 20-byte 'IDTC', 'IDTM', 'IDKY', 'IDCR', 'IDSN', 'IDNP', 'IDCO'; 48-byte 'IDDM'; 80-byte 'IDCM' |
//! | audio | TCP port + 1 | 16-byte 'IDAU', then interleaved PCM | nothing |
//! | battery | Unix stream (--battery-socket) | nothing | 40-byte 'IDBT' |
//! | torch | Unix stream (--torch-socket) | 12-byte 'IDTR' | 16-byte 'IDTS' |
//! | volume | Unix stream (`volume.sock` beside the root) | 8-byte 'IDVL' | nothing |

use onebridges::sensors::compass::CompassSample;

/// A tag's word: the four ASCII bytes read as a little-endian u32 ('IDFB' is 0x42464449).
pub const fn tag(t: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*t)
}

pub const IDFB: u32 = tag(b"IDFB");
pub const IDPW: u32 = tag(b"IDPW");
pub const IDSR: u32 = tag(b"IDSR");
pub const IDCX: u32 = tag(b"IDCX");
pub const IDTC: u32 = tag(b"IDTC");
pub const IDTP: u32 = tag(b"IDTP");
pub const IDPT: u32 = tag(b"IDPT");
pub const IDTM: u32 = tag(b"IDTM");
pub const IDKY: u32 = tag(b"IDKY");
pub const IDCR: u32 = tag(b"IDCR");
pub const IDSN: u32 = tag(b"IDSN");
pub const IDDM: u32 = tag(b"IDDM");
pub const IDCM: u32 = tag(b"IDCM");
pub const IDNP: u32 = tag(b"IDNP");
pub const IDCO: u32 = tag(b"IDCO");
pub const IDAU: u32 = tag(b"IDAU");
pub const IDBT: u32 = tag(b"IDBT");
pub const IDTS: u32 = tag(b"IDTS");
pub const IDTR: u32 = tag(b"IDTR");
pub const IDVL: u32 = tag(b"IDVL");

/// The largest panel side a frame header may name (the reference server takes 320..4096).
pub const MAX_SIDE: u32 = 8192;

/// A touch's phase in 'IDTC'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Phase {
    Down = 0,
    Move = 1,
    Up = 2,
    Cancel = 3,
}

/// The motion and ambient-light sensors' numbers in 'IDSR' and 'IDSN'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Sensor {
    Accelerometer = 1,
    Gyro = 2,
    Magnetometer = 3,
    DeviceMotion = 4,
    Orientation = 5,
    /// Ambient light sensor (CIE XYZ with Y in lux).
    AmbientLight = 6,
    /// The compass's device motion.
    CompassMotion = 7,
}

impl Sensor {
    pub const ALL: [Sensor; 7] = [
        Sensor::Accelerometer,
        Sensor::Gyro,
        Sensor::Magnetometer,
        Sensor::DeviceMotion,
        Sensor::Orientation,
        Sensor::AmbientLight,
        Sensor::CompassMotion,
    ];
    /// The length of a table by [`Sensor::index`].
    pub const COUNT: usize = Sensor::CompassMotion as usize;

    pub fn from_u32(n: u32) -> Option<Sensor> {
        Self::ALL.into_iter().find(|s| *s as u32 == n)
    }

    /// 0-based index for per-sensor tables.
    pub fn index(self) -> usize {
        self as usize - 1
    }
}

/// HID usage pages and usages of the phone's buttons and external keyboards ('IDKY').
pub const PAGE_KEYBOARD: u16 = 0x07;
pub const PAGE_CONSUMER: u32 = 0x0c;
pub const PAGE_TELEPHONY: u32 = 0x0b;
pub const USAGE_POWER: u32 = 0x30;
pub const USAGE_VOLUME_UP: u32 = 0xe9;
pub const USAGE_VOLUME_DOWN: u32 = 0xea;
pub const USAGE_PLAY_PAUSE: u32 = 0xcd;
pub const USAGE_NEXT_TRACK: u32 = 0xb5;
pub const USAGE_PREVIOUS_TRACK: u32 = 0xb6;
pub const USAGE_ACTION_BUTTON: u32 = 0x2d;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireError {
    /// A tag this side does not take: the stream is out of step and must be closed.
    UnknownTag(u32),
    /// A frame header whose size is out of range (or whose byte count overflows).
    BadFrame { width: u32, height: u32 },
    /// A record whose fields are invalid.
    BadValue,
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WireError::UnknownTag(t) => write!(f, "unknown tag {:#010x} ({})", t, tag_text(*t)),
            WireError::BadFrame { width, height } => write!(f, "frame {width}x{height} out of range"),
            WireError::BadValue => f.write_str("invalid field"),
        }
    }
}

/// A tag as text, for log lines ("IDFB").
pub fn tag_text(t: u32) -> String {
    t.to_le_bytes().iter().map(|&b| if b.is_ascii_graphic() { b as char } else { '?' }).collect()
}

fn word(b: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]])
}

fn put(out: &mut [u8], i: usize, v: u32) {
    out[4 * i..4 * i + 4].copy_from_slice(&v.to_le_bytes());
}

// ---- the panel link: server to client ---------------------------------------------------------------------------

/// A 16-byte header from the panel link's server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelMsg {
    /// RGBA8 pixels follow: `width * height * 4` bytes.
    Frame { width: u32, height: u32, seq: u32 },
    /// The panel's power and how often iOS draws at most (0: the server does not say).
    Power { on: bool, refresh_hz: u32 },
    /// How often iOS wants a sensor's samples: microseconds between them, 0 off.
    SensorRate { sensor: Sensor, interval_us: u32 },
    /// Display 3x3 linear-RGB colour matrix (Night Shift / True Tone): 36 bytes (9 little-endian f32) follow.
    ColorMatrix { seq: u32 },
}

impl PanelMsg {
    pub fn decode(h: &[u8; 16]) -> Result<PanelMsg, WireError> {
        let (t, a, b, c) = (word(h, 0), word(h, 1), word(h, 2), word(h, 3));
        match t {
            IDFB => {
                if a == 0 || b == 0 || a > MAX_SIDE || b > MAX_SIDE {
                    return Err(WireError::BadFrame { width: a, height: b });
                }
                Ok(PanelMsg::Frame { width: a, height: b, seq: c })
            }
            IDPW => Ok(PanelMsg::Power { on: a != 0, refresh_hz: b }),
            IDSR => match Sensor::from_u32(a) {
                Some(sensor) => Ok(PanelMsg::SensorRate { sensor, interval_us: b }),
                None => Err(WireError::BadValue),
            },
            IDCX => Ok(PanelMsg::ColorMatrix { seq: a }),
            other => Err(WireError::UnknownTag(other)),
        }
    }

    /// The bytes of payload that follow this header.
    pub fn payload_len(&self) -> usize {
        match *self {
            PanelMsg::Frame { width, height, .. } => width as usize * height as usize * 4,
            PanelMsg::ColorMatrix { .. } => 36,
            _ => 0,
        }
    }

    pub fn encode(&self) -> [u8; 16] {
        let mut o = [0u8; 16];
        let (t, a, b, c) = match *self {
            PanelMsg::Frame { width, height, seq } => (IDFB, width, height, seq),
            PanelMsg::Power { on, refresh_hz } => (IDPW, u32::from(on), refresh_hz, 0),
            PanelMsg::SensorRate { sensor, interval_us } => (IDSR, sensor as u32, interval_us, 0),
            PanelMsg::ColorMatrix { seq } => (IDCX, seq, 0, 0),
        };
        put(&mut o, 0, t);
        put(&mut o, 1, a);
        put(&mut o, 2, b);
        put(&mut o, 3, c);
        o
    }
}

/// Decodes the 36-byte payload of [`PanelMsg::ColorMatrix`] into nine row-major linear-RGB f32 coefficients.
pub fn decode_color_matrix(payload: &[u8; 36]) -> [f32; 9] {
    let mut m = [0.0f32; 9];
    for (i, slot) in m.iter_mut().enumerate() {
        *slot = f32::from_bits(word(payload, i));
    }
    m
}

/// Encodes nine row-major linear-RGB f32 coefficients into the 36-byte payload of [`PanelMsg::ColorMatrix`].
pub fn encode_color_matrix(m: &[f32; 9]) -> [u8; 36] {
    let mut o = [0u8; 36];
    for (i, v) in m.iter().enumerate() {
        put(&mut o, i, v.to_bits());
    }
    o
}

// ---- the panel link: client to server ---------------------------------------------------------------------------

fn record(t: u32, w: [u32; 4]) -> [u8; 20] {
    let mut o = [0u8; 20];
    put(&mut o, 0, t);
    for (i, v) in w.into_iter().enumerate() {
        put(&mut o, i + 1, v);
    }
    o
}

/// 'IDTC': a finger's change; x and y are 0..1 across the panel from its top left.
pub fn touch(finger: u32, phase: Phase, x: f32, y: f32) -> [u8; 20] {
    record(IDTC, [finger, phase as u32, x.to_bits(), y.to_bits()])
}

/// 'IDTP': a trackpad finger's change (macOS); x and y are 0..1 across the surface from its top left.
pub fn trackpad(finger: u32, phase: Phase, x: f32, y: f32) -> [u8; 20] {
    record(IDTP, [finger, phase as u32, x.to_bits(), y.to_bits()])
}

/// 'IDPT': a desktop pointer event (macOS); `buttons` is a 5-bit button mask (bit 0 left, 1 right, 2 middle, 3 side,
/// 4 extra), `absolute` selects normalized 0..1 coordinates (`true`) vs relative deltas (`false`).
pub fn pointer(buttons: u32, absolute: bool, x: f32, y: f32) -> [u8; 20] {
    record(IDPT, [buttons & 0x1f, u32::from(absolute), x.to_bits(), y.to_bits()])
}

/// 'IDTM': when the touches and samples that follow happened, CLOCK_MONOTONIC nanoseconds (0: when they arrive).
pub fn time(ns: u64) -> [u8; 20] {
    record(IDTM, [ns as u32, (ns >> 32) as u32, 0, 0])
}

/// 'IDKY': a button's change.
pub fn key(page: u32, usage: u32, down: bool) -> [u8; 20] {
    record(IDKY, [page, usage, u32::from(down), 0])
}

/// 'IDCR': a wheel's vertical turn (backward compatible with `wheel_xy(amount, 0.0)`).
pub fn wheel(amount: f32) -> [u8; 20] {
    wheel_xy(amount, 0.0)
}

/// 'IDCR': a wheel's vertical (`dy`) and horizontal (`dx`) turn.
pub fn wheel_xy(dy: f32, dx: f32) -> [u8; 20] {
    record(IDCR, [dy.to_bits(), dx.to_bits(), 0, 0])
}

/// 'IDSN': a sample in iOS's axes and units.
pub fn sensor(s: Sensor, xyz: [f32; 3]) -> [u8; 20] {
    record(IDSN, [s as u32, xyz[0].to_bits(), xyz[1].to_bits(), xyz[2].to_bits()])
}

/// 'IDNP': 1 the client takes no picture the GPU host shows itself, 0 every picture again.
pub fn no_pictures(none: bool) -> [u8; 20] {
    record(IDNP, [u32::from(none), 0, 0, 0])
}

/// 'IDCO': 1 opt in to receiving 'IDCX' display colour matrices, 0 opt out.
pub fn color_opt_in(enable: bool) -> [u8; 20] {
    record(IDCO, [u32::from(enable), 0, 0, 0])
}

/// A device motion sample: attitude quaternion (x, y, z, w), rotation rate (rad/s), user acceleration (g).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DeviceMotion {
    pub attitude: [f32; 4],
    pub rotation_rate: [f32; 3],
    pub user_acceleration: [f32; 3],
}

/// 'IDDM': 48 bytes.
pub fn device_motion(m: &DeviceMotion) -> [u8; 48] {
    let mut o = [0u8; 48];
    put(&mut o, 0, IDDM);
    let all = m.attitude.iter().chain(&m.rotation_rate).chain(&m.user_acceleration);
    for (i, v) in all.enumerate() {
        put(&mut o, i + 1, v.to_bits());
    }
    o
}

/// 'IDCM': 80 bytes, the compass's motion: attitude (x magnetic north, y west, z up), rotation rate, user acceleration,
/// the field and the phone's part of it, the heading and its accuracy, then the calibration level with 0x100 when the
/// rotation rate is the gyroscope's.
pub fn compass_motion(m: &CompassSample) -> [u8; 80] {
    let mut o = [0u8; 80];
    put(&mut o, 0, IDCM);
    let vectors = m.attitude.iter().chain(&m.rotation_rate).chain(&m.user_acceleration).chain(&m.mag_raw);
    let all = vectors.chain(&m.mag_bias).chain([&m.heading_deg, &m.heading_accuracy_deg]);
    for (i, v) in all.enumerate() {
        put(&mut o, i + 1, v.to_bits());
    }
    put(&mut o, 19, m.level | if m.gyro { 0x100 } else { 0 });
    o
}

/// What a panel server reads from a client (the tests' and the fake server's decoder).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClientMsg {
    Touch { finger: u32, phase: u32, x: f32, y: f32 },
    Trackpad { finger: u32, phase: u32, x: f32, y: f32 },
    Pointer { buttons: u32, absolute: bool, x: f32, y: f32 },
    Time(u64),
    Key { page: u32, usage: u32, down: bool },
    Wheel(f32),
    WheelXy { dy: f32, dx: f32 },
    Sensor { sensor: u32, xyz: [f32; 3] },
    DeviceMotion(DeviceMotion),
    CompassMotion(CompassSample),
    NoPictures(bool),
    ColorOptIn(bool),
}

impl ClientMsg {
    /// Decodes one record from the front of `b`: the message and its length, None when `b` holds less than one.
    pub fn decode(b: &[u8]) -> Result<Option<(ClientMsg, usize)>, WireError> {
        if b.len() < 20 {
            return Ok(None);
        }
        let w = |i| word(b, i);
        let f = |i| f32::from_bits(word(b, i));
        let m = match w(0) {
            IDTC => ClientMsg::Touch { finger: w(1), phase: w(2), x: f(3), y: f(4) },
            IDTP => ClientMsg::Trackpad { finger: w(1), phase: w(2), x: f(3), y: f(4) },
            IDPT => ClientMsg::Pointer { buttons: w(1) & 0x1f, absolute: w(2) != 0, x: f(3), y: f(4) },
            IDTM => ClientMsg::Time(u64::from(w(1)) | u64::from(w(2)) << 32),
            IDKY => ClientMsg::Key { page: w(1), usage: w(2), down: w(3) != 0 },
            IDCR => {
                if w(2) == 0 {
                    ClientMsg::Wheel(f(1))
                } else {
                    ClientMsg::WheelXy { dy: f(1), dx: f(2) }
                }
            }
            IDSN => ClientMsg::Sensor { sensor: w(1), xyz: [f(2), f(3), f(4)] },
            IDNP => ClientMsg::NoPictures(w(1) != 0),
            IDCO => ClientMsg::ColorOptIn(w(1) != 0),
            IDDM => {
                if b.len() < 48 {
                    return Ok(None);
                }
                let m = DeviceMotion {
                    attitude: [f(1), f(2), f(3), f(4)],
                    rotation_rate: [f(5), f(6), f(7)],
                    user_acceleration: [f(8), f(9), f(10)],
                };
                return Ok(Some((ClientMsg::DeviceMotion(m), 48)));
            }
            IDCM => {
                if b.len() < 80 {
                    return Ok(None);
                }
                let m = CompassSample {
                    attitude: [f(1), f(2), f(3), f(4)],
                    rotation_rate: [f(5), f(6), f(7)],
                    user_acceleration: [f(8), f(9), f(10)],
                    mag_raw: [f(11), f(12), f(13)],
                    mag_bias: [f(14), f(15), f(16)],
                    heading_deg: f(17),
                    heading_accuracy_deg: f(18),
                    level: w(19) & 0xff,
                    gyro: w(19) & 0x100 != 0,
                };
                return Ok(Some((ClientMsg::CompassMotion(m), 80)));
            }
            other => return Err(WireError::UnknownTag(other)),
        };
        Ok(Some((m, 20)))
    }
}

// ---- the audio link ------------------------------------------------------------------------------------------------

/// 'IDAU': what the samples that follow are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFormat {
    pub rate: u32,
    pub channels: u32,
    pub bits: u32,
}

impl AudioFormat {
    pub fn decode(h: &[u8; 16]) -> Result<AudioFormat, WireError> {
        match word(h, 0) {
            IDAU => {
                let f = AudioFormat { rate: word(h, 1), channels: word(h, 2), bits: word(h, 3) };
                if f.rate == 0 || f.channels == 0 || f.channels > 8 || !matches!(f.bits, 8 | 16 | 24 | 32) {
                    return Err(WireError::BadValue);
                }
                Ok(f)
            }
            other => Err(WireError::UnknownTag(other)),
        }
    }

    pub fn encode(&self) -> [u8; 16] {
        let mut o = [0u8; 16];
        put(&mut o, 0, IDAU);
        put(&mut o, 1, self.rate);
        put(&mut o, 2, self.channels);
        put(&mut o, 3, self.bits);
        o
    }

    /// Bytes of one frame (a sample of each channel).
    pub fn frame_bytes(&self) -> usize {
        self.channels as usize * (self.bits as usize / 8)
    }
}

/// 'IDVL': the speaker's volume, 0..1 (clamped; NaN is 1, as no change).
pub fn decode_volume(b: &[u8; 8]) -> Result<f32, WireError> {
    if word(b, 0) != IDVL {
        return Err(WireError::UnknownTag(word(b, 0)));
    }
    let v = f32::from_bits(word(b, 1));
    Ok(if v.is_nan() { 1.0 } else { v.clamp(0.0, 1.0) })
}

pub fn encode_volume(v: f32) -> [u8; 8] {
    let mut o = [0u8; 8];
    put(&mut o, 0, IDVL);
    put(&mut o, 1, v.to_bits());
    o
}

// ---- the battery link ----------------------------------------------------------------------------------------------

/// BatteryManager's status numbers, as the link carries them.
pub const BATTERY_STATUS_UNKNOWN: i32 = 1;
pub const BATTERY_STATUS_CHARGING: i32 = 2;
pub const BATTERY_STATUS_DISCHARGING: i32 = 3;
pub const BATTERY_STATUS_NOT_CHARGING: i32 = 4;
pub const BATTERY_STATUS_FULL: i32 = 5;
/// BatteryManager.BATTERY_PLUGGED_AC / _USB / _WIRELESS.
pub const BATTERY_PLUGGED_AC: i32 = 1;
pub const BATTERY_PLUGGED_USB: i32 = 2;

/// One 'IDBT' reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BatteryReport {
    pub percent: i32,
    pub status: i32,
    pub plugged: i32,
    pub present: i32,
    /// tenths of a degree Celsius
    pub temperature: i32,
    pub millivolts: i32,
    /// into the battery, negative while it discharges
    pub milliamps: i32,
    /// mAh left, -1 unknown
    pub charge: i32,
    /// -1 unknown
    pub cycles: i32,
}

impl BatteryReport {
    /// The ranges the server accepts; a record outside them is dropped there, so it is not sent.
    pub fn valid(&self) -> bool {
        (0..=100).contains(&self.percent)
            && (1..=5).contains(&self.status)
            && self.plugged >= 0
            && (self.present == 0 || self.present == 1)
            && (-2731..=2000).contains(&self.temperature)
            && (0..=100_000).contains(&self.millivolts)
            && (-100_000..=100_000).contains(&self.milliamps)
            && self.charge >= -1
            && self.cycles >= -1
    }

    pub fn encode(&self) -> [u8; 40] {
        let mut o = [0u8; 40];
        put(&mut o, 0, IDBT);
        let f = [
            self.percent,
            self.status,
            self.plugged,
            self.present,
            self.temperature,
            self.millivolts,
            self.milliamps,
            self.charge,
            self.cycles,
        ];
        for (i, v) in f.into_iter().enumerate() {
            put(&mut o, i + 1, v as u32);
        }
        o
    }
}

// ---- the torch link ------------------------------------------------------------------------------------------------

pub const TORCH_AVAILABLE: u32 = 1 << 0;
pub const TORCH_ON: u32 = 1 << 1;
pub const TORCH_HAS_FLASH: u32 = 1 << 2;
pub const TORCH_CAPABILITY: u32 = 1 << 3;
pub const TORCH_BRIDGE_ENABLED: u32 = 1 << 4;

/// 'IDTS': the torch as the host has it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TorchStatus {
    pub flags: u32,
    /// 1 on/off only, 0 no flash
    pub max_strength: u32,
    pub level: f32,
}

impl TorchStatus {
    pub fn encode(&self) -> [u8; 16] {
        let mut o = [0u8; 16];
        put(&mut o, 0, IDTS);
        put(&mut o, 1, self.flags);
        put(&mut o, 2, self.max_strength);
        put(&mut o, 3, self.level.to_bits());
        o
    }
}

/// 'IDTR': what iOS asks of the torch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TorchRequest {
    Off,
    On(f32),
    /// Off, if the torch is still the one iOS turned on.
    Release,
}

impl TorchRequest {
    pub fn decode(b: &[u8; 12]) -> Result<TorchRequest, WireError> {
        if word(b, 0) != IDTR {
            return Err(WireError::UnknownTag(word(b, 0)));
        }
        let level = f32::from_bits(word(b, 2));
        match word(b, 1) {
            0 => Ok(TorchRequest::Off),
            1 if level.is_finite() => Ok(TorchRequest::On(level.clamp(0.0, 1.0))),
            2 => Ok(TorchRequest::Release),
            _ => Err(WireError::BadValue),
        }
    }

    pub fn encode(&self) -> [u8; 12] {
        let mut o = [0u8; 12];
        put(&mut o, 0, IDTR);
        let (op, level) = match *self {
            TorchRequest::Off => (0, 0.0),
            TorchRequest::On(l) => (1, l),
            TorchRequest::Release => (2, 0.0),
        };
        put(&mut o, 1, op);
        put(&mut o, 2, f32::to_bits(level));
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_the_published_words() {
        assert_eq!(IDFB, 0x4246_4449);
        assert_eq!(IDPW, 0x5750_4449);
        assert_eq!(IDTC, 0x4354_4449);
        assert_eq!(IDTP, 0x5054_4449);
        assert_eq!(IDPT, 0x5450_4449);
        assert_eq!(IDKY, 0x594b_4449);
        assert_eq!(PAGE_KEYBOARD, 0x07);
        assert_eq!(IDCR, 0x5243_4449);
        assert_eq!(IDTM, 0x4d54_4449);
        assert_eq!(IDNP, 0x504e_4449);
        assert_eq!(IDCO, 0x4f43_4449);
        assert_eq!(IDCX, 0x5843_4449);
        assert_eq!(IDSR, 0x5253_4449);
        assert_eq!(IDSN, 0x4e53_4449);
        assert_eq!(IDDM, 0x4d44_4449);
        assert_eq!(IDAU, 0x5541_4449);
        assert_eq!(IDBT, 0x5442_4449);
        assert_eq!(IDVL, 0x4c56_4449);
        assert_eq!(tag_text(IDFB), "IDFB");
    }

    #[test]
    fn panel_headers_round_trip_and_reject_bad_frames() {
        for m in [
            PanelMsg::Frame { width: 1440, height: 3120, seq: 7 },
            PanelMsg::Power { on: true, refresh_hz: 120 },
            PanelMsg::Power { on: false, refresh_hz: 0 },
            PanelMsg::SensorRate { sensor: Sensor::Gyro, interval_us: 10_000 },
            PanelMsg::SensorRate { sensor: Sensor::AmbientLight, interval_us: 100_000 },
            PanelMsg::ColorMatrix { seq: 42 },
        ] {
            assert_eq!(PanelMsg::decode(&m.encode()), Ok(m));
        }
        assert_eq!(PanelMsg::ColorMatrix { seq: 1 }.payload_len(), 36);
        let mat = [1.0f32, 0.0, 0.0, 0.0, 0.9, -0.02, 0.0, 0.01, 0.7];
        assert_eq!(decode_color_matrix(&encode_color_matrix(&mat)), mat);
        let f = PanelMsg::Frame { width: 1440, height: 3120, seq: 1 };
        assert_eq!(f.payload_len(), 1440 * 3120 * 4);
        let mut bad = f.encode();
        bad[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert!(matches!(PanelMsg::decode(&bad), Err(WireError::BadFrame { .. })));
        bad[4..8].copy_from_slice(&(MAX_SIDE + 1).to_le_bytes());
        assert!(matches!(PanelMsg::decode(&bad), Err(WireError::BadFrame { .. })));
        let mut unknown = f.encode();
        unknown[..4].copy_from_slice(b"XXXX");
        assert!(matches!(PanelMsg::decode(&unknown), Err(WireError::UnknownTag(_))));
        let mut sensor = PanelMsg::SensorRate { sensor: Sensor::Gyro, interval_us: 1 }.encode();
        sensor[4..8].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(PanelMsg::decode(&sensor), Err(WireError::BadValue));
    }

    #[test]
    fn client_records_have_the_published_layout() {
        let t = touch(3, Phase::Move, 0.25, 0.75);
        assert_eq!(&t[..4], b"IDTC");
        assert_eq!(&t[4..8], &3u32.to_le_bytes());
        assert_eq!(&t[8..12], &1u32.to_le_bytes());
        assert_eq!(&t[12..16], &0.25f32.to_le_bytes());
        assert_eq!(&t[16..20], &0.75f32.to_le_bytes());
        let tm = time(0x1122_3344_5566_7788);
        assert_eq!(&tm[4..12], &0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(&tm[12..], &[0; 8]);
        let k = key(PAGE_CONSUMER, USAGE_VOLUME_UP, true);
        assert_eq!(ClientMsg::decode(&k), Ok(Some((ClientMsg::Key { page: 0x0c, usage: 0xe9, down: true }, 20))));
        let s = sensor(Sensor::Accelerometer, [0.0, 0.0, -1.0]);
        assert_eq!(ClientMsg::decode(&s), Ok(Some((ClientMsg::Sensor { sensor: 1, xyz: [0.0, 0.0, -1.0] }, 20))));
        assert_eq!(ClientMsg::decode(&no_pictures(true)), Ok(Some((ClientMsg::NoPictures(true), 20))));
        assert_eq!(ClientMsg::decode(&color_opt_in(true)), Ok(Some((ClientMsg::ColorOptIn(true), 20))));
        assert_eq!(ClientMsg::decode(&color_opt_in(false)), Ok(Some((ClientMsg::ColorOptIn(false), 20))));
        assert_eq!(ClientMsg::decode(&wheel(1.5)), Ok(Some((ClientMsg::Wheel(1.5), 20))));
        assert_eq!(ClientMsg::decode(&wheel_xy(-2.0, 3.5)), Ok(Some((ClientMsg::WheelXy { dy: -2.0, dx: 3.5 }, 20))));
        let tp = trackpad(1, Phase::Move, 0.4, 0.6);
        assert_eq!(&tp[..4], b"IDTP");
        assert_eq!(
            ClientMsg::decode(&tp),
            Ok(Some((ClientMsg::Trackpad { finger: 1, phase: Phase::Move as u32, x: 0.4, y: 0.6 }, 20)))
        );
        let pt_rel = pointer(0x3f, false, -4.5, 8.25);
        assert_eq!(&pt_rel[..4], b"IDPT");
        assert_eq!(
            ClientMsg::decode(&pt_rel),
            Ok(Some((ClientMsg::Pointer { buttons: 0x1f, absolute: false, x: -4.5, y: 8.25 }, 20)))
        );
        let pt_abs = pointer(1, true, 0.5, 0.25);
        assert_eq!(
            ClientMsg::decode(&pt_abs),
            Ok(Some((ClientMsg::Pointer { buttons: 1, absolute: true, x: 0.5, y: 0.25 }, 20)))
        );
        let kb = key(u32::from(PAGE_KEYBOARD), 0x04, true);
        assert_eq!(ClientMsg::decode(&kb), Ok(Some((ClientMsg::Key { page: 0x07, usage: 0x04, down: true }, 20))));
        let m = DeviceMotion {
            attitude: [0.0, 0.0, 0.0, 1.0],
            rotation_rate: [0.1, 0.2, 0.3],
            user_acceleration: [0.01, 0.02, 0.03],
        };
        let dm = device_motion(&m);
        assert_eq!(dm.len(), 48);
        assert_eq!(&dm[44..], &[0; 4]);
        assert_eq!(ClientMsg::decode(&dm[..20]), Ok(None));
        assert_eq!(ClientMsg::decode(&dm), Ok(Some((ClientMsg::DeviceMotion(m), 48))));
        assert_eq!(ClientMsg::decode(&t[..19]), Ok(None));
        let c = CompassSample {
            attitude: [0.0, 0.0, -0.5, 0.5],
            rotation_rate: [0.1, 0.2, 0.3],
            user_acceleration: [0.01, 0.02, 0.03],
            mag_raw: [20.0, 1.0, -40.0],
            mag_bias: [3.0, 4.0, 5.0],
            heading_deg: 271.5,
            heading_accuracy_deg: 10.0,
            level: 5,
            gyro: true,
        };
        let cm = compass_motion(&c);
        assert_eq!(&cm[..4], b"IDCM");
        assert_eq!(&cm[68..72], &271.5f32.to_le_bytes());
        assert_eq!(&cm[76..], &0x105u32.to_le_bytes());
        assert_eq!(ClientMsg::decode(&cm[..79]), Ok(None));
        assert_eq!(ClientMsg::decode(&cm), Ok(Some((ClientMsg::CompassMotion(c), 80))));
        assert_eq!(Sensor::from_u32(7), Some(Sensor::CompassMotion));
        assert_eq!(Sensor::from_u32(6), Some(Sensor::AmbientLight));
        assert_eq!(Sensor::from_u32(8), None);
        assert!(Sensor::ALL.iter().all(|s| s.index() < Sensor::COUNT));
    }

    #[test]
    fn audio_volume_battery_and_torch_records() {
        let f = AudioFormat { rate: 48_000, channels: 2, bits: 16 };
        assert_eq!(AudioFormat::decode(&f.encode()), Ok(f));
        assert_eq!(f.frame_bytes(), 4);
        let mut bad = f.encode();
        bad[12..16].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(AudioFormat::decode(&bad), Err(WireError::BadValue));
        assert_eq!(decode_volume(&encode_volume(0.5)), Ok(0.5));
        assert_eq!(decode_volume(&encode_volume(3.0)), Ok(1.0));
        assert_eq!(decode_volume(&encode_volume(f32::NAN)), Ok(1.0));
        let r = BatteryReport {
            percent: 80,
            status: BATTERY_STATUS_CHARGING,
            plugged: BATTERY_PLUGGED_USB,
            present: 1,
            temperature: 312,
            millivolts: 4100,
            milliamps: 900,
            charge: 4000,
            cycles: -1,
        };
        assert!(r.valid());
        let b = r.encode();
        assert_eq!(&b[..4], b"IDBT");
        assert_eq!(&b[36..40], &(-1i32).to_le_bytes());
        assert!(!BatteryReport { percent: 101, ..r }.valid());
        assert!(!BatteryReport { status: 0, ..r }.valid());
        for q in [TorchRequest::Off, TorchRequest::On(0.5), TorchRequest::Release] {
            assert_eq!(TorchRequest::decode(&q.encode()), Ok(q));
        }
        let mut nan = TorchRequest::On(1.0).encode();
        nan[8..12].copy_from_slice(&f32::NAN.to_le_bytes());
        assert_eq!(TorchRequest::decode(&nan), Err(WireError::BadValue));
        let s = TorchStatus { flags: TORCH_AVAILABLE | TORCH_HAS_FLASH, max_strength: 1, level: 0.0 }.encode();
        assert_eq!(&s[..4], b"IDTS");
        assert_eq!(&s[4..8], &5u32.to_le_bytes());
    }
}
