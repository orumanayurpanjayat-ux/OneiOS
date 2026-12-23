// SPDX-License-Identifier: GPL-3.0-or-later

//! Port of iDroid's `kernel/display_link.h`: the display link to iDroid's Android app. The GPU's host process draws
//! each presented frame into an AHardwareBuffer (a Vulkan swapchain image) and sends the buffer's handle; the app
//! gives it to SurfaceFlinger as its panel layer's buffer and says when it is off the screen.
//!
//! A SOCK_SEQPACKET unix socket, one message a packet, 32-bit little-endian words.
//!
//! Host to app:
//! - a buffer: 'IDBF', id low, id high, width, height. The next packet is the buffer's handle, as
//!   AHardwareBuffer_sendHandleToUnixSocket writes it. Sent once a buffer, before its first frame.
//! - a frame: 'IDFR', id low, id high, sequence, flags. Bit 0: the packet carries an acquire fence. Bit 1: this host
//!   accepts release fences and retains frames until they are released even if the app's layer goes away.
//!
//! App to host:
//! - released: 'IDRL', sequence, flags. Bit 0: exactly one release fence is attached.
//! - showing: 'IDSH', 1 or 0, supports release fences (1 or 0), then the protocol version.
//!
//! OneiOS has no app: its frames go to xnuhost over the scanout link (`scanout.rs`, PROTOCOL.md). This link stays
//! for iDroid's app (`--display RELAY`).

pub const LINK_NAME: &str = "idroid-display";

pub const BUFFER: u32 = 0x4642_4449; // 'IDBF'
pub const FRAME: u32 = 0x5246_4449; // 'IDFR'
pub const RELEASED: u32 = 0x4c52_4449; // 'IDRL'
pub const SHOWING: u32 = 0x4853_4449; // 'IDSH'
pub const REFRESH: u32 = 0x5252_4449; // 'IDRR'

pub const ACQUIRE_FENCE: u32 = 1 << 0;
pub const RELEASE_FENCES: u32 = 1 << 1;
pub const RELEASE_FENCE: u32 = 1 << 0;

pub const VERSION: u32 = 1;

pub const REFRESH_MIN_HZ: u32 = 30;
pub const REFRESH_MAX_HZ: u32 = 480;
pub const REFRESH_PERIOD_MIN_NS: i64 = 1_000_000_000 / REFRESH_MAX_HZ as i64;
pub const REFRESH_PERIOD_MAX_NS: i64 = 1_000_000_000 / REFRESH_MIN_HZ as i64;

/// Parses an `IDRR` live refresh packet into its period in nanoseconds when within `[30 Hz, 480 Hz]`.
pub fn parse_refresh_packet(p: &Packet) -> Option<i64> {
    if p.magic != REFRESH {
        return None;
    }
    let v = (u64::from(p.b) << 32) | u64::from(p.a);
    (v >= REFRESH_PERIOD_MIN_NS as u64 && v <= REFRESH_PERIOD_MAX_NS as u64).then_some(v as i64)
}

/// Converts a physical display refresh rate in millihertz (within `[30 Hz, 480 Hz]`) to its period in nanoseconds.
pub fn refresh_mhz_to_period_ns(refresh_mhz: u32) -> i64 {
    if !(REFRESH_MIN_HZ * 1000..=REFRESH_MAX_HZ * 1000).contains(&refresh_mhz) {
        return 0;
    }
    1_000_000_000_000i64 / i64::from(refresh_mhz)
}

/// `struct DisplayPacket`: magic, then a, b, c, d as the message's kind says, in its order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    pub magic: u32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub d: u32,
}

pub const PACKET_SIZE: usize = 20;

impl Packet {
    pub fn encode(&self) -> [u8; PACKET_SIZE] {
        let mut out = [0u8; PACKET_SIZE];
        for (i, w) in [self.magic, self.a, self.b, self.c, self.d].iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
        }
        out
    }

    pub fn decode(b: &[u8]) -> Option<Packet> {
        if b.len() != PACKET_SIZE {
            return None;
        }
        let w = |i: usize| u32::from_le_bytes(b[4 * i..4 * i + 4].try_into().unwrap());
        Some(Packet { magic: w(0), a: w(1), b: w(2), c: w(3), d: w(4) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn magics_spell_their_names() {
        assert_eq!(&BUFFER.to_le_bytes(), b"IDBF");
        assert_eq!(&FRAME.to_le_bytes(), b"IDFR");
        assert_eq!(&RELEASED.to_le_bytes(), b"IDRL");
        assert_eq!(&SHOWING.to_le_bytes(), b"IDSH");
        assert_eq!(&REFRESH.to_le_bytes(), b"IDRR");
    }

    #[test]
    fn refresh_packet_and_mhz_conversion_clamp_to_valid_panel_range() {
        let p = Packet { magic: REFRESH, a: 16_666_666, b: 0, c: 0, d: 0 };
        assert_eq!(parse_refresh_packet(&p), Some(16_666_666));
        assert_eq!(parse_refresh_packet(&Packet { magic: REFRESH, a: 0, b: 0, c: 0, d: 0 }), None);
        assert_eq!(parse_refresh_packet(&Packet { magic: REFRESH, a: 100_000_000, b: 0, c: 0, d: 0 }), None);
        assert_eq!(parse_refresh_packet(&Packet { magic: SHOWING, a: 16_666_666, b: 0, c: 0, d: 0 }), None);
        assert_eq!(refresh_mhz_to_period_ns(120_000), 8_333_333);
        assert_eq!(refresh_mhz_to_period_ns(60_000), 16_666_666);
        assert_eq!(refresh_mhz_to_period_ns(0), 0);
        assert_eq!(refresh_mhz_to_period_ns(10_000), 0);
        assert_eq!(refresh_mhz_to_period_ns(600_000), 0);
    }

    #[test]
    fn packet_round_trips() {
        let p = Packet { magic: FRAME, a: 1, b: 2, c: 3, d: ACQUIRE_FENCE | RELEASE_FENCES };
        assert_eq!(Packet::decode(&p.encode()), Some(p));
        assert_eq!(Packet::decode(&[0; 19]), None);
    }
}
