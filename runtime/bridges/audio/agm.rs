// SPDX-License-Identifier: Apache-2.0
//! HAL-free direct Qualcomm AGM + AudioRoute audio bridge for OneOS iOS on S25 (SM8750).
//!
//! Talks directly in-process to `/vendor/lib64/libagm.so` + `/vendor/lib64/libaudioroute.so`
//! (over `/dev/aud_pasthru_adsp`, `/dev/msm_audio_ion`, `/dev/snd/controlC0`, `audioadsprpcd`)
//! with ZERO Android audio HALs (`audioserver`, `vendor.audio-hal-aidl`, `vendor.secaudiohal-aidl`
//! all remain stopped).
//!
//! Accepts Unix `SOCK_STREAM` connections from `crosvm --virtio-snd backend=socket,playback_path=...`:
//!   - 16-byte LE header: magic `0x4F415544` ("OAUD"), dir (0=playback/RX, 1=capture/TX),
//!     channels, bits, reserved, sample_rate (u32), period_bytes (u32).
//!   - Followed by raw interleaved PCM frames.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const HEADER_MAGIC: u32 = 0x4F41_5544; // "OAUD" LE
const DIR_PLAYBACK: u8 = 0;
const DIR_CAPTURE: u8 = 1;
const DIR_HAPTIC: u8 = 2;

const AGM_DIR_RX: u32 = 1;
const AGM_DIR_TX: u32 = 2;
const AGM_SESSION_DEFAULT: u32 = 0;
const AGM_DATA_BLOCKING: u32 = 1;
const AGM_FORMAT_PCM_S16_LE: u32 = 2;
const AGM_FORMAT_PCM_S24_LE: u32 = 3;
const AGM_FORMAT_PCM_S32_LE: u32 = 5;
const AGM_DATA_FORMAT_FIXED_POINT: u32 = 1;

// KV constants from Qualcomm kvh2xml.h + S25 /vendor/etc/usecaseKvManager.xml
const KV_STREAMRX: u32 = 0xA100_0000;
const KV_PCM_LL_PLAYBACK: u32 = 0xA100_000E;
const KV_HAPTICS_PLAYBACK: u32 = 0xA100_0015;
const KV_DEVICERX: u32 = 0xA200_0000;
const KV_SPEAKER: u32 = 0xA200_0001;
const KV_HAPTICS_DEVICE: u32 = 0xA200_0009;
const KV_DEVICETX: u32 = 0xA300_0000;
const KV_SPEAKER_MIC: u32 = 0xA300_0001;
const KV_VOLUME: u32 = 0xA400_0000;
const KV_LEVEL_15: u32 = 15;
const KV_SAMPLINGRATE: u32 = 0xA500_0000;
const KV_BITWIDTH: u32 = 0xA600_0000;
const KV_INSTANCE: u32 = 0xAB00_0000;
const KV_DEVICEPP_RX: u32 = 0xAC00_0000;
const KV_DEVICEPP_RX_AUDIO_MBDRC: u32 = 0xAC00_0002;
const KV_STREAMTX: u32 = 0xB100_0000;
const KV_RAW_RECORD: u32 = 0xB100_0009;
const KV_GAIN: u32 = 0xD200_0000;

// Tag & parameter IDs from Qualcomm kvh2xml.h / PAL PayloadBuilder.cpp / agmmixer.c
const TAG_MUTE: u32 = 0xC000_0007;
const TAG_STREAM_VOLUME: u32 = 0xC000_000D;
const TAG_DEVICE_PP_MFC: u32 = 0xC000_0011;
const PER_STREAM_PER_DEVICE_MFC: u32 = 0xC000_0019;
const TAG_MFC_SPEAKER_SWAP: u32 = 0xC000_0039;
const TAG_DEVICE_MUX: u32 = 0xC000_0040;
const TAG_KEY_SLOT_MASK: u32 = 0xE000_0000;
const PARAM_ID_MFC_OUTPUT_MEDIA_FORMAT: u32 = 0x0800_1024;
const PARAM_ID_VOL_CTRL_MASTER_GAIN: u32 = 0x0800_1035;
const PARAM_ID_VOL_CTRL_MUTE_CONFIG: u32 = 0x0800_1036;
const VOL_CTRL_UNITY_Q13: u16 = 0x2000;

const RX_SESSION_ID: u32 = 100;
const TX_SESSION_ID: u32 = 101;
const HAP_SESSION_ID: u32 = 102;

const SPK_AIF_NAME: &str = "TDM-LPAIF-RX-PRIMARY";
const MIC_AIF_NAME: &str = "CODEC_DMA-LPAIF_RXTX-TX-3";
const HAP_AIF_NAME: &str = "MI2S-LPAIF-RX-SECONDARY";
const MIXER_PATHS_XML: &str = "/vendor/etc/audio/sku_sun/mixer_paths.xml";

