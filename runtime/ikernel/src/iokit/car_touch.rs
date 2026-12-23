// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from tiann/iDroid b9405663, kernel/carplay_touch.h and kernel/iokit.cpp.

//! AirPlay's external digitizer has a producer in airplayd and a separate
//! IOHIDEventService queue owned by backboardd. Only fixed-size records
//! cross the process boundary. The phone has independent contacts and IDs.

use super::*;
#[cfg(test)]
mod tests;
use crate::carplay::{is_valid_uuid, DigitizerReport, DigitizerScreen};

const CAPACITY: usize = 64;
pub(super) const EXCLUSIVE: i32 = 0xe00002c5u32 as i32;

#[derive(Clone, Copy)]
pub(super) struct Display {
    source: u32,
    uuid: [u8; 37],
    name: [u8; 128],
    vendor: u32,
    product: u32,
    approval: u8, // 0 absent, 1 explicit no, 2 explicit yes
}

impl Display {
    const EMPTY: Self = Self { source: 0, uuid: [0; 37], name: [0; 128], vendor: 0, product: 0, approval: 0 };

    fn parse(exe: &[u8], props: &Value) -> Option<Self> {
        let string = |key: &[u8]| props.get(key).filter(|v| v.t == T::kString).map(|v| v.s.as_slice());
        let flag = |key: &[u8]| props.get(key).filter(|v| v.t == T::kBool).map(|v| v.b);
        let number = |key: &[u8]| props.get(key).filter(|v| v.t == T::kNumber).map_or(0, |v| v.num as u32);
        let uuid = std::str::from_utf8(string(b"displayUUID")?).ok()?;
        if exe != b"/usr/libexec/airplayd"
            || string(b"Transport")? != b"AirPlay"
            || !flag(b"isCarPlayDevice")?
            || !is_valid_uuid(uuid)
            || uuid == "00000000-0000-0000-0000-000000000000"
        {
            return None;
        }
        let mut out = Display::EMPTY;
        crate::global::copy_cstr(&mut out.uuid, uuid.as_bytes());
        crate::global::copy_cstr(&mut out.name, string(b"Product").unwrap_or_default());
        out.vendor = number(b"VendorID");
        out.product = number(b"ProductID");
        out.approval = flag(b"isApprovedCarPlayDevice").map_or(0, |v| 1 + u8::from(v));
        Some(out)
    }

    pub(super) fn properties(&self, props: &mut Value) {
        set_prop(props, b"Built-In", vflag(false));
        set_prop(props, b"Transport", vstr(b"AirPlay"));
        set_prop(props, b"Manufacturer", vstr(b""));
        set_prop(props, b"Product", vstr(cbuf(&self.name).to_bytes()));
        set_prop(props, b"VendorID", make_num(self.vendor as u64, 32));
        set_prop(props, b"ProductID", make_num(self.product as u64, 32));
        set_prop(props, b"displayUUID", vstr(cbuf(&self.uuid).to_bytes()));
        set_prop(props, b"isCarPlayDevice", vflag(true));
        props.dict.retain(|(k, _)| k != b"isApprovedCarPlayDevice");
        if self.approval != 0 {
            set_prop(props, b"isApprovedCarPlayDevice", vflag(self.approval == 2));
        }
    }
}

// The receiver's 109-byte absolute touchscreen descriptor. Only the two
// logical maxima vary, and both collections must describe the same axes.
fn layout(desc: &[u8]) -> Option<DigitizerScreen> {
    if desc.len() != 109 || desc[..6] != [5, 13, 9, 4, 0xa1, 1] || desc[108] != 0xc0 || desc[6..57] != desc[57..108] {
        return None;
    }
    let finger = &desc[6..57];
    if finger[..33]
        != [
            5, 13, 9, 0x22, 0xa1, 2, 9, 0x38, 0x75, 8, 0x95, 1, 0x81, 2, 0x15, 0, 0x25, 1, 9, 0x33, 0x75, 1, 0x95, 1,
            0x81, 2, 0x95, 7, 0x81, 3, 5, 1, 0x26,
        ]
        || finger[35..44] != [9, 0x30, 0x75, 16, 0x95, 1, 0x81, 2, 0x26]
        || finger[46..] != [9, 0x31, 0x81, 2, 0xc0]
    {
        return None;
    }
    let xmax = u16::from_le_bytes([finger[33], finger[34]]);
    let ymax = u16::from_le_bytes([finger[44], finger[45]]);
    (xmax != 0 && ymax != 0).then_some(DigitizerScreen { count: 2, xmax, ymax })
}

