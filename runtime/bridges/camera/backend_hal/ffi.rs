// SPDX-License-Identifier: MIT
//! The provider HAL over libbinder_ndk (Android only): the binder calls, the callback object the HAL calls, our gralloc
//! buffers. The parcels' layouts are the parent module's.
//!
//! Locks: the set-up (classes, provider, devices) is the back end's own (one thread: the helper's or camctl's). The
//! stream's state is one static lock shared with the HAL's calls into the callback (on this process's binder
//! threads) and the request thread; it is never held across a binder call of ours, since the HAL may call back while
//! it serves one.
use super::*;
use crate::cam_log;
use crate::convert::Yuv;
use crate::core::{Backend, FrameSink};
use crate::meta::{
    find as meta_find, set_i32, torch_strength_level, CamInfo, CAM_MAX_LIST, CAM_META_BYTE,
    CAM_TAG_AE_TARGET_FPS_RANGE, CAM_TAG_BUFFER_MANAGEMENT,
};
use crate::msg::{CameraControl, ControlState};
use crate::util::verbose;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::io::Write;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

fn flush_stderr() {
    let _ = std::io::stderr().flush();
}

macro_rules! opaque {
    ($($name:ident),*) => { $( #[repr(C)] pub struct $name { _p: [u8; 0] } )* };
}
opaque!(AIBinder, AIBinderClass, AParcel, AStatus, AHardwareBuffer);

const STATUS_OK: i32 = 0;
const STATUS_UNKNOWN_TRANSACTION: i32 = -libc::EBADMSG;

type OnCreate = extern "C" fn(*mut c_void) -> *mut c_void;
type OnDestroy = extern "C" fn(*mut c_void);
type OnTransact = extern "C" fn(*mut AIBinder, u32, *const AParcel, *mut AParcel) -> i32;
type StringAllocator = extern "C" fn(*mut c_void, i32, *mut *mut c_char) -> bool;
type ByteAllocator = extern "C" fn(*mut c_void, i32, *mut *mut i8) -> bool;
type ArrayAllocator = extern "C" fn(*mut c_void, i32) -> bool;
type ElementAllocator = extern "C" fn(*mut c_void, usize, i32, *mut *mut c_char) -> bool;

#[repr(C)]
struct HardwareBufferDesc {
    width: u32,
    height: u32,
    layers: u32,
    format: u32,
    usage: u64,
    stride: u32,
    rfu0: u32,
    rfu1: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct HardwareBufferPlane {
    data: *mut u8,
    pixel_stride: u32,
    row_stride: u32,
}

#[repr(C)]
struct HardwareBufferPlanes {
    count: u32,
    planes: [HardwareBufferPlane; 4],
}

/// native_handle_t: version, numFds, numInts, then the fds and the ints.
#[repr(C)]
struct RawNativeHandle {
    version: c_int,
    num_fds: c_int,
    num_ints: c_int,
    data: [c_int; 0],
}

extern "C" {
    fn AIBinder_Class_define(
        descriptor: *const c_char,
        create: OnCreate,
        destroy: OnDestroy,
        transact: OnTransact,
    ) -> *mut AIBinderClass;
    fn AIBinder_associateClass(binder: *mut AIBinder, class: *const AIBinderClass) -> bool;
    fn AIBinder_new(class: *const AIBinderClass, args: *mut c_void) -> *mut AIBinder;
    fn AIBinder_decStrong(binder: *mut AIBinder);
    fn AIBinder_prepareTransaction(binder: *mut AIBinder, input: *mut *mut AParcel) -> i32;
    fn AIBinder_transact(
        binder: *mut AIBinder,
        code: u32,
        input: *mut *mut AParcel,
        output: *mut *mut AParcel,
        flags: u32,
    ) -> i32;
    fn AParcel_delete(parcel: *mut AParcel);
    fn AParcel_readStatusHeader(parcel: *const AParcel, status: *mut *mut AStatus) -> i32;
    fn AParcel_writeStatusHeader(parcel: *mut AParcel, status: *const AStatus) -> i32;
    fn AStatus_isOk(status: *const AStatus) -> bool;
    fn AStatus_getExceptionCode(status: *const AStatus) -> i32;
    fn AStatus_getServiceSpecificError(status: *const AStatus) -> i32;
    fn AStatus_newOk() -> *mut AStatus;
    fn AStatus_fromServiceSpecificError(error: i32) -> *mut AStatus;
    fn AStatus_delete(status: *mut AStatus);
    fn AParcel_getDataPosition(parcel: *const AParcel) -> i32;
    fn AParcel_setDataPosition(parcel: *const AParcel, position: i32) -> i32;
    fn AParcel_writeInt32(parcel: *mut AParcel, v: i32) -> i32;
    fn AParcel_writeInt64(parcel: *mut AParcel, v: i64) -> i32;
    fn AParcel_writeBool(parcel: *mut AParcel, v: bool) -> i32;
    fn AParcel_writeString(parcel: *mut AParcel, s: *const c_char, length: i32) -> i32;
    fn AParcel_writeByteArray(parcel: *mut AParcel, data: *const i8, length: i32) -> i32;
    fn AParcel_writeInt32Array(parcel: *mut AParcel, data: *const i32, length: i32) -> i32;
    fn AParcel_writeParcelFileDescriptor(parcel: *mut AParcel, fd: c_int) -> i32;
    fn AParcel_writeStrongBinder(parcel: *mut AParcel, binder: *mut AIBinder) -> i32;
    fn AParcel_readInt32(parcel: *const AParcel, v: *mut i32) -> i32;
    fn AParcel_readInt64(parcel: *const AParcel, v: *mut i64) -> i32;
    fn AParcel_readBool(parcel: *const AParcel, v: *mut bool) -> i32;
    fn AParcel_readString(parcel: *const AParcel, data: *mut c_void, allocator: StringAllocator) -> i32;
    fn AParcel_readByteArray(parcel: *const AParcel, data: *mut c_void, allocator: ByteAllocator) -> i32;
    fn AParcel_readStringArray(
        parcel: *const AParcel,
        data: *mut c_void,
        array: ArrayAllocator,
        element: ElementAllocator,
    ) -> i32;
    fn AParcel_readParcelFileDescriptor(parcel: *const AParcel, fd: *mut c_int) -> i32;
    fn AParcel_readStrongBinder(parcel: *const AParcel, binder: *mut *mut AIBinder) -> i32;
    fn AHardwareBuffer_allocate(desc: *const HardwareBufferDesc, out: *mut *mut AHardwareBuffer) -> c_int;
    fn AHardwareBuffer_release(buffer: *mut AHardwareBuffer);
    fn AHardwareBuffer_describe(buffer: *const AHardwareBuffer, out: *mut HardwareBufferDesc);
    fn AHardwareBuffer_lock(
        buffer: *mut AHardwareBuffer,
        usage: u64,
        fence: i32,
        rect: *const c_void,
        out: *mut *mut c_void,
    ) -> c_int;
    fn AHardwareBuffer_lockPlanes(
        buffer: *mut AHardwareBuffer,
        usage: u64,
        fence: i32,
        rect: *const c_void,
        out: *mut HardwareBufferPlanes,
    ) -> c_int;
    fn AHardwareBuffer_unlock(buffer: *mut AHardwareBuffer, fence: *mut i32) -> c_int;
}

// ---- parcels -----------------------------------------------------------------------------------------------------
/// An AParcel of libbinder_ndk as a [`Parcel`] (not owned: the reply type below deletes its own).
struct AParcelRef(*mut AParcel);

extern "C" fn string_allocator(ctx: *mut c_void, length: i32, out: *mut *mut c_char) -> bool {
    // SAFETY: ctx is the Option<Vec<u8>> read_string passed; out is the NDK's to fill.
    let into = unsafe { &mut *ctx.cast::<Option<Vec<u8>>>() };
    // length counts the terminator; -1 is a null string.
    if length < 0 {
        *into = Some(Vec::new());
        return true;
    }
    if length > 256 {
        return false;
    }
    let v = into.insert(vec![0; length as usize]);
    // SAFETY: as above.
    unsafe { *out = v.as_mut_ptr().cast() };
    true
}

extern "C" fn byte_allocator(ctx: *mut c_void, length: i32, out: *mut *mut i8) -> bool {
    // SAFETY: ctx is the Option<Vec<u8>> read_bytes passed; out is the NDK's to fill.
    let into = unsafe { &mut *ctx.cast::<Option<Vec<u8>>>() };
    if length < 0 {
        return false;
    }
    let v = into.insert(vec![0; (length as usize).max(1)]);
    v.truncate(length as usize);
    // SAFETY: as above (the capacity is at least one byte).
    unsafe { *out = v.as_mut_ptr().cast() };
    true
}

fn ok(rc: i32) -> Option<()> {
    (rc == STATUS_OK).then_some(())
}

impl Parcel for AParcelRef {
    fn position(&mut self) -> i32 {
        // SAFETY: a live parcel.
        unsafe { AParcel_getDataPosition(self.0) }
    }
    fn set_position(&mut self, at: i32) -> bool {
        // SAFETY: a live parcel.
        unsafe { AParcel_setDataPosition(self.0, at) == STATUS_OK }
    }
    fn write_i32(&mut self, v: i32) {
        // SAFETY: a live parcel.
        unsafe { AParcel_writeInt32(self.0, v) };
    }
    fn write_i64(&mut self, v: i64) {
        // SAFETY: a live parcel.
        unsafe { AParcel_writeInt64(self.0, v) };
    }
    fn write_bool(&mut self, v: bool) {
        // SAFETY: a live parcel.
        unsafe { AParcel_writeBool(self.0, v) };
    }
    fn write_string(&mut self, s: &str) {
        // SAFETY: a live parcel and `s.len()` bytes of UTF-8.
        unsafe { AParcel_writeString(self.0, s.as_ptr().cast(), s.len() as i32) };
    }
    fn write_bytes(&mut self, b: &[u8]) {
        let p = if b.is_empty() { std::ptr::null() } else { b.as_ptr().cast() };
        // SAFETY: a live parcel and `b.len()` bytes (NULL and 0 for none, as the C).
        unsafe { AParcel_writeByteArray(self.0, p, b.len() as i32) };
    }
    fn write_i32_array(&mut self, a: &[i32]) {
        let p = if a.is_empty() { std::ptr::null() } else { a.as_ptr() };
        // SAFETY: a live parcel and `a.len()` ints.
        unsafe { AParcel_writeInt32Array(self.0, p, a.len() as i32) };
    }
    fn write_fd(&mut self, fd: i32) {
        // SAFETY: a live parcel; binder duplicates the descriptor.
        unsafe { AParcel_writeParcelFileDescriptor(self.0, fd) };
    }
    fn read_i32(&mut self) -> Option<i32> {
        let mut v = 0;
        // SAFETY: a live parcel.
        ok(unsafe { AParcel_readInt32(self.0, &mut v) }).map(|()| v)
    }
    fn read_i64(&mut self) -> Option<i64> {
        let mut v = 0;
        // SAFETY: a live parcel.
        ok(unsafe { AParcel_readInt64(self.0, &mut v) }).map(|()| v)
    }
    fn read_bool(&mut self) -> Option<bool> {
        let mut v = false;
        // SAFETY: a live parcel.
        ok(unsafe { AParcel_readBool(self.0, &mut v) }).map(|()| v)
    }
    fn read_string(&mut self) -> Option<String> {
        let mut into: Option<Vec<u8>> = None;
        // SAFETY: a live parcel; the allocator fills `into`.
        ok(unsafe { AParcel_readString(self.0, (&mut into as *mut Option<Vec<u8>>).cast(), string_allocator) })?;
        let mut v = into.unwrap_or_default();
        if v.last() == Some(&0) {
            v.pop();
        }
        Some(String::from_utf8_lossy(&v).into_owned())
    }
    fn read_bytes(&mut self) -> Option<Vec<u8>> {
        let mut into: Option<Vec<u8>> = None;
        // SAFETY: a live parcel; the allocator fills `into`.
        ok(unsafe { AParcel_readByteArray(self.0, (&mut into as *mut Option<Vec<u8>>).cast(), byte_allocator) })?;
        Some(into.unwrap_or_default())
    }
    fn read_fd(&mut self) -> Option<i32> {
        let mut fd = -1;
        // SAFETY: a live parcel; the descriptor is ours.
        ok(unsafe { AParcel_readParcelFileDescriptor(self.0, &mut fd) }).map(|()| fd)
    }
}

impl AParcelRef {
    fn read_binder(&mut self) -> Option<*mut AIBinder> {
        let mut b = null_mut();
        // SAFETY: a live parcel; the binder's reference is ours.
        ok(unsafe { AParcel_readStrongBinder(self.0, &mut b) })?;
        (!b.is_null()).then_some(b)
    }

    fn write_binder(&mut self, b: *mut AIBinder) {
        // SAFETY: a live parcel and binder.
        unsafe { AParcel_writeStrongBinder(self.0, b) };
    }
}

/// A reply parcel, deleted on drop.
struct Reply(AParcelRef);

impl Drop for Reply {
    fn drop(&mut self) {
        // SAFETY: the reply transact gave us, deleted once.
        unsafe { AParcel_delete(self.0 .0) };
    }
}

/// A call (`call`): `fill` writes the arguments; the reply after its status was read (None on failure, said).
fn call(binder: *mut AIBinder, method: u32, what: &str, fill: impl FnOnce(&mut AParcelRef)) -> Option<Reply> {
    call_with_status(binder, method, what, fill).ok()
}

fn call_with_status(
    binder: *mut AIBinder,
    method: u32,
    what: &str,
    fill: impl FnOnce(&mut AParcelRef),
) -> Result<Reply, CallFailure> {
    let (mut input, mut output) = (null_mut(), null_mut());
    // SAFETY: a live binder; the parcels are the NDK's (transact takes `input`; `output` is ours to delete).
    let mut rc = unsafe { AIBinder_prepareTransaction(binder, &mut input) };
    if rc == STATUS_OK {
        fill(&mut AParcelRef(input));
        // SAFETY: as above.
        rc = unsafe { AIBinder_transact(binder, FIRST_CALL_TRANSACTION + method, &mut input, &mut output, 0) };
    }
    if rc != STATUS_OK {
        cam_log!("hal: {what}: binder status {rc}");
        flush_stderr();
        if !input.is_null() {
            // SAFETY: a parcel transact did not take.
            unsafe { AParcel_delete(input) };
        }
        return Err(CallFailure::Transaction(rc));
    }
    let reply = Reply(AParcelRef(output));
    let mut status = null_mut();
    // SAFETY: the reply parcel; the status is deleted below.
    if unsafe { AParcel_readStatusHeader(output, &mut status) } != STATUS_OK || status.is_null() {
        cam_log!("hal: {what}: no status in the reply");
        flush_stderr();
        return Err(CallFailure::Transaction(0));
    }
    // SAFETY: the status read above, deleted once.
    unsafe {
        if AStatus_isOk(status) {
            AStatus_delete(status);
            return Ok(reply);
        }
        let exception = AStatus_getExceptionCode(status);
        let code = AStatus_getServiceSpecificError(status);
        AStatus_delete(status);
        cam_log!("hal: {what}: exception {exception}, camera status {code}");
        flush_stderr();
        Err(CallFailure::Service { exception, status: code })
    }
}

// ---- the stream's state ------------------------------------------------------------------------------------------
struct Buffer {
    buffer: *mut AHardwareBuffer,
    state: BufferState,
}

struct Stream {
    session: *mut AIBinder,
    running: bool,
    submitting: bool,
    hal_buffers: bool,
    still_hal_buffers: bool,
    width: usize,
    height: usize,
    /// negotiated still output stream dimensions (`None` when preview-only)
    still: Option<(usize, usize)>,
    max_inflight: usize,
    inflight: usize,
    /// binder callback / still worker threads currently copying out of a locked AHardwareBuffer (outside STREAM lock)
    copying: usize,
    /// one-shot flag so AHardwareBuffer_lockPlanes / plane stride failures are logged once per stream
    lock_err_logged: bool,
    buffers: Vec<Buffer>,
    /// queued and in-flight still capture requests on `STILL_STREAM`
    stills: StillPlan,
    /// Queue shared by logical and physical results for this session only.
    result_queue: Option<fmq::ResultQueue>,
    physical_id: String,
    /// Continuously tracked control metadata from CaptureResults.
    ae: ResultAe,
    /// one-shot bitmask for inline/FMQ result metadata logging (bit 0 = FMQ, bit 1 = inline)
    results_said: u8,
    /// count of benign flush errors (`code != 1`) received after `running` became false
    flushed: u32,
    /// the preview template with our frame rate, sent with frame 0 (and updated on torch/control changes)
    settings: Vec<u8>,
    /// original preview template kept so control/torch/still-bias patches stay clean
    base_settings: Vec<u8>,
    /// The current lens's HAL photo defaults. Empty when the provider has only a preview template.
    still_settings: Vec<u8>,
    raw_sensor: Option<raw::Sensor>,
    /// active camera id while streaming (so set_torch knows whether to patch request settings vs device AIDL)
    active_id: String,
    /// active camera's control capabilities (active array, EV step/range, AF modes, focus/zoom ranges)
    caps: ControlCaps,
    /// torch level in 0..=1000 applied to the active capture stream
    torch_level: u32,
    /// live camera control overrides (AF, AE, bias, ISO, exposure duration, zoom, flash)
    controls: ControlState,
    /// Values at the transition to AF/AE OFF. Preserve them across unrelated request changes.
    locked: ResultAe,
    /// set after a one-shot AF_TRIGGER (START/CANCEL) is queued so the next request resets AF_TRIGGER to IDLE
    pending_af_idle_reset: bool,
    /// First frame that could have received the updated controls. Older frames are still in flight.
    ctrl_feedback_from: Option<u32>,
    next_frame: u32,
    /// the shutter's time of each frame (frame % 64)
    stamps: [(u32, u64); 64],
    sink: Option<Arc<dyn FrameSink>>,
}

// SAFETY: the binder and buffer pointers are libbinder_ndk's and libnativewindow's objects, usable from any thread;
// they are reached only with STREAM's lock held.
unsafe impl Send for Stream {}

impl Stream {
    fn effective_controls(&self) -> ControlState {
        self.caps.exposure_settings(self.locked.manual_defaults(self.controls))
    }

    /// Decide only on the preview submission path. No callback, control
    /// handler or buffer waits for a sensor reading.
    fn take_still(&mut self, frame: u32) -> Option<(i32, u32)> {
        if self.stills.asks.is_empty() || !still_buffer_free(self) {
            return None;
        }
        let controls = self.effective_controls();
        let af = if self.controls.af_mode == Some(0) {
            // A pending manual lock may still be using the automatic
            // template. Never initiate a scan on the user's behalf here.
            0
        } else {
            self.caps.focus_settings(&controls).0.unwrap_or_else(|| {
                let template = meta_find(&self.base_settings, TAG_CONTROL_AF_MODE)
                    .ok()
                    .filter(|e| e.ty == CAM_META_BYTE && e.count > 0)
                    .map_or(4, |e| e.data[0]);
                self.caps.resolve_af_mode(template)
            })
        };
        let action = self.stills.shutter(std::time::Instant::now(), &self.ae, af, controls.ae_mode != Some(0));
        match action {
            Shutter::Preview => None,
            Shutter::Refocus => {
                let retry = ControlState { af_trigger: 1, ..controls };
                if let Some(settings) =
                    build_control_settings_with_caps(&self.base_settings, &retry, self.torch_level, &self.caps, false)
                {
                    self.settings = settings;
                    self.pending_af_idle_reset = true;
                    self.stills.metering_from = frame;
                    self.ctrl_feedback_from = Some(frame);
                    cam_log!("hal: still refocus frame {frame} after af_state={}", self.ae.af_state);
                }
                None
            }
            Shutter::Ready | Shutter::FailedLock | Shutter::Deadline => {
                let (_, tag) = self.stills.arm(true)?;
                cam_log!(
                    "hal: still {tag} {action:?} frame {frame} from {} af={}@{:?} ae={}@{:?} moving={:?}",
                    self.stills.metering_from,
                    self.ae.af_state,
                    self.ae.af_state_frame,
                    self.ae.ae_state,
                    self.ae.ae_state_frame,
                    self.ae.lens_motion.map(|(_, moving)| moving)
                );
                self.stills.attach(frame)
            }
        }
    }
}

static STREAM: Mutex<Stream> = Mutex::new(Stream {
    session: null_mut(),
    running: false,
    submitting: false,
    hal_buffers: false,
    still_hal_buffers: false,
    width: 0,
    height: 0,
    still: None,
    max_inflight: 0,
    inflight: 0,
    copying: 0,
    lock_err_logged: false,
    buffers: Vec::new(),
    stills: StillPlan::new(),
    result_queue: None,
    physical_id: String::new(),
    ae: ResultAe::new(),
    results_said: 0,
    flushed: 0,
    settings: Vec::new(),
    base_settings: Vec::new(),
    still_settings: Vec::new(),
    raw_sensor: None,
    active_id: String::new(),
    caps: ControlCaps::empty(),
    torch_level: 0,
    controls: ControlState {
        af_mode: None,
        af_trigger: 0,
        af_region: None,
        manual_focus: None,
        ae_mode: None,
        ae_lock: None,
        ae_bias_milli_ev: None,
        ae_region: None,
        iso: None,
        exposure_duration_ns: None,
        zoom_ratio: None,
        flash_mode: None,
    },
    pending_af_idle_reset: false,
    locked: ResultAe::new(),
    ctrl_feedback_from: None,
    next_frame: 0,
    stamps: [(u32::MAX, u64::MAX); 64],
    sink: None,
});
/// open replies of the buffers and new free buffers (the request thread waits on it)
static WAKE: Condvar = Condvar::new();

fn stream() -> MutexGuard<'static, Stream> {
    STREAM.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The platform's `AHardwareBuffer_getNativeHandle` (dlsym'd at the set-up).
static BUFFER_HANDLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

/// A buffer's handle, copied (for its first trip to the HAL).
fn handle_of(buffer: *mut AHardwareBuffer) -> Option<NativeHandle> {
    let f = *BUFFER_HANDLE.get()?;
    // SAFETY: the platform function by its C signature; the handle belongs to the buffer and is read at once.
    unsafe {
        let f: extern "C" fn(*const AHardwareBuffer) -> *const RawNativeHandle = std::mem::transmute(f);
        let h = f(buffer);
        if h.is_null() {
            return None;
        }
        let (nf, ni) = ((*h).num_fds.max(0) as usize, (*h).num_ints.max(0) as usize);
        let data = std::slice::from_raw_parts((*h).data.as_ptr(), nf + ni);
        Some(NativeHandle { fds: data[..nf].to_vec(), ints: data[nf..].to_vec() })
    }
}

struct CopyJob {
    raw: Option<[u8; crate::proto::OC_RAW_HEADER_BYTES]>,
    feedback: u32,
    buffer: usize,
    index: usize,
    width: usize,
    height: usize,
    sink: Option<Arc<dyn FrameSink>>,
    time: u64,
    still: Option<(i32, u32)>,
}

fn still_thread_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("ONEIOS_CAMERA_STILL_THREAD").map_or(true, |v| v.trim() != "0"))
}

