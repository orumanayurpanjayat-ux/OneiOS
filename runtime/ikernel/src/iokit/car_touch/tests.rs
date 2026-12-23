// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const UUID: &[u8] = b"12345678-9abC-4000-8000-0123456789ab";
const AIRPLAYD: &[u8] = b"/usr/libexec/airplayd";
const BACKBOARD: &[u8] = b"/usr/libexec/backboardd";
const DOWN: [u8; 12] = [0, 1, 0xc0, 3, 0x1c, 2, 1, 0, 0, 0, 0, 0];
const UP: [u8; 12] = [0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0];

fn descriptor() -> Vec<u8> {
    // Independent 1920x1080 receiver fixture from iDroid #4217.
    let finger = b"\x05\x0d\x09\x22\xa1\x02\x09\x38\x75\x08\x95\x01\x81\x02\x15\x00\x25\x01\x09\x33\x75\x01\x95\x01\x81\x02\x95\x07\x81\x03\x05\x01\x26\x80\x07\x09\x30\x75\x10\x95\x01\x81\x02\x26\x38\x04\x09\x31\x81\x02\xc0";
    [b"\x05\x0d\x09\x04\xa1\x01".as_slice(), finger, finger, b"\xc0"].concat()
}

fn props() -> Value {
    let mut v = Value::default();
    set_prop(&mut v, b"Transport", vstr(b"AirPlay"));
    set_prop(&mut v, b"isCarPlayDevice", vflag(true));
    set_prop(&mut v, b"displayUUID", vstr(UUID));
    set_prop(&mut v, b"ReportDescriptor", vbytes(&descriptor()));
    set_prop(&mut v, b"Product", vstr(b"Head Unit"));
    set_prop(&mut v, b"VendorID", make_num(321, 32));
    set_prop(&mut v, b"ProductID", make_num(42, 32));
    v
}

#[test]
fn only_the_bound_two_contact_receiver_is_accepted() {
    let valid = descriptor();
    assert_eq!(layout(&valid), Some(DigitizerScreen { count: 2, xmax: 1920, ymax: 1080 }));
    for i in 0..valid.len() {
        assert!(layout(&valid[..i]).is_none());
        let mut broken = valid.clone();
        broken[i] ^= 1;
        assert!(layout(&broken).is_none(), "byte {i}");
    }
    let mut zero = valid;
    zero[39..41].fill(0);
    zero[90..92].fill(0);
    assert!(layout(&zero).is_none());
    assert!(Display::parse(b"/private/tmp/airplayd", &props()).is_none());
    for (k, v) in [
        (b"displayUUID".as_slice(), vstr(b"00000000-0000-0000-0000-000000000000")),
        (b"displayUUID", vstr(b"12345678-9abc-4x00-8000-0123456789ab")),
        (b"isCarPlayDevice", vflag(false)),
        (b"isCarPlayDevice", make_num(1, 8)),
        (b"Transport", vstr(b"USB")),
    ] {
        let mut p = props();
        set_prop(&mut p, k, v);
        assert!(Display::parse(AIRPLAYD, &p).is_none());
    }
    for approval in [None, Some(false), Some(true)] {
        let mut p = props();
        if let Some(v) = approval {
            set_prop(&mut p, b"isApprovedCarPlayDevice", vflag(v));
        }
        let display = Display::parse(AIRPLAYD, &p).unwrap();
        let mut result = Value::default();
        set_prop(&mut result, b"isApprovedCarPlayDevice", vflag(true));
        display.properties(&mut result);
        assert_eq!(result.get(b"isApprovedCarPlayDevice").map(|v| v.b), approval);
        assert_eq!(result.get(b"displayUUID").unwrap().s, UUID);
        assert_eq!(result.get(b"VendorID").unwrap().num, 321);
        assert_eq!(result.get(b"ProductID").unwrap().num, 42);
        assert_eq!(result.get(b"Product").unwrap().s, b"Head Unit");
        assert!(!result.get(b"Built-In").unwrap().b);
    }
}