#[derive(Default)]
pub(super) struct Producer {
    pub(super) source: u32,
    screen: DigitizerScreen,
}

pub(super) struct Shared {
    serial: u32,
    requested: Display,
    published: Display,
    head: usize,
    count: usize,
    frames: [DigitizerReport; CAPACITY],
}

pub(super) enum Action {
    Display(Display),
    Touch(DigitizerReport),
}

impl Shared {
    fn attach(&mut self, mut display: Display) -> u32 {
        self.serial = if self.serial == i32::MAX as u32 { 1 } else { self.serial + 1 };
        display.source = self.serial;
        self.requested = display;
        self.head = 0;
        self.count = 0;
        self.serial
    }

    fn detach(&mut self, source: u32) -> bool {
        if source == 0 || source != self.requested.source {
            return false;
        }
        self.requested = Display::EMPTY;
        self.head = 0;
        self.count = 0;
        true
    }

    fn push(&mut self, source: u32, frame: DigitizerReport) -> bool {
        if source == 0 || source != self.requested.source {
            return false;
        }
        self.count = (self.count + 1).min(CAPACITY);
        // An absolute report is a complete snapshot. At overflow the newest
        // snapshot replaces the tail, keeping the initial edges and final lift.
        self.frames[(self.head + self.count - 1) % CAPACITY] = frame;
        true
    }

    pub(super) fn next(&mut self, source: &mut u32) -> Option<Action> {
        if *source != self.requested.source {
            *source = self.requested.source;
            return Some(Action::Display(self.requested));
        }
        if self.count == 0 {
            return None;
        }
        let frame = self.frames[self.head];
        self.head = (self.head + 1) % CAPACITY;
        self.count -= 1;
        Some(Action::Touch(frame))
    }
}

static OWN_SOURCE: AtomicU32 = AtomicU32::new(0);

fn shared<T>(f: impl FnOnce(&mut Shared, &AtomicU32) -> T) -> Option<T> {
    // SAFETY: init_input creates this arena before the first fork. The
    // shared lock protects just the queue, independently of the wake word.
    unsafe {
        let b = *g_buttons.get();
        if b.is_null() {
            return None;
        }
        let _guard = shm::Hold::new(&(*b).lock);
        Some(f(&mut (*b).car, &(*b).changed))
    }
}

fn detach(source: u32) {
    if source == 0 {
        return;
    }
    shared(|q, changed| {
        if q.detach(source) {
            shm::wake_all(changed);
        }
        let _ = OWN_SOURCE.compare_exchange(source, 0, Ordering::Relaxed, Ordering::Relaxed);
    });
}

pub(super) fn on_exit() {
    detach(OWN_SOURCE.load(Ordering::Relaxed));
}

pub(super) fn close(cn: &mut ConnectionState) {
    cn.home_button = false;
    detach(std::mem::take(&mut cn.car).source);
}

fn exe() -> &'static [u8] {
    // SAFETY: the executable path is stable while guest threads run.
    unsafe { cbuf(&*crate::g_exe_path.get()) }.to_bytes()
}

pub(super) fn reader() -> bool {
    reg().g_car_touch >= 0 && exe().rsplit(|&c| c == b'/').next() == Some(b"backboardd")
}

pub(super) fn create(cn: &mut ConnectionState, props: &Value, desc: &[u8]) -> i32 {
    if reg().g_car_touch < 0 {
        return kIOReturnUnsupported;
    }
    let Some(display) = Display::parse(exe(), props) else { return kIOReturnUnsupported };
    if crate::carplay::current_config()
        .display_uuid
        .as_ref()
        .is_some_and(|uuid| !uuid.as_bytes().eq_ignore_ascii_case(cbuf(&display.uuid).to_bytes()))
    {
        return kIOReturnUnsupported;
    }
    let Some(screen) = layout(desc) else { return kIOReturnUnsupported };
    shared(|q, changed| {
        cn.car = Producer { source: q.attach(display), screen };
        OWN_SOURCE.store(cn.car.source, Ordering::Relaxed);
        shm::wake_all(changed);
        0
    })
    .unwrap_or(kIOReturnNoDevice)
}