#[repr(C)]
#[derive(Clone, Copy)]
struct AifInfo {
    aif_name: [u8; 32],
    dir: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AgmMediaConfig {
    rate: u32,
    channels: u32,
    format: u32,
    data_format: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AgmBufferConfig {
    count: u32,
    size: usize,
    max_metadata_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct AgmSessionConfig {
    dir: u32,
    sess_mode: u32,
    start_threshold: u32,
    stop_threshold: u32,
    codec: [u8; 32],
    data_mode: u32,
    sess_flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<AifInfo>() == 36);
    assert!(std::mem::size_of::<AgmMediaConfig>() == 16);
    assert!(std::mem::size_of::<AgmBufferConfig>() == 24);
    assert!(std::mem::size_of::<AgmSessionConfig>() == 56);
};

type FnAgmInit = unsafe extern "C" fn() -> c_int;
type FnAgmDeinit = unsafe extern "C" fn() -> c_int;
type FnAgmGetAifInfoList = unsafe extern "C" fn(*mut AifInfo, *mut usize) -> c_int;
type FnAgmAifSetMediaConfig = unsafe extern "C" fn(u32, *mut AgmMediaConfig) -> c_int;
type FnAgmAifSetMetadata = unsafe extern "C" fn(u32, u32, *mut u8) -> c_int;
type FnAgmSessionSetMetadata = unsafe extern "C" fn(u32, u32, *mut u8) -> c_int;
type FnAgmSessionAifSetMetadata = unsafe extern "C" fn(u32, u32, u32, *mut u8) -> c_int;
type FnAgmSessionAifConnect = unsafe extern "C" fn(u32, u32, bool) -> c_int;
type FnAgmSessionAifGetTagModuleInfo = unsafe extern "C" fn(u32, u32, *mut c_void, *mut usize) -> c_int;
type FnAgmSessionAifSetParams = unsafe extern "C" fn(u32, u32, *mut c_void, usize) -> c_int;
type FnAgmSessionSetParams = unsafe extern "C" fn(u32, *mut c_void, usize) -> c_int;
type FnAgmSetParamsWithTag = unsafe extern "C" fn(u32, u32, *mut c_void) -> c_int;
type FnAgmSessionOpen = unsafe extern "C" fn(u32, u32, *mut u64) -> c_int;
type FnAgmSessionSetConfig =
    unsafe extern "C" fn(u64, *mut AgmSessionConfig, *mut AgmMediaConfig, *mut AgmBufferConfig) -> c_int;
type FnAgmSessionPrepare = unsafe extern "C" fn(u64) -> c_int;
type FnAgmSessionStart = unsafe extern "C" fn(u64) -> c_int;
type FnAgmSessionWrite = unsafe extern "C" fn(u64, *mut c_void, *mut usize) -> c_int;
type FnAgmSessionRead = unsafe extern "C" fn(u64, *mut c_void, *mut usize) -> c_int;
type FnAgmSessionStop = unsafe extern "C" fn(u64) -> c_int;
type FnAgmSessionClose = unsafe extern "C" fn(u64) -> c_int;

type FnAudioRouteInit = unsafe extern "C" fn(c_uint, *const c_char) -> *mut c_void;
type FnAudioRouteFree = unsafe extern "C" fn(*mut c_void);
type FnAudioRouteApply = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;
type FnAudioRouteReset = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int;

struct AgmApi {
    _libagm: *mut c_void,
    _libar: *mut c_void,
    ar_handle: *mut c_void,
    agm_deinit: FnAgmDeinit,
    agm_aif_set_media_config: FnAgmAifSetMediaConfig,
    agm_aif_set_metadata: FnAgmAifSetMetadata,
    agm_session_set_metadata: FnAgmSessionSetMetadata,
    agm_session_aif_set_metadata: FnAgmSessionAifSetMetadata,
    agm_session_aif_connect: FnAgmSessionAifConnect,
    agm_session_aif_get_tag_module_info: FnAgmSessionAifGetTagModuleInfo,
    agm_session_aif_set_params: FnAgmSessionAifSetParams,
    agm_session_set_params: FnAgmSessionSetParams,
    agm_set_params_with_tag: FnAgmSetParamsWithTag,
    agm_session_open: FnAgmSessionOpen,
    agm_session_set_config: FnAgmSessionSetConfig,
    agm_session_prepare: FnAgmSessionPrepare,
    agm_session_start: FnAgmSessionStart,
    agm_session_write: FnAgmSessionWrite,
    agm_session_read: FnAgmSessionRead,
    agm_session_stop: FnAgmSessionStop,
    agm_session_close: FnAgmSessionClose,
    audio_route_free: FnAudioRouteFree,
    audio_route_apply: FnAudioRouteApply,
    audio_route_reset: FnAudioRouteReset,
    spk_aif: Option<u32>,
    mic_aif: Option<u32>,
    hap_aif: Option<u32>,
    ctl_lock: Mutex<()>,
    rx_lock: Mutex<()>,
    tx_lock: Mutex<()>,
    hap_lock: Mutex<()>,
}

// SAFETY: the fields are process-wide dlopen handles, function pointers and locks. The session calls take the
// ctl, rx, tx or hap lock, so the value may move to another thread.
unsafe impl Send for AgmApi {}
// SAFETY: as for Send: shared use goes through the same locks.
unsafe impl Sync for AgmApi {}

/// Raises the audio thread to nice -16. OneiOS helpers never run realtime threads, because the way back to
/// One UI must always work. So Cris's SCHED_FIFO 10 boost is not kept here.
fn boost_audio_thread() {
    // SAFETY: setpriority on the calling thread (who 0) takes no pointers.
    let _ = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -16) };
}

/// # Safety
/// `lib` is a live `dlopen` handle, and `T` is the function pointer type of the symbol `name`.
unsafe fn load_sym<T>(lib: *mut c_void, name: &str) -> Result<T, String> {
    let cname = CString::new(name).map_err(|e| e.to_string())?;
    // SAFETY: the caller gives a live dlopen handle, and cname ends with a NUL.
    let ptr = unsafe { libc::dlsym(lib, cname.as_ptr()) };
    if ptr.is_null() {
        // SAFETY: dlerror reads this thread's last dl error.
        let err = unsafe { libc::dlerror() };
        let msg = if err.is_null() {
            "unknown dlerror".to_string()
        } else {
            // SAFETY: dlerror gave a NUL-terminated string that lives until the next dl call.
            unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned()
        };
        return Err(format!("dlsym({name}) failed: {msg}"));
    }
    // SAFETY: the caller states that T is the symbol's function pointer type, which has pointer size.
    Ok(unsafe { std::mem::transmute_copy(&ptr) })
}

