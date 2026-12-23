// SPDX-License-Identifier: MIT
//! Pure-Rust HIDL `android.frameworks.sensorservice@1.0::ISensorManager/default` stand-in over `/dev/hwbinder`.
//!
//! In a takeover session (`system_server` stopped), Samsung's vendor camera provider (e.g. SM8550 / Galaxy Z Fold5
//! SM-F946B, issue #444) blocks inside `open` / `configureStreams` waiting for the HIDL `ISensorManager@1.0/default`
//! service in addition to the AIDL `ISensorManager/default` service. When a live service is already registered on
//! `hwservicemanager` (One UI running), this module leaves it untouched. When it is absent or its remote binder is
//! dead (left over from a previously recycled helper), this module registers a minimal empty-sensor stand-in and runs
//! a background binder [`Looper`] thread for the lifetime of the helper process.

use onehal::aidl::FlatObject;
use onehal::binder::{self, Binder, Handler, Incoming, Looper, NoObjects, OpenError};
use onehal::hidl::{self, HidlParcel, HidlReader};
use std::ffi::CStr;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

pub const HIDL_MANAGER: &CStr = c"android.hidl.manager@1.0::IServiceManager";
pub const HIDL_BASE: &CStr = c"android.hidl.base@1.0::IBase";
pub const SENSOR_MANAGER_1_0: &CStr = c"android.frameworks.sensorservice@1.0::ISensorManager";
pub const DEFAULT_INSTANCE: &CStr = c"default";

/// `android.hidl.manager@1.0::IServiceManager::get(string fqName, string name) -> interface`.
pub const SM_GET: u32 = 1;
/// `android.hidl.manager@1.0::IServiceManager::add(string name, interface service) -> bool`.
pub const SM_ADD: u32 = 2;

/// `android.frameworks.sensorservice@1.0::ISensorManager` transaction codes.
pub const GET_SENSOR_LIST: u32 = 1;
pub const GET_DEFAULT_SENSOR: u32 = 2;
pub const CREATE_ASHMEM_DIRECT_CHANNEL: u32 = 3;
pub const CREATE_GRALLOC_DIRECT_CHANNEL: u32 = 4;
pub const CREATE_EVENT_QUEUE: u32 = 5;

/// `android.frameworks.sensorservice@1.0::Result`.
pub const RESULT_OK: i32 = 0;
pub const RESULT_NOT_EXIST: i32 = 1;

/// `sizeof(android::hardware::sensors::V1_0::SensorInfo)` on 64-bit Android (8-byte aligned).
pub const SENSOR_INFO_BYTES: usize = 112;
/// Byte offsets of the four `hidl_string` fields inside `sensors@1.0::SensorInfo`:
/// `name` (8), `vendor` (24), `typeAsString` (48), `requiredPermission` (88).
pub const SENSOR_INFO_STRING_OFFSETS: [usize; 4] = [8, 24, 48, 88];

/// Opaque local binder pointer identifying our `ISensorManager@1.0` object to the kernel binder driver.
pub const SERVICE_PTR: u64 = 0x5345_4e53_4d47_5231;

/// Verified AOSP `android.frameworks.sensorservice@1.0::ISensorManager` interface hash.
pub const HASH_ISENSOR_MANAGER: [u8; 32] = [
    0x24, 0xbf, 0x4a, 0xb7, 0xc7, 0xe0, 0xd7, 0xeb, 0x8d, 0xce, 0x8e, 0xb1, 0xac, 0x4e, 0xa7, 0xbd, 0x1c, 0xc9, 0x5c,
    0x44, 0x77, 0x9f, 0xb2, 0x3e, 0x13, 0x7d, 0x3e, 0x87, 0xa1, 0x5f, 0xac, 0x7d,
];
/// Verified AOSP `android.hidl.base@1.0::IBase` interface hash.
pub const HASH_IBASE: [u8; 32] = [
    0xec, 0x7f, 0xd7, 0x9e, 0xd0, 0x2d, 0xfa, 0x85, 0xbc, 0x49, 0x94, 0x26, 0xad, 0xae, 0x3e, 0xbe, 0x23, 0xef, 0x05,
    0x24, 0xf3, 0xcd, 0x69, 0x57, 0x13, 0x93, 0x24, 0xb8, 0x3b, 0x18, 0xca, 0x4c,
];

