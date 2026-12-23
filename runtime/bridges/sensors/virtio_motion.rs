// SPDX-License-Identifier: Apache-2.0
//! Direct Qualcomm SSC / SEE sensor hub forwarder over Linux `AF_QIPCRTR` (QRTR service 400,
//! zero Android sensors HAL) feeding `crosvm --input custom[path=motion.sock,config-path=motion-input.json]`
//! and the front Ambient Light Sensor into `crate::brightness::Bright::als_feed`.

use std::fs;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::sensors::compass::{parse_cal_event, MagCal, MSG_CAL_EVENT};
use crate::sensors::pb;
use crate::sensors::qrtr::{self, Server};
use crate::sensors::sns::{self, Sns, Suid};
use crate::sensors::{self, Hub, Kind, LightFn, Listeners, Motion, MotionFn, PressureFn, ProximityFn};

/// The last motion frame sent to the guest (14 fields) and when it was sent.
type LastMotion = ([i32; 14], Instant);

fn parse_prox_std_event(p: &[u8]) -> Option<(bool, u32)> {
    let mut floats = Vec::new();
    for f in pb::fields(p)? {
        if f.num == 1 && matches!(f.wire, pb::FIXED32 | pb::LEN) {
            pb::floats(&f, &mut floats, 24);
        }
    }
    let code = floats.first()?.round() as i32;
    let raw = floats.get(2).copied().filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0).round() as u32;
    // Samsung TMD4914 Proximity (verified in sensors.qsh.so proximity::handle_sns_std_sensor_event):
    //   1 => NEAR (0 cm)
    //   2 => FAR (maxRange - 1 = 8 cm)
    //   3 => FAR (initial baseline state, maxRange = 9 cm)
    //   4 => FAR (mid/alert 4 cm)
    //   5 => calibration/debug heartbeat (-1.0, ignored by Samsung HAL)
    match code {
        1 => Some((true, raw)),
        2..=4 => Some((false, raw)),
        _ => None,
    }
}

fn parse_prox_qcom_event(p: &[u8]) -> Option<(bool, u32)> {
    let mut ptype: Option<u64> = None;
    let mut raw: u32 = 0;
    for f in pb::fields(p)? {
        if f.wire == pb::VARINT {
            match f.num {
                1 => ptype = Some(f.v),
                2 => raw = f.v as u32,
                _ => {}
            }
        }
    }
    ptype.map(|t| (t == u64::from(sns::PROX_NEAR), raw))
}