impl AgmApi {
    fn open() -> Result<Self, String> {
        // SAFETY: dlopen and dlsym take NUL-terminated CStrings that live for the call, each load_sym type is the vendor's prototype of that symbol, and the handles are checked for null before use.
        unsafe {
            let p_agm = CString::new("/vendor/lib64/libagm.so").unwrap();
            let libagm = libc::dlopen(p_agm.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL);
            if libagm.is_null() {
                let err = libc::dlerror();
                let msg = if err.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(err).to_string_lossy().into_owned()
                };
                return Err(format!("dlopen(libagm.so) failed: {msg}"));
            }
            let p_ar = CString::new("/vendor/lib64/libaudioroute.so").unwrap();
            let libar = libc::dlopen(p_ar.as_ptr(), libc::RTLD_NOW);
            if libar.is_null() {
                let err = libc::dlerror();
                let msg = if err.is_null() {
                    "unknown".to_string()
                } else {
                    CStr::from_ptr(err).to_string_lossy().into_owned()
                };
                return Err(format!("dlopen(libaudioroute.so) failed: {msg}"));
            }

            let agm_init: FnAgmInit = load_sym(libagm, "agm_init")?;
            let agm_deinit: FnAgmDeinit = load_sym(libagm, "agm_deinit")?;
            let agm_get_aif_info_list: FnAgmGetAifInfoList = load_sym(libagm, "agm_get_aif_info_list")?;
            let agm_aif_set_media_config: FnAgmAifSetMediaConfig = load_sym(libagm, "agm_aif_set_media_config")?;
            let agm_aif_set_metadata: FnAgmAifSetMetadata = load_sym(libagm, "agm_aif_set_metadata")?;
            let agm_session_set_metadata: FnAgmSessionSetMetadata = load_sym(libagm, "agm_session_set_metadata")?;
            let agm_session_aif_set_metadata: FnAgmSessionAifSetMetadata =
                load_sym(libagm, "agm_session_aif_set_metadata")?;
            let agm_session_aif_connect: FnAgmSessionAifConnect = load_sym(libagm, "agm_session_aif_connect")?;
            let agm_session_aif_get_tag_module_info: FnAgmSessionAifGetTagModuleInfo =
                load_sym(libagm, "agm_session_aif_get_tag_module_info")?;
            let agm_session_aif_set_params: FnAgmSessionAifSetParams = load_sym(libagm, "agm_session_aif_set_params")?;
            let agm_session_set_params: FnAgmSessionSetParams = load_sym(libagm, "agm_session_set_params")?;
            let agm_set_params_with_tag: FnAgmSetParamsWithTag = load_sym(libagm, "agm_set_params_with_tag")?;
            let agm_session_open: FnAgmSessionOpen = load_sym(libagm, "agm_session_open")?;
            let agm_session_set_config: FnAgmSessionSetConfig = load_sym(libagm, "agm_session_set_config")?;
            let agm_session_prepare: FnAgmSessionPrepare = load_sym(libagm, "agm_session_prepare")?;
            let agm_session_start: FnAgmSessionStart = load_sym(libagm, "agm_session_start")?;
            let agm_session_write: FnAgmSessionWrite = load_sym(libagm, "agm_session_write")?;
            let agm_session_read: FnAgmSessionRead = load_sym(libagm, "agm_session_read")?;
            let agm_session_stop: FnAgmSessionStop = load_sym(libagm, "agm_session_stop")?;
            let agm_session_close: FnAgmSessionClose = load_sym(libagm, "agm_session_close")?;

            let audio_route_init: FnAudioRouteInit = load_sym(libar, "audio_route_init")?;
            let audio_route_free: FnAudioRouteFree = load_sym(libar, "audio_route_free")?;
            let audio_route_apply: FnAudioRouteApply = load_sym(libar, "audio_route_apply_and_update_path")?;
            let audio_route_reset: FnAudioRouteReset = load_sym(libar, "audio_route_reset_and_update_path")?;

            let rc = agm_init();
            if rc != 0 {
                return Err(format!("agm_init() returned {rc}"));
            }

            let mut n_aif: usize = 0;
            let rc = agm_get_aif_info_list(std::ptr::null_mut(), &mut n_aif);
            if rc != 0 || n_aif == 0 {
                let _ = agm_deinit();
                return Err(format!("agm_get_aif_info_list(count) rc={rc} n={n_aif}"));
            }
            let mut list = vec![AifInfo { aif_name: [0u8; 32], dir: 0 }; n_aif];
            let rc = agm_get_aif_info_list(list.as_mut_ptr(), &mut n_aif);
            if rc != 0 {
                let _ = agm_deinit();
                return Err(format!("agm_get_aif_info_list(fill) rc={rc}"));
            }

            let mut spk_aif = None;
            let mut mic_aif = None;
            let mut hap_aif = None;
            for (idx, item) in list.iter().enumerate() {
                let end = item.aif_name.iter().position(|&b| b == 0).unwrap_or(32);
                let name = std::str::from_utf8(&item.aif_name[..end]).unwrap_or("");
                if name == SPK_AIF_NAME {
                    spk_aif = Some(idx as u32);
                } else if name == MIC_AIF_NAME {
                    mic_aif = Some(idx as u32);
                } else if name == HAP_AIF_NAME {
                    hap_aif = Some(idx as u32);
                }
            }

            let xml = CString::new(MIXER_PATHS_XML).unwrap();
            let ar_handle = audio_route_init(0, xml.as_ptr());
            if ar_handle.is_null() {
                eprintln!("[audio] warning: audio_route_init(0, {MIXER_PATHS_XML}) returned null");
            }

            eprintln!(
                "[audio] HAL-free libagm ready: aifs={n_aif} speaker={spk_aif:?} ({SPK_AIF_NAME}) mic={mic_aif:?} ({MIC_AIF_NAME}) haptics={hap_aif:?} ({HAP_AIF_NAME}) ar={}",
                !ar_handle.is_null()
            );

            Ok(Self {
                _libagm: libagm,
                _libar: libar,
                ar_handle,
                agm_deinit,
                agm_aif_set_media_config,
                agm_aif_set_metadata,
                agm_session_set_metadata,
                agm_session_aif_set_metadata,
                agm_session_aif_connect,
                agm_session_aif_get_tag_module_info,
                agm_session_aif_set_params,
                agm_session_set_params,
                agm_set_params_with_tag,
                agm_session_open,
                agm_session_set_config,
                agm_session_prepare,
                agm_session_start,
                agm_session_write,
                agm_session_read,
                agm_session_stop,
                agm_session_close,
                audio_route_free,
                audio_route_apply,
                audio_route_reset,
                spk_aif,
                mic_aif,
                hap_aif,
                ctl_lock: Mutex::new(()),
                rx_lock: Mutex::new(()),
                tx_lock: Mutex::new(()),
                hap_lock: Mutex::new(()),
            })
        }
    }

    fn query_tag_modules(&self, sid: u32, aif_id: u32) -> Vec<(u32, u32, u32)> {
        let mut sz: usize = 0;
        // SAFETY: a size query: the null buffer asks libagm only for the size, written into the live local sz.
        let rc = unsafe { (self.agm_session_aif_get_tag_module_info)(sid, aif_id, std::ptr::null_mut(), &mut sz) };
        if rc != 0 || !(4..=65536).contains(&sz) {
            return Vec::new();
        }
        let mut buf = vec![0u8; sz];
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let rc = unsafe {
            (self.agm_session_aif_get_tag_module_info)(sid, aif_id, buf.as_mut_ptr() as *mut c_void, &mut sz)
        };
        if rc != 0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        let num_tags = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let mut off = 4usize;
        for _ in 0..num_tags {
            if off + 8 > buf.len() {
                break;
            }
            let tag_id = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            let n_mods = u32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]) as usize;
            off += 8;
            for _ in 0..n_mods {
                if off + 8 > buf.len() {
                    break;
                }
                let mid = u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
                let miid = u32::from_le_bytes([buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]]);
                off += 8;
                out.push((tag_id, mid, miid));
            }
        }
        out
    }

    fn set_mfc_output_fmt(&self, sid: u32, aif_id: u32, miid: u32, rate: u32, bits: u16, ch: u16) -> c_int {
        let param_size = 8 + (ch as usize) * 2;
        let raw_len = 16 + param_size;
        let padded_len = (raw_len + 7) & !7;
        let mut pkt = vec![0u8; padded_len];
        pkt[0..4].copy_from_slice(&miid.to_le_bytes());
        pkt[4..8].copy_from_slice(&PARAM_ID_MFC_OUTPUT_MEDIA_FORMAT.to_le_bytes());
        pkt[8..12].copy_from_slice(&(param_size as u32).to_le_bytes());
        pkt[12..16].copy_from_slice(&0u32.to_le_bytes());
        pkt[16..20].copy_from_slice(&(rate as i32).to_le_bytes());
        pkt[20..22].copy_from_slice(&(bits as i16).to_le_bytes());
        pkt[22..24].copy_from_slice(&(ch as i16).to_le_bytes());
        if ch == 1 {
            pkt[24..26].copy_from_slice(&3u16.to_le_bytes());
        } else {
            for c in 0..(ch as usize) {
                let off = 24 + c * 2;
                pkt[off..off + 2].copy_from_slice(&((c + 1) as u16).to_le_bytes());
            }
        }
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        unsafe { (self.agm_session_aif_set_params)(sid, aif_id, pkt.as_mut_ptr() as *mut c_void, pkt.len()) }
    }

    fn set_master_volume_unity(&self, sid: u32, aif_id: u32, miid: u32) -> (c_int, c_int) {
        let mut pkt = [0u8; 24];
        pkt[0..4].copy_from_slice(&miid.to_le_bytes());
        pkt[4..8].copy_from_slice(&PARAM_ID_VOL_CTRL_MASTER_GAIN.to_le_bytes());
        pkt[8..12].copy_from_slice(&4u32.to_le_bytes());
        pkt[12..16].copy_from_slice(&0u32.to_le_bytes());
        pkt[16..18].copy_from_slice(&VOL_CTRL_UNITY_Q13.to_le_bytes());
        pkt[18..20].copy_from_slice(&0u16.to_le_bytes());
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let rc_s = unsafe { (self.agm_session_set_params)(sid, pkt.as_mut_ptr() as *mut c_void, pkt.len()) };
        let rc_a =
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            unsafe { (self.agm_session_aif_set_params)(sid, aif_id, pkt.as_mut_ptr() as *mut c_void, pkt.len()) };
        (rc_s, rc_a)
    }

    fn set_unmute(&self, sid: u32, miid: u32) -> c_int {
        let mut pkt = [0u8; 24];
        pkt[0..4].copy_from_slice(&miid.to_le_bytes());
        pkt[4..8].copy_from_slice(&PARAM_ID_VOL_CTRL_MUTE_CONFIG.to_le_bytes());
        pkt[8..12].copy_from_slice(&4u32.to_le_bytes());
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        unsafe { (self.agm_session_set_params)(sid, pkt.as_mut_ptr() as *mut c_void, pkt.len()) }
    }

    fn set_device_mux_slot_mask(&self, sid: u32, aif_id: u32, slot_mask: u32) -> c_int {
        let mut pkt = [0u8; 16];
        pkt[0..4].copy_from_slice(&TAG_DEVICE_MUX.to_le_bytes());
        pkt[4..8].copy_from_slice(&1u32.to_le_bytes());
        pkt[8..12].copy_from_slice(&TAG_KEY_SLOT_MASK.to_le_bytes());
        pkt[12..16].copy_from_slice(&slot_mask.to_le_bytes());
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        unsafe { (self.agm_set_params_with_tag)(sid, aif_id, pkt.as_mut_ptr() as *mut c_void) }
    }

    fn apply_route(&self, path: &str) {
        if self.ar_handle.is_null() {
            return;
        }
        let cp = CString::new(path).unwrap();
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let rc = unsafe { (self.audio_route_apply)(self.ar_handle, cp.as_ptr()) };
        if rc != 0 {
            eprintln!("[audio] audio_route_apply({path}) -> {rc}");
        }
    }

    fn reset_route(&self, path: &str) {
        if self.ar_handle.is_null() {
            return;
        }
        let cp = CString::new(path).unwrap();
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (self.audio_route_reset)(self.ar_handle, cp.as_ptr()) };
    }
}

