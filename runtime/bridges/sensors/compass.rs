// SPDX-License-Identifier: Apache-2.0
//! The compass's device motion: attitude with its x axis to magnetic north, from the hub's accelerometer, gyroscope
//! and magnetometer, with the magnetometer calibration the hub itself keeps (`mag_cal`). Upstream iDroid (#3721)
//! gets the same from Android's rotation vector, which a OneiOS session does not have.

use super::pb;
use super::Motion;

pub(crate) const MSG_CAL_EVENT: u32 = 1022; // SNS_CAL_MSGID_SNS_CAL_EVENT

/// The hub's magnetometer calibration: `(raw - bias) * scale`, then the soft-iron matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MagCal {
    pub bias: [f32; 3],
    pub scale: [f32; 3],
    pub matrix: Option<[f32; 9]>,
    /// SNS_STD_SENSOR_SAMPLE_STATUS: 0 unreliable, 1 low, 2 medium, 3 high (Android's accuracy)
    pub status: u32,
    pub valid: bool,
}

impl Default for MagCal {
    fn default() -> Self {
        Self { bias: [0.0; 3], scale: [1.0; 3], matrix: None, status: 0, valid: false }
    }
}

impl MagCal {
    pub fn apply(&self, raw: [f32; 3]) -> [f32; 3] {
        if !self.valid {
            return raw;
        }
        let d = [
            (raw[0] - self.bias[0]) * self.scale[0],
            (raw[1] - self.bias[1]) * self.scale[1],
            (raw[2] - self.bias[2]) * self.scale[2],
        ];
        if let Some(m) = self.matrix {
            [
                m[0] * d[0] + m[1] * d[1] + m[2] * d[2],
                m[3] * d[0] + m[4] * d[1] + m[5] * d[2],
                m[6] * d[0] + m[7] * d[1] + m[8] * d[2],
            ]
        } else {
            d
        }
    }
}

pub(crate) fn parse_cal_event(p: &[u8]) -> Option<MagCal> {
    let mut bias = Vec::new();
    let mut scale = Vec::new();
    let mut matrix = Vec::new();
    let mut status = 0u32;
    for f in pb::fields(p)? {
        match (f.num, f.wire) {
            (1, pb::FIXED32 | pb::LEN) => pb::floats(&f, &mut bias, 3),
            (2, pb::FIXED32 | pb::LEN) => pb::floats(&f, &mut scale, 3),
            (3, pb::FIXED32 | pb::LEN) => pb::floats(&f, &mut matrix, 9),
            (4, pb::VARINT) => status = f.v as u32,
            _ => {}
        }
    }
    if bias.len() < 3 || !bias[..3].iter().all(|v| v.is_finite()) {
        return None;
    }
    let sc = if scale.len() >= 3 && scale[..3].iter().all(|v| v.is_finite() && *v > 0.01 && *v < 100.0) {
        [scale[0], scale[1], scale[2]]
    } else {
        [1.0; 3]
    };
    let mat = if matrix.len() == 9 && matrix.iter().all(|v| v.is_finite()) {
        let mut arr = [0.0f32; 9];
        arr.copy_from_slice(&matrix);
        // Guard against degenerate zero matrix
        let trace = arr[0].abs() + arr[4].abs() + arr[8].abs();
        if trace > 0.1 {
            Some(arr)
        } else {
            None
        }
    } else {
        None
    };
    Some(MagCal { bias: [bias[0], bias[1], bias[2]], scale: sc, matrix: mat, status, valid: true })
}

/// iOS's compass calibration level (0: no heading, 2 low, 4 medium, 5 high) and the heading's accuracy in degrees,
/// from the hub's status of its calibration. A magnetometer the hub has not calibrated gives no heading.
pub fn calibration(cal: Option<&MagCal>) -> Option<(u32, f32)> {
    match cal.filter(|c| c.valid)?.status {
        0 => None,
        1 => Some((2, 25.0)),
        2 => Some((4, 15.0)),
        _ => Some((5, 10.0)),
    }
}