/// Copies a still buffer on a dedicated worker thread (PR #291 `still_thread`) so a large still conversion
/// never stalls the HAL's binder result callback for subsequent preview frames. Falls back inline if disabled
/// (`ONEIOS_CAMERA_STILL_THREAD=0`) or if spawning fails.
fn dispatch_still_copy(job: CopyJob) {
    static WORKER: Mutex<Option<std::sync::mpsc::Sender<CopyJob>>> = Mutex::new(None);
    if !still_thread_on() {
        copy_out(job);
        return;
    }
    let mut worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
    if worker.is_none() {
        let (tx, rx) = std::sync::mpsc::channel::<CopyJob>();
        match std::thread::Builder::new().name("oneios-cam-still".into()).spawn(move || {
            for job in rx {
                copy_out(job);
            }
        }) {
            Ok(_) => *worker = Some(tx),
            Err(e) => cam_log!("hal: still worker thread failed ({e}); copying stills inline"),
        }
    }
    let job = match worker.as_ref() {
        Some(tx) => match tx.send(job) {
            Ok(()) => return,
            Err(std::sync::mpsc::SendError(job)) => job,
        },
        None => job,
    };
    *worker = None;
    drop(worker);
    copy_out(job);
}

/// Locks `job.buffer`, converts and delivers it to the ring (preview or still lane), unlocks, and releases
/// buffer ownership (`held = false`, `copying -= 1`) back to the request thread.
fn copy_out(job: CopyJob) {
    let CopyJob { buffer, index, width, height, sink, time, still, feedback, raw } = job;
    let buffer = buffer as *mut AHardwareBuffer;
    let lock_err = if let Some(header) = raw {
        let result = with_raw_buffer(buffer, width, height, |ptr, len, stride| {
            if let (Some(sink), Some((bias, tag))) = (&sink, still) {
                // SAFETY: validated RAW16 extent of the returned picture, held
                // through sink delivery and unlocked by with_raw_buffer.
                let samples = unsafe { std::slice::from_raw_parts(ptr, len) };
                sink.raw_still(samples, stride, width, height, &header, time, bias, tag);
            }
        });
        result.err().map(|e| format!("RAW16 lock failed ({e})"))
    } else {
        // SAFETY: an all-zero planes record to fill.
        let mut planes: HardwareBufferPlanes = unsafe { std::mem::zeroed() };
        // SAFETY: our buffer, held and counted in `copying` until unlock completes.
        let lock_rc = unsafe {
            AHardwareBuffer_lockPlanes(buffer, AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, -1, std::ptr::null(), &mut planes)
        };
        let mut lock_err: Option<String> = None;
        if lock_rc == 0 {
            let p = planes.planes;
            let y_stride = p[0].row_stride as usize;
            let uv_stride = p[1].row_stride as usize;
            let uv_step = p[1].pixel_stride as usize;
            let valid_strides = y_stride >= width && uv_step >= 1 && uv_stride >= (width / 2) * uv_step;
            if planes.count >= 3
                && !p[0].data.is_null()
                && !p[1].data.is_null()
                && !p[2].data.is_null()
                && valid_strides
            {
                // SAFETY: the locked buffer's planes, as gralloc describes them, valid until the unlock.
                let picture = unsafe {
                    Yuv::from_raw(p[0].data, p[1].data, p[2].data, y_stride, uv_stride, uv_step, width, height)
                };
                if let Some(sink) = &sink {
                    match still {
                        Some((bias_milli, tag)) => sink.still(&picture, time, bias_milli, tag),
                        None => sink.frame_with_feedback(&picture, time, feedback),
                    }
                }
            } else {
                lock_err = Some(format!(
                    "unexpected planes: count={}, y_stride={}, uv_stride={}, uv_step={} for {}x{}",
                    planes.count, y_stride, uv_stride, uv_step, width, height
                ));
            }
            // SAFETY: as above.
            unsafe { AHardwareBuffer_unlock(buffer, null_mut()) };
        } else {
            lock_err = Some(format!("AHardwareBuffer_lockPlanes returned {lock_rc}"));
        }
        lock_err
    };
    let mut st = stream();
    if let Some(err) = lock_err {
        if !st.lock_err_logged {
            st.lock_err_logged = true;
            cam_log!("hal: frame drop: {err}");
            flush_stderr();
        }
    }
    st.copying -= 1;
    if index < st.buffers.len() && st.buffers[index].buffer == buffer {
        st.buffers[index].state.held = false;
    }
    WAKE.notify_all();
}