impl Drop for AgmApi {
    fn drop(&mut self) {
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        unsafe {
            if !self.ar_handle.is_null() {
                (self.audio_route_free)(self.ar_handle);
                self.ar_handle = std::ptr::null_mut();
            }
            let _ = (self.agm_deinit)();
        }
    }
}

fn pack_meta(gkv: &[(u32, u32)], ckv: &[(u32, u32)], include_ckv: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&(gkv.len() as u32).to_le_bytes());
    for &(k, v) in gkv {
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    if !include_ckv {
        return out;
    }
    out.extend_from_slice(&(ckv.len() as u32).to_le_bytes());
    for &(k, v) in ckv {
        out.extend_from_slice(&k.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

fn bits_to_agm_fmt(bits: u8) -> u32 {
    match bits {
        32 => AGM_FORMAT_PCM_S32_LE,
        24 => AGM_FORMAT_PCM_S24_LE,
        _ => AGM_FORMAT_PCM_S16_LE,
    }
}

#[derive(Clone, Copy, Debug)]
struct StreamHeader {
    dir: u8,
    channels: u8,
    bits: u8,
    sample_rate: u32,
    period_bytes: u32,
}

fn read_header(sock: &mut UnixStream) -> io::Result<StreamHeader> {
    let mut buf = [0u8; 16];
    sock.read_exact(&mut buf)?;
    let magic = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if magic != HEADER_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("bad audio header magic {magic:#x}")));
    }
    let dir = buf[4];
    let channels = buf[5].clamp(1, 8);
    let bits = if buf[6] == 0 { 16 } else { buf[6] };
    let sample_rate = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]).clamp(8000, 192000);
    let period_bytes = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]).clamp(96, 65536);
    Ok(StreamHeader { dir, channels, bits, sample_rate, period_bytes })
}

struct JitterState {
    buf: VecDeque<u8>,
    eof: bool,
    overruns: u64,
}

struct JitterQueue {
    st: Mutex<JitterState>,
    cv: Condvar,
    cap: usize,
    frame_size: usize,
}

impl JitterQueue {
    fn new(cap: usize, frame_size: usize) -> Self {
        Self {
            st: Mutex::new(JitterState { buf: VecDeque::with_capacity(cap), eof: false, overruns: 0 }),
            cv: Condvar::new(),
            cap,
            frame_size: frame_size.max(1),
        }
    }