#[test]
fn overflow_keeps_the_head_and_final_lift_and_replacement_discards_the_old_owner() {
    // SAFETY: the pre-fork queue is made of integers, byte buffers and bools.
    let mut queue: Shared = unsafe { core::mem::zeroed() };
    let screen = layout(&descriptor()).unwrap();
    let frame = DigitizerReport { screen, contacts: screen.decode(&DOWN).unwrap(), ..Default::default() };
    assert!(!queue.push(0, frame));
    queue.serial = i32::MAX as u32;
    let first = queue.attach(Display::EMPTY);
    assert_eq!(first, 1);
    let mut source = 0;
    assert!(matches!(queue.next(&mut source), Some(Action::Display(_))));
    for _ in 0..2 {
        for i in 0..CAPACITY + 8 {
            assert!(queue.push(first, DigitizerReport { timestamp: i as u64, ..frame }));
        }
        assert!(queue.push(first, DigitizerReport { screen, ..Default::default() }));
        for i in 0..CAPACITY - 1 {
            let Some(Action::Touch(f)) = queue.next(&mut source) else { panic!() };
            assert_eq!((f.active_mask(), f.timestamp), (1, i as u64));
        }
        let Some(Action::Touch(f)) = queue.next(&mut source) else { panic!() };
        assert_eq!(f.active_mask(), 0);
        assert!(queue.next(&mut source).is_none());
        assert!(queue.push(first, frame));
        assert!(queue.next(&mut source).is_some());
    }
    assert!(queue.push(first, frame));
    let next = queue.attach(Display::EMPTY);
    assert_ne!(first, next);
    assert!(!queue.detach(first));
    assert!(!queue.push(first, frame));
    assert!(matches!(queue.next(&mut source), Some(Action::Display(_))));
    assert!(queue.next(&mut source).is_none());
    assert!(queue.detach(next));
    assert!(matches!(queue.next(&mut source), Some(Action::Display(_))));
    assert_eq!(source, 0);
}

fn call(kind: Kobj, index: u64, id: u32, body: &[u8], port: u32) -> ReplySpec {
    let mut rq = Request {
        id,
        kobj_data: index,
        data: body.as_ptr(),
        data_size: body.len() as u32,
        nports: u32::from(port != 0),
        ..Default::default()
    };
    rq.ports[0] = port;
    let mut out = ReplySpec::default();
    assert!(serve(kind, &rq, &mut out));
    out
}

fn index(port: u32, kind: Kobj) -> u64 {
    let mut data = 0;
    assert_eq!(ipc::kobject_of(port, Some(&mut data)), kind);
    data
}

fn method(cn: u64, selector: u32, input: &[u8]) -> i32 {
    let mut q = ReplySpec::default();
    q.u32(selector);
    q.u32(1);
    q.u64(0);
    q.inband(input);
    q.append(&[0; 40]);
    call(Kobj::kIoConnect, cn, 2865, &q.payload, 0).ret
}

fn register(kind: &[u8], wake: u32) -> u64 {
    let mut args = ReplySpec::default();
    reply_cstr(&mut args, kind);
    args.inband(b"<dict><key>IOProviderClass</key><string>IOHIDEventService</string><key>Transport</key><string>AirPlay</string></dict>");
    args.u32(1);
    args.u64(0x12345678abcde);
    let reply = call(Kobj::kIoMain, 0, 2884, &args.payload, wake);
    assert_eq!(reply.ret, 0);
    assert_ne!(reply.reply_notifier, 0);
    index(ipc::test_register_interest(reply.reply_notifier), Kobj::kIoIterator)
}

fn next_object(iter: u64) -> u32 {
    call(Kobj::kIoIterator, iter, 2802, &[], 0).ports[0]
}

fn receive(wake: u32, kind: u32) -> Vec<u8> {
    assert_eq!(ipc::port_peek(ipc::current_task(), wake, 0, 0, 8).unwrap().id, 53);
    let mut msg = vec![0u8; 256];
    assert_eq!(ipc::receive_into(wake, 0, msg.as_mut_ptr() as u64, 256, &mut 0), 0);
    let header = if kind == 160 { 40 } else { 24 };
    assert_eq!(&msg[header + 4..header + 8], &kind.to_le_bytes());
    assert_eq!(&msg[header + 8..header + 16], &0x12345678abcdeu64.to_le_bytes());
    msg
}

fn pump(source: &mut u32) {
    let action = shared(|q, _| q.next(source)).flatten().unwrap();
    dispatch(&mut hid_lock(), action);
}

fn set_exe(name: &[u8]) {
    // SAFETY: called by an isolated test with no worker threads.
    unsafe { crate::global::copy_cstr(&mut *crate::g_exe_path.get(), name) };
}