/// Check RAW_SENSOR allocation and CPU accessibility before accepting a stream.
/// RAW16 has one plane and AHardwareBuffer_Desc.stride counts pixels.
fn with_raw_buffer(
    buffer: *mut AHardwareBuffer,
    width: usize,
    height: usize,
    use_data: impl FnOnce(*const u8, usize, usize),
) -> Result<(), i32> {
    // SAFETY: the owner keeps this AHardwareBuffer live for this call.
    let desc = unsafe {
        let mut desc = std::mem::MaybeUninit::uninit();
        AHardwareBuffer_describe(buffer, desc.as_mut_ptr());
        desc.assume_init()
    };
    if desc.format != raw::RAW16 as u32
        || desc.width as usize != width
        || desc.height as usize != height
        || desc.layers != 1
        || !(width..=width + 4096).contains(&(desc.stride as usize))
        || height == 0
    {
        return Err(libc::EINVAL);
    }
    let stride = desc.stride as usize * 2;
    let len = stride.checked_mul(height - 1).and_then(|n| n.checked_add(width * 2)).ok_or(libc::EOVERFLOW)?;
    let mut ptr = null_mut();
    // SAFETY: buffer is held exclusively until unlock. The release fence
    // has already been consumed for a returned still.
    let rc =
        unsafe { AHardwareBuffer_lock(buffer, AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN, -1, std::ptr::null(), &mut ptr) };
    if rc != 0 {
        return Err(rc);
    }
    if !ptr.is_null() {
        use_data(ptr.cast(), len, stride);
    }
    // SAFETY: successful lock above, one synchronous unlock.
    unsafe { AHardwareBuffer_unlock(buffer, null_mut()) };
    if ptr.is_null() {
        Err(libc::EIO)
    } else {
        Ok(())
    }
}

/// A buffer came back: in a result (the request it belonged to is done) or unused (`buffer_done`).
/// Releases the STREAM lock while locking/converting/unlocking the AHardwareBuffer so binder callbacks
/// (shutter timestamps, buffer requests) are not blocked during frame conversion.
fn buffer_done(mut st: MutexGuard<'static, Stream>, r: Returned) {
    let Some(index) = usize::try_from(r.id).ok().filter(|&i| i >= 1 && i <= st.buffers.len()).map(|i| i - 1) else {
        if r.result && st.inflight > 0 {
            st.inflight -= 1;
        }
        WAKE.notify_all();
        return;
    };
    let is_still = st.buffers[index].state.stream == STILL_STREAM;
    // Preview requests (and dual preview+still requests) bump `inflight` once per request; decrement once when the
    // preview output returns so a dual-output result never under-counts `inflight`.
    if r.result && !is_still && st.inflight > 0 {
        st.inflight -= 1;
    }
    let still_req = if is_still { st.stills.done(r.frame) } else { None };
    if is_still && still_req.is_none() {
        st.buffers[index].state.held = false;
        WAKE.notify_all();
        return;
    }
    if let (Some((_, tag)), false) = (still_req, r.picture) {
        cam_log!("hal: still {tag} lost: frame {}'s still buffer came back without a picture", r.frame);
        flush_stderr();
    }
    let b = &st.buffers[index];
    if r.picture && st.running && b.state.held {
        let stamp = st.stamps[(r.frame % 64) as usize];
        let time = if stamp.0 == r.frame && stamp.1 != 0 { stamp.1 } else { crate::util::monotonic_ns() };
        let buffer = b.buffer as usize;
        let (width, height) = match (still_req, st.still) {
            (Some(_), Some(size)) => size,
            _ => (st.width, st.height),
        };
        let sink = st.sink.clone();
        let feedback = st.ae.preview_feedback(&st.caps);
        let raw = still_req.and_then(|_| {
            st.raw_sensor.as_ref().map(|sensor| sensor.header(r.frame, st.controls.zoom_ratio.unwrap_or(1.0)))
        });
        // Keep `held = true` and bump `copying` so neither submit()/CALLBACK_REQUEST_BUFFERS nor teardown()
        // reuses or releases this AHardwareBuffer until the copy + unlock finishes.
        st.copying += 1;
        drop(st);
        let job = CopyJob { buffer, index, width, height, sink, time, still: still_req, feedback, raw };
        if still_req.is_some() {
            dispatch_still_copy(job);
        } else {
            copy_out(job);
        }
        return;
    }
    st.buffers[index].state.held = false;
    WAKE.notify_all();
}

/// The provider sends the earliest focus results through the metadata
/// queue. A failed read invalidates its cursor for the rest of this session.
fn result_meta(frame: u32, physical: Option<&str>, fmq: i64, inline: &[u8]) {
    let mut st = stream();
    let mut queued = None;
    if fmq != 0 {
        if let Some(queue) = st.result_queue.as_mut() {
            queued = usize::try_from(fmq).ok().and_then(|size| queue.read(size));
            if queued.is_none() {
                st.result_queue = None;
                cam_log!("hal: invalid result queue record at frame {frame} ({fmq} bytes), using inline results");
            } else if st.results_said & 1 == 0 {
                st.results_said |= 1;
                cam_log!("hal: consumed result FMQ frame {frame} ({fmq} bytes)");
            }
        }
    }
    // Drain every physical record above. Only meter the selected lens.
    if physical.is_some_and(|id| id.is_empty() || id != st.physical_id) {
        return;
    }
    let meta = queued.as_deref().unwrap_or(inline);
    if meta.is_empty() {
        return;
    }
    if fmq == 0 && st.results_said & 2 == 0 {
        st.results_said |= 2;
        if verbose() != 0 {
            cam_log!("hal: result metadata inline from frame {frame} ({} bytes)", meta.len());
        }
    }
    st.ae.update_from_metadata(frame, meta);
    if let Some(sensor) = st.raw_sensor.as_mut() {
        sensor.update(frame, meta);
    }
    if st.stills.inflight.iter().any(|&(f, _)| frame == f) {
        let modes = quality::reported(meta);
        if modes.iter().any(Option::is_some) {
            cam_log!("hal: still result frame {frame} processing {modes:?}");
        }
    }
    let live = st.ae;
    let controls = st.controls;
    if st.running && st.locked.complete_locks(&live, controls) {
        if let Some(settings) = build_control_settings_with_caps(
            &st.base_settings,
            &st.effective_controls(),
            st.torch_level,
            &st.caps,
            false,
        ) {
            st.settings = settings;
            st.ctrl_feedback_from = Some(st.next_frame);
            st.stills.metering_from = st.next_frame;
        }
    }
    if st.ctrl_feedback_from.is_some_and(|first| frame >= first) {
        st.ctrl_feedback_from = None;
        cam_log!(
            "hal: ctrl feedback frame {frame}: af_state={} ae_state={} ae_comp={} fd={:.2} iso={} exp={}us zoom={:.2}x",
            st.ae.af_state,
            st.ae.ae_state,
            st.ae.ae_comp,
            st.ae.focus_distance.unwrap_or(f32::NAN),
            st.ae.iso,
            st.ae.exposure_ns / 1000,
            st.ae.zoom_ratio
        );
    }
}

use crate::backend_ndk::AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN;

fn reply_ok(out: *mut AParcel) {
    // SAFETY: a fresh OK status written into the reply and deleted.
    unsafe {
        let status = AStatus_newOk();
        AParcel_writeStatusHeader(out, status);
        AStatus_delete(status);
    }
}

/// The stream's end by itself: the sink's error, outside the lock.
fn stream_error(st: MutexGuard<'_, Stream>, errno: i32) {
    let sink = if st.running { st.sink.clone() } else { None };
    drop(st);
    if let Some(s) = sink {
        s.error(errno);
    }
}

/// The callback the HAL calls (ICameraDeviceCallback), on this process's binder threads.
extern "C" fn callback_transact(_: *mut AIBinder, code: u32, input: *const AParcel, out: *mut AParcel) -> i32 {
    let mut p = AParcelRef(input.cast_mut());
    match code.wrapping_sub(FIRST_CALL_TRANSACTION) {
        CALLBACK_NOTIFY => {
            for m in read_notify(&mut p) {
                match m {
                    Notify::Shutter { frame, time } => stream().stamps[(frame % 64) as usize] = (frame, time),
                    Notify::Error { frame, code } => {
                        let mut st = stream();
                        if code != 1 && !st.running {
                            st.flushed = st.flushed.saturating_add(1);
                            continue;
                        }
                        drop(st);
                        cam_log!("hal: error {code} for frame {frame} (1 device, 2 request, 3 result, 4 buffer)");
                        if code == 1 {
                            stream_error(stream(), libc::EIO);
                        }
                    }
                }
            }
            reply_ok(out);
        }
        CALLBACK_RESULT => {
            read_results_with_physical(&mut p, true, &mut result_meta, &mut |r| buffer_done(stream(), r));
            reply_ok(out);
        }
        CALLBACK_REQUEST_BUFFERS => {
            // The HAL asks for buffers itself (HAL buffer management): every free buffer of ours may go out.
            let requests = read_buffer_requests(&mut p);
            reply_ok(out);
            let mut st = stream();
            let handles: Vec<Option<NativeHandle>> =
                st.buffers.iter().map(|b| if b.state.sent { None } else { handle_of(b.buffer) }).collect();
            let running = st.running;
            let mut states: Vec<BufferState> = st.buffers.iter().map(|b| b.state).collect();
            write_buffer_replies(&mut AParcelRef(out), &requests, running, &mut states, |i| handles[i].as_ref());
            for (b, s) in st.buffers.iter_mut().zip(states) {
                b.state = s;
            }
        }
        CALLBACK_RETURN_BUFFERS => {
            read_returned(&mut p, &mut |r| {
                buffer_done(stream(), r);
            });
            reply_ok(out);
        }
        METHOD_INTERFACE_VERSION => {
            reply_ok(out);
            AParcelRef(out).write_i32(3);
        }
        METHOD_INTERFACE_HASH => {
            reply_ok(out);
            AParcelRef(out).write_string(DEVICE_V3_HASH);
        }
        other => {
            static UNKNOWN_LOGGED: AtomicBool = AtomicBool::new(false);
            if !UNKNOWN_LOGGED.swap(true, Ordering::Relaxed) {
                cam_log!("hal: callback: unknown transaction code {code} (method {other})");
                flush_stderr();
            }
            return STATUS_UNKNOWN_TRANSACTION;
        }
    }
    STATUS_OK
}

/// Minimal `ICameraProviderCallback` registered in takeover mode (when `cameraserver` is stopped) so vendor
/// HALs that notify provider callbacks on camera open/torch changes see a live v3 callback instead of DEAD_OBJECT.
extern "C" fn provider_callback_transact(_: *mut AIBinder, code: u32, _: *const AParcel, out: *mut AParcel) -> i32 {
    match code.wrapping_sub(FIRST_CALL_TRANSACTION) {
        0..=2 => reply_ok(out), // cameraDeviceStatusChange, torchModeStatusChange, physicalCameraDeviceStatusChange
        METHOD_INTERFACE_VERSION => {
            reply_ok(out);
            AParcelRef(out).write_i32(3);
        }
        METHOD_INTERFACE_HASH => {
            reply_ok(out);
            AParcelRef(out).write_string(PROVIDER_V3_HASH);
        }
        _ => return STATUS_UNKNOWN_TRANSACTION,
    }
    STATUS_OK
}

extern "C" fn class_create(args: *mut c_void) -> *mut c_void {
    args
}
extern "C" fn class_destroy(_: *mut c_void) {}
extern "C" fn no_transact(_: *mut AIBinder, _: u32, _: *const AParcel, _: *mut AParcel) -> i32 {
    STATUS_UNKNOWN_TRANSACTION
}

/// Whether the next still request has a free still buffer (or room under HAL buffer management).
fn still_buffer_free(st: &Stream) -> bool {
    if st.still.is_none() {
        return false;
    }
    let ours = st.buffers.iter().filter(|b| b.state.stream == STILL_STREAM);
    if st.still_hal_buffers {
        return st.stills.inflight() < ours.count().max(1);
    }
    ours.clone().any(|b| !b.state.held)
}