pub(super) fn registered(p: &Producer) -> bool {
    p.source != 0 && shared(|q, _| q.requested.source == p.source).unwrap_or(false)
}

pub(super) fn report(p: &Producer, scalars: &[u64], input: &[u8]) -> i32 {
    if scalars.len() != 1 || input.len() != 12 || input[0] != 0 || input[6] != 1 {
        return kIOReturnBadArgument;
    }
    let Some(contacts) = p.screen.decode(input) else { return kIOReturnBadArgument };
    let frame = DigitizerReport { timestamp: now_ns(), contacts, screen: p.screen, ..Default::default() };
    shared(|q, changed| {
        if !q.push(p.source, frame) {
            return kIOReturnNoDevice;
        }
        shm::wake_all(changed);
        0
    })
    .unwrap_or(kIOReturnNoDevice)
}

pub(super) fn add_slot() {
    if !crate::carplay::is_enabled() {
        return;
    }
    let touch = hid_node_of(kUsagePageDigitizer, kUsageTouchScreen);
    let Some(mut clone) = g_nodes().get(touch as usize).cloned() else { return };
    let Some(next) = g_nodes().iter().map(|n| n.id).max().and_then(|id| id.checked_add(1)) else { return };
    if clone.parent < 0 || clone.parent as usize >= g_nodes().len() {
        return;
    }
    clone.id = next;
    clone.name = b"CarPlayTouchScreen".to_vec();
    clone.planes = 1;
    clone.children.clear();
    clone.car_touch = true;
    let at = g_nodes().len() as c_int;
    building_registry().g_car_touch = at;
    building_nodes()[clone.parent as usize].children.push(at);
    building_nodes().push(clone);
}

pub(super) fn published() -> Display {
    shared(|q, _| q.published).unwrap_or(Display::EMPTY)
}

pub(super) fn present(n: &Node) -> bool {
    !n.car_touch || published().source != 0
}

pub(super) fn object_data(node: c_int) -> u64 {
    let generation = if node >= 0 && node == reg().g_car_touch { published().source } else { 0 };
    (u64::from(generation) << 32) | u64::from(node as u32)
}

pub(super) fn registry_id(data: u64) -> u64 {
    g_nodes()[data as u32 as usize].id.wrapping_add(data & 0xffff_ffff_0000_0000)
}

pub(super) fn current(data: u64) -> bool {
    let generation = (data >> 32) as u32;
    generation != 0 && published().source == generation
}

// Local to backboardd. Serialize initial matching, iterator drains and both
// halves of a replacement. Never enter the HID lock while holding WATCHERS.
struct Matching {
    key: u64,
    index: usize,
    filter: Value,
    kind: u32,
    refs: [u64; 8],
    pending: VecDeque<u64>,
    armed: bool,
}

struct Interest {
    key: u64,
    refs: [u64; 8],
}

struct Watchers {
    matches: Vec<Matching>,
    interests: Vec<Interest>,
}

static WATCHERS: Global<Mutex<Watchers>> = Global::new(Mutex::new(Watchers::new()));

fn watchers() -> std::sync::MutexGuard<'static, Watchers> {
    // SAFETY: reset only in a single-threaded child.
    unsafe { &*WATCHERS.get() }.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn reset_after_fork() {
    OWN_SOURCE.store(0, Ordering::Relaxed);
    // SAFETY: a child may inherit a locked mutex. Do not inspect its contents.
    unsafe { WATCHERS.get().write(Mutex::new(Watchers::new())) };
}