const fn concat_hashes(a: [u8; 32], b: [u8; 32]) -> [u8; 64] {
    let mut out = [0u8; 64];
    let mut i = 0;
    while i < 32 {
        out[i] = a[i];
        out[i + 32] = b[i];
        i += 1;
    }
    out
}

/// Two 32-byte hashes back-to-back for `hidl_vec<uint8_t[32]>`.
static HASH_CHAIN_DATA: [u8; 64] = concat_hashes(HASH_ISENSOR_MANAGER, HASH_IBASE);

/// Empty NUL-terminated C string storage (`length = 1` byte for `libhwbinder` `hidl_string`).
static EMPTY_CSTR: &[u8] = b"\0";

/// Stack storage referenced by reply scatter-gather buffer objects while a transaction reply is being sent.
pub struct ReplyScratch {
    hash_header: [u8; hidl::HIDL_REF],
    sensor_info: [u8; SENSOR_INFO_BYTES],
}

impl Default for ReplyScratch {
    fn default() -> Self {
        Self::new()
    }
}

impl ReplyScratch {
    pub fn new() -> Self {
        let mut hash_header = [0u8; hidl::HIDL_REF];
        hash_header[0..8].copy_from_slice(&(HASH_CHAIN_DATA.as_ptr() as u64).to_ne_bytes());
        hash_header[8..12].copy_from_slice(&2u32.to_ne_bytes()); // 2 elements of uint8_t[32]

        let mut sensor_info = [0u8; SENSOR_INFO_BYTES];
        let empty_ptr = (EMPTY_CSTR.as_ptr() as u64).to_ne_bytes();
        for off in SENSOR_INFO_STRING_OFFSETS {
            sensor_info[off..off + 8].copy_from_slice(&empty_ptr);
        }
        Self { hash_header, sensor_info }
    }
}

/// Builds an `IServiceManager::get(fqName, name)` request parcel.
pub fn write_get_service<'a>(p: &mut HidlParcel<'a>, fq_name: &'a CStr, instance: &'a CStr) {
    p.clear();
    p.put_token(HIDL_MANAGER);
    p.put_string(fq_name);
    p.put_string(instance);
}

/// Builds an `IServiceManager::add(name, service)` request parcel.
pub fn write_add_service<'a>(p: &mut HidlParcel<'a>, instance: &'a CStr, service_ptr: u64) {
    p.clear();
    p.put_token(HIDL_MANAGER);
    p.put_string(instance);
    p.put_binder(service_ptr, service_ptr);
}

/// Builds an `IBase::ping()` request parcel.
pub fn write_ping(p: &mut HidlParcel<'_>) {
    p.clear();
    p.put_token(HIDL_BASE);
}

/// Writes a null strong binder the way `libhwbinder` does: 24-byte `flat_binder_object` with `TYPE_BINDER`,
/// `binder = 0`, `cookie = 0`, and NO entry in the parcel's object offsets table.
pub fn write_null_binder(p: &mut HidlParcel<'_>) {
    let raw = FlatObject { kind: hidl::TYPE_BINDER, flags: 0x17f, binder_or_handle: 0, cookie: 0 }.to_bytes();
    for &chunk in raw.as_chunks::<4>().0 {
        p.put_i32(i32::from_ne_bytes(chunk));
    }
}