/// The request thread: a request per free buffer (or, with the HAL's own buffer management, up to its count in
/// flight), until the stop (`submit`).
fn submit() {
    let mut st = stream();
    while st.submitting {
        let buffer =
            if st.hal_buffers { None } else { st.buffers.iter().position(|b| !b.state.held && b.state.stream == 0) };
        if st.inflight >= st.max_inflight || (!st.hal_buffers && buffer.is_none()) {
            let (guard, timeout) =
                WAKE.wait_timeout(st, Duration::from_secs(1)).unwrap_or_else(PoisonError::into_inner);
            st = guard;
            // With the HAL's own buffer management a failed request returns no buffer: after a second without one,
            // the count of requests in flight starts again.
            if timeout.timed_out() && st.hal_buffers {
                st.inflight = 0;
            }
            continue;
        }
        let frame = st.next_frame;
        st.next_frame += 1;
        st.inflight += 1;
        let still_req = st.take_still(frame);
        // The settings go with the first request and whenever controls/torch change (empty = as the request before);
        // a buffer's handle only on its first trip. One-shot AF_TRIGGER (START/CANCEL) queues an IDLE reset for the
        // very next request so autofocus does not re-trigger on every frame.
        let mut settings = std::mem::take(&mut st.settings);
        if let Some((bias_milli, _)) = still_req {
            if let Some((photo, restore)) = still_and_restore(
                &st.base_settings,
                &st.still_settings,
                st.effective_controls(),
                st.torch_level,
                &st.caps,
                bias_milli,
            ) {
                settings = photo;
                cam_log!("hal: still request frame {frame} processing {:?}", quality::reported(&settings));
                st.settings = restore;
            }
        }
        if st.pending_af_idle_reset && !settings.is_empty() {
            st.pending_af_idle_reset = false;
            st.controls.af_trigger = 0;
            if let Some(idle_settings) = build_control_settings_with_caps(
                &st.base_settings,
                &st.effective_controls(),
                st.torch_level,
                &st.caps,
                true,
            ) {
                st.settings = idle_settings;
            }
        }
        let handle = buffer.and_then(|b| {
            st.buffers[b].state.held = true;
            (!st.buffers[b].state.sent).then(|| handle_of(st.buffers[b].buffer)).flatten()
        });
        let still_buffer = still_req.and_then(|_| {
            if st.still_hal_buffers {
                return None;
            }
            let i = st.buffers.iter().position(|b| !b.state.held && b.state.stream == STILL_STREAM)?;
            st.buffers[i].state.held = true;
            Some(i)
        });
        let still_handle =
            still_buffer.and_then(|i| (!st.buffers[i].state.sent).then(|| handle_of(st.buffers[i].buffer)).flatten());
        let session = st.session;
        drop(st);
        let request = match buffer {
            Some(b) => RequestBuffer::Ours { id: b as i64 + 1, handle: handle.as_ref() },
            None => RequestBuffer::HalAsks,
        };
        let reply = if let Some((_, tag)) = still_req {
            let still_buf = match still_buffer {
                Some(i) => RequestBuffer::Ours { id: i as i64 + 1, handle: still_handle.as_ref() },
                None => RequestBuffer::HalAsks,
            };
            if verbose() != 0 {
                cam_log!("hal: still {tag} with request {frame}");
            }
            call(session, SESSION_PROCESS_REQUEST, "processCaptureRequest", |p| {
                write_still_request(p, frame, &settings, request, still_buf)
            })
        } else {
            call(session, SESSION_PROCESS_REQUEST, "processCaptureRequest", |p| {
                write_request(p, frame, &settings, request)
            })
        };
        st = stream();
        if let Some(b) = buffer {
            st.buffers[b].state.sent = true;
        }
        if let Some(i) = still_buffer {
            st.buffers[i].state.sent = true;
            if reply.is_none() {
                st.buffers[i].state.held = false;
            }
        }
        if reply.is_none() {
            if still_req.is_some() {
                st.stills.unsent(frame);
            }
            if st.inflight > 0 {
                st.inflight -= 1;
            }
            if let Some(b) = buffer {
                st.buffers[b].state.held = false;
            }
            st.submitting = false;
            stream_error(st, libc::EIO);
            return;
        }
    }
}

// ---- the back end ------------------------------------------------------------------------------------------------
type CheckService = extern "C" fn(*const c_char) -> *mut AIBinder;
type MarkVintf = extern "C" fn(*mut AIBinder);
type AddService = extern "C" fn(*mut AIBinder, *const c_char) -> i32;
type IsDeclared = extern "C" fn(*const c_char) -> bool;
type WaitForService = extern "C" fn(*const c_char) -> *mut AIBinder;

/// How long to wait at init for a VINTF-declared `internal/0` camera provider that is mid-restart.
const PROVIDER_WAIT: Duration = Duration::from_secs(15);

fn property(name: &CStr) -> String {
    let mut buf = [0 as c_char; 92];
    // SAFETY: two valid pointers; __system_property_get NUL-terminates `buf`.
    let n = unsafe { libc::__system_property_get(name.as_ptr(), buf.as_mut_ptr()) };
    if n <= 0 {
        return String::new();
    }
    // SAFETY: NUL-terminated buffer written by __system_property_get.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_string_lossy().into_owned()
}

/// If a VINTF-declared `ICameraProvider/internal/0` is mid-restart at helper startup, wait up to `limit`
/// on a helper thread instead of immediately falling through to `external/0` (0 cameras).
fn wait_declared(name: &CStr, limit: Duration) -> Option<*mut AIBinder> {
    let declared = crate::android::platform_symbol(c"AServiceManager_isDeclared");
    let wait = crate::android::platform_symbol(c"AServiceManager_waitForService");
    let (Some(declared), Some(wait)) = (declared, wait) else { return None };
    // SAFETY: platform libbinder_ndk API 31+ functions by their C signatures.
    let (declared, wait): (IsDeclared, WaitForService) = unsafe {
        (
            std::mem::transmute::<*mut c_void, IsDeclared>(declared),
            std::mem::transmute::<*mut c_void, WaitForService>(wait),
        )
    };
    let svc = name.to_string_lossy().into_owned();
    if !declared(name.as_ptr()) {
        return None;
    }
    let started = std::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::channel::<usize>();
    let owned = name.to_owned();
    let spawned = std::thread::Builder::new().name("cam-provider-wait".into()).spawn(move || {
        let found = wait(owned.as_ptr());
        if !found.is_null() && tx.send(found as usize).is_err() {
            // SAFETY: nobody consumes this late binder reference.
            unsafe { AIBinder_decStrong(found) };
        }
    });
    if spawned.is_err() {
        return None;
    }
    match rx.recv_timeout(limit) {
        Ok(found) => {
            cam_log!(
                "hal: {svc} was not registered at startup (restarting?): ready after {} ms",
                started.elapsed().as_millis()
            );
            flush_stderr();
            Some(found as *mut AIBinder)
        }
        Err(_) => {
            cam_log!("hal: {svc} is declared but not registered in {} s: trying next provider", limit.as_secs());
            flush_stderr();
            None
        }
    }
}

/// The framework's sensor service, which Samsung's vendor camera provider (`sec-camera-provider`) blocks waiting
/// for inside `configureStreams` (PR #291, 2026-12-09 / Boot #20 root cause: `system_server` is stopped in a
/// takeover session so nothing serves `ISensorManager/default`, hanging `configureStreams` forever).
const SENSOR_MANAGER: &str = "android.frameworks.sensorservice.ISensorManager";
/// `ISensorManager::RESULT_NOT_EXIST`: tells the HAL there are no framework sensors so it streams immediately.
const SENSOR_RESULT_NOT_EXIST: i32 = 1;
const GET_INTERFACE_VERSION: u32 = 0x00ff_fffe;
const GET_INTERFACE_HASH: u32 = 0x00ff_ffff;
static SENSOR_STAND_IN: AtomicUsize = AtomicUsize::new(0);
static CAMERASERVER_STOPPED: AtomicBool = AtomicBool::new(false);

fn stop_cameraserver_for_session() {
    if CAMERASERVER_STOPPED.load(Ordering::Relaxed) || property(c"init.svc.cameraserver") != "running" {
        return;
    }
    // SAFETY: two NUL-terminated C strings; init stops cameraserver cleanly.
    let rc = unsafe { libc::__system_property_set(c"ctl.stop".as_ptr(), c"cameraserver".as_ptr()) };
    if rc == 0 {
        CAMERASERVER_STOPPED.store(true, Ordering::Relaxed);
    }
    cam_log!(
        "hal: cameraserver runs without system_server (takeover session): {} for the session (status {rc})",
        if rc == 0 { "stopped" } else { "could not be stopped" }
    );
    flush_stderr();
}

/// Restarts Android's `cameraserver` on helper exit if this helper stopped it for a takeover session.
pub fn restore_cameraserver() {
    if CAMERASERVER_STOPPED.swap(false, Ordering::Relaxed) {
        // SAFETY: two NUL-terminated C strings; init starts cameraserver again.
        let rc = unsafe { libc::__system_property_set(c"ctl.start".as_ptr(), c"cameraserver".as_ptr()) };
        cam_log!("hal: cameraserver started again (status {rc})");
        flush_stderr();
    }
}

extern "C" fn sensor_manager_transact(_: *mut AIBinder, code: u32, _: *const AParcel, out: *mut AParcel) -> i32 {
    // SAFETY: reply parcel supplied by libbinder_ndk; every AStatus is deleted right after writing.
    unsafe {
        if code == GET_INTERFACE_VERSION || code == GET_INTERFACE_HASH {
            let ok = AStatus_newOk();
            AParcel_writeStatusHeader(out, ok);
            AStatus_delete(ok);
            return if code == GET_INTERFACE_VERSION {
                AParcel_writeInt32(out, 1)
            } else {
                AParcel_writeString(out, c"notfrozen".as_ptr(), 9)
            };
        }
        let status = AStatus_fromServiceSpecificError(SENSOR_RESULT_NOT_EXIST);
        let rc = AParcel_writeStatusHeader(out, status);
        AStatus_delete(status);
        rc
    }
}

/// Returns `true` when `binder` refers to a live remote (or local) object. Checks both `AIBinder_isAlive` and
/// `AIBinder_ping` so a freshly looked-up proxy to a dead process (e.g. a previously recycled helper or crashed
/// `ICameraProvider`) is immediately recognized as dead.
fn binder_is_alive(binder: *mut AIBinder) -> bool {
    if binder.is_null() {
        return false;
    }
    if let Some(f) = crate::android::platform_symbol(c"AIBinder_isAlive") {
        // SAFETY: NDK libbinder_ndk API 29+ function by its C signature.
        let is_alive: extern "C" fn(*const AIBinder) -> bool = unsafe { std::mem::transmute(f) };
        if !is_alive(binder) {
            return false;
        }
    }
    if let Some(f) = crate::android::platform_symbol(c"AIBinder_ping") {
        // SAFETY: NDK libbinder_ndk API 29+ function by its C signature.
        let ping: extern "C" fn(*mut AIBinder) -> i32 = unsafe { std::mem::transmute(f) };
        return ping(binder) == STATUS_OK;
    }
    true
}

/// Process-lifetime `AIBinderClass` pointers (cached once so reconnecting never leaks classes).
#[derive(Clone, Copy)]
struct BinderClasses {
    provider: usize,
    provider_cb: usize,
    device: usize,
    session: usize,
    callback: usize,
}

static BINDER_CLASSES: std::sync::OnceLock<BinderClasses> = std::sync::OnceLock::new();

fn binder_classes() -> Result<BinderClasses, i32> {
    if let Some(&classes) = BINDER_CLASSES.get() {
        return Ok(classes);
    }
    let define = |name: &str, transact: OnTransact| {
        let name = CString::new(name).unwrap();
        // SAFETY: NUL-terminated descriptor and valid callbacks; classes live for the process's lifetime.
        unsafe { AIBinder_Class_define(name.as_ptr(), class_create, class_destroy, transact) }
    };
    let provider = define(PROVIDER, no_transact);
    let provider_cb = define(PROVIDER_CALLBACK, provider_callback_transact);
    let device = define(DEVICE, no_transact);
    let session = define(SESSION, no_transact);
    let callback = define(CALLBACK, callback_transact);
    if provider.is_null() || provider_cb.is_null() || device.is_null() || session.is_null() || callback.is_null() {
        return Err(libc::ENOMEM);
    }
    let classes = BinderClasses {
        provider: provider as usize,
        provider_cb: provider_cb as usize,
        device: device as usize,
        session: session as usize,
        callback: callback as usize,
    };
    Ok(*BINDER_CLASSES.get_or_init(|| classes))
}