    fn push(&self, data: &[u8]) {
        let mut g = self.st.lock().unwrap();
        let avail = self.cap.saturating_sub(g.buf.len());
        if data.len() > avail {
            let need = data.len() - avail;
            let drop_n = need.div_ceil(self.frame_size) * self.frame_size;
            let actual = drop_n.min(g.buf.len());
            g.buf.drain(..actual);
            g.overruns += 1;
        }
        g.buf.extend(data);
        self.cv.notify_all();
    }

    fn set_eof(&self) {
        let mut g = self.st.lock().unwrap();
        g.eof = true;
        self.cv.notify_all();
    }

    fn wait_prefill(&self, min_bytes: usize, max_wait: Duration, stop: &AtomicBool) -> bool {
        let deadline = Instant::now() + max_wait;
        let mut g = self.st.lock().unwrap();
        while g.buf.len() < min_bytes && !g.eof && !stop.load(Ordering::Relaxed) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (ng, _) = self.cv.wait_timeout(g, rem.min(Duration::from_millis(20))).unwrap();
            g = ng;
        }
        g.buf.len() >= min_bytes || !g.buf.is_empty()
    }

    /// Pops exactly `out.len()` bytes; waits up to `timeout` if slightly short.
    /// Returns `Ok(true)` if real data filled `out`, `Ok(false)` on soft underrun (out zeroed),
    /// `Err(())` when EOF and drained (or stop requested).
    fn pop_chunk(&self, out: &mut [u8], timeout: Duration, stop: &AtomicBool) -> Result<bool, ()> {
        let deadline = Instant::now() + timeout;
        let mut g = self.st.lock().unwrap();
        while g.buf.len() < out.len() {
            if stop.load(Ordering::Relaxed) {
                return Err(());
            }
            if g.eof {
                if g.buf.is_empty() {
                    return Err(());
                }
                let n = g.buf.len().min(out.len());
                for b in &mut out[..n] {
                    *b = g.buf.pop_front().unwrap();
                }
                out[n..].fill(0);
                return Ok(true);
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                // Soft underrun: hand AGM a clean silence period instead of starving DMA
                out.fill(0);
                return Ok(false);
            };
            let (ng, _) = self.cv.wait_timeout(g, rem.min(Duration::from_millis(5))).unwrap();
            g = ng;
        }
        for b in out.iter_mut() {
            *b = g.buf.pop_front().unwrap();
        }
        Ok(true)
    }
}

fn handle_playback(agm: Arc<AgmApi>, mut sock: UnixStream, hdr: StreamHeader, stop: Arc<AtomicBool>) {
    let Some(spk_aif) = agm.spk_aif else {
        eprintln!("[audio] playback requested but speaker AIF not found");
        return;
    };
    let _rx_guard = agm.rx_lock.lock().unwrap();
    boost_audio_thread();

    let frame_size = (hdr.channels as usize) * ((hdr.bits as usize) / 8).max(1);
    let sock_period = hdr.period_bytes as usize;
    // Qualcomm ADSP PCM_LL + MBDRC + SmartPA runs natively at 10 ms (480 frames = 1920 B @ 48kHz stereo S16).
    let ten_ms_bytes = ((hdr.sample_rate as usize) / 100) * frame_size;
    let agm_period =
        if sock_period < ten_ms_bytes && ten_ms_bytes.is_multiple_of(sock_period) { ten_ms_bytes } else { sock_period };

    // Decoupled socket reader -> 120 ms jitter queue so agm_session_write never stalls socket reads.
    let q = Arc::new(JitterQueue::new(agm_period * 12, frame_size));
    let q_reader = Arc::clone(&q);
    let stop_reader = Arc::clone(&stop);
    let reader_handle = std::thread::Builder::new()
        .name("agm-rx-sock".to_string())
        .spawn(move || {
            let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
            let mut rbuf = vec![0u8; sock_period];
            while !stop_reader.load(Ordering::Relaxed) {
                match sock.read_exact(&mut rbuf) {
                    Ok(()) => q_reader.push(&rbuf),
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            q_reader.set_eof();
        })
        .ok();

    // Pre-buffer 30 ms (3 x 10 ms) BEFORE starting ADSP DMA so the hardware ring never starves.
    if !q.wait_prefill(agm_period * 3, Duration::from_millis(120), &stop) {
        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        return;
    }

    let mut hndl: u64 = 0;
    let open_res = {
        let _ctl = agm.ctl_lock.lock().unwrap();
        agm.apply_route("speaker");

        let mut be_cfg = AgmMediaConfig {
            rate: 48000,
            channels: 2,
            format: AGM_FORMAT_PCM_S24_LE,
            data_format: AGM_DATA_FORMAT_FIXED_POINT,
        };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let mut rc = unsafe { (agm.agm_aif_set_media_config)(spk_aif, &mut be_cfg) };
        if rc == 0 {
            let mut m = pack_meta(
                &[(KV_DEVICERX, KV_SPEAKER)],
                &[(KV_SAMPLINGRATE, 48000), (KV_BITWIDTH, 24), (KV_GAIN, 0)],
                true,
            );
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_aif_set_metadata)(spk_aif, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            let mut m =
                pack_meta(&[(KV_STREAMRX, KV_PCM_LL_PLAYBACK), (KV_INSTANCE, 1)], &[(KV_VOLUME, KV_LEVEL_15)], true);
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_metadata)(RX_SESSION_ID, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            let mut m = pack_meta(
                &[(KV_STREAMRX, KV_PCM_LL_PLAYBACK), (KV_DEVICEPP_RX, KV_DEVICEPP_RX_AUDIO_MBDRC)],
                &[],
                false,
            );
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_aif_set_metadata)(RX_SESSION_ID, spk_aif, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_aif_connect)(RX_SESSION_ID, spk_aif, true) };
        }
        let tags = if rc == 0 { agm.query_tag_modules(RX_SESSION_ID, spk_aif) } else { Vec::new() };
        if rc == 0 {
            for &(tag, _mid, miid) in &tags {
                if tag == PER_STREAM_PER_DEVICE_MFC || tag == TAG_DEVICE_PP_MFC || tag == TAG_MFC_SPEAKER_SWAP {
                    let _ = agm.set_mfc_output_fmt(RX_SESSION_ID, spk_aif, miid, 48000, 24, 2);
                }
            }
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_open)(RX_SESSION_ID, AGM_SESSION_DEFAULT, &mut hndl) };
        }
        if rc == 0 && hndl != 0 {
            let mut st_media = AgmMediaConfig {
                rate: hdr.sample_rate,
                channels: u32::from(hdr.channels),
                format: bits_to_agm_fmt(hdr.bits),
                data_format: AGM_DATA_FORMAT_FIXED_POINT,
            };
            let mut buf_cfg = AgmBufferConfig { count: 6, size: agm_period, max_metadata_size: 0 };
            let mut sess_cfg = AgmSessionConfig {
                dir: AGM_DIR_RX,
                sess_mode: AGM_SESSION_DEFAULT,
                start_threshold: (agm_period * 2) as u32,
                stop_threshold: 0,
                codec: [0u8; 32],
                data_mode: AGM_DATA_BLOCKING,
                sess_flags: 0,
            };
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_config)(hndl, &mut sess_cfg, &mut st_media, &mut buf_cfg) };
            if rc == 0 {
                for &(tag, _mid, _miid) in &tags {
                    if tag == TAG_DEVICE_MUX {
                        let _ = agm.set_device_mux_slot_mask(RX_SESSION_ID, spk_aif, 3);
                    }
                }
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_prepare)(hndl) };
            }
            if rc == 0 {
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_start)(hndl) };
            }
            if rc == 0 {
                for &(tag, _mid, miid) in &tags {
                    if tag == TAG_STREAM_VOLUME {
                        let _ = agm.set_master_volume_unity(RX_SESSION_ID, spk_aif, miid);
                    }
                    if tag == TAG_MUTE {
                        let _ = agm.set_unmute(RX_SESSION_ID, miid);
                    }
                }
            }
        }
        rc
    };

    if open_res != 0 || hndl == 0 {
        eprintln!("[audio] speaker session open/start failed: rc={open_res} hdr={hdr:?}");
        let _ctl = agm.ctl_lock.lock().unwrap();
        if hndl != 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            let _ = unsafe { (agm.agm_session_close)(hndl) };
        }
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(RX_SESSION_ID, spk_aif, false) };
        agm.reset_route("speaker");
        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        return;
    }

    eprintln!(
        "[audio] speaker ON: {} Hz {} ch {}-bit sock={} B agm={} B x6 (30 ms prefill)",
        hdr.sample_rate, hdr.channels, hdr.bits, sock_period, agm_period
    );

    let mut pcm = vec![0u8; agm_period];
    let mut periods: u64 = 0;
    let mut underruns: u64 = 0;
    let mut peak_abs: i32 = 0;
    let mut nonzero_periods: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match q.pop_chunk(&mut pcm, Duration::from_millis(12), &stop) {
            Ok(real) => {
                if !real {
                    underruns += 1;
                } else {
                    let mut p_peak: i32 = 0;
                    for ch in pcm.as_chunks::<2>().0 {
                        let a = (i16::from_le_bytes([ch[0], ch[1]]) as i32).abs();
                        if a > p_peak {
                            p_peak = a;
                        }
                    }
                    if p_peak > 0 {
                        nonzero_periods += 1;
                        if p_peak > peak_abs {
                            peak_abs = p_peak;
                        }
                    }
                }
                let mut cnt = agm_period;
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                let rc = unsafe { (agm.agm_session_write)(hndl, pcm.as_mut_ptr() as *mut c_void, &mut cnt) };
                if rc != 0 {
                    eprintln!("[audio] agm_session_write error {rc} after {periods} periods");
                    break;
                }
                periods += 1;
            }
            Err(()) => break,
        }
    }

    {
        let _ctl = agm.ctl_lock.lock().unwrap();
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_stop)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_close)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(RX_SESSION_ID, spk_aif, false) };
        agm.reset_route("speaker");
    }
    let overruns = q.st.lock().unwrap().overruns;
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    eprintln!(
        "[audio] speaker OFF after {periods} x10ms (nonzero={nonzero_periods} peak={peak_abs} underruns={underruns} overruns={overruns})"
    );
}