/// Dedicated Qualcomm SSC QRTR client subscribing to `"proximity"` (`TMD4914 Proximity`) using
/// `DELIVERY_NO_WAKEUP` + `MSG_ONCHANGE_CONFIG` (zero ADSP SSR, zero idle wakeups, and stays armed
/// while the display is blanked so `FAR` always wakes iOS back up).
fn spawn_prox_thread(
    prox_cb: ProximityFn,
    guest_ready: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("hw-prox".to_string())
        .spawn(move || {
            // Defer TMD4914 Proximity subscription until iOS XNU has booted and answered
            // OB_CTL_HELLO (well past crosvm's Gunyah hugepage-share & drop_caches burst).
            // Subscribing during Gunyah memory-share stalls triggers a Hexagon sns_tmd4914
            // real-time exception (SNS_SEE_H_0_4 / SNS_SEE_H_1_4 SSR).
            while !guest_ready.load(Ordering::Acquire) {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            for _ in 0..20 {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
            let timeout = Duration::from_millis(1500);
            let sock = match qrtr::Socket::open() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[hw-motion] proximity QRTR socket failed: {e}");
                    return;
                }
            };
            let svc = match sock.lookup(sns::SERVICE, timeout) {
                Ok(v) if !v.is_empty() => v[0],
                Ok(_) => {
                    eprintln!("[hw-motion] proximity: no QRTR SNS service 400");
                    return;
                }
                Err(e) => {
                    eprintln!("[hw-motion] proximity QRTR lookup failed: {e}");
                    return;
                }
            };
            let mut txn = 1u16;
            let lookup = sns::suid_req("proximity", false, true);
            if let Err(e) = send_sns_req(&sock, &svc, &mut txn, &sns::SUID_LOOKUP, sns::MSG_SUID_REQ, &lookup) {
                eprintln!("[hw-motion] proximity SUID req failed: {e}");
                return;
            }
            let mut buf = [0u8; 4096];
            let deadline = Instant::now() + timeout;
            let mut prox_suid: Option<Suid> = None;
            while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
                if let Ok(Some(pkt)) = sock.recv(&mut buf, Some(rem)) {
                    if let Some(Sns::Report { payload, .. }) = sns::parse(&buf[..pkt.len]) {
                        if let Some((_, evs)) = sns::events(payload) {
                            for ev in evs {
                                if ev.msg_id == sns::MSG_SUID_EVENT {
                                    if let Some((dt, suids)) = sns::suid_event(ev.payload) {
                                        if dt == "proximity" && !suids.is_empty() {
                                            prox_suid = Some(suids[0]);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if prox_suid.is_some() {
                    break;
                }
            }
            let Some(suid) = prox_suid else {
                eprintln!("[hw-motion] proximity: SUID not found on SSC");
                return;
            };
            if let Err(e) = send_sns_req(&sock, &svc, &mut txn, &suid, sns::MSG_ONCHANGE_CONFIG, &[]) {
                eprintln!("[hw-motion] proximity enable failed: {e}");
                return;
            }
            eprintln!("[hw-motion] proximity: subscribed to SSC SUID {suid} (on-change, NO_WAKEUP)");
            let mut last_near: Option<bool> = None;
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(pkt)) = sock.recv(&mut buf, Some(Duration::from_millis(500))) {
                    if let Some(Sns::Report { payload, .. }) = sns::parse(&buf[..pkt.len]) {
                        if let Some((ev_suid, evs)) = sns::events(payload) {
                            if ev_suid != suid {
                                continue;
                            }
                            for ev in evs {
                                let parsed = match ev.msg_id {
                                    sns::MSG_SENSOR_EVENT => parse_prox_std_event(ev.payload),
                                    sns::MSG_PROXIMITY_EVENT => parse_prox_qcom_event(ev.payload),
                                    _ => None,
                                };
                                if let Some((near, raw)) = parsed {
                                    if last_near != Some(near) {
                                        last_near = Some(near);
                                        prox_cb(near, raw);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let _ = send_sns_req(&sock, &svc, &mut txn, &suid, sns::MSG_DISABLE, &[]);
        })
        .ok()
}

fn send_sns_req(
    sock: &qrtr::Socket,
    svc: &Server,
    txn: &mut u16,
    suid: &Suid,
    msg_id: u32,
    payload: &[u8],
) -> io::Result<()> {
    let req = sns::client_request(suid, msg_id, payload, sns::DELIVERY_NO_WAKEUP);
    let qmi = sns::qmi_request(*txn, &req, true)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "qmi_request too large"))?;
    *txn = txn.wrapping_add(1).max(1);
    sock.send(svc.node, svc.port, &qmi)?;
    Ok(())
}

/// Background Qualcomm SSC QRTR client subscribing to `"mag_cal"` (on-change).
/// Runs Samsung's/Qualcomm's factory+volatile AKM hard-iron/soft-iron calibration directly on the
/// Hexagon Sensors DSP with zero Android HALs and zero idle wakeups.
fn spawn_mag_cal_thread(cal_state: Arc<Mutex<MagCal>>, stop: Arc<AtomicBool>) -> Option<JoinHandle<()>> {
    thread::Builder::new()
        .name("hw-mag-cal".to_string())
        .spawn(move || {
            let timeout = Duration::from_millis(1500);
            let sock = match qrtr::Socket::open() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[hw-motion] mag_cal QRTR socket failed: {e}");
                    return;
                }
            };
            let svc = match sock.lookup(sns::SERVICE, timeout) {
                Ok(v) if !v.is_empty() => v[0],
                Ok(_) => {
                    eprintln!("[hw-motion] mag_cal: no QRTR SNS service 400");
                    return;
                }
                Err(e) => {
                    eprintln!("[hw-motion] mag_cal QRTR lookup failed: {e}");
                    return;
                }
            };
            let mut txn = 1u16;
            let lookup = sns::suid_req("mag_cal", false, true);
            if let Err(e) = send_sns_req(&sock, &svc, &mut txn, &sns::SUID_LOOKUP, sns::MSG_SUID_REQ, &lookup) {
                eprintln!("[hw-motion] mag_cal SUID req failed: {e}");
                return;
            }
            let mut buf = [0u8; 4096];
            let deadline = Instant::now() + timeout;
            let mut mag_cal_suid: Option<Suid> = None;
            while Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
                let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(200));
                if let Ok(Some(pkt)) = sock.recv(&mut buf, Some(rem)) {
                    if let Some(Sns::Report { payload, .. }) = sns::parse(&buf[..pkt.len]) {
                        if let Some((_, evs)) = sns::events(payload) {
                            for ev in evs {
                                if ev.msg_id == sns::MSG_SUID_EVENT {
                                    if let Some((dt, suids)) = sns::suid_event(ev.payload) {
                                        if dt == "mag_cal" && !suids.is_empty() {
                                            mag_cal_suid = Some(suids[0]);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                if mag_cal_suid.is_some() {
                    break;
                }
            }
            let Some(suid) = mag_cal_suid else {
                eprintln!("[hw-motion] mag_cal: SUID not found on SSC");
                return;
            };
            if let Err(e) = send_sns_req(&sock, &svc, &mut txn, &suid, sns::MSG_ONCHANGE_CONFIG, &[]) {
                eprintln!("[hw-motion] mag_cal enable failed: {e}");
                return;
            }
            eprintln!("[hw-motion] mag_cal: subscribed to SSC SUID {suid} (on-change)");
            let mut unknown_logs = 0u32;
            while !stop.load(Ordering::Relaxed) {
                if let Ok(Some(pkt)) = sock.recv(&mut buf, Some(Duration::from_millis(500))) {
                    if let Some(Sns::Report { payload, .. }) = sns::parse(&buf[..pkt.len]) {
                        if let Some((ev_suid, evs)) = sns::events(payload) {
                            if ev_suid != suid {
                                continue;
                            }
                            for ev in evs {
                                if ev.msg_id == MSG_CAL_EVENT {
                                    if let Some(cal) = parse_cal_event(ev.payload) {
                                        eprintln!(
                                            "[hw-motion] mag_cal: bias=({:.2},{:.2},{:.2})uT status={} matrix={}",
                                            cal.bias[0],
                                            cal.bias[1],
                                            cal.bias[2],
                                            cal.status,
                                            cal.matrix.is_some()
                                        );
                                        if let Ok(mut g) = cal_state.lock() {
                                            *g = cal;
                                        }
                                    }
                                } else if unknown_logs < 3 {
                                    unknown_logs += 1;
                                    eprintln!(
                                        "[hw-motion] mag_cal: event msg_id={} len={}",
                                        ev.msg_id,
                                        ev.payload.len()
                                    );
                                }
                            }
                        }
                    }
                }
            }
            let _ = send_sns_req(&sock, &svc, &mut txn, &suid, sns::MSG_DISABLE, &[]);
        })
        .ok()
}

const EV_SYN: u16 = 0;
const EV_ABS: u16 = 3;
const SYN_REPORT: u16 = 0;

/// ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y, ABS_HAT1X,
/// ABS_HAT1Y (qx*1e6), ABS_HAT2X (qy*1e6), ABS_HAT2Y (qz*1e6), ABS_HAT3X (qw*1e6), ABS_HAT3Y (heading mdeg)
const AXIS_CODES: [u16; 14] = [0, 1, 2, 3, 4, 5, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17];

fn encode_virtio_ev(type_: u16, code: u16, value: i32) -> [u8; 8] {
    let mut b = [0u8; 8];
    b[0..2].copy_from_slice(&type_.to_le_bytes());
    b[2..4].copy_from_slice(&code.to_le_bytes());
    b[4..8].copy_from_slice(&value.to_le_bytes());
    b
}

/// 9-axis gyro-assisted complementary attitude filter producing Apple CoreMotion
/// `CMAttitudeReferenceFrameXMagneticNorthZVertical` quaternion `(qx, qy, qz, qw)`
/// (device -> world where World X = Magnetic North, Y = West, Z = Up) and tilt-compensated
/// magnetic heading in degrees `[0, 360)`.
struct FusionState {
    q: [f32; 4], // [qx, qy, qz, qw]
    initialized: bool,
    have_heading: bool,
    last_ts: Option<Instant>,
    last_log: Option<Instant>,
}

impl FusionState {
    fn new() -> Self {
        Self { q: [0.0, 0.0, 0.0, 1.0], initialized: false, have_heading: false, last_ts: None, last_log: None }
    }

    fn normalize_q(q: [f32; 4]) -> [f32; 4] {
        let n = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        if n > 1e-6 {
            [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        }
    }

    /// Convert rotation matrix R (rows = [North, West, Up] in device frame) -> unit quaternion [qx,qy,qz,qw].
    fn mat_to_quat(r: [[f32; 3]; 3]) -> [f32; 4] {
        let tr = r[0][0] + r[1][1] + r[2][2];
        let (qx, qy, qz, qw) = if tr > 0.0 {
            let s = (tr + 1.0).sqrt() * 2.0;
            ((r[2][1] - r[1][2]) / s, (r[0][2] - r[2][0]) / s, (r[1][0] - r[0][1]) / s, 0.25 * s)
        } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
            let s = (1.0 + r[0][0] - r[1][1] - r[2][2]).max(1e-12).sqrt() * 2.0;
            (0.25 * s, (r[0][1] + r[1][0]) / s, (r[0][2] + r[2][0]) / s, (r[2][1] - r[1][2]) / s)
        } else if r[1][1] > r[2][2] {
            let s = (1.0 + r[1][1] - r[0][0] - r[2][2]).max(1e-12).sqrt() * 2.0;
            ((r[0][1] + r[1][0]) / s, 0.25 * s, (r[1][2] + r[2][1]) / s, (r[0][2] - r[2][0]) / s)
        } else {
            let s = (1.0 + r[2][2] - r[0][0] - r[1][1]).max(1e-12).sqrt() * 2.0;
            ((r[0][2] + r[2][0]) / s, (r[1][2] + r[2][1]) / s, 0.25 * s, (r[1][0] - r[0][1]) / s)
        };
        Self::normalize_q([qx, qy, qz, qw])
    }

    /// Extract rows [North, West, Up] of R(q) (device -> world).
    fn quat_to_rows(q: [f32; 4]) -> ([f32; 3], [f32; 3], [f32; 3]) {
        let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
        let n = [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)];
        let west = [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)];
        let u = [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)];
        (n, west, u)
    }

    /// Tilt-compensated portrait heading [0, 360) deg clockwise from Magnetic North.
    fn heading_from_q(q: [f32; 4]) -> f32 {
        let (n, w, u) = Self::quat_to_rows(q);
        // Smooth blend of top edge (+Y_dev) when flat and back camera (-Z_dev) when upright.
        let wy_w = u[2].max(0.0);
        let wmz_w = u[1].max(0.0);
        let (mut nh, mut eh) =
            if wy_w + wmz_w < 0.01 { (n[1], -w[1]) } else { (n[1] * wy_w - n[2] * wmz_w, -w[1] * wy_w + w[2] * wmz_w) };
        if nh * nh + eh * eh < 1e-6 {
            nh = n[1];
            eh = -w[1];
        }
        let deg = eh.atan2(nh).to_degrees();
        if deg < 0.0 {
            deg + 360.0
        } else if deg >= 360.0 {
            deg - 360.0
        } else {
            deg
        }
    }

    /// Update attitude with latest sensor sample and return `[qx*1e6, qy*1e6, qz*1e6, qw*1e6, heading_mdeg]`.
    fn update(&mut self, m: &Motion, now: Instant) -> [i32; 5] {
        let dt = self.last_ts.map(|prev| now.duration_since(prev).as_secs_f32().clamp(0.001, 0.25)).unwrap_or(0.05);
        self.last_ts = Some(now);

        // 1. Gyro prediction: dq/dt = 0.5 * q (*) (wx, wy, wz, 0)
        if self.initialized && m.have_gyro {
            let (qx, qy, qz, qw) = (self.q[0], self.q[1], self.q[2], self.q[3]);
            let (wx, wy, wz) = (m.gyro[0], m.gyro[1], m.gyro[2]);
            let hdt = 0.5 * dt;
            let dq = [
                qw * wx + qy * wz - qz * wy,
                qw * wy - qx * wz + qz * wx,
                qw * wz + qx * wy - qy * wx,
                -qx * wx - qy * wy - qz * wz,
            ];
            self.q = Self::normalize_q([qx + dq[0] * hdt, qy + dq[1] * hdt, qz + dq[2] * hdt, qw + dq[3] * hdt]);
        }

        // 2. Accel + Mag absolute orientation measurement (device -> world: X=North, Y=West, Z=Up)
        // Android accel is reaction to gravity -> points directly along Up in device frame!
        let a_norm = (m.accel[0] * m.accel[0] + m.accel[1] * m.accel[1] + m.accel[2] * m.accel[2]).sqrt();
        if a_norm > 0.5 {
            let u = [m.accel[0] / a_norm, m.accel[1] / a_norm, m.accel[2] / a_norm];
            let mut q_meas: Option<[f32; 4]> = None;

            if m.have_mag {
                let dot_mu = m.mag[0] * u[0] + m.mag[1] * u[1] + m.mag[2] * u[2];
                let nr = [m.mag[0] - dot_mu * u[0], m.mag[1] - dot_mu * u[1], m.mag[2] - dot_mu * u[2]];
                let nn = (nr[0] * nr[0] + nr[1] * nr[1] + nr[2] * nr[2]).sqrt();
                if nn > 2.0 {
                    let n = [nr[0] / nn, nr[1] / nn, nr[2] / nn];
                    // West = Up x North
                    let w = [u[1] * n[2] - u[2] * n[1], u[2] * n[0] - u[0] * n[2], u[0] * n[1] - u[1] * n[0]];
                    q_meas = Some(Self::mat_to_quat([n, w, u]));
                    self.have_heading = true;
                }
            }

            if q_meas.is_none() {
                // Tilt-only fallback: construct orthonormal basis keeping horizontal X arbitrary
                let ref_v = if u[1].abs() < 0.9 { [0.0f32, 1.0, 0.0] } else { [1.0f32, 0.0, 0.0] };
                let dot_ru = ref_v[0] * u[0] + ref_v[1] * u[1] + ref_v[2] * u[2];
                let nr = [ref_v[0] - dot_ru * u[0], ref_v[1] - dot_ru * u[1], ref_v[2] - dot_ru * u[2]];
                let nn = (nr[0] * nr[0] + nr[1] * nr[1] + nr[2] * nr[2]).sqrt().max(1e-6);
                let n = [nr[0] / nn, nr[1] / nn, nr[2] / nn];
                let w = [u[1] * n[2] - u[2] * n[1], u[2] * n[0] - u[0] * n[2], u[0] * n[1] - u[1] * n[0]];
                q_meas = Some(Self::mat_to_quat([n, w, u]));
            }

            if let Some(mut qm) = q_meas {
                if !self.initialized || !m.have_gyro {
                    self.q = qm;
                    self.initialized = true;
                } else {
                    let dot = self.q[0] * qm[0] + self.q[1] * qm[1] + self.q[2] * qm[2] + self.q[3] * qm[3];
                    if dot < 0.0 {
                        qm = [-qm[0], -qm[1], -qm[2], -qm[3]];
                    }
                    // Complementary gain: responsive magnetic north lock without jitter (~0.25s time constant at 20 Hz)
                    let alpha = (dt / 0.25).clamp(0.04, 0.35);
                    let beta = 1.0 - alpha;
                    self.q = Self::normalize_q([
                        beta * self.q[0] + alpha * qm[0],
                        beta * self.q[1] + alpha * qm[1],
                        beta * self.q[2] + alpha * qm[2],
                        beta * self.q[3] + alpha * qm[3],
                    ]);
                }
            }
        }

        let heading_deg = if self.have_heading { Self::heading_from_q(self.q) } else { -1.0 };
        let heading_mdeg =
            if heading_deg >= 0.0 { ((heading_deg * 1000.0).round() as i32).clamp(0, 359_999) } else { -1 };

        let should_log = self.last_log.map(|t| now.duration_since(t) >= Duration::from_secs(60)).unwrap_or(true);
        if should_log && self.initialized {
            self.last_log = Some(now);
            eprintln!(
                "[hw-motion] fusion: heading={:.1} deg mag=({:.1},{:.1},{:.1})uT accel=({:.2},{:.2},{:.2}) q=({:.3},{:.3},{:.3},{:.3})",
                heading_deg,
                m.mag[0], m.mag[1], m.mag[2],
                m.accel[0], m.accel[1], m.accel[2],
                self.q[0], self.q[1], self.q[2], self.q[3],
            );
        }

        let qf = |v: f32| (v * 1_000_000.0).round().clamp(-1_000_000.0, 1_000_000.0) as i32;
        [qf(self.q[0]), qf(self.q[1]), qf(self.q[2]), qf(self.q[3]), heading_mdeg]
    }
}

pub struct MotionBridge {
    hub: Arc<Hub>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
    mag_cal_thread: Option<JoinHandle<()>>,
    prox_thread: Option<JoinHandle<()>>,
    socket_path: PathBuf,
}

impl MotionBridge {
    pub fn open_hub() -> Option<Arc<Hub>> {
        let opts = sensors::Options {
            hz: 20,
            motion: true,
            coalesce_motion: true,
            light: true,
            pressure: true,
            // Proximity is handled on its own dedicated QRTR NO_WAKEUP thread (spawn_prox_thread)
            // so Samsung TMD4914's 20-float state enum decodes accurately with zero ADSP SSR and
            // stays armed while the display is blanked so FAR wakes iOS back up.
            proximity: false,
            ..sensors::Options::default()
        };
        match Hub::open(&opts) {
            Ok(hub) => {
                eprintln!(
                    "[hw-motion] Qualcomm SSC QRTR hub open: accel={} gyro={} mag={} front_light={} baro={} prox={} hz={}",
                    hub.has(Kind::Accel),
                    hub.has(Kind::Gyro),
                    hub.has(Kind::Mag),
                    hub.has(Kind::Light),
                    hub.has(Kind::Pressure),
                    hub.has(Kind::Proximity),
                    hub.hz(),
                );
                Some(Arc::new(hub))
            }
            Err(e) => {
                eprintln!("[hw-motion] Qualcomm SSC QRTR hub unavailable: {e}");
                None
            }
        }
    }

    pub fn start(
        hub: Arc<Hub>,
        socket_path: PathBuf,
        light_cb: Option<LightFn>,
        pressure_cb: Option<PressureFn>,
        proximity_cb: Option<ProximityFn>,
        guest_ready: Arc<AtomicBool>,
    ) -> io::Result<Self> {
        let _ = fs::remove_file(&socket_path);
        let listener = UnixListener::bind(&socket_path)?;
        listener.set_nonblocking(true)?;
        eprintln!("[hw-motion] listening on {}", socket_path.display());

        let stop = Arc::new(AtomicBool::new(false));
        let client: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));

        let accept_stop = Arc::clone(&stop);
        let accept_client = Arc::clone(&client);
        let accept_thread = thread::Builder::new().name("hw-motion-acc".to_string()).spawn(move || {
            while !accept_stop.load(Ordering::Relaxed) {
                let mut pfd = libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: the pollfd memory is live and the count passed matches it.
                let ret = unsafe { libc::poll(&mut pfd, 1, 250) };
                if ret <= 0 {
                    continue;
                }
                if (pfd.revents & libc::POLLIN) != 0 {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            let _ = stream.set_nonblocking(true);
                            eprintln!("[hw-motion] crosvm virtio-input motion connected");
                            if let Ok(mut g) = accept_client.lock() {
                                *g = Some(stream);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                        Err(e) => eprintln!("[hw-motion] accept error: {e}"),
                    }
                }
            }
        })?;

        let mag_cal = Arc::new(Mutex::new(MagCal::default()));
        let mag_cal_thread =
            if hub.has(Kind::Mag) { spawn_mag_cal_thread(Arc::clone(&mag_cal), Arc::clone(&stop)) } else { None };
        let prox_thread = proximity_cb.and_then(|cb| spawn_prox_thread(cb, guest_ready, Arc::clone(&stop)));

        let motion_cb: Option<MotionFn> = if hub.has(Kind::Accel) {
            let tx_client = Arc::clone(&client);
            let last_orient = Arc::new(std::sync::atomic::AtomicI32::new(0));
            let fusion = Arc::new(Mutex::new(FusionState::new()));
            let last_sent: Arc<Mutex<Option<LastMotion>>> = Arc::new(Mutex::new(None));
            let mag_cal_cb = Arc::clone(&mag_cal);
            Some(Arc::new(move |m: &Motion| -> bool {
                let now = Instant::now();
                let mut mc = *m;
                if mc.have_mag {
                    if let Ok(cal) = mag_cal_cb.lock() {
                        mc.mag = cal.apply(mc.mag);
                    }
                }
                let fus = if let Ok(mut f) = fusion.lock() { f.update(&mc, now) } else { [0, 0, 0, 1_000_000, -1] };
                let Ok(mut guard) = tx_client.lock() else {
                    return false;
                };
                let Some(stream) = guard.as_mut() else {
                    return false;
                };
                let raw9 = sensors::axes(&mc);
                let mut values = [0i32; 14];
                values[..9].copy_from_slice(&raw9);
                values[9..14].copy_from_slice(&fus);
                // Deadband + 2 Hz idle heartbeat: when the phone is resting or held steady, skip
                // redundant virtio-input IRQs so policy0 & backboardd/locationd can sleep cleanly.
                // Any real movement, tilt, or compass turn bypasses the deadband immediately at 20 Hz.
                if let Ok(mut prev) = last_sent.lock() {
                    if let Some((ref prev_vals, prev_at)) = *prev {
                        let accel_changed = (0..3).any(|i| values[i].abs_diff(prev_vals[i]) >= 4);
                        let gyro_changed = (3..6).any(|i| values[i].abs_diff(prev_vals[i]) >= 6);
                        let mag_changed = m.have_mag && (6..9).any(|i| values[i].abs_diff(prev_vals[i]) >= 4);
                        let quat_changed = (9..13).any(|i| values[i].abs_diff(prev_vals[i]) >= 3_000);
                        let hdg_changed = values[13].abs_diff(prev_vals[13]) >= 500;
                        if !accel_changed
                            && !gyro_changed
                            && !mag_changed
                            && !quat_changed
                            && !hdg_changed
                            && now.duration_since(prev_at) < Duration::from_millis(500)
                        {
                            return true;
                        }
                    }
                    *prev = Some((values, now));
                }
                // Log orientation transitions (mirrors DroidVMVirtioInput.c motion_orientation)
                let (x, y, z) = (i64::from(values[0]), i64::from(values[1]), i64::from(values[2]));
                let along_x = 100 * x * x > 49 * (y * y + z * z);
                let along_y = 100 * y * y > 49 * (x * x + z * z);
                if along_x != along_y {
                    let orient = if along_x {
                        if x > 0 {
                            4
                        } else {
                            3
                        }
                    } else if y > 0 {
                        2
                    } else {
                        1
                    };
                    let prev = last_orient.swap(orient, Ordering::Relaxed);
                    if prev != orient {
                        let name = match orient {
                            1 => "portrait",
                            2 => "upside-down",
                            3 => "landscape-left",
                            4 => "landscape-right",
                            _ => "unknown",
                        };
                        eprintln!(
                            "[hw-motion] orientation -> {name} ({orient}) accel=({:.2},{:.2},{:.2}) axes=({},{},{})",
                            m.accel[0], m.accel[1], m.accel[2], values[0], values[1], values[2]
                        );
                    }
                }
                let mut pkt = [0u8; 120]; // up to 14 axes + SYN_REPORT = 15 * 8 bytes
                let mut idx = 0usize;
                for i in 0..14 {
                    if !m.have_mag && (6..9).contains(&i) {
                        continue;
                    }
                    pkt[idx * 8..(idx + 1) * 8].copy_from_slice(&encode_virtio_ev(EV_ABS, AXIS_CODES[i], values[i]));
                    idx += 1;
                }
                pkt[idx * 8..(idx + 1) * 8].copy_from_slice(&encode_virtio_ev(EV_SYN, SYN_REPORT, 0));
                let len = (idx + 1) * 8;
                match stream.write_all(&pkt[..len]) {
                    Ok(()) => true,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => false,
                    Err(e) => {
                        eprintln!("[hw-motion] crosvm motion client disconnected: {e}");
                        *guard = None;
                        false
                    }
                }
            }))
        } else {
            None
        };

        let ok =
            hub.start_with(Listeners { motion: motion_cb, light: light_cb, pressure: pressure_cb, proximity: None });
        if !ok {
            eprintln!("[hw-motion] warning: hub.start_with returned false");
        }

        Ok(Self { hub, stop, accept_thread: Some(accept_thread), mag_cal_thread, prox_thread, socket_path })
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.hub.close();
        if let Some(h) = self.accept_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.mag_cal_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.prox_thread.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.socket_path);
        eprintln!("[hw-motion] stopped cleanly");
    }
}