/// Registers a minimal VINTF-stability stand-in for `ISensorManager/default` (both AIDL on `/dev/binder` and HIDL
/// `android.frameworks.sensorservice@1.0::ISensorManager/default` on `/dev/hwbinder`) when `system_server` is stopped
/// (takeover session), and stops any lingering `cameraserver` whose stalled callback hangs rear camera opens.
/// Never replaces a live `ISensorManager/default` (One UI / `system_server` running), but replaces stale dead
/// binders left behind by a previously recycled helper.
fn stand_in_sensor_manager(check: CheckService, vintf: MarkVintf) {
    if SENSOR_STAND_IN.load(Ordering::Relaxed) == 0 {
        let name = CString::new(format!("{SENSOR_MANAGER}/default")).unwrap();
        let found = check(name.as_ptr());
        let alive = !found.is_null() && binder_is_alive(found);
        if !found.is_null() {
            // SAFETY: reference returned by AServiceManager_checkService.
            unsafe { AIBinder_decStrong(found) };
        }
        if alive {
            // One UI's sensor service is alive; check HIDL independently (it will also see a live service and skip).
            super::hidl_sensor::stand_in_if_missing();
            return;
        }
        if !found.is_null() {
            cam_log!("hal: {SENSOR_MANAGER}/default is registered but dead; replacing with a live stand-in");
            flush_stderr();
        }
        stop_cameraserver_for_session();
        if let Some(add) = crate::android::platform_symbol(c"AServiceManager_addService") {
            // SAFETY: platform function by its C signature; the class and binder live for the helper process's life.
            let status = unsafe {
                let add: AddService = std::mem::transmute(add);
                let descriptor = CString::new(SENSOR_MANAGER).unwrap();
                let class =
                    AIBinder_Class_define(descriptor.as_ptr(), class_create, class_destroy, sensor_manager_transact);
                let binder = if class.is_null() { null_mut() } else { AIBinder_new(class, null_mut()) };
                if binder.is_null() {
                    cam_log!("hal: no {SENSOR_MANAGER}/default, and no stand-in could be made");
                    flush_stderr();
                    super::hidl_sensor::stand_in_if_missing();
                    return;
                }
                vintf(binder); // vendor camera provider requires VINTF stability
                let status = add(binder, name.as_ptr());
                if status == STATUS_OK {
                    SENSOR_STAND_IN.store(binder as usize, Ordering::Relaxed);
                } else {
                    AIBinder_decStrong(binder);
                }
                status
            };
            cam_log!(
                "hal: {SENSOR_MANAGER}/default is not running (system_server is stopped): a stand-in with no sensors {} (status {status})",
                if status == STATUS_OK { "is registered" } else { "was refused" }
            );
            flush_stderr();
        } else {
            cam_log!("hal: no {SENSOR_MANAGER}/default and no AServiceManager_addService: the HAL may wait for it");
            flush_stderr();
        }
    }
    super::hidl_sensor::stand_in_if_missing();
}