/// Dispatches an incoming HIDL transaction for `android.frameworks.sensorservice@1.0::ISensorManager`.
pub fn handle_transaction<'a>(
    code: u32,
    r: &mut HidlReader<'_>,
    reply: &mut HidlParcel<'a>,
    scratch: &'a ReplyScratch,
) -> Result<(), i32> {
    const CHAIN: [&CStr; 2] = [SENSOR_MANAGER_1_0, HIDL_BASE];
    reply.clear();
    let token = r.token().ok_or(hidl::UNKNOWN_TRANSACTION)?;
    reply.put_i32(0); // Status::ok()
    match code {
        GET_SENSOR_LIST => {
            if token != SENSOR_MANAGER_1_0 {
                return Err(hidl::UNKNOWN_TRANSACTION);
            }
            reply.put_empty_vec();
            reply.put_i32(RESULT_OK);
            Ok(())
        }
        GET_DEFAULT_SENSOR => {
            if token != SENSOR_MANAGER_1_0 {
                return Err(hidl::UNKNOWN_TRANSACTION);
            }
            let _sensor_type = r.i32();
            if r.is_bad() {
                return Err(hidl::UNKNOWN_TRANSACTION);
            }
            let parent = reply.put_buffer(&scratch.sensor_info);
            for off in SENSOR_INFO_STRING_OFFSETS {
                reply.put_embedded(EMPTY_CSTR, parent, off);
            }
            reply.put_i32(RESULT_NOT_EXIST);
            Ok(())
        }
        CREATE_ASHMEM_DIRECT_CHANNEL | CREATE_GRALLOC_DIRECT_CHANNEL | CREATE_EVENT_QUEUE => {
            if token != SENSOR_MANAGER_1_0 {
                return Err(hidl::UNKNOWN_TRANSACTION);
            }
            write_null_binder(reply);
            reply.put_i32(RESULT_NOT_EXIST);
            Ok(())
        }
        hidl::INTERFACE_CHAIN => {
            reply.put_string_vec(&CHAIN);
            Ok(())
        }
        hidl::INTERFACE_DESCRIPTOR => {
            reply.put_string(SENSOR_MANAGER_1_0);
            Ok(())
        }
        hidl::GET_HASH_CHAIN => {
            let parent = reply.put_buffer(&scratch.hash_header);
            reply.put_embedded(&HASH_CHAIN_DATA, parent, 0);
            Ok(())
        }
        hidl::GET_DEBUG_INFO => {
            let pid = u64::from(std::process::id());
            let arch: u64 = if cfg!(target_pointer_width = "64") { 1 } else { 2 };
            reply.put_struct(&[pid, 0, arch]);
            Ok(())
        }
        hidl::PING | hidl::DEBUG | hidl::SET_HAL_INSTRUMENTATION | hidl::NOTIFY_SYSPROPS_CHANGED => Ok(()),
        _ => Err(hidl::UNKNOWN_TRANSACTION),
    }
}

struct SensorManagerHandler;

impl Handler for SensorManagerHandler {
    fn transaction(&self, tr: Incoming<'_>) {
        let scratch = ReplyScratch::new();
        let mut reply = HidlParcel::new();
        let (data, offsets) = tr.parts();
        // SAFETY: the binder driver keeps the transaction's mapped buffers valid until `tr.finish`.
        let mut r = unsafe { HidlReader::new(data, offsets) };
        let res = handle_transaction(tr.code(), &mut r, &mut reply, &scratch);
        tr.finish(res.map(|()| &reply as &dyn binder::Outgoing));
    }
}

struct StandIn {
    _binder: Arc<Binder>,
    _looper: Looper,
}

static HIDL_STAND_IN: Mutex<Option<StandIn>> = Mutex::new(None);

/// Checks whether `ISensorManager@1.0/default` is already registered and alive on `hwservicemanager`.
/// Returns `Ok(true)` if an existing live service answered `PING`, `Ok(false)` if missing or dead,
/// and `Err(rc)` if `hwservicemanager` itself could not be reached.
fn existing_service_alive(binder: &Binder) -> Result<bool, i32> {
    let mut p = HidlParcel::new();
    write_get_service(&mut p, SENSOR_MANAGER_1_0, DEFAULT_INSTANCE);
    let reply = binder.transact(0, SM_GET, &p, &NoObjects)?;
    if let Some(status) = reply.status_code() {
        return Err(if status != 0 { status } else { -libc::EIO });
    }
    let handle = {
        let (data, offsets) = reply.parts();
        // SAFETY: the driver keeps the reply's mapped buffers valid until `reply` drops.
        let mut r = unsafe { HidlReader::new(data, offsets) };
        let exception = r.i32();
        if r.is_bad() || exception != 0 {
            return Err(-libc::EPROTO);
        }
        let h = r.handle();
        if let Some(handle) = h {
            let _ = binder.acquire(handle);
        }
        h
    };
    drop(reply);
    let Some(handle) = handle else {
        return Ok(false);
    };
    write_ping(&mut p);
    let alive = match binder.transact(handle, hidl::PING, &p, &NoObjects) {
        Ok(ping_reply) if ping_reply.status_code().is_none() => {
            let (data, offsets) = ping_reply.parts();
            // SAFETY: the driver keeps the reply's mapped buffers valid until `ping_reply` drops.
            let mut r = unsafe { HidlReader::new(data, offsets) };
            let status = r.i32();
            !r.is_bad() && status == 0
        }
        _ => false,
    };
    binder.release(handle);
    Ok(alive)
}

