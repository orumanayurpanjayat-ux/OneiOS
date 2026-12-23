// SPDX-License-Identifier: GPL-3.0-or-later
//! Mac pointer reports. Physical buttons belong to the sending connection.
use super::{
    as_bytes, g_nodes, hid_enqueue, kHidOptAbsolute, mach_time_of, HidEventHeader, HidPointerEventData, HidState,
};

pub(super) struct Buttons {
    held: Vec<(i32, u32)>,
    previous: u32,
}

impl Buttons {
    pub(super) const fn new() -> Self {
        Self { held: Vec::new(), previous: 0 }
    }

    pub(super) fn set(&mut self, source: i32, mask: u32) -> bool {
        if let Some(i) = self.held.iter().position(|&(fd, _)| fd == source) {
            if mask == 0 {
                self.held.swap_remove(i);
            } else {
                self.held[i].1 = mask;
            }
            return true;
        }
        if mask != 0 {
            self.held.push((source, mask));
        }
        false
    }

    fn combined(&self, tap: u32) -> u32 {
        self.held.iter().fold(tap, |mask, &(_, buttons)| mask | buttons)
    }
}

// Each change is also a depth-one IOHIDButtonEvent child of the pointer.
#[repr(C, packed)]
#[derive(Clone, Copy, Default)]
struct Button {
    header: HidEventHeader,
    size: u32,
    kind: u32,
    options: u32,
    depth: u8,
    reserved: [u8; 3],
    mask: u32,
    pressure: u32,
    number: u8,
    clicks: u8,
    pad: [u8; 2],
    state: u32,
}
const _: () = assert!(size_of::<Button>() == 60);

#[repr(C, packed)]
struct Report {
    header: HidEventHeader,
    pointer: HidPointerEventData,
    buttons: [Button; 5],
}

impl Report {
    fn build(mut header: HidEventHeader, pos: (f64, f64), absolute: bool, previous: u32, mask: u32) -> Self {
        let mut changed = (previous ^ mask) & 31;
        header.options = if absolute { kHidOptAbsolute } else { 0 };
        header.event_count = 1 + changed.count_ones();
        let coord = |x: f64| if absolute { x.clamp(0.0, 1.0) } else { x };
        let pointer = HidPointerEventData {
            size: size_of::<HidPointerEventData>() as u32,
            type_: 17,
            options: header.options,
            x: coord(pos.0),
            y: coord(pos.1),
            button_mask: mask,
            ..Default::default()
        };
        let mut buttons = [Button::default(); 5];
        for button in &mut buttons {
            if changed == 0 {
                break;
            }
            let bit = changed.trailing_zeros();
            changed &= changed - 1;
            let state = (mask >> bit) & 1;
            *button = Button {
                header: HidEventHeader { options: kHidOptAbsolute, ..header },
                size: 32,
                kind: 2,
                options: kHidOptAbsolute,
                depth: 1,
                mask,
                pressure: state << 16,
                number: bit as u8 + 1,
                clicks: 1,
                state,
                ..Default::default()
            };
        }
        Self { header, pointer, buttons }
    }
    fn bytes(&self) -> &[u8] {
        let len = size_of::<HidEventHeader>()
            + size_of::<HidPointerEventData>()
            + (self.header.event_count as usize - 1) * size_of::<Button>();
        &as_bytes(self)[..len]
    }
}

pub(super) fn send(st: &mut HidState, idx: usize, pos: (f64, f64), absolute: bool, tap: u32, time: u64) {
    let mask = st.buttons.combined(tap | u32::from(st.trackpad.dragging));
    let d = &mut st.hid[idx];
    if d.queue.is_null() || d.notify_port == 0 {
        return;
    }
    let header = HidEventHeader {
        timestamp: mach_time_of(&mut d.input_time, time),
        sender: g_nodes()[d.node as usize].id,
        ..Default::default()
    };
    let report = Report::build(header, pos, absolute, st.buttons.previous, mask);
    st.buttons.previous = mask;
    hid_enqueue(d, report.bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disconnect_cannot_release_another_source_or_a_trackpad_drag() {
        let mut buttons = Buttons::new();
        buttons.set(4, 3);
        buttons.set(5, 2);
        assert_eq!(buttons.combined(0), 3);
        assert!(buttons.set(4, 0));
        assert_eq!(buttons.combined(0), 2);
        assert!(buttons.set(5, 0));
        assert_eq!(buttons.combined(1), 1);
        assert!(!buttons.set(5, 0));
    }
    #[test]
    fn only_transitions_append_button_children_in_bit_order() {
        let r = Report::build(HidEventHeader::default(), (-0.1, 1.2), true, 2, 17);
        let bytes = r.bytes();
        assert_eq!(bytes.len(), 76 + 3 * 60);
        let p = r.pointer;
        assert_eq!((p.x, p.y, p.options, p.button_mask), (0., 1., 1, 17));
        for (i, (number, state)) in [(1, 1), (2, 0), (5, 1)].into_iter().enumerate() {
            let child = r.buttons[i];
            assert_eq!(
                (child.number, child.state, child.pressure, child.header.event_count),
                (number, state, state << 16, 4)
            );
        }
        let r = Report::build(HidEventHeader::default(), (-8., 4.), false, 17, 17);
        let p = r.pointer;
        assert_eq!((r.bytes().len(), p.x, p.y, p.options), (76, -8., 4., 0));
    }
}