fn fixture() {
    shm::init();
    ipc::init(1);
    crate::proc::init_first(1);
    crate::memobj::init();
    vm::reserve_all();
    init_input();
    let mut screen = Node {
        name: b"Phone".to_vec(),
        cls: b"IOHIDEventDriver".to_vec(),
        chain: chain(&[b"IOHIDEventDriver", b"IOHIDEventService", b"IOService"]),
        id: 7,
        parent: 0,
        planes: 1,
        ..Default::default()
    };
    set_prop(&mut screen.props, b"PrimaryUsagePage", make_num(kUsagePageDigitizer as u64, 32));
    set_prop(&mut screen.props, b"PrimaryUsage", make_num(kUsageTouchScreen as u64, 32));
    set_prop(&mut screen.props, b"Built-In", vflag(true));
    let hid = Node {
        name: b"IOHIDResource".to_vec(),
        cls: b"IOHIDResource".to_vec(),
        parent: 0,
        id: 11,
        planes: 1,
        ..Default::default()
    };
    building_nodes().extend([Node { children: vec![1, 2], parent: -1, planes: 1, ..Default::default() }, screen, hid]);
    crate::carplay::set_enabled(false);
    add_slot();
    assert_eq!(reg().g_car_touch, -1);
    assert_eq!(g_nodes().len(), 3);
    crate::carplay::set_enabled(true);
    assert!(crate::carplay::set_display_uuid(None));
    add_slot();
    REGISTRY_READY.store(true, Ordering::Release);
}

fn open_object(data: u64, kind: u32) -> u64 {
    let r = call(Kobj::kIoObject, data, 2862, &kind.to_le_bytes(), 0);
    assert_eq!(r.ret, 0);
    index(r.ports[0], Kobj::kIoConnect)
}

#[test]
fn forked_event_system_can_drain_the_shared_producer_without_owning_it() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    fixture();
    crate::iosurface::init();
    set_exe(AIRPLAYD);
    let producer = open_object(2, 0);
    assert_eq!(method(producer, 0, &serialize(&props())), 0);
    assert_eq!(method(producer, 2, &DOWN), 0);
    let child = crate::proc::fork();
    assert_eq!(child.err, 0);
    if child.v1 == 1 {
        let result = std::panic::catch_unwind(|| {
            set_exe(BACKBOARD);
            assert!(reader());
            assert_eq!(OWN_SOURCE.load(Ordering::Relaxed), 0);
            let mut source = 0;
            pump(&mut source);
            pump(&mut source);
            let data = object_data(3);
            let (client, addr) = open_queue(data, false);
            assert_eq!(inspect(addr, 0, registry_id(data), 2, 3, 0.5, 0.5), tail(addr));
            assert_eq!(call(Kobj::kIoConnect, client, 2816, &[], 0).ret, 0);
            on_exit();
        });
        // SAFETY: leave the isolated fork without unwinding into the parent's test runner.
        unsafe { libc::_exit(i32::from(result.is_err())) };
    }
    let pid = crate::proc::host_pid_of(child.v0 as i32);
    assert!(pid > 0);
    let mut status = 0;
    // SAFETY: the returned host PID is this test's child.
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    assert_eq!(status, 0);
    assert_eq!(method(producer, 4, &[]), 0);
    assert_eq!(shared(|q, _| q.count), Some(0));
    assert!(current(object_data(3)));
    on_exit();
    assert_eq!(method(producer, 4, &[]), kIOReturnNoDevice);
    assert_eq!(shared(|q, _| q.requested.source), Some(0));
}

#[test]
fn a_stalled_guest_ring_reserves_space_for_both_lifts() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    fixture();
    set_exe(AIRPLAYD);
    let producer = open_object(2, 0);
    assert_eq!(method(producer, 0, &serialize(&props())), 0);
    set_exe(BACKBOARD);
    let mut source = 0;
    pump(&mut source);
    let data = object_data(3);
    let (client, addr) = open_queue(data, false);
    let mut moving = DOWN;
    moving[7] = 1;
    for i in 0..320 {
        moving[2] = i as u8;
        moving[8] = (i + 5) as u8;
        assert_eq!(method(producer, 2, &moving), 0);
        pump(&mut source);
    }
    let before = tail(addr);
    let held = hid_lock().car.fingers;
    assert!(held.iter().all(|f| f.down));
    assert!(before > kHidQueueSize - 4096 && before < kHidQueueSize);
    assert_eq!(method(producer, 2, &UP), 0);
    pump(&mut source);
    let id = registry_id(data);
    let lifted = inspect(addr, before, id, 3, 3, held[0].x.into(), held[0].y.into());
    assert_eq!(inspect(addr, lifted, id, 2, 3, held[1].x.into(), held[1].y.into()), tail(addr));
    assert!(hid_lock().car.fingers.iter().all(|f| !f.down));
    assert_eq!(call(Kobj::kIoConnect, client, 2816, &[], 0).ret, 0);
}