type ConfiguredStreams = (HalStream, Option<HalStream>, ConfigureAttempt);
type ConfigureErr = (Option<CallFailure>, &'static str);

#[derive(Clone, Copy)]
struct OpenErr {
    step: &'static str,
    dead: bool,
}

impl OpenErr {
    fn step(step: &'static str) -> Self {
        Self { step, dead: false }
    }

    fn dead(step: &'static str) -> Self {
        Self { step, dead: true }
    }
}

/// The provider-HAL back end: its binder objects (the set-up of `hal_init`) and the request thread.
#[derive(Default)]
pub struct HalBackend {
    ready: bool,
    inventory_only: bool,
    device_class: usize,
    session_class: usize,
    provider: usize,
    provider_callback: usize,
    callback: usize,
    devices: Vec<(String, usize)>,
    /// Cameras advertising `ANDROID_INFO_SUPPORTED_BUFFER_MANAGEMENT_VERSION_SESSION_CONFIGURABLE` (AIDL v2/v3).
    session_configurable: Vec<String>,
    /// Control capabilities of logical parent cameras (used if a physical stream falls back to its logical parent).
    parent_caps: Vec<(String, ControlCaps, u32)>,
    /// Retained FMQ reply parcels so the HAL's request/result metadata queue FDs stay alive until `SESSION_CLOSE`.
    req_queue: Option<Reply>,
    res_queue: Option<Reply>,
    streams_configured: bool,
    stream_config_counter: i32,
    /// Optional second YUV still output stream target `(w, h)` requested for the next `start`.
    still_wanted: Option<(i32, i32)>,
    raw_wanted: bool,
    raw_profiles: Vec<(CamInfo, raw::Calibration)>,
    /// Bounded exponential backoff on consecutive non-`EOPNOTSUPP` start failures.
    backoff: StartBackoff,
    submitter: Option<JoinHandle<()>>,
    /// Camera id currently holding an AIDL torch lock (so Drop always turns it OFF cleanly).
    torch_device_id: Option<String>,
    /// Sysfs fallback path if used (so Drop always restores it to 0 cleanly).
    torch_sysfs: Option<String>,
}

impl HalBackend {
    pub(crate) fn for_inventory(mut self) -> Self {
        self.inventory_only = true;
        self
    }

    fn init(&mut self) -> Result<(), i32> {
        if self.ready {
            return Ok(());
        }
        let check = crate::android::platform_symbol(c"AServiceManager_checkService");
        let vintf = crate::android::platform_symbol(c"AIBinder_markVintfStability");
        let handle = crate::android::platform_symbol(c"AHardwareBuffer_getNativeHandle");
        let (Some(check), Some(vintf), Some(handle), Ok(())) = (check, vintf, handle, crate::android::binder_threads())
        else {
            cam_log!(
                "hal: this Android's libbinder_ndk or libnativewindow lacks a platform symbol (service {}, vintf {}, handle {}, or the thread pool's)",
                i32::from(check.is_some()),
                i32::from(vintf.is_some()),
                i32::from(handle.is_some())
            );
            return Err(libc::ENOSYS);
        };
        let _ = BUFFER_HANDLE.set(handle as usize);
        let classes = binder_classes()?;
        // SAFETY: the platform functions by their C signatures; the cached classes live for the process's life.
        unsafe {
            let check: CheckService = std::mem::transmute(check);
            let vintf: MarkVintf = std::mem::transmute(vintf);
            let provider_class = classes.provider as *const AIBinderClass;
            let provider_cb_class = classes.provider_cb as *const AIBinderClass;
            let callback_class = classes.callback as *const AIBinderClass;
            // binder_threads() above: the HAL's calls into the callback arrive on those threads.
            // Discover AIDL ICameraProvider instances (ONEIOS_CAMERA_PROVIDER override, VINTF manifests, then
            // standard Treble fallbacks starting with internal/0 so Samsung/Qualcomm takes the exact same first hit).
            let env_override = std::env::var("ONEIOS_CAMERA_PROVIDER").ok();
            let candidates = super::discover_provider_instances("", env_override.as_deref());
            let mut chosen: Option<(*mut AIBinder, String)> = None;
            for svc in &candidates {
                let Ok(name) = CString::new(svc.as_str()) else { continue };
                let mut candidate = check(name.as_ptr());
                if !candidate.is_null() && !binder_is_alive(candidate) {
                    cam_log!("hal: {svc} is dead (restarting?); waiting for a live instance");
                    flush_stderr();
                    AIBinder_decStrong(candidate);
                    candidate = null_mut();
                }
                if candidate.is_null() && svc.ends_with("/internal/0") {
                    candidate = wait_declared(&name, PROVIDER_WAIT).unwrap_or(null_mut());
                    if !candidate.is_null() && !binder_is_alive(candidate) {
                        AIBinder_decStrong(candidate);
                        candidate = null_mut();
                    }
                }
                if candidate.is_null() {
                    continue;
                }
                if !AIBinder_associateClass(candidate, provider_class) {
                    cam_log!("hal: {svc} is not an {PROVIDER}");
                    AIBinder_decStrong(candidate);
                    continue;
                }
                chosen = Some((candidate, svc.clone()));
                break;
            }
            let Some((provider, chosen_name)) = chosen else {
                cam_log!("hal: no service {PROVIDER}/internal/0 (tried: {})", candidates.join(", "));
                return Err(libc::ENOENT);
            };
            if chosen_name != format!("{PROVIDER}/internal/0") {
                cam_log!("hal: using camera provider {chosen_name}");
            }
            let callback = AIBinder_new(callback_class, null_mut());
            if callback.is_null() {
                AIBinder_decStrong(provider);
                return Err(libc::ENOMEM);
            }
            vintf(callback); // a vendor process may call it only with this
                             // A captured session needs the sensor service before the provider opens a stream.
                             // A metadata-only command must leave service and callback ownership alone.
            if !self.inventory_only {
                stand_in_sensor_manager(check, vintf);
            }
            let mut provider_callback: *mut AIBinder = null_mut();
            // In takeover mode cameraserver is stopped (so its old provider callback is dead); register a live
            // no-op ICameraProviderCallback so vendor HAL status/torch callbacks never hit DEAD_OBJECT.
            if !self.inventory_only
                && (!crate::core::cameraserver_running() || CAMERASERVER_STOPPED.load(Ordering::Relaxed))
            {
                let pcb = AIBinder_new(provider_cb_class, null_mut());
                if !pcb.is_null() {
                    vintf(pcb);
                    if call(provider, PROVIDER_SET_CALLBACK, "setCallback", |p| p.write_binder(pcb)).is_some() {
                        provider_callback = pcb;
                    } else {
                        AIBinder_decStrong(pcb);
                    }
                }
            }
            (self.device_class, self.session_class) = (classes.device, classes.session);
            (self.provider, self.provider_callback, self.callback) =
                (provider as usize, provider_callback as usize, callback as usize);
        }
        self.ready = true;
        Ok(())
    }

    /// Releases every binder reference held for the current `ICameraProvider` connection and marks the backend
    /// uninitialized. Safe to call on dead providers and during `Drop`.
    fn reset_provider(&mut self) {
        for (_, d) in self.devices.drain(..) {
            // SAFETY: our reference to a camera device binder, released once.
            unsafe { AIBinder_decStrong(d as *mut AIBinder) };
        }
        for slot in [&mut self.provider_callback, &mut self.provider, &mut self.callback] {
            let ptr = std::mem::replace(slot, 0) as *mut AIBinder;
            if !ptr.is_null() {
                // SAFETY: our reference to a provider/callback binder, released once.
                unsafe { AIBinder_decStrong(ptr) };
            }
        }
        self.torch_device_id = None;
        self.ready = false;
    }

    /// Drops stale handles after `STATUS_DEAD_OBJECT` (`-32`), re-attaches to the restarted `ICameraProvider`,
    /// and re-populates `self.devices` via `getCameraDeviceInterface`.
    fn reconnect_provider(&mut self) -> Result<(), i32> {
        cam_log!("hal: provider died (STATUS_DEAD_OBJECT); reconnecting to {PROVIDER}");
        flush_stderr();
        self.reset_provider();
        self.list(CAM_MAX_LIST)?;
        if self.devices.is_empty() {
            cam_log!("hal: reconnected to {PROVIDER} with 0 devices");
            flush_stderr();
            return Err(libc::ENODEV);
        }
        cam_log!("hal: reconnected to {PROVIDER} ({} devices)", self.devices.len());
        flush_stderr();
        Ok(())
    }

    fn teardown(&mut self) {
        let session = std::mem::replace(&mut stream().session, null_mut());
        let configured = std::mem::replace(&mut self.streams_configured, false);
        if !session.is_null() {
            if configured {
                drop(call(session, SESSION_FLUSH, "flush", |_| {}));
            }
            drop(call(session, SESSION_CLOSE, "close", |_| {})); // returns when the HAL holds nothing of ours
                                                                 // SAFETY: our reference to the session, given back once.
            unsafe { AIBinder_decStrong(session) };
        }
        self.req_queue = None;
        self.res_queue = None;
        let mut st = stream();
        st.result_queue = None;
        st.physical_id.clear();
        while st.copying > 0 {
            st = WAKE.wait(st).unwrap_or_else(PoisonError::into_inner);
        }
        for b in st.buffers.drain(..) {
            // SAFETY: our buffer, released once.
            unsafe { AHardwareBuffer_release(b.buffer) };
        }
        st.inflight = 0;
        st.still = None;
        st.still_hal_buffers = false;
        st.stills = StillPlan::new();
        st.ae = ResultAe::default();
        st.results_said = 0;
        st.settings = Vec::new();
        st.base_settings = Vec::new();
        st.still_settings = Vec::new();
        st.raw_sensor = None;
        st.active_id.clear();
        st.caps = ControlCaps::empty();
        st.torch_level = 0;
        st.controls = ControlState::default();
        st.pending_af_idle_reset = false;
        st.locked = ResultAe::default();
        st.ctrl_feedback_from = None;
    }

    fn allocate_stream_buffers(
        stream_id: i32,
        width: i32,
        height: i32,
        hal: HalStream,
        count: usize,
        out: &mut Vec<Buffer>,
    ) -> Result<(u32, u64), &'static str> {
        let mut desc = HardwareBufferDesc {
            width: width as u32,
            height: height as u32,
            layers: 1,
            format: resolve_alloc_format(hal.format),
            usage: hal.producer as u64 | hal.consumer as u64 | AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN,
            stride: 0,
            rfu0: 0,
            rfu1: 0,
        };
        let start_len = out.len();
        for i in 0..count {
            let mut buffer = null_mut();
            // SAFETY: a buffer description; the buffer is released at teardown (or on error below).
            let mut rc = unsafe { AHardwareBuffer_allocate(&desc, &mut buffer) };
            // Some vendor HALs (e.g. QTI/Samsung) report a private overrideFormat or vendor usage bit that
            // AHardwareBuffer_allocate refuses; fall back cleanly to standard YCbCr_420_888 / CAMERA_OUTPUT.
            if (rc != 0 || buffer.is_null())
                && i == 0
                && desc.format != FORMAT_YCBCR_420_888 as u32
                && desc.format != raw::RAW16 as u32
            {
                cam_log!(
                    "hal: AHardwareBuffer_allocate(stream {stream_id} {width}x{height} fmt={:#x} usage={:#x}) returned {rc}; retrying with YCbCr_420_888",
                    desc.format,
                    desc.usage
                );
                desc.format = FORMAT_YCBCR_420_888 as u32;
                buffer = null_mut();
                // SAFETY: as above.
                rc = unsafe { AHardwareBuffer_allocate(&desc, &mut buffer) };
            }
            if (rc != 0 || buffer.is_null()) && i == 0 {
                let fallback_usage = USAGE_CAMERA_OUTPUT | AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN;
                if desc.usage != fallback_usage {
                    cam_log!(
                        "hal: AHardwareBuffer_allocate(stream {stream_id} {width}x{height} fmt={:#x} usage={:#x}) returned {rc}; retrying with usage={:#x}",
                        desc.format,
                        desc.usage,
                        fallback_usage
                    );
                    desc.usage = fallback_usage;
                    buffer = null_mut();
                    // SAFETY: as above.
                    rc = unsafe { AHardwareBuffer_allocate(&desc, &mut buffer) };
                }
            }
            if rc != 0 || buffer.is_null() {
                cam_log!(
                    "hal: AHardwareBuffer_allocate(stream {stream_id} {width}x{height} fmt={:#x} usage={:#x}) failed: {rc}",
                    desc.format,
                    desc.usage
                );
                flush_stderr();
                for b in out.drain(start_len..) {
                    // SAFETY: releasing buffers allocated earlier in this failed attempt.
                    unsafe { AHardwareBuffer_release(b.buffer) };
                }
                return Err("AHardwareBuffer_allocate");
            }
            out.push(Buffer { buffer, state: BufferState { held: false, sent: false, stream: stream_id } });
            if handle_of(buffer).is_none() {
                cam_log!("hal: AHardwareBuffer_getNativeHandle returned null for stream {stream_id} buffer {i}");
                flush_stderr();
                for b in out.drain(start_len..) {
                    // SAFETY: releasing buffers allocated earlier in this failed attempt.
                    unsafe { AHardwareBuffer_release(b.buffer) };
                }
                return Err("AHardwareBuffer_allocate");
            }
        }
        Ok((desc.format, desc.usage))
    }

    fn try_configure_streams(
        &mut self,
        session: *mut AIBinder,
        size: (i32, i32),
        physical_id: &str,
        still: Option<(i32, i32, i32)>,
        session_params: &[u8],
        plan: &[ConfigureAttempt],
    ) -> Result<ConfiguredStreams, ConfigureErr> {
        let (width, height) = size;
        let step = "configureStreams";
        let mut last_failure: Option<CallFailure> = None;
        let mut skip_v2 = false;
        for &attempt in plan {
            if attempt.use_v2 && skip_v2 {
                continue;
            }
            let counter = if !attempt.use_v2 && !attempt.use_session_params && self.stream_config_counter == 0 {
                0
            } else {
                self.stream_config_counter = self.stream_config_counter.wrapping_add(1).max(1);
                self.stream_config_counter
            };
            let params_slice = if attempt.use_session_params { session_params } else { &[] };
            let spec = StreamConfigSpec {
                width,
                height,
                physical_camera_id: physical_id,
                dataspace: attempt.dataspace,
                session_params: params_slice,
                stream_config_counter: counter,
                still: still.map(|(w, h, _)| (w, h)),
            };
            let (method, name) = if attempt.use_v2 {
                (SESSION_CONFIGURE_STREAMS_V2, "configureStreamsV2")
            } else {
                (SESSION_CONFIGURE_STREAMS, step)
            };
            let format = still.map_or(FORMAT_YCBCR_420_888, |(_, _, fmt)| fmt);
            match call_with_status(session, method, name, |p| write_configuration_with_still_format(p, &spec, format)) {
                Ok(reply) => {
                    let parsed = if attempt.use_v2 {
                        read_configure_streams_ret_streams(&mut AParcelRef(reply.0 .0))
                    } else {
                        read_hal_streams(&mut AParcelRef(reply.0 .0))
                    };
                    drop(reply);
                    let Some(streams) = parsed else {
                        cam_log!("hal: {name}: the answer could not be read");
                        flush_stderr();
                        return Err((None, step));
                    };
                    let Some(preview) = streams.iter().find(|(id, _)| *id == 0).map(|(_, s)| *s) else {
                        cam_log!("hal: {name}: answer missing preview stream 0");
                        flush_stderr();
                        return Err((None, step));
                    };
                    let still_hal = if still.is_some() {
                        streams.iter().find(|(id, _)| *id == STILL_STREAM).map(|(_, s)| *s)
                    } else {
                        None
                    };
                    return Ok((preview, still_hal, attempt));
                }
                Err(failure) => {
                    last_failure = Some(failure);
                    if attempt.use_v2
                        && matches!(
                            failure,
                            CallFailure::Transaction(_) | CallFailure::Service { exception: -8, status: 4 }
                        )
                    {
                        skip_v2 = true;
                    }
                    if !configure_attempt_retryable(failure, attempt.use_v2) {
                        break;
                    }
                }
            }
        }
        Err((last_failure, step))
    }

    /// The steps of a start up to the request thread (`hal_start` before its `failed:` label): the failed step.
    fn open(&mut self, camera: &CamInfo, device: *mut AIBinder, fps: [i32; 2]) -> Result<(), OpenErr> {
        let (width, height) = {
            let st = stream();
            (st.width as i32, st.height as i32)
        };
        let physical_id = if !camera.parent.is_empty() { camera.id.as_str() } else { "" };
        cam_log!(
            "hal: opening cam {} (parent='{}', phys='{}') {width}x{height}@{}-{}",
            camera.id,
            camera.parent,
            physical_id,
            fps[0],
            fps[1]
        );
        flush_stderr();

        let callback = self.callback as *mut AIBinder;
        let reply = call_with_status(device, DEVICE_OPEN, "open", |p| p.write_binder(callback)).map_err(|f| {
            if f.is_dead_object() {
                OpenErr::dead("")
            } else {
                OpenErr::step("")
            }
        })?;
        let session = AParcelRef(reply.0 .0).read_binder().ok_or_else(|| OpenErr::step("open"))?;
        stream().session = session;
        drop(reply);
        // SAFETY: a live binder and our class.
        if !unsafe { AIBinder_associateClass(session, self.session_class as *const AIBinderClass) } {
            return Err(OpenErr::step("open"));
        }
        let session_version = call(session, METHOD_INTERFACE_VERSION, "getInterfaceVersion", |_| {})
            .and_then(|r| AParcelRef(r.0 .0).read_i32())
            .unwrap_or(1);
        // Keep both FMQ reply parcels alive for the entire session lifetime (matching AOSP AidlCamera3Device) so
        // the underlying ashmem/memfd descriptors stay valid until SESSION_CLOSE.
        self.req_queue = call(session, SESSION_REQUEST_QUEUE, "getCaptureRequestMetadataQueue", |_| {});
        self.res_queue = call(session, SESSION_RESULT_QUEUE, "getCaptureResultMetadataQueue", |_| {});
        if std::env::var("ONEIOS_CAMERA_RESULT_FMQ").as_deref() != Ok("0") {
            let result_queue = self.res_queue.as_mut().and_then(|reply| fmq::ResultQueue::from_parcel(&mut reply.0));
            if result_queue.is_none() {
                cam_log!("hal: no usable result queue, using inline results");
            }
            stream().result_queue = result_queue;
        }

        let step = "constructDefaultRequestSettings";
        let reply = call_with_status(session, SESSION_DEFAULT_SETTINGS, step, |p| {
            p.write_i32(crate::backend_ndk::TEMPLATE_PREVIEW)
        })
        .map_err(|f| if f.is_dead_object() { OpenErr::dead(step) } else { OpenErr::step(step) })?;
        let mut settings =
            get_metadata(&mut AParcelRef(reply.0 .0)).filter(|s| s.len() >= 48).ok_or_else(|| OpenErr::step(step))?;
        drop(reply);
        if set_i32(&mut settings, CAM_TAG_AE_TARGET_FPS_RANGE, &fps).is_err() {
            cam_log!("hal: the preview template has no frame rate range: the camera's own rate is used");
        }
        let session_params = settings.clone();
        {
            let mut st = stream();
            st.physical_id = physical_id.to_owned();
            st.caps = ControlCaps::from_cam_info(camera, width, height);
            // Physical streams on a logical device submit a shared request to the parent.
            if !camera.parent.is_empty() {
                let parent = self.parent_caps.iter().find(|(id, ..)| id == &camera.parent);
                st.caps
                    .still_quality_keys
                    .retain(|key| parent.is_some_and(|(_, p, _)| p.still_quality_keys.contains(key)));
            }
            st.base_settings = settings.clone();
            let armed = st.controls.af_trigger != 0;
            st.pending_af_idle_reset = armed;
            st.settings =
                build_control_settings_with_caps(&st.base_settings, &st.controls, st.torch_level, &st.caps, false)
                    .unwrap_or(settings);
        }
        let open_id = if !camera.parent.is_empty() { camera.parent.as_str() } else { camera.id.as_str() };
        let session_configurable = self.session_configurable.iter().any(|id| id == open_id || id == &camera.id);
        cam_log!(
            "hal: opened cam {} (session v{session_version}, session_cfg={}, template={}B)",
            camera.id,
            i32::from(session_configurable),
            session_params.len()
        );
        flush_stderr();

        let step = "configureStreams";
        let plan = configure_stream_plan(session_version, session_configurable, !session_params.is_empty());
        let still_req = self.still_wanted;
        let try_with_still_ladder = |this: &mut Self, phys: &str| {
            if let Some((sw, sh)) = still_req {
                let mut candidates = vec![(sw, sh)];
                candidates.extend(camera.fallback_still_sizes(sw, sh, width, height));
                for &(cw, ch) in &candidates {
                    match this.try_configure_streams(
                        session,
                        (width, height),
                        phys,
                        Some((cw, ch, FORMAT_YCBCR_420_888)),
                        &session_params,
                        &plan,
                    ) {
                        Ok((preview, still_hal, used_attempt)) => {
                            if still_hal.is_none() {
                                cam_log!(
                                    "hal: camera {}: configureStreams omitted still stream {cw}x{ch}: preview alone",
                                    camera.id
                                );
                            } else if (cw, ch) != (sw, sh) {
                                cam_log!(
                                    "hal: camera {}: still stream stepped down {sw}x{sh} -> {cw}x{ch} beside {width}x{height}",
                                    camera.id
                                );
                            }
                            return Ok((preview, still_hal.map(|h| (h, cw, ch)), used_attempt));
                        }
                        Err((Some(f), _)) if !preview_configuration_refused(f) => {
                            return Err((Some(f), step));
                        }
                        Err(_) => {
                            cam_log!(
                                "hal: camera {}: configureStreams refused still stream {cw}x{ch} beside {width}x{height}",
                                camera.id
                            );
                            flush_stderr();
                        }
                    }
                }
                cam_log!(
                    "hal: camera {}: configureStreams refused all still sizes beside {width}x{height}; retrying preview alone",
                    camera.id
                );
                flush_stderr();
            }
            this.try_configure_streams(session, (width, height), phys, None, &session_params, &plan)
                .map(|(preview, _, used_attempt)| (preview, None, used_attempt))
        };

        let mut raw_buffers = Vec::new();
        let mut raw_sensor = None;
        let mut raw_config = None;
        if let Some((sw, sh)) = still_req.filter(|_| self.raw_wanted) {
            // A hidden physical lens needs its own calibration. Never
            // apply it to a logical-parent zoom fallback.
            let profile = self
                .raw_profiles
                .iter()
                .find(|(c, _)| c.id == camera.id && c.parent == camera.parent)
                .map(|(_, profile)| *profile);
            if let Some(calibration) = profile.filter(|_| raw::eligible(camera, (sw, sh))) {
                let attempt = self.try_configure_streams(
                    session,
                    (width, height),
                    physical_id,
                    Some((sw, sh, raw::RAW16)),
                    &session_params,
                    &plan,
                );
                match attempt {
                    Ok((preview, Some(photo), used)) if photo.format == raw::RAW16 => {
                        let count = (photo.max_buffers.max(1) as usize).min(STILL_BUFFERS);
                        let allocated =
                            Self::allocate_stream_buffers(STILL_STREAM, sw, sh, photo, count, &mut raw_buffers);
                        if allocated.is_ok()
                            && raw_buffers
                                .iter()
                                .all(|b| with_raw_buffer(b.buffer, sw as usize, sh as usize, |_, _, _| {}).is_ok())
                        {
                            raw_config = Some((preview, Some((photo, sw, sh)), used));
                            raw_sensor = Some(raw::Sensor::new(calibration));
                            cam_log!("hal: camera {} RAW16 still {sw}x{sh} phys='{physical_id}' beside {width}x{height} preview",camera.id);
                        } else {
                            for b in raw_buffers.drain(..) {
                                // SAFETY: preflight has unlocked all buffers. None went to the HAL.
                                unsafe { AHardwareBuffer_release(b.buffer) };
                            }
                            cam_log!(
                                "hal: camera {} RAW16 allocation or CPU lock unavailable, using YUV still",
                                camera.id
                            );
                        }
                    }
                    Err((Some(f), _)) if !preview_configuration_refused(f) => {
                        return Err(if f.is_dead_object() { OpenErr::dead(step) } else { OpenErr::step(step) });
                    }
                    Err((None, _)) => return Err(OpenErr::step(step)),
                    _ => cam_log!("hal: camera {} RAW16 configuration refused, using YUV still", camera.id),
                }
            } else {
                cam_log!("hal: camera {} lacks calibrated RAW16 at {sw}x{sh}, using YUV still", camera.id);
            }
        }
        let mut configured = raw_config.map_or_else(|| try_with_still_ladder(self, physical_id), Ok);
        // If Samsung's AIDL HAL refuses a standalone physical-camera stream (e.g. tele3 id=52 or tele5 id=58 behind
        // logical parent cam 0), fall back cleanly to the already-open logical parent stream with the lens's optical
        // baseline zoom ratio so 3x / 5x / 0.6x still stream smoothly.
        if let Err((Some(f), _)) = configured {
            if !physical_id.is_empty() && preview_configuration_refused(f) {
                let role_zoom = match camera.role {
                    crate::proto::Role::Ultrawide => 0.6f32,
                    crate::proto::Role::Tele3 | crate::proto::Role::Tele5 => {
                        let wide = self.parent_caps.iter().find(|(id, ..)| id == open_id).map_or(0, |p| p.2);
                        camera.role.tele_base_zoom(wide, camera.to_wire().equiv35_mm)
                    }
                    _ => 1.0f32,
                };
                cam_log!(
                    "hal: camera {} refused physical stream (phys='{physical_id}'); retrying logical parent '{open_id}' at {role_zoom:.1}x zoom",
                    camera.id
                );
                flush_stderr();
                configured = try_with_still_ladder(self, "");
                if configured.is_ok() {
                    let mut st = stream();
                    st.physical_id.clear();
                    if let Some(parent_caps) =
                        self.parent_caps.iter().find(|(id, ..)| id == open_id).map(|(_, c, _)| c.clone())
                    {
                        st.caps = parent_caps;
                        st.caps.preview_size = [width, height];
                    }
                    st.caps.base_zoom_ratio = role_zoom;
                    if let Some(patched) = build_control_settings_with_caps(
                        &st.base_settings,
                        &st.controls,
                        st.torch_level,
                        &st.caps,
                        false,
                    ) {
                        st.settings = patched;
                    }
                }
            }
        }
        let (hal, still_cfg, used_attempt) = match configured {
            Ok(v) => v,
            Err((last_failure, _)) => {
                flush_stderr();
                return Err(match last_failure {
                    Some(f) if f.is_dead_object() => OpenErr::dead(step),
                    Some(f) if preview_configuration_refused(f) => OpenErr::step("unsupported stream configuration"),
                    _ => OpenErr::step(step),
                });
            }
        };
        self.streams_configured = true;
        let hal_buffers = resolve_hal_buffers(hal.hal_buffers, camera.hal_buffers);
        let max_inflight = (hal.max_buffers.max(1) as usize).min(MAX_BUFFERS - 1);
        let count = max_inflight + 1;
        cam_log!(
            "hal: configured cam {} {width}x{height} fmt={:#x} usage={:#x}/{:#x} max_buf={} hal_buf={} still={} (v2={}, ds={:#x}, params={}B)",
            camera.id,
            hal.format,
            hal.producer as u64,
            hal.consumer as u64,
            hal.max_buffers,
            i32::from(hal_buffers),
            still_cfg.map_or_else(|| "none".to_owned(), |(_, sw, sh)| format!("{sw}x{sh}")),
            i32::from(used_attempt.use_v2),
            used_attempt.dataspace as u32,
            if used_attempt.use_session_params { session_params.len() } else { 0 }
        );
        flush_stderr();
        // Allocate AHardwareBuffers outside the STREAM mutex so gralloc binder calls never block HAL callbacks.
        let mut allocated: Vec<Buffer> = Vec::with_capacity(count + STILL_BUFFERS);
        let (prev_fmt, prev_usage) = Self::allocate_stream_buffers(0, width, height, hal, count, &mut allocated)
            .inspect_err(|_| {
                for b in raw_buffers.drain(..) {
                    // SAFETY: no capture request has referenced these buffers yet.
                    unsafe { AHardwareBuffer_release(b.buffer) };
                }
            })
            .map_err(OpenErr::step)?;
        let (negotiated_still, still_hal_buffers) = if let Some((shal, sw, sh)) = still_cfg {
            let s_count = (shal.max_buffers.max(1) as usize).min(STILL_BUFFERS);
            if raw_sensor.is_some() {
                allocated.append(&mut raw_buffers);
                (Some((sw as usize, sh as usize)), resolve_hal_buffers(shal.hal_buffers, camera.hal_buffers))
            } else {
                match Self::allocate_stream_buffers(STILL_STREAM, sw, sh, shal, s_count, &mut allocated) {
                    Ok(_) => {
                        (Some((sw as usize, sh as usize)), resolve_hal_buffers(shal.hal_buffers, camera.hal_buffers))
                    }
                    Err(_) => {
                        cam_log!("hal: still buffer allocation ({sw}x{sh}) failed; continuing preview-only");
                        flush_stderr();
                        (None, false)
                    }
                }
            }
        } else {
            (None, false)
        };
        cam_log!(
            "hal: allocated {} buffers for cam {} ({width}x{height} fmt={:#x} usage={:#x}{})",
            allocated.len(),
            camera.id,
            prev_fmt,
            prev_usage,
            negotiated_still.map_or_else(String::new, |(sw, sh)| format!(" + still {sw}x{sh}"))
        );
        flush_stderr();
        // Request the provider's per-lens photo defaults once, before starting the submit thread.
        // Keep the binder call outside STREAM, just like the preview template above.
        let still_settings = negotiated_still.and_then(|_| {
            let reply =
                call(session, SESSION_DEFAULT_SETTINGS, "constructDefaultRequestSettings(STILL_CAPTURE)", |p| {
                    p.write_i32(crate::backend_ndk::TEMPLATE_STILL_CAPTURE)
                })?;
            get_metadata(&mut AParcelRef(reply.0 .0)).filter(|s| s.len() >= 48)
        });
        let mut still_settings = still_settings.unwrap_or_default();
        if raw_sensor.is_some() {
            let base = if still_settings.is_empty() { &session_params } else { &still_settings };
            let parent = self.raw_profiles.iter().find(|(c, _)| c.id == camera.parent).map(|(c, _)| c);
            if let Some(unprocessed) = raw::unprocessed(base, camera, parent) {
                still_settings = unprocessed;
            }
        } else if negotiated_still.is_some() && std::env::var("ONEIOS_CAMERA_STILL_QUALITY").as_deref() != Ok("0") {
            let keys = stream().caps.still_quality_keys.clone();
            let base = if still_settings.is_empty() { &session_params } else { &still_settings };
            if let Some(upgraded) = quality::upgrade(base, &keys) {
                still_settings = upgraded;
            }
        }
        // A supported lower AE range can permit longer still exposures without
        // changing preview FPS. Actual AE convergence remains HAL-dependent.
        let still_fps = if raw_sensor.is_none() && negotiated_still.is_some() && !still_settings.is_empty() {
            still_fps_range(&camera.fps)
        } else {
            None
        };
        if let Some((lo, hi)) = still_fps {
            let fps = [lo, hi];
            if let Some(patched) =
                patch_camera_metadata(&still_settings, &[MetaOverride::i32s(CAM_TAG_AE_TARGET_FPS_RANGE, &fps)])
            {
                still_settings = patched;
                cam_log!("hal: still request frame rate range {lo}-{hi}");
            }
        }
        let mut st = stream();
        st.still_settings = still_settings;
        st.raw_sensor = raw_sensor;
        st.hal_buffers = hal_buffers;
        st.still_hal_buffers = still_hal_buffers;
        st.still = negotiated_still;
        st.max_inflight = max_inflight;
        st.buffers = allocated;
        Ok(())
    }
}