fn handle_capture(agm: Arc<AgmApi>, mut sock: UnixStream, hdr: StreamHeader, stop: Arc<AtomicBool>) {
    let Some(mic_aif) = agm.mic_aif else {
        eprintln!("[audio] capture requested but mic AIF not found");
        return;
    };
    let _tx_guard = agm.tx_lock.lock().unwrap();
    boost_audio_thread();
    let _ = sock.set_write_timeout(Some(Duration::from_millis(250)));

    let frame_size = (hdr.channels as usize) * ((hdr.bits as usize) / 8).max(1);
    let sock_period = hdr.period_bytes as usize;
    let ten_ms_bytes = ((hdr.sample_rate as usize) / 100) * frame_size;
    let agm_period =
        if sock_period < ten_ms_bytes && ten_ms_bytes.is_multiple_of(sock_period) { ten_ms_bytes } else { sock_period };

    let mut hndl: u64 = 0;
    let open_res = {
        let _ctl = agm.ctl_lock.lock().unwrap();
        agm.apply_route("main-mic");

        let mut be_cfg = AgmMediaConfig {
            rate: 48000,
            channels: 1,
            format: AGM_FORMAT_PCM_S16_LE,
            data_format: AGM_DATA_FORMAT_FIXED_POINT,
        };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let mut rc = unsafe { (agm.agm_aif_set_media_config)(mic_aif, &mut be_cfg) };
        if rc == 0 {
            let mut m = pack_meta(
                &[(KV_DEVICETX, KV_SPEAKER_MIC)],
                &[(KV_SAMPLINGRATE, 48000), (KV_BITWIDTH, 16), (KV_GAIN, 0)],
                true,
            );
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_aif_set_metadata)(mic_aif, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            let mut m = pack_meta(&[(KV_STREAMTX, KV_RAW_RECORD)], &[(KV_VOLUME, KV_LEVEL_15)], true);
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_metadata)(TX_SESSION_ID, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_aif_connect)(TX_SESSION_ID, mic_aif, true) };
        }
        let tags = if rc == 0 { agm.query_tag_modules(TX_SESSION_ID, mic_aif) } else { Vec::new() };
        if rc == 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_open)(TX_SESSION_ID, AGM_SESSION_DEFAULT, &mut hndl) };
        }
        if rc == 0 && hndl != 0 {
            let mut st_media = AgmMediaConfig {
                rate: hdr.sample_rate,
                channels: u32::from(hdr.channels),
                format: bits_to_agm_fmt(hdr.bits),
                data_format: AGM_DATA_FORMAT_FIXED_POINT,
            };
            let mut buf_cfg = AgmBufferConfig { count: 6, size: agm_period, max_metadata_size: 0 };
            let mut sess_cfg = AgmSessionConfig {
                dir: AGM_DIR_TX,
                sess_mode: AGM_SESSION_DEFAULT,
                start_threshold: 0,
                stop_threshold: 0,
                codec: [0u8; 32],
                data_mode: AGM_DATA_BLOCKING,
                sess_flags: 0,
            };
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_config)(hndl, &mut sess_cfg, &mut st_media, &mut buf_cfg) };
            if rc == 0 {
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_prepare)(hndl) };
            }
            if rc == 0 {
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_start)(hndl) };
            }
            if rc == 0 {
                for &(tag, _mid, miid) in &tags {
                    if tag == TAG_STREAM_VOLUME {
                        let _ = agm.set_master_volume_unity(TX_SESSION_ID, mic_aif, miid);
                    }
                    if tag == TAG_MUTE {
                        let _ = agm.set_unmute(TX_SESSION_ID, miid);
                    }
                }
            }
        }
        rc
    };

    if open_res != 0 || hndl == 0 {
        eprintln!("[audio] mic session open/start failed: rc={open_res} hdr={hdr:?}");
        let _ctl = agm.ctl_lock.lock().unwrap();
        if hndl != 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            let _ = unsafe { (agm.agm_session_close)(hndl) };
        }
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(TX_SESSION_ID, mic_aif, false) };
        agm.reset_route("main-mic");
        return;
    }

    eprintln!(
        "[audio] mic ON: {} Hz {} ch {}-bit sock={} B agm={} B x6",
        hdr.sample_rate, hdr.channels, hdr.bits, sock_period, agm_period
    );

    let mut pcm = vec![0u8; agm_period];
    let mut periods: u64 = 0;
    let mut peak_abs: i32 = 0;
    while !stop.load(Ordering::Relaxed) {
        let mut cnt = agm_period;
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let rc = unsafe { (agm.agm_session_read)(hndl, pcm.as_mut_ptr() as *mut c_void, &mut cnt) };
        if rc != 0 {
            eprintln!("[audio] agm_session_read error {rc} after {periods} periods");
            break;
        }
        if cnt < agm_period {
            pcm[cnt..].fill(0);
        }
        for ch in pcm.as_chunks::<2>().0 {
            let a = (i16::from_le_bytes([ch[0], ch[1]]) as i32).abs();
            if a > peak_abs {
                peak_abs = a;
            }
        }
        if sock.write_all(&pcm).is_err() {
            break;
        }
        periods += 1;
    }

    {
        let _ctl = agm.ctl_lock.lock().unwrap();
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_stop)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_close)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(TX_SESSION_ID, mic_aif, false) };
        agm.reset_route("main-mic");
    }
    eprintln!("[audio] mic OFF after {periods} x10ms (peak={peak_abs})");
}