/// One sample: what iOS's compass service reports, but for the level's encoding.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CompassSample {
    /// Body to world (x magnetic north, y west, z up): x, y, z, w
    pub attitude: [f32; 4],
    /// rad/s; zero with `gyro` false
    pub rotation_rate: [f32; 3],
    /// g, in iOS's sign, without gravity
    pub user_acceleration: [f32; 3],
    /// microtesla: the field as measured, and the part of it that is the phone's own
    pub mag_raw: [f32; 3],
    pub mag_bias: [f32; 3],
    /// Degrees clockwise from magnetic north, [0, 360)
    pub heading_deg: f32,
    pub heading_accuracy_deg: f32,
    pub level: u32,
    pub gyro: bool,
}

type Quat = [f32; 4];

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The unit vector along `v`, if it is at least `least` long (and finite).
fn unit(v: [f32; 3], least: f32) -> Option<[f32; 3]> {
    let n = dot(v, v).sqrt();
    (n.is_finite() && n >= least).then(|| v.map(|c| c / n))
}

fn normalize(q: Quat) -> Quat {
    let n = q.iter().map(|c| c * c).sum::<f32>().sqrt();
    if n.is_finite() && n > 1e-6 {
        q.map(|c| c / n)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// The quaternion of a rotation matrix given by its rows (north, west, up in body axes).
fn quat_of_rows(r: [[f32; 3]; 3]) -> Quat {
    let trace = r[0][0] + r[1][1] + r[2][2];
    let root = |v: f32| v.max(1e-12).sqrt() * 2.0;
    normalize(if trace > 0.0 {
        let s = root(trace + 1.0);
        [(r[2][1] - r[1][2]) / s, (r[0][2] - r[2][0]) / s, (r[1][0] - r[0][1]) / s, 0.25 * s]
    } else if r[0][0] > r[1][1] && r[0][0] > r[2][2] {
        let s = root(1.0 + r[0][0] - r[1][1] - r[2][2]);
        [0.25 * s, (r[0][1] + r[1][0]) / s, (r[0][2] + r[2][0]) / s, (r[2][1] - r[1][2]) / s]
    } else if r[1][1] > r[2][2] {
        let s = root(1.0 + r[1][1] - r[0][0] - r[2][2]);
        [(r[0][1] + r[1][0]) / s, 0.25 * s, (r[1][2] + r[2][1]) / s, (r[0][2] - r[2][0]) / s]
    } else {
        let s = root(1.0 + r[2][2] - r[0][0] - r[1][1]);
        [(r[0][2] + r[2][0]) / s, (r[1][2] + r[2][1]) / s, 0.25 * s, (r[1][0] - r[0][1]) / s]
    })
}

/// The rows (north, west, up in body axes) of a body-to-world quaternion.
fn rows_of_quat([x, y, z, w]: Quat) -> [[f32; 3]; 3] {
    [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ]
}

/// The heading of an attitude, in degrees clockwise from north, [0, 360): where the screen's top points, and above
/// about 45 degrees of tilt more and more where the back camera looks, so that an upright phone has one too.
pub fn heading(q: Quat) -> f32 {
    let [north, west, up] = rows_of_quat(q);
    let (mut n, mut e) = (north[1], -west[1]);
    if up[1].abs() > 0.7 {
        let t = ((up[1].abs() - 0.7) / 0.25).min(1.0);
        // The screen's normal: away from the back camera, so turned round when the top is up.
        let side = if up[1] > 0.0 { -t } else { t };
        n = (1.0 - t) * n + side * north[2];
        e = (1.0 - t) * e - side * west[2];
    }
    if n.hypot(e) < 1e-5 {
        return 0.0;
    }
    let deg = e.atan2(n).to_degrees();
    let deg = if deg < 0.0 { deg + 360.0 } else { deg };
    if deg >= 360.0 {
        0.0
    } else {
        deg
    }
}

/// The attitude between samples: the gyroscope turns it, gravity and the calibrated field pull it back.
#[derive(Default)]
pub struct CompassFusion {
    q: Option<Quat>,
    last_ns: u64,
}

impl CompassFusion {
    /// How fast the measured attitude wins over the gyroscope's.
    const TIME_CONSTANT_SECS: f32 = 0.25;
    /// A gap after which the attitude starts anew.
    const MAX_GAP_NS: u64 = 500_000_000;

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// The attitude gravity and the field alone give. None in free fall, or where the field points straight down.
    fn measured(accel: [f32; 3], mag: [f32; 3]) -> Option<Quat> {
        let up = unit(accel, 0.5)?;
        let along = dot(mag, up);
        let north = unit([mag[0] - along * up[0], mag[1] - along * up[1], mag[2] - along * up[2]], 2.0)?;
        Some(quat_of_rows([north, cross(up, north), up]))
    }

    /// The sample of one hub reading, or None while there is no heading to give.
    pub fn update(&mut self, m: &Motion, now_ns: u64) -> Option<CompassSample> {
        let level = calibration(m.mag_cal.as_ref()).filter(|_| m.have_mag);
        let finite = |v: &[f32; 3]| v.iter().all(|c| c.is_finite());
        let (Some((level, accuracy)), Some(cal)) = (level, m.mag_cal) else {
            self.reset();
            return None;
        };
        if !finite(&m.accel) || !finite(&m.mag) {
            return None;
        }
        let gyro = m.have_gyro && finite(&m.gyro);
        let rate = if gyro { m.gyro } else { [0.0; 3] };
        let measured = Self::measured(m.accel, cal.apply(m.mag));
        let gap = now_ns.saturating_sub(self.last_ns);
        let held = self.q.filter(|_| gyro && gap <= Self::MAX_GAP_NS);
        let q = match (held, measured) {
            (Some([x, y, z, w]), measured) => {
                let dt = gap as f32 * 1e-9;
                let h = 0.5 * dt;
                let turned = normalize([
                    x + h * (w * rate[0] + y * rate[2] - z * rate[1]),
                    y + h * (w * rate[1] - x * rate[2] + z * rate[0]),
                    z + h * (w * rate[2] + x * rate[1] - y * rate[0]),
                    w + h * (-x * rate[0] - y * rate[1] - z * rate[2]),
                ]);
                match measured {
                    Some(to) => {
                        let alpha = (dt / Self::TIME_CONSTANT_SECS).min(0.35);
                        let same = turned.iter().zip(&to).map(|(a, b)| a * b).sum::<f32>();
                        let sign = if same < 0.0 { -1.0 } else { 1.0 };
                        normalize(std::array::from_fn(|i| (1.0 - alpha) * turned[i] + alpha * sign * to[i]))
                    }
                    None => turned,
                }
            }
            (None, Some(to)) => to,
            (None, None) => return None,
        };
        self.q = Some(q);
        self.last_ns = now_ns;
        let up = rows_of_quat(q)[2];
        Some(CompassSample {
            attitude: q,
            rotation_rate: rate,
            user_acceleration: std::array::from_fn(|i| up[i] - m.accel[i] / super::STANDARD_GRAVITY),
            mag_raw: m.mag,
            mag_bias: cal.bias,
            heading_deg: heading(q),
            heading_accuracy_deg: accuracy,
            level,
            gyro,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: f32 = super::super::STANDARD_GRAVITY;
    /// The field at middle latitudes: 20 uT to the north, 40 uT down.
    const FIELD_NORTH: f32 = 20.0;
    const FIELD_DOWN: f32 = 40.0;

    fn cal(status: u32, bias: [f32; 3]) -> MagCal {
        MagCal { bias, status, valid: true, ..MagCal::default() }
    }

    /// The reading of a phone at rest whose axes point to these world directions (east, north, up).
    fn at_rest(axes: [[f32; 3]; 3], bias: [f32; 3]) -> Motion {
        let field = [0.0, FIELD_NORTH, -FIELD_DOWN];
        Motion {
            accel: axes.map(|a| a[2] * G),
            mag: std::array::from_fn(|i| dot(axes[i], field) + bias[i]),
            have_gyro: true,
            have_mag: true,
            mag_cal: Some(cal(3, bias)),
            ..Motion::default()
        }
    }

    /// Flat on a table, its top `deg` clockwise from north.
    fn flat(deg: f32) -> [[f32; 3]; 3] {
        let (s, c) = deg.to_radians().sin_cos();
        [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]]
    }

    fn apart(a: f32, b: f32) -> f32 {
        let d = (a - b).rem_euclid(360.0);
        d.min(360.0 - d)
    }

    #[test]
    fn a_flat_phone_points_where_its_top_does() {
        for deg in [0.0, 45.0, 90.0, 180.0, 270.0, 359.0] {
            let s = CompassFusion::default().update(&at_rest(flat(deg), [0.0; 3]), 1).unwrap();
            assert!(apart(s.heading_deg, deg) < 0.1, "{deg}: {}", s.heading_deg);
            assert!((0.0..360.0).contains(&s.heading_deg));
            assert!(s.user_acceleration.iter().all(|v| v.abs() < 1e-4), "at rest: {:?}", s.user_acceleration);
            assert_eq!((s.level, s.heading_accuracy_deg, s.gyro), (5, 10.0, true));
        }
    }

    #[test]
    fn the_top_to_the_north_is_a_quarter_turn_from_the_reference() {
        // The world's x is north, and the screen's x points east: a turn by -90 degrees about the vertical. That is
        // upstream's conversion of Android's identity attitude.
        let s = CompassFusion::default().update(&at_rest(flat(0.0), [0.0; 3]), 1).unwrap();
        let r = std::f32::consts::FRAC_1_SQRT_2;
        let sign = s.attitude[3].signum();
        for (got, want) in s.attitude.iter().zip([0.0, 0.0, -r, r]) {
            assert!((got * sign - want).abs() < 1e-4, "{:?}", s.attitude);
        }
    }

    #[test]
    fn an_upright_phone_points_where_its_back_camera_looks() {
        // The screen faces west: the camera looks east.
        let upright = [[0.0, -1.0, 0.0], [0.0, 0.0, 1.0], [-1.0, 0.0, 0.0]];
        let s = CompassFusion::default().update(&at_rest(upright, [0.0; 3]), 1).unwrap();
        assert!(apart(s.heading_deg, 90.0) < 0.1, "{}", s.heading_deg);
        // Upside down, the screen still to the west.
        let hanging = [[0.0, 1.0, 0.0], [0.0, 0.0, -1.0], [-1.0, 0.0, 0.0]];
        let s = CompassFusion::default().update(&at_rest(hanging, [0.0; 3]), 1).unwrap();
        assert!(apart(s.heading_deg, 270.0) < 0.1, "{}", s.heading_deg);
    }

    #[test]
    fn the_phones_own_field_is_taken_out() {
        let bias = [120.0, -80.0, 35.0];
        let s = CompassFusion::default().update(&at_rest(flat(30.0), bias), 1).unwrap();
        assert!(apart(s.heading_deg, 30.0) < 0.1, "{}", s.heading_deg);
        assert_eq!(s.mag_bias, bias);
        assert!((s.mag_raw[0] - bias[0]).abs() > 5.0, "the raw field is reported as measured");
    }

    #[test]
    fn no_heading_without_a_calibration() {
        let good = at_rest(flat(0.0), [0.0; 3]);
        let mut f = CompassFusion::default();
        assert!(f.update(&Motion { mag_cal: None, ..good }, 1).is_none());
        assert!(f.update(&Motion { mag_cal: Some(cal(0, [0.0; 3])), ..good }, 2).is_none());
        assert!(f.update(&Motion { have_mag: false, ..good }, 3).is_none());
        assert_eq!(calibration(Some(&cal(1, [0.0; 3]))), Some((2, 25.0)));
        assert_eq!(calibration(Some(&cal(2, [0.0; 3]))), Some((4, 15.0)));
        assert!(f.update(&good, 4).is_some());
    }

    #[test]
    fn the_gyroscope_turns_the_attitude_and_the_field_holds_it() {
        let mut f = CompassFusion::default();
        let step = 20_000_000u64;
        let rate = 90f32.to_radians();
        let mut at = 1u64;
        f.update(&at_rest(flat(0.0), [0.0; 3]), at).unwrap();
        // A clockwise turn of 90 degrees in a second: negative about the screen's normal.
        let mut last = 0.0;
        for i in 1..=50 {
            at += step;
            let mut m = at_rest(flat(90.0 * i as f32 / 50.0), [0.0; 3]);
            m.gyro = [0.0, 0.0, -rate];
            last = f.update(&m, at).unwrap().heading_deg;
            assert!(apart(last, 90.0 * i as f32 / 50.0) < 1.0, "step {i}: {last}");
        }
        // A gyroscope that drifts while the phone lies still does not carry the heading away.
        for _ in 0..500 {
            at += step;
            let mut m = at_rest(flat(90.0), [0.0; 3]);
            m.gyro = [0.0, 0.0, 0.02];
            last = f.update(&m, at).unwrap().heading_deg;
        }
        assert!(apart(last, 90.0) < 1.0, "{last}");
    }
}