fn open_queue(object: u64, port_first: bool) -> (u64, u64) {
    let client = open_object(object, kHidEventServiceClientType);
    let notify = ipc::port_allocate(1);
    let arm = || assert_eq!(call(Kobj::kIoConnect, client, 2867, &[0; 12], notify).ret, 0);
    if port_first {
        arm();
    }
    let reply = call(Kobj::kIoConnect, client, 2863, &[0; 24], 0);
    assert_eq!(reply.ret, 0);
    if !port_first {
        arm();
    }
    (client, u64::from_le_bytes(reply.payload[..8].try_into().unwrap()))
}

fn tail(addr: u64) -> u32 {
    // SAFETY: address is the test's live event mapping.
    unsafe { ((addr + 8) as *const u32).read() }
}

fn inspect(addr: u64, off: u32, sender: u64, count: u32, phase: u32, x: f64, y: f64) -> u32 {
    let len = size_of::<HidEventHeader>() + size_of::<HidDigitizerEventData>();
    assert!(off + 4 + count * len as u32 <= tail(addr));
    let start = addr + 12 + u64::from(off);
    // SAFETY: the checked, complete event sits in the client's live mapping.
    unsafe {
        assert_eq!((start as *const u32).read_unaligned(), count * len as u32);
        let head = ((start + 4) as *const HidEventHeader).read_unaligned();
        assert_eq!(({ head.sender }, { head.event_count }), (sender, count));
        let hand = ((start + 4 + size_of::<HidEventHeader>() as u64) as *const HidDigitizerEventData).read_unaligned();
        assert_eq!(({ hand.x }, { hand.y }, { hand.child_event_mask }), (x, y, phase));
    }
    off + 4 + count * len as u32
}