/// Registers a minimal HIDL `android.frameworks.sensorservice@1.0::ISensorManager/default` stand-in on
/// `/dev/hwbinder` when no live instance is currently registered. Safe to call repeatedly; leaves One UI's live
/// sensor service untouched.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) fn stand_in_if_missing() {
    let mut slot = HIDL_STAND_IN.lock().unwrap_or_else(PoisonError::into_inner);
    if slot.is_some() {
        return;
    }
    let path = Binder::path_from_env("ONEIOS_HWBINDER", "/dev/hwbinder");
    let binder = match Binder::open(Path::new(&path)) {
        Ok(b) => Arc::new(b),
        Err(OpenError::Open(e)) if e.raw_os_error() == Some(libc::ENOENT) => {
            // Newer AIDL-only Android builds without /dev/hwbinder need no HIDL stand-in.
            return;
        }
        Err(e) => {
            crate::cam_log!(
                "hal: hwbinder ({path}) unavailable for HIDL ISensorManager: {}",
                binder::strerror(e.errno())
            );
            return;
        }
    };
    match existing_service_alive(&binder) {
        Ok(true) => return,
        Ok(false) => {}
        Err(rc) => {
            crate::cam_log!(
                "hal: hwservicemanager query for {}/default failed ({})",
                SENSOR_MANAGER_1_0.to_string_lossy(),
                binder::strerror(rc)
            );
            return;
        }
    }
    let handler: Arc<dyn Handler> = Arc::new(SensorManagerHandler);
    let mut p = HidlParcel::new();
    write_add_service(&mut p, DEFAULT_INSTANCE, SERVICE_PTR);
    let added = match binder.transact(0, SM_ADD, &p, &*handler) {
        Ok(reply) if reply.status_code().is_none() => {
            let (data, offsets) = reply.parts();
            // SAFETY: the driver keeps the reply's mapped buffers valid until `reply` drops.
            let mut r = unsafe { HidlReader::new(data, offsets) };
            let exception = r.i32();
            let ok = r.i32();
            !r.is_bad() && exception == 0 && ok != 0
        }
        Ok(reply) => {
            crate::cam_log!(
                "hal: hwservicemanager::add for {}/default returned status {:?}",
                SENSOR_MANAGER_1_0.to_string_lossy(),
                reply.status_code()
            );
            false
        }
        Err(rc) => {
            crate::cam_log!(
                "hal: hwservicemanager::add for {}/default failed ({})",
                SENSOR_MANAGER_1_0.to_string_lossy(),
                binder::strerror(rc)
            );
            false
        }
    };
    if !added {
        crate::cam_log!(
            "hal: {}/default is not running: HIDL stand-in was refused",
            SENSOR_MANAGER_1_0.to_string_lossy()
        );
        return;
    }
    match Looper::start(Arc::clone(&binder), handler) {
        Ok(looper) => {
            *slot = Some(StandIn { _binder: binder, _looper: looper });
            crate::cam_log!(
                "hal: {}/default is not running: HIDL stand-in with no sensors is registered",
                SENSOR_MANAGER_1_0.to_string_lossy()
            );
        }
        Err(e) => {
            crate::cam_log!("hal: failed to start HIDL ISensorManager looper thread: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use onehal::hidl::{BUFFER_HAS_PARENT, HIDL_REF, TYPE_BINDER, TYPE_PTR};
    use xh_core::bytes::ne;

    fn read_hidl_ref(at: u64) -> (u64, u32) {
        // SAFETY: scratch buffer of the parcel under test, alive for the call.
        let b = unsafe { std::slice::from_raw_parts(at as *const u8, HIDL_REF) };
        (ne::u64(b, 0), ne::u32(b, 8))
    }

    fn read_cstr(at: u64) -> &'static CStr {
        // SAFETY: NUL-terminated static string referenced by the parcel under test.
        unsafe { CStr::from_ptr(at as *const libc::c_char) }
    }

    fn read_bytes<'a>(at: u64, len: usize) -> &'a [u8] {
        if len == 0 {
            return &[];
        }
        // SAFETY: buffer owned by the parcel or scratch alive for the call.
        unsafe { std::slice::from_raw_parts(at as *const u8, len) }
    }

    #[test]
    fn get_and_add_service_request_parcels() {
        let mut p = HidlParcel::new();
        write_get_service(&mut p, SENSOR_MANAGER_1_0, DEFAULT_INSTANCE);
        assert!(!p.is_overflow());
        assert_eq!(p.object_offsets().len(), 4);
        assert_eq!(CStr::from_bytes_until_nul(p.bytes()).unwrap(), HIDL_MANAGER);
        let (o0, o1, o2, o3) = (p.buffer_object(0), p.buffer_object(1), p.buffer_object(2), p.buffer_object(3));
        assert_eq!((o0.kind, o0.flags, o0.length), (TYPE_PTR, 0, HIDL_REF as u64));
        assert_eq!(
            (o1.kind, o1.flags, o1.parent, o1.parent_offset, o1.length),
            (TYPE_PTR, BUFFER_HAS_PARENT, 0, 0, (SENSOR_MANAGER_1_0.to_bytes().len() + 1) as u64)
        );
        assert_eq!(read_cstr(o1.buffer), SENSOR_MANAGER_1_0);
        let (ptr0, sz0) = read_hidl_ref(o0.buffer);
        assert_eq!((ptr0, sz0 as usize), (o1.buffer, SENSOR_MANAGER_1_0.to_bytes().len()));
        assert_eq!((o2.kind, o2.flags, o2.length), (TYPE_PTR, 0, HIDL_REF as u64));
        assert_eq!((o3.kind, o3.flags, o3.parent, o3.parent_offset, o3.length), (TYPE_PTR, BUFFER_HAS_PARENT, 2, 0, 8));
        assert_eq!(read_cstr(o3.buffer), DEFAULT_INSTANCE);

        write_add_service(&mut p, DEFAULT_INSTANCE, SERVICE_PTR);
        assert!(!p.is_overflow());
        assert_eq!(p.object_offsets().len(), 3);
        assert_eq!(CStr::from_bytes_until_nul(p.bytes()).unwrap(), HIDL_MANAGER);
        let (a0, a1) = (p.buffer_object(0), p.buffer_object(1));
        assert_eq!((a0.kind, a0.length), (TYPE_PTR, HIDL_REF as u64));
        assert_eq!((a1.kind, a1.flags, a1.parent, a1.parent_offset, a1.length), (TYPE_PTR, BUFFER_HAS_PARENT, 0, 0, 8));
        assert_eq!(read_cstr(a1.buffer), DEFAULT_INSTANCE);
        let flat_at = p.object_offsets()[2] as usize;
        let flat = FlatObject::parse(&p.bytes()[flat_at..flat_at + FlatObject::SIZE]);
        assert_eq!(flat.kind, TYPE_BINDER);
        assert_eq!(flat.binder_or_handle, SERVICE_PTR);
        assert_eq!(flat.cookie, SERVICE_PTR);
    }

    #[test]
    fn ibase_methods_encode_exact_hidl_replies() {
        let scratch = ReplyScratch::new();
        let mut req = HidlParcel::new();
        let mut reply = HidlParcel::new();

        // INTERFACE_CHAIN: [ISensorManager@1.0, IBase@1.0]
        req.put_token(HIDL_BASE);
        assert_eq!(handle_transaction(hidl::INTERFACE_CHAIN, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert!(!reply.is_overflow());
        assert_eq!(ne::u32(reply.bytes(), 0), 0); // Status::ok
        assert_eq!(reply.object_offsets().len(), 4);
        let (v, arr, s0, s1) =
            (reply.buffer_object(0), reply.buffer_object(1), reply.buffer_object(2), reply.buffer_object(3));
        assert_eq!((v.flags, v.length), (0, HIDL_REF as u64));
        assert_eq!(read_hidl_ref(v.buffer), (arr.buffer, 2));
        assert_eq!((arr.flags, arr.parent, arr.parent_offset, arr.length), (BUFFER_HAS_PARENT, 0, 0, 32));
        assert_eq!((s0.flags, s0.parent, s0.parent_offset), (BUFFER_HAS_PARENT, 1, 0));
        assert_eq!(read_cstr(s0.buffer), SENSOR_MANAGER_1_0);
        assert_eq!((s1.flags, s1.parent, s1.parent_offset), (BUFFER_HAS_PARENT, 1, 16));
        assert_eq!(read_cstr(s1.buffer), HIDL_BASE);

        // INTERFACE_DESCRIPTOR: ISensorManager@1.0
        assert_eq!(handle_transaction(hidl::INTERFACE_DESCRIPTOR, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert_eq!(reply.object_offsets().len(), 2);
        assert_eq!(read_cstr(reply.buffer_object(1).buffer), SENSOR_MANAGER_1_0);

        // GET_HASH_CHAIN: vec<uint8_t[32]> with size=2 and 64-byte child buffer
        assert_eq!(handle_transaction(hidl::GET_HASH_CHAIN, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert!(!reply.is_overflow());
        assert_eq!(ne::u32(reply.bytes(), 0), 0);
        assert_eq!(reply.object_offsets().len(), 2);
        let (h0, h1) = (reply.buffer_object(0), reply.buffer_object(1));
        assert_eq!((h0.kind, h0.flags, h0.length), (TYPE_PTR, 0, HIDL_REF as u64));
        assert_eq!(
            (h1.kind, h1.flags, h1.parent, h1.parent_offset, h1.length),
            (TYPE_PTR, BUFFER_HAS_PARENT, 0, 0, 64)
        );
        assert_eq!(read_hidl_ref(h0.buffer), (h1.buffer, 2));
        let hashes = read_bytes(h1.buffer, 64);
        assert_eq!(&hashes[0..32], &HASH_ISENSOR_MANAGER);
        assert_eq!(&hashes[32..64], &HASH_IBASE);
        assert_eq!(reply.buffers(), 16 + 64);

        // GET_DEBUG_INFO: 24-byte DebugInfo { pid, ptr=0, arch }
        assert_eq!(handle_transaction(hidl::GET_DEBUG_INFO, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert_eq!(reply.object_offsets().len(), 1);
        let dbg = reply.buffer_object(0);
        assert_eq!((dbg.kind, dbg.flags, dbg.length), (TYPE_PTR, 0, 24));
        let dbg_bytes = read_bytes(dbg.buffer, 24);
        assert_eq!(ne::u32(dbg_bytes, 0), std::process::id());
        assert_eq!(ne::u64(dbg_bytes, 8), 0);
        assert_eq!(ne::u32(dbg_bytes, 16), if cfg!(target_pointer_width = "64") { 1 } else { 2 });

        // PING, DEBUG, SET_HAL_INSTRUMENTATION, NOTIFY_SYSPROPS_CHANGED: Status::ok() only
        for code in [hidl::PING, hidl::DEBUG, hidl::SET_HAL_INSTRUMENTATION, hidl::NOTIFY_SYSPROPS_CHANGED] {
            write_ping(&mut req);
            assert_eq!(handle_transaction(code, &mut req.reader(), &mut reply, &scratch), Ok(()));
            assert_eq!(reply.size(), 4);
            assert_eq!(ne::u32(reply.bytes(), 0), 0);
            assert!(reply.object_offsets().is_empty());
        }
    }

    #[test]
    fn sensor_manager_methods_encode_exact_hidl_replies() {
        let scratch = ReplyScratch::new();
        let mut req = HidlParcel::new();
        let mut reply = HidlParcel::new();

        // getSensorList() -> (empty vec<SensorInfo>, Result::OK)
        req.put_token(SENSOR_MANAGER_1_0);
        assert_eq!(handle_transaction(GET_SENSOR_LIST, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert!(!reply.is_overflow());
        assert_eq!(reply.object_offsets().len(), 2);
        let (top, child) = (reply.buffer_object(0), reply.buffer_object(1));
        assert_eq!((top.flags, top.length), (0, HIDL_REF as u64));
        assert_eq!(read_hidl_ref(top.buffer), (0, 0));
        assert_eq!((child.flags, child.parent, child.parent_offset, child.length), (BUFFER_HAS_PARENT, 0, 0, 0));
        // Status::ok (4) + 2*BufferObject (80) + Result::OK (4)
        assert_eq!(reply.size(), 4 + 80 + 4);
        assert_eq!(ne::u32(reply.bytes(), 0), 0);
        assert_eq!(ne::u32(reply.bytes(), 84) as i32, RESULT_OK);

        // getDefaultSensor(SensorType::GYROSCOPE=4) -> (zeroed 112B SensorInfo + 4 empty strings, Result::NOT_EXIST)
        req.clear();
        req.put_token(SENSOR_MANAGER_1_0);
        req.put_i32(4);
        assert_eq!(handle_transaction(GET_DEFAULT_SENSOR, &mut req.reader(), &mut reply, &scratch), Ok(()));
        assert!(!reply.is_overflow());
        assert_eq!(reply.object_offsets().len(), 5);
        let info_obj = reply.buffer_object(0);
        assert_eq!((info_obj.kind, info_obj.flags, info_obj.length), (TYPE_PTR, 0, SENSOR_INFO_BYTES as u64));
        let info_bytes = read_bytes(info_obj.buffer, SENSOR_INFO_BYTES);
        for (i, &off) in SENSOR_INFO_STRING_OFFSETS.iter().enumerate() {
            let child = reply.buffer_object(i + 1);
            assert_eq!(
                (child.kind, child.flags, child.parent, child.parent_offset, child.length),
                (TYPE_PTR, BUFFER_HAS_PARENT, 0, off as u64, 1)
            );
            assert_eq!(read_bytes(child.buffer, 1), b"\0");
            assert_eq!(ne::u64(info_bytes, off), child.buffer);
            assert_eq!(ne::u32(info_bytes, off + 8), 0);
        }
        // Status::ok (4) + 5*BufferObject (200) + Result::NOT_EXIST (4)
        assert_eq!(reply.size(), 4 + 200 + 4);
        assert_eq!(ne::u32(reply.bytes(), 0), 0);
        assert_eq!(ne::u32(reply.bytes(), 204) as i32, RESULT_NOT_EXIST);
        assert_eq!(reply.buffers(), 112 + 4 * 8);

        // createAshmemDirectChannel, createGrallocDirectChannel, createEventQueue -> (null binder, Result::NOT_EXIST)
        for code in [CREATE_ASHMEM_DIRECT_CHANNEL, CREATE_GRALLOC_DIRECT_CHANNEL, CREATE_EVENT_QUEUE] {
            req.clear();
            req.put_token(SENSOR_MANAGER_1_0);
            assert_eq!(handle_transaction(code, &mut req.reader(), &mut reply, &scratch), Ok(()));
            assert!(!reply.is_overflow());
            // Null binder MUST NOT be placed in object_offsets (libhwbinder convention).
            assert!(reply.object_offsets().is_empty());
            assert_eq!(reply.size(), 4 + FlatObject::SIZE + 4);
            assert_eq!(ne::u32(reply.bytes(), 0), 0);
            let flat = FlatObject::parse(&reply.bytes()[4..4 + FlatObject::SIZE]);
            assert_eq!(flat.kind, TYPE_BINDER);
            assert_eq!(flat.binder_or_handle, 0);
            assert_eq!(flat.cookie, 0);
            assert_eq!(ne::u32(reply.bytes(), 4 + FlatObject::SIZE) as i32, RESULT_NOT_EXIST);
        }

        // Wrong token, truncated getDefaultSensor, and unknown method code are rejected.
        req.clear();
        req.put_token(HIDL_BASE);
        assert_eq!(
            handle_transaction(GET_SENSOR_LIST, &mut req.reader(), &mut reply, &scratch),
            Err(hidl::UNKNOWN_TRANSACTION)
        );
        req.clear();
        req.put_token(SENSOR_MANAGER_1_0);
        assert_eq!(
            handle_transaction(GET_DEFAULT_SENSOR, &mut req.reader(), &mut reply, &scratch),
            Err(hidl::UNKNOWN_TRANSACTION)
        );
        assert_eq!(handle_transaction(99, &mut req.reader(), &mut reply, &scratch), Err(hidl::UNKNOWN_TRANSACTION));
    }
}