fn handle_haptics(agm: Arc<AgmApi>, mut sock: UnixStream, hdr: StreamHeader, stop: Arc<AtomicBool>) {
    let Some(hap_aif) = agm.hap_aif else {
        eprintln!("[audio] haptics PCM requested but CS40L26A AIF ({HAP_AIF_NAME}) not found");
        return;
    };
    let _hap_guard = agm.hap_lock.lock().unwrap();
    boost_audio_thread();

    let in_ch = hdr.channels as usize;
    let in_frame_size = in_ch * ((hdr.bits as usize) / 8).max(1);
    let sock_period = hdr.period_bytes as usize;
    // CS40L26A ASP runs 48 kHz 2 ch S16_LE (4 bytes/frame); 10 ms = 480 frames = 1920 B.
    let out_frame_size: usize = 4;
    let agm_period: usize = ((hdr.sample_rate as usize) / 100) * out_frame_size; // 1920 B @ 48kHz

    let q = Arc::new(JitterQueue::new(agm_period * 8, out_frame_size));
    let q_reader = Arc::clone(&q);
    let stop_reader = Arc::clone(&stop);
    let reader_handle = std::thread::Builder::new()
        .name("agm-hap-sock".to_string())
        .spawn(move || {
            let _ = sock.set_read_timeout(Some(Duration::from_millis(200)));
            let mut rbuf = vec![0u8; sock_period];
            let mut stereo = Vec::with_capacity(sock_period * 2);
            while !stop_reader.load(Ordering::Relaxed) {
                match sock.read_exact(&mut rbuf) {
                    Ok(()) => {
                        if in_ch == 1 && in_frame_size == 2 {
                            stereo.clear();
                            for s in rbuf.as_chunks::<2>().0 {
                                stereo.extend_from_slice(s);
                                stereo.extend_from_slice(s);
                            }
                            q_reader.push(&stereo);
                        } else {
                            q_reader.push(&rbuf);
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
                        continue;
                    }
                    Err(_) => break,
                }
            }
            q_reader.set_eof();
        })
        .ok();

    // Minimal 10 ms pre-fill so UI taps/keyboard clicks start almost immediately.
    if !q.wait_prefill(agm_period, Duration::from_millis(80), &stop) {
        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        return;
    }

    let mut hndl: u64 = 0;
    let open_res = {
        let _ctl = agm.ctl_lock.lock().unwrap();
        agm.apply_route("haptics-dev");

        let mut be_cfg = AgmMediaConfig {
            rate: 48000,
            channels: 2,
            format: AGM_FORMAT_PCM_S16_LE,
            data_format: AGM_DATA_FORMAT_FIXED_POINT,
        };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let mut rc = unsafe { (agm.agm_aif_set_media_config)(hap_aif, &mut be_cfg) };
        if rc == 0 {
            let mut m =
                pack_meta(&[(KV_DEVICERX, KV_HAPTICS_DEVICE)], &[(KV_SAMPLINGRATE, 48000), (KV_BITWIDTH, 16)], true);
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_aif_set_metadata)(hap_aif, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            let mut m = pack_meta(&[(KV_STREAMRX, KV_HAPTICS_PLAYBACK)], &[(KV_VOLUME, KV_LEVEL_15)], true);
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_metadata)(HAP_SESSION_ID, m.len() as u32, m.as_mut_ptr()) };
        }
        if rc == 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_aif_connect)(HAP_SESSION_ID, hap_aif, true) };
        }
        let tags = if rc == 0 { agm.query_tag_modules(HAP_SESSION_ID, hap_aif) } else { Vec::new() };
        if rc == 0 {
            for &(tag, _mid, miid) in &tags {
                if tag == PER_STREAM_PER_DEVICE_MFC || tag == TAG_DEVICE_PP_MFC {
                    let _ = agm.set_mfc_output_fmt(HAP_SESSION_ID, hap_aif, miid, 48000, 16, 2);
                }
            }
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_open)(HAP_SESSION_ID, AGM_SESSION_DEFAULT, &mut hndl) };
        }
        if rc == 0 && hndl != 0 {
            let mut st_media = AgmMediaConfig {
                rate: hdr.sample_rate,
                channels: 2,
                format: AGM_FORMAT_PCM_S16_LE,
                data_format: AGM_DATA_FORMAT_FIXED_POINT,
            };
            let mut buf_cfg = AgmBufferConfig { count: 4, size: agm_period, max_metadata_size: 0 };
            let mut sess_cfg = AgmSessionConfig {
                dir: AGM_DIR_RX,
                sess_mode: AGM_SESSION_DEFAULT,
                start_threshold: agm_period as u32,
                stop_threshold: 0,
                codec: [0u8; 32],
                data_mode: AGM_DATA_BLOCKING,
                sess_flags: 0,
            };
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            rc = unsafe { (agm.agm_session_set_config)(hndl, &mut sess_cfg, &mut st_media, &mut buf_cfg) };
            if rc == 0 {
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_prepare)(hndl) };
            }
            if rc == 0 {
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                rc = unsafe { (agm.agm_session_start)(hndl) };
            }
            if rc == 0 {
                for &(tag, _mid, miid) in &tags {
                    if tag == TAG_STREAM_VOLUME || tag == TAG_MUTE {
                        let _ = agm.set_master_volume_unity(HAP_SESSION_ID, hap_aif, miid);
                        let _ = agm.set_unmute(HAP_SESSION_ID, miid);
                    }
                }
            }
        }
        rc
    };

    if open_res != 0 || hndl == 0 {
        eprintln!("[audio] haptics PCM session open/start failed: rc={open_res} hdr={hdr:?}");
        let _ctl = agm.ctl_lock.lock().unwrap();
        if hndl != 0 {
            // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
            let _ = unsafe { (agm.agm_session_close)(hndl) };
        }
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(HAP_SESSION_ID, hap_aif, false) };
        agm.reset_route("haptics-dev");
        if let Some(h) = reader_handle {
            let _ = h.join();
        }
        return;
    }

    eprintln!(
        "[audio] haptics PCM ON (CS40L26A): {} Hz {}->2 ch {}-bit sock={} B agm={} B x4 (10 ms prefill)",
        hdr.sample_rate, hdr.channels, hdr.bits, sock_period, agm_period
    );

    let mut pcm = vec![0u8; agm_period];
    let mut periods: u64 = 0;
    let mut underruns: u64 = 0;
    let mut peak_abs: i32 = 0;
    let mut nonzero_periods: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        match q.pop_chunk(&mut pcm, Duration::from_millis(12), &stop) {
            Ok(real) => {
                if !real {
                    underruns += 1;
                } else {
                    let mut p_peak: i32 = 0;
                    for ch in pcm.as_chunks::<2>().0 {
                        let a = (i16::from_le_bytes([ch[0], ch[1]]) as i32).abs();
                        if a > p_peak {
                            p_peak = a;
                        }
                    }
                    if p_peak > 0 {
                        nonzero_periods += 1;
                        if p_peak > peak_abs {
                            peak_abs = p_peak;
                        }
                    }
                }
                let mut cnt = agm_period;
                // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
                let rc = unsafe { (agm.agm_session_write)(hndl, pcm.as_mut_ptr() as *mut c_void, &mut cnt) };
                if rc != 0 {
                    eprintln!("[audio] haptics agm_session_write error {rc} after {periods} periods");
                    break;
                }
                periods += 1;
            }
            Err(()) => break,
        }
    }

    {
        let _ctl = agm.ctl_lock.lock().unwrap();
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_stop)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_close)(hndl) };
        // SAFETY: the function pointer was resolved from the vendor library by AgmApi::open with the vendor's prototype, and each pointer argument refers to a live local or buffer of the length passed.
        let _ = unsafe { (agm.agm_session_aif_connect)(HAP_SESSION_ID, hap_aif, false) };
        agm.reset_route("haptics-dev");
    }
    let overruns = q.st.lock().unwrap().overruns;
    if let Some(h) = reader_handle {
        let _ = h.join();
    }
    eprintln!(
        "[audio] haptics PCM OFF after {periods} x10ms (nonzero={nonzero_periods} peak={peak_abs} underruns={underruns} overruns={overruns})"
    );
}