#[test]
fn guest_hotplug_keeps_phone_and_display_contacts_ports_and_lifetimes_separate() {
    if !crate::kevent::tests::isolated_kevent_test() {
        return;
    }
    fixture();
    assert_eq!(reg().g_car_touch, 3);
    assert_eq!(children_in(0, 1), [1, 2]);
    assert_eq!(registry_walk(g_nodes(), 0, 1, 1), [1, 2]);
    assert_eq!(from_path(b"IOService:/CarPlayTouchScreen"), -1);
    set_exe(BACKBOARD);
    let wake = ipc::port_allocate(1);
    let added = register(b"IOServiceFirstMatch", wake);
    let removed = register(b"IOServiceTerminate", wake);
    assert_eq!((next_object(added), next_object(removed)), (0, 0));
    let first = open_object(2, 0);
    let second = open_object(2, 0);
    let create = serialize(&props());
    set_exe(b"/private/tmp/airplayd");
    assert_eq!(method(first, 0, &create), kIOReturnUnsupported);
    assert_eq!(method(first, 2, &DOWN), kIOReturnNoDevice);
    set_exe(AIRPLAYD);
    assert!(crate::carplay::set_display_uuid(Some("12345678-9abc-4000-8000-0123456789aa")));
    assert_eq!(method(first, 0, &create), kIOReturnUnsupported);
    assert!(crate::carplay::set_display_uuid(Some("12345678-9abc-4000-8000-0123456789ab")));
    assert_eq!(method(first, 0, &create), 0);
    assert_eq!(method(first, 0, &create), EXCLUSIVE);
    assert_eq!(method(first, 2, &DOWN[..11]), kIOReturnBadArgument);
    for (i, value) in [(0, 1), (6, 0), (1, 2), (7, 2), (3, 9), (11, 5)] {
        let mut bad = DOWN;
        bad[i] = value;
        assert_eq!(method(first, 2, &bad), kIOReturnBadArgument);
    }
    assert_eq!(method(first, 2, &DOWN), 0); // no separate RegisterService required
    assert_eq!(method(first, 4, &[]), 0);
    set_exe(BACKBOARD);
    let mut source = 0;
    pump(&mut source);
    pump(&mut source); // pending until backboardd has mapped and armed
    assert_eq!(children_in(0, 1), [1, 2, 3]);
    assert_eq!(from_path(b"IOService:/CarPlayTouchScreen"), 3);
    receive(wake, 101);
    let data = index(next_object(added), Kobj::kIoObject);
    assert_eq!(data, (1u64 << 32) + 3);
    assert_eq!(next_object(added), 0);
    let id = (1u64 << 32) + 12;
    assert_eq!(call(Kobj::kIoObject, data, 2871, &[], 0).payload, id.to_le_bytes());
    let mut context = Value::default();
    let live = node_properties(3, &mut context);
    assert_eq!(live.get(b"displayUUID").unwrap().s, UUID);
    assert!(live.get(b"isApprovedCarPlayDevice").is_none());
    assert!(g_nodes()[1].props.get(b"Built-In").unwrap().b);
    let mut sub = ReplySpec::default();
    reply_cstr(&mut sub, b"IOGeneralInterest");
    sub.u32(1);
    sub.u64(0x12345678abcde);
    let interest = call(Kobj::kIoObject, data, 2869, &sub.payload, wake);
    assert_ne!(ipc::test_register_interest(interest.reply_notifier), 0);
    set_exe(AIRPLAYD);
    assert_eq!(
        call(Kobj::kIoObject, data, 2862, &kHidEventServiceClientType.to_le_bytes(), 0).ret,
        kIOReturnUnsupported
    );
    set_exe(BACKBOARD);
    let (client, addr) = open_queue(data, false);
    let after_down = inspect(addr, 0, id, 2, 3, 0.5, 0.5);
    assert_eq!(tail(addr), after_down);
    {
        let mut st = hid_lock();
        assert_eq!(hid_service_for_idx(&st, kUsagePageDigitizer, kUsageTouchScreen), None);
        let built_in = hid_service_idx(&mut st, 1);
        assert_eq!(hid_service_for_idx(&st, kUsagePageDigitizer, kUsageTouchScreen), Some(built_in));
        assert!(!st.fingers[0].down);
        st.fingers[0].down = true;
    }
    assert_eq!(call(Kobj::kIoConnect, client, 2816, &[], 0).ret, 0);
    let (reopened, addr) = open_queue(data, true);
    assert_eq!(inspect(addr, 0, id, 2, 3, 0.5, 0.5), tail(addr));
    assert_eq!(method(first, 2, &DOWN), 0);
    pump(&mut source);
    assert_eq!(tail(addr), after_down); // unchanged report
    let both = [0, 1, 0xc0, 3, 0x1c, 2, 1, 1, 0x80, 7, 0x38, 4];
    assert_eq!(method(first, 2, &both), 0);
    pump(&mut source);
    let after_both = inspect(addr, after_down, id, 3, 3, 1.0, 1.0);
    assert_eq!(tail(addr), after_both);
    assert!(!hid_lock().car.fingers[1].from_edge);

    set_exe(AIRPLAYD);
    assert_eq!(method(second, 0, &create), 0);
    assert_eq!(method(first, 4, &[]), kIOReturnNoDevice);
    assert_eq!(method(first, 2, &UP), kIOReturnNoDevice);
    assert_eq!(call(Kobj::kIoConnect, first, 2816, &[], 0).ret, 0);
    assert_eq!(method(second, 2, &DOWN), 0);
    set_exe(BACKBOARD);
    pump(&mut source);
    pump(&mut source);
    let partial = inspect(addr, after_both, id, 3, 0x83, 0.5, 0.5);
    assert_eq!(inspect(addr, partial, id, 2, 0x83, 1.0, 1.0), tail(addr));
    receive(wake, 102);
    let terminated = receive(wake, 160);
    assert_eq!(&terminated[112..116], &0xe0000010u32.to_le_bytes());
    receive(wake, 101);
    assert_eq!(index(next_object(removed), Kobj::kIoObject), data);
    assert_eq!(next_object(removed), 0);
    let new_data = index(next_object(added), Kobj::kIoObject);
    assert_ne!(data, new_data);
    assert_eq!(call(Kobj::kIoObject, data, 2862, &[0; 4], 0).ret, kIOReturnNoDevice);
    assert_eq!(call(Kobj::kIoConnect, reopened, 2863, &[0; 24], 0).ret, kIOReturnNoDevice);
    let (new_client, fresh) = open_queue(new_data, false);
    assert_ne!(fresh, addr);
    assert_eq!(call(Kobj::kIoConnect, reopened, 2816, &[], 0).ret, 0);
    let new_id = (2u64 << 32) + 12;
    assert_eq!(inspect(fresh, 0, new_id, 2, 3, 0.5, 0.5), tail(fresh));
    assert_eq!(method(second, 2, &UP), 0);
    pump(&mut source);
    assert_eq!(inspect(fresh, after_down, new_id, 2, 3, 0.5, 0.5), tail(fresh));
    assert!(hid_lock().fingers[0].down);
    assert_eq!(method(second, 1, &[]), 0);
    assert_eq!(method(second, 2, &DOWN), kIOReturnNoDevice);
    pump(&mut source);
    assert_eq!(children_in(0, 1), [1, 2]);
    assert_eq!(call(Kobj::kIoConnect, new_client, 2816, &[], 0).ret, 0);
    assert!(hid_lock().fingers[0].down);
}