fn notify(key: u64, kind: u32, refs: &[u64; 8]) -> bool {
    let mut message = [0u8; 84];
    let size = if kind == 160 { 12u32 } else { 0 };
    message[..4].copy_from_slice(&size.to_le_bytes());
    message[4..8].copy_from_slice(&kind.to_le_bytes());
    for (slot, r) in message[8..72].chunks_exact_mut(8).zip(refs) {
        slot.copy_from_slice(&r.to_le_bytes());
    }
    // kIOMessageServiceIsTerminated followed by a null argument.
    message[72..76].copy_from_slice(&0xe0000010u32.to_le_bytes());
    ipc::io_interest_notify(key, 53, message.as_ptr().cast(), 72 + size)
}

impl Watchers {
    const fn new() -> Self {
        Self { matches: Vec::new(), interests: Vec::new() }
    }

    fn change(&mut self, attached: bool) {
        let node = reg().g_car_touch;
        let data = object_data(node);
        self.matches.retain_mut(|watch| {
            if !ipc::io_interest_alive(watch.key) {
                return false;
            }
            if (watch.kind == 102) == attached || !matches(node, &watch.filter) {
                return true;
            }
            if watch.pending.back() != Some(&data) {
                if watch.pending.len() == 256 {
                    watch.pending.pop_front();
                }
                watch.pending.push_back(data);
            }
            !std::mem::take(&mut watch.armed) || notify(watch.key, watch.kind, &watch.refs)
        });
        if !attached {
            for i in self.interests.drain(..) {
                notify(i.key, 160, &i.refs);
            }
        }
    }
}

pub(super) fn matching(kind: &[u8], filter: &Value, rq: &Request, rd: &mut Reader, out: &mut ReplySpec) -> bool {
    let kind = match kind {
        b"IOServiceFirstPublish" | b"IOServicePublish" => 100,
        b"IOServiceFirstMatch" | b"IOServiceMatched" => 101,
        b"IOServiceTerminate" => 102,
        _ => return false,
    };
    if rq.nports != 1
        || !reader()
        || filter.get(b"IOProviderClass").is_some_and(|p| !conforms(&g_nodes()[reg().g_car_touch as usize], &p.s))
    {
        return false;
    }
    let mut refs = [0; 8];
    if !rd.references(&mut refs, matches!(rq.id, 2884 | 2868)) {
        return false;
    }
    let mut w = watchers();
    w.matches.retain(|m| ipc::io_interest_alive(m.key));
    let found = if kind != 102 { match_all(filter) } else { Vec::new() };
    let armed = found.is_empty();
    let index = iters().add(Iterator_::new(found, true));
    let key = ipc::io_matching_create(rq.ports[0], index as u64);
    if key == 0 {
        out.ret = kIOReturnBadArgument;
    } else {
        w.matches.push(Matching { key, index, filter: filter.clone(), kind, refs, pending: VecDeque::new(), armed });
        out.reply_notifier = key;
        out.ports.push(0);
    }
    true
}

pub(super) fn next(index: usize, iter: &Iterator_) -> u32 {
    let mut w = watchers();
    let Some(watch) = w.matches.iter_mut().find(|m| m.index == index) else { return 0 };
    if let Some(first) = iter.next_data() {
        return ipc::kobject_port(Kobj::kIoObject, first);
    }
    if let Some(next) = watch.pending.pop_front() {
        return ipc::kobject_port(Kobj::kIoObject, next);
    }
    // IOIteratorNext returning null arms a new wakeup.
    watch.armed = true;
    0
}

pub(super) fn interest(rq: &Request, refs: [u64; 8], out: &mut ReplySpec) {
    let mut w = watchers();
    if !reader() || !current(rq.kobj_data) {
        out.ret = kIOReturnNoDevice;
        return;
    }
    w.interests.retain(|i| ipc::io_interest_alive(i.key));
    let key = ipc::io_interest_create(rq.ports[0], rq.kobj_data);
    if key == 0 {
        out.ret = kIOReturnBadArgument;
        return;
    }
    w.interests.push(Interest { key, refs });
    out.reply_notifier = key;
    out.ports.push(0);
}

pub(super) struct ReaderState {
    pub(super) fingers: [FingerState; 2],
    pub(super) source: u32,
    pub(super) owner: Option<usize>,
    ready: bool,
    pending: VecDeque<DigitizerReport>,
}