impl Backend for HalBackend {
    fn name(&self) -> &'static str {
        "hal"
    }

    fn list(&mut self, max: usize) -> Result<Vec<CamInfo>, i32> {
        self.init()?;
        let reply = retry_once_on_dead_object(
            self,
            |this| call_with_status(this.provider as *mut AIBinder, PROVIDER_GET_ID_LIST, "getCameraIdList", |_| {}),
            |f| f.is_dead_object(),
            |this| {
                cam_log!("hal: getCameraIdList hit STATUS_DEAD_OBJECT; reconnecting to {PROVIDER}");
                flush_stderr();
                this.reset_provider();
                this.init()
            },
        )
        .map_err(|_| libc::EIO)?;
        let mut names = Names::default();
        // SAFETY: the reply parcel; the allocators fill `names`.
        let status = unsafe {
            AParcel_readStringArray(reply.0 .0, (&mut names as *mut Names).cast(), names_allocator, name_allocator)
        };
        drop(reply);
        if status != STATUS_OK {
            cam_log!("hal: getCameraIdList: the list could not be read ({status})");
            return Err(libc::EIO);
        }
        for (_, d) in self.devices.drain(..) {
            // SAFETY: our references to the devices of the last list.
            unsafe { AIBinder_decStrong(d as *mut AIBinder) };
        }
        self.session_configurable.clear();
        self.raw_profiles.clear();
        self.parent_caps.clear();
        let is_session_configurable = |meta: &[u8]| {
            meta_find(meta, CAM_TAG_BUFFER_MANAGEMENT).ok().is_some_and(|e| {
                e.ty == CAM_META_BYTE && e.count >= 1 && e.data[0] == BUFFER_MANAGEMENT_SESSION_CONFIGURABLE
            })
        };
        let mut out = Vec::new();
        let mut logical_parents: Vec<(String, *mut AIBinder, Vec<String>)> = Vec::new();
        let limit = max.min(CAM_MAX_LIST);
        for name in names.names.iter().take(names.count) {
            if out.len() >= limit {
                break;
            }
            let name = xh_core::text::nul_text(name);
            let id = camera_id(&name).to_owned();
            let Some(reply) =
                call(self.provider as *mut AIBinder, PROVIDER_GET_DEVICE, "getCameraDeviceInterface", |p| {
                    p.write_string(&name)
                })
            else {
                continue;
            };
            let device = AParcelRef(reply.0 .0).read_binder();
            drop(reply);
            let Some(device) = device else { continue };
            // SAFETY: a live binder and our class.
            if !unsafe { AIBinder_associateClass(device, self.device_class as *const AIBinderClass) } {
                // SAFETY: our reference, given back.
                unsafe { AIBinder_decStrong(device) };
                continue;
            }
            let meta = call(device, DEVICE_GET_CHARACTERISTICS, "getCameraCharacteristics", |_| {})
                .and_then(|reply| get_metadata(&mut AParcelRef(reply.0 .0)));
            let Some(meta) = meta else {
                // SAFETY: as above.
                unsafe { AIBinder_decStrong(device) };
                continue;
            };
            let mut c = CamInfo::named(&id, "");
            c.read(&meta[..]);
            if let Some(calibration) = raw::Calibration::parse(&meta) {
                self.raw_profiles.push((c.clone(), calibration));
            }
            if is_session_configurable(&meta[..]) {
                self.session_configurable.push(c.id.clone());
            }
            if c.logical {
                let phys = CamInfo::physical_ids(&meta[..]);
                if !phys.is_empty() {
                    self.parent_caps.push((c.id.clone(), ControlCaps::from_cam_info(&c, 0, 0), c.to_wire().equiv35_mm));
                    logical_parents.push((c.id.clone(), device, phys));
                }
            }
            out.push(c);
            self.devices.push((crate::util::truncate(&id, 31).to_owned(), device as usize));
        }
        // Discover physical sub-cameras hidden behind logical multi-cameras (e.g. telephotos or wide/ultrawide
        // lenses exposed only via their logical parent's getPhysicalCameraCharacteristics).
        for (parent, device, phys_ids) in logical_parents {
            if verbose() != 0 {
                cam_log!("hal: logical camera {parent} has {} physical cameras", phys_ids.len());
            }
            for phys_id in phys_ids {
                if out.len() >= limit {
                    break;
                }
                if out.iter().any(|c| c.id == phys_id) {
                    continue;
                }
                let meta = call(device, DEVICE_GET_PHYSICAL_CHARACTERISTICS, "getPhysicalCameraCharacteristics", |p| {
                    p.write_string(&phys_id)
                })
                .and_then(|reply| get_metadata(&mut AParcelRef(reply.0 .0)));
                let Some(meta) = meta else { continue };
                let mut c = CamInfo::named(&phys_id, &parent);
                c.read(&meta[..]);
                if let Some(calibration) = raw::Calibration::parse(&meta) {
                    self.raw_profiles.push((c.clone(), calibration));
                }
                if is_session_configurable(&meta[..]) {
                    self.session_configurable.push(c.id.clone());
                }
                out.push(c);
            }
        }
        Ok(out)
    }

    fn start(
        &mut self,
        camera: &CamInfo,
        width: i32,
        height: i32,
        fps_lo: i32,
        fps_hi: i32,
        sink: Arc<dyn FrameSink>,
    ) -> Result<(), i32> {
        if let Some(wait) = self.backoff.check(std::time::Instant::now()) {
            cam_log!(
                "hal: camera {}: start throttled for {} ms after consecutive HAL failures",
                camera.id,
                wait.as_millis()
            );
            flush_stderr();
            return Err(libc::EAGAIN);
        }
        self.init()?;
        let open_id = if !camera.parent.is_empty() { camera.parent.as_str() } else { camera.id.as_str() };
        enum StartOpenErr {
            NoDevice,
            Open(OpenErr),
        }
        let result = retry_once_on_dead_object(
            self,
            |this| {
                let device = match this.devices.iter().find(|(id, _)| id == open_id).map(|d| d.1 as *mut AIBinder) {
                    Some(dev) if binder_is_alive(dev) => dev,
                    Some(_) => return Err(StartOpenErr::Open(OpenErr::dead(""))),
                    None if this.devices.is_empty() => return Err(StartOpenErr::Open(OpenErr::dead(""))),
                    None => return Err(StartOpenErr::NoDevice),
                };
                {
                    let mut st = stream();
                    (st.width, st.height, st.next_frame) = (width as usize, height as usize, 0);
                    st.active_id = open_id.to_owned();
                    st.lock_err_logged = false;
                    st.flushed = 0;
                    st.results_said = 0;
                    st.ae = ResultAe::default();
                    st.stills = StillPlan::new();
                    st.sink = Some(Arc::clone(&sink));
                    st.stamps = [(u32::MAX, u64::MAX); 64];
                }
                this.open(camera, device, [fps_lo, fps_hi]).map_err(StartOpenErr::Open)
            },
            |e| matches!(e, StartOpenErr::Open(o) if o.dead),
            |this| {
                stream().sink = None;
                this.teardown();
                this.reconnect_provider()
            },
        );
        let failed = match result {
            Err(StartOpenErr::NoDevice) => return Err(libc::ENODEV),
            Err(StartOpenErr::Open(OpenErr { step: "", .. })) => {
                stream().sink = None;
                let (n, wait) = self.backoff.fail(std::time::Instant::now());
                cam_log!("hal: camera {}: open refused ({n} in a row, backoff {} ms)", camera.id, wait.as_millis());
                flush_stderr();
                return Err(libc::EBUSY); // open refused: in use, or the HAL said no
            }
            Err(StartOpenErr::Open(OpenErr { step, .. })) => step,
            Ok(()) => {
                {
                    let mut st = stream();
                    (st.running, st.submitting) = (true, true);
                }
                match std::thread::Builder::new().name("camera-hal".into()).spawn(submit) {
                    Ok(t) => {
                        self.backoff.reset();
                        self.submitter = Some(t);
                        return Ok(());
                    }
                    Err(_) => {
                        let mut st = stream();
                        (st.running, st.submitting) = (false, false);
                        "the request thread"
                    }
                }
            }
        };
        cam_log!("hal: camera {}: {failed} failed", camera.id);
        flush_stderr();
        stream().sink = None;
        self.teardown();
        let err = if failed == "unsupported stream configuration" { libc::EOPNOTSUPP } else { libc::EIO };
        if err != libc::EOPNOTSUPP {
            let (n, wait) = self.backoff.fail(std::time::Instant::now());
            cam_log!(
                "hal: camera {}: start failed ({n} in a row; next retry allowed after {} ms)",
                camera.id,
                wait.as_millis()
            );
            flush_stderr();
        }
        Err(err)
    }

    fn stop(&mut self) {
        let was = {
            let mut st = stream();
            let was = st.running;
            (st.running, st.submitting) = (false, false); // from here no frame is handed on
            WAKE.notify_all();
            was
        };
        if !was {
            return;
        }
        if let Some(t) = self.submitter.take() {
            let _ = t.join();
        }
        stream().sink = None;
        self.teardown();
        let flushed = std::mem::take(&mut stream().flushed);
        if flushed != 0 {
            cam_log!("hal: {flushed} flush notifications for in-flight requests at stop (normal)");
        }
    }

    fn set_still(&mut self, size: Option<(i32, i32)>) {
        self.still_wanted = size;
    }

    fn set_raw_still(&mut self, enabled: bool) {
        self.raw_wanted = enabled;
    }

    fn still_size(&self) -> Option<(i32, i32)> {
        let st = stream();
        st.running.then(|| st.still.map(|(w, h)| (w as i32, h as i32))).flatten()
    }

    fn request_still(&mut self, bias_milli: i32, tag: u32) -> Result<(), i32> {
        let mut st = stream();
        if !st.running || st.still.is_none() {
            return Err(libc::ENOSYS);
        }
        st.stills.ask(bias_milli, tag);
        WAKE.notify_all();
        Ok(())
    }

    fn set_torch(&mut self, camera: &CamInfo, level_milli: u32) -> Result<(), i32> {
        self.init()?;
        let level = level_milli.min(1000);
        let torch_id = if !camera.parent.is_empty() { camera.parent.as_str() } else { camera.id.as_str() };
        // Capture metadata cannot turn off a separate sysfs path we used as a fallback.
        let had_sysfs = self.torch_sysfs.is_some();
        let tracked_off = if level == 0 {
            clear_tracked_torch_at("", &mut self.torch_sysfs).map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))
        } else {
            Ok(())
        };
        // If this camera (or its parent logical camera) is currently streaming, patch CAM_TAG_FLASH_MODE in the
        // capture request settings (ICameraDevice::setTorchMode returns CAMERA_IN_USE while a capture session is open).
        {
            let mut st = stream();
            if st.running && st.active_id == torch_id {
                st.torch_level = level;
                if !st.base_settings.is_empty() {
                    if let Some(patched) = build_control_settings_with_caps(
                        &st.base_settings,
                        &st.effective_controls(),
                        level,
                        &st.caps,
                        false,
                    ) {
                        st.settings = patched;
                        st.stills.metering_from = st.next_frame;
                        WAKE.notify_all();
                        cam_log!("hal: camera {torch_id} torch {level}/1000 via capture request");
                        return tracked_off;
                    }
                }
            }
        }
        if level == 0 {
            let aidl_off = |this: &mut Self| -> Option<Result<(), CallFailure>> {
                let dev = this.devices.iter().find(|(id, _)| id == torch_id).map(|d| d.1 as *mut AIBinder)?;
                if !binder_is_alive(dev) {
                    return Some(Err(CallFailure::Transaction(STATUS_DEAD_OBJECT)));
                }
                Some(
                    call_with_status(dev, DEVICE_SET_TORCH_MODE, "setTorchMode(off)", |p| write_torch_mode(p, false))
                        .map(|_| ()),
                )
            };
            let aidl_result = match aidl_off(self) {
                Some(Err(f)) if f.is_dead_object() => {
                    if self.reconnect_provider().is_ok() {
                        aidl_off(self)
                    } else {
                        Some(Err(f))
                    }
                }
                other => other,
            };
            let aidl_ok = matches!(aidl_result, Some(Ok(())));
            let sysfs_ok = (!aidl_ok || had_sysfs) && force_sysfs_torch_off(None);
            let via_sysfs =
                resolve_torch_off(aidl_result, had_sysfs, tracked_off, sysfs_ok, &mut self.torch_device_id)?;
            cam_log!("hal: camera {torch_id} torch off{}", if via_sysfs { " (sysfs failsafe)" } else { "" });
            return Ok(());
        }
        // No opened device for this camera (its open failed this boot): reconnect once if the provider died, else use
        // the sysfs fallback below rather than returning ENODEV before trying sysfs (issue #248).
        let strength = torch_strength_level(level, camera.flash_max_level);
        let aidl_on = |this: &mut Self| -> Option<Result<(), CallFailure>> {
            let dev = this.devices.iter().find(|(id, _)| id == torch_id).map(|d| d.1 as *mut AIBinder)?;
            if !binder_is_alive(dev) {
                return Some(Err(CallFailure::Transaction(STATUS_DEAD_OBJECT)));
            }
            if camera.flash_max_level > 1 {
                match call_with_status(dev, DEVICE_TURN_ON_TORCH_STRENGTH, "turnOnTorchWithStrengthLevel", |p| {
                    write_torch_strength(p, strength)
                }) {
                    Ok(_) => Some(Ok(())),
                    Err(f) if f.is_dead_object() => Some(Err(f)),
                    Err(_) => Some(
                        call_with_status(dev, DEVICE_SET_TORCH_MODE, "setTorchMode(on)", |p| write_torch_mode(p, true))
                            .map(|_| ()),
                    ),
                }
            } else {
                Some(
                    call_with_status(dev, DEVICE_SET_TORCH_MODE, "setTorchMode(on)", |p| write_torch_mode(p, true))
                        .map(|_| ()),
                )
            }
        };
        let aidl_result = match aidl_on(self) {
            Some(Err(f)) if f.is_dead_object() => {
                if self.reconnect_provider().is_ok() {
                    aidl_on(self)
                } else {
                    Some(Err(f))
                }
            }
            None if self.devices.is_empty() => {
                if self.reconnect_provider().is_ok() {
                    aidl_on(self)
                } else {
                    None
                }
            }
            other => other,
        };
        if matches!(aidl_result, Some(Ok(()))) {
            self.torch_device_id = Some(torch_id.to_owned());
            cam_log!(
                "hal: camera {torch_id} torch {level}/1000 (strength {strength}/{})",
                camera.flash_max_level.max(1)
            );
            return Ok(());
        }
        if let Some(path) = set_sysfs_torch(level, self.torch_sysfs.as_deref()) {
            cam_log!("hal: camera {torch_id} torch {level}/1000 via sysfs {path}");
            self.torch_sysfs = Some(path);
            return Ok(());
        }
        Err(libc::EIO)
    }

    fn set_control(&mut self, control: CameraControl) -> Result<(), i32> {
        let mut st = stream();
        let mut updated = st.controls;
        st.caps.apply_control(&mut updated, control);
        if updated == st.controls && !matches!(control, CameraControl::AfTrigger(_) | CameraControl::Reset) {
            return Ok(());
        }
        let force_idle = matches!(control, CameraControl::AfTrigger(0) | CameraControl::Reset);
        if st.running && !st.base_settings.is_empty() {
            let mut locked = st.locked;
            locked.capture_locks(&st.ae, &st.controls, &updated);
            let effective = st.caps.exposure_settings(locked.manual_defaults(updated));
            if let Some(patched) =
                build_control_settings_with_caps(&st.base_settings, &effective, st.torch_level, &st.caps, force_idle)
            {
                st.controls = updated;
                st.locked = locked;
                st.pending_af_idle_reset = updated.af_trigger != 0;
                let ev_steps = st.controls.ae_compensation_steps_for(
                    st.caps.ae_comp_step.0,
                    st.caps.ae_comp_step.1,
                    st.caps.ae_comp_range[0],
                    st.caps.ae_comp_range[1],
                );
                let (af_mode, focus_distance) = st.caps.focus_settings(&effective);
                cam_log!(
                    "hal: ctrl cam {} {:?} -> af={:?}/trig={} ae={:?}/lock={:?}/bias={:?}mEV(step={:?}) fd={:?} zoom={:?}(base={:.1}x)",
                    st.active_id,
                    control,
                    af_mode,
                    st.controls.af_trigger,
                    effective.ae_mode,
                    st.controls.ae_lock,
                    st.controls.ae_bias_milli_ev,
                    ev_steps,
                    focus_distance,
                    st.controls.zoom_ratio,
                    st.caps.base_zoom_ratio
                );
                st.settings = patched;
                st.ctrl_feedback_from = Some(st.next_frame);
                st.stills.metering_from = st.next_frame;
                WAKE.notify_all();
                return Ok(());
            }
            return Err(libc::EINVAL);
        }
        st.controls = updated;
        Ok(())
    }
}