pub struct AudioBridge {
    stop: Arc<AtomicBool>,
    socket_path: PathBuf,
    handle: Option<JoinHandle<()>>,
}

impl AudioBridge {
    pub fn start(socket_path: PathBuf) -> Result<Self, String> {
        let agm = Arc::new(AgmApi::open()?);
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)
            .map_err(|e| format!("bind audio socket {}: {e}", socket_path.display()))?;
        let _ = fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o666));
        listener.set_nonblocking(true).map_err(|e| format!("set_nonblocking audio socket: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_loop = Arc::clone(&stop);
        let path_log = socket_path.clone();

        let handle = std::thread::Builder::new()
            .name("audio-bridge".to_string())
            .spawn(move || {
                eprintln!("[audio] listening on {}", path_log.display());
                while !stop_loop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                            match read_header(&mut stream) {
                                Ok(hdr) => {
                                    let agm_c = Arc::clone(&agm);
                                    let stop_c = Arc::clone(&stop_loop);
                                    let dir = hdr.dir;
                                    let _ = std::thread::Builder::new()
                                        .name(match dir {
                                            DIR_PLAYBACK => "agm-rx".to_string(),
                                            DIR_CAPTURE => "agm-tx".to_string(),
                                            DIR_HAPTIC => "agm-hap".to_string(),
                                            _ => "agm-unk".to_string(),
                                        })
                                        .spawn(move || {
                                            if dir == DIR_PLAYBACK {
                                                handle_playback(agm_c, stream, hdr, stop_c);
                                            } else if dir == DIR_CAPTURE {
                                                handle_capture(agm_c, stream, hdr, stop_c);
                                            } else if dir == DIR_HAPTIC {
                                                handle_haptics(agm_c, stream, hdr, stop_c);
                                            } else {
                                                eprintln!("[audio] unknown dir={dir}");
                                            }
                                        });
                                }
                                Err(e) => {
                                    eprintln!("[audio] bad client header: {e}");
                                }
                            }
                        }
                        Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        Err(e) => {
                            eprintln!("[audio] accept error: {e}");
                            std::thread::sleep(Duration::from_millis(100));
                        }
                    }
                }
                eprintln!("[audio] listener exiting");
            })
            .map_err(|e| format!("spawn audio listener: {e}"))?;

        Ok(Self { stop, socket_path, handle: Some(handle) })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
    }
}

#[allow(dead_code)]
fn _path_exists(p: &Path) -> bool {
    p.exists()
}