impl ReaderState {
    pub(super) const fn new() -> Self {
        Self {
            fingers: [FingerState { down: false, from_edge: false, source: 0, x: 0.0, y: 0.0 }; 2],
            source: 0,
            owner: None,
            ready: false,
            pending: VecDeque::new(),
        }
    }
}

pub(super) fn close_reader(st: &mut HidState, index: usize) {
    if st.car.owner == Some(index) {
        let d = hid_service_idx(st, reg().g_car_touch);
        st.hid[d].queue = core::ptr::null_mut();
        st.hid[d].notify_port = 0;
        st.car.owner = None;
        st.car.ready = false;
    }
}

fn fits(d: &HidService) -> bool {
    // Reserve room for a pair of changed fingers, two eventual cancellations
    // and one tail wrap. The producer must be able to release held fingers
    // even if the client stops advancing the queue.
    let entry = 4 + 3 * (size_of::<HidEventHeader>() + size_of::<HidDigitizerEventData>());
    // SAFETY: ready implies a mapped IODataQueue. The HID lock covers its
    // lifetime and the guest updates head concurrently with enqueue.
    let (head, tail) = unsafe {
        (
            (&*d.queue.add(1).cast::<AtomicU32>()).load(Ordering::Acquire),
            (&*d.queue.add(2).cast::<AtomicU32>()).load(Ordering::Acquire),
        )
    };
    if head > kHidQueueSize || tail > kHidQueueSize {
        return false;
    }
    let free = if head > tail { head - tail } else { head + kHidQueueSize - tail };
    free > (5 * entry) as u32
}

fn deliver(st: &mut HidState, d: usize, frame: DigitizerReport) {
    let room = fits(&st.hid[d]);
    for (i, contact) in frame.contacts.iter().enumerate() {
        let old = st.car.fingers[i];
        if !contact.down {
            if old.down {
                touch_from_host(st, d, i as u32, 2, old.x, old.y, frame.timestamp);
            }
        } else if room {
            let (x, y) = frame.screen.normalize(*contact);
            if !old.down || (x, y) != (old.x, old.y) {
                touch_from_host(st, d, i as u32, u32::from(old.down), x, y, frame.timestamp);
            }
        }
    }
}

pub(super) fn open_reader(st: &mut HidState, d: usize) {
    if st.hid[d].node != reg().g_car_touch {
        return;
    }
    if st.hid[d].queue.is_null() || st.hid[d].notify_port == 0 {
        st.car.ready = false;
        return;
    }
    if st.car.ready {
        return;
    }
    st.car.ready = true;
    // A new queue on the same display begins with its current contacts.
    let held = st.car.fingers;
    st.car.fingers = [FingerState::default(); 2];
    for (i, f) in held.iter().enumerate() {
        if f.down {
            touch_from_host(st, d, i as u32, 0, f.x, f.y, 0);
        }
    }
    while let Some(frame) = st.car.pending.pop_front() {
        deliver(st, d, frame);
    }
}

pub(super) fn dispatch(st: &mut HidState, action: Action) {
    let d = hid_service_idx(st, reg().g_car_touch);
    match action {
        Action::Display(display) => {
            let mut w = watchers();
            if st.car.source != 0 {
                for i in 0..2 {
                    let f = st.car.fingers[i];
                    if f.down {
                        touch_from_host(st, d, i as u32, 3, f.x, f.y, 0);
                    }
                }
                // The old owner may still drain its mapping. Its connection
                // retains that mapping until close, never for the new sender.
                st.hid[d].queue = core::ptr::null_mut();
                st.hid[d].notify_port = 0;
                w.change(false);
            }
            st.car = ReaderState::new();
            st.car.source = display.source;
            shared(|q, _| q.published = display);
            if display.source != 0 {
                w.change(true);
            }
        }
        Action::Touch(frame) => {
            if st.car.ready {
                deliver(st, d, frame);
            } else {
                // Reports can arrive before discovery, map or registration.
                if st.car.pending.len() == CAPACITY {
                    st.car.pending.pop_back();
                }
                st.car.pending.push_back(frame);
            }
        }
    }
}