impl Drop for HalBackend {
    fn drop(&mut self) {
        self.stop();
        let mut aidl_ok = true;
        if let Some(id) = self.torch_device_id.take() {
            aidl_ok =
                self.devices.iter().find(|(did, _)| *did == id).map(|d| d.1 as *mut AIBinder).is_some_and(|device| {
                    call(device, DEVICE_SET_TORCH_MODE, "setTorchMode(off on drop)", |p| write_torch_mode(p, false))
                        .is_some()
                });
        }
        let prev_sysfs = self.torch_sysfs.take();
        if !aidl_ok || prev_sysfs.is_some() {
            let _ = force_sysfs_torch_off(prev_sysfs.as_deref());
        }
        self.reset_provider();
    }
}

// SAFETY: the back end's binder objects are libbinder_ndk's, usable from any thread; it is used by one at a time.
unsafe impl Send for HalBackend {}

/// getCameraIdList's names: 32 of 96 bytes at most.
struct Names {
    names: [[u8; 96]; CAM_MAX_LIST],
    count: usize,
}

impl Default for Names {
    fn default() -> Names {
        Names { names: [[0; 96]; CAM_MAX_LIST], count: 0 }
    }
}

extern "C" fn names_allocator(ctx: *mut c_void, length: i32) -> bool {
    // SAFETY: ctx is the Names list() passed.
    let l = unsafe { &mut *ctx.cast::<Names>() };
    l.count = length.clamp(0, CAM_MAX_LIST as i32) as usize;
    length <= CAM_MAX_LIST as i32
}

extern "C" fn name_allocator(ctx: *mut c_void, index: usize, length: i32, out: *mut *mut c_char) -> bool {
    // SAFETY: ctx is the Names list() passed; out is the NDK's to fill.
    let l = unsafe { &mut *ctx.cast::<Names>() };
    if index >= CAM_MAX_LIST || length > 96 {
        return false;
    }
    if length < 0 {
        l.names[index][0] = 0;
        return true;
    }
    // SAFETY: as above.
    unsafe { *out = l.names[index].as_mut_ptr().cast() };
    true
}
