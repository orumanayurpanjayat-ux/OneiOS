// SPDX-License-Identifier: GPL-3.0-or-later
//! Bounded EBSP reader for AVC slice headers and HEVC sequence parameters.
//! Skip emulation prevention while reading headers without copying a picture.

pub(super) struct Bits<'a> {
    input: &'a [u8],
    byte: u8,
    left: u8,
    zeroes: u8,
}

impl<'a> Bits<'a> {
    pub(super) fn new(input: &'a [u8]) -> Self {
        Self { input: &input[..input.len().min(4096)], byte: 0, left: 0, zeroes: 0 }
    }

    pub(super) fn bit(&mut self) -> Option<bool> {
        if self.left == 0 {
            let (&next, rest) = self.input.split_first()?;
            self.input = rest;
            self.byte = next;
            if self.zeroes == 2 && self.byte == 3 {
                let (&byte, rest) = self.input.split_first()?;
                if byte > 3 {
                    return None;
                }
                self.input = rest;
                self.byte = byte;
                self.zeroes = 0;
            }
            self.zeroes = if self.byte == 0 { (self.zeroes + 1).min(2) } else { 0 };
            self.left = 8;
        }
        self.left -= 1;
        Some(self.byte & (1 << self.left) != 0)
    }

    pub(super) fn read(&mut self, count: u32) -> Option<u32> {
        let mut value = 0;
        for _ in 0..count {
            value = value << 1 | u32::from(self.bit()?);
        }
        Some(value)
    }

    pub(super) fn ue(&mut self) -> Option<u32> {
        let mut n = 0;
        while !self.bit()? {
            n += 1;
            if n > 30 {
                return None;
            }
        }
        Some((1 << n) - 1 + self.read(n)?)
    }

    pub(super) fn bounded(&mut self, max: u32) -> Option<u32> {
        self.ue().filter(|&n| n <= max)
    }
}
