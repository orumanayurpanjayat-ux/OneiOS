// SPDX-License-Identifier: MIT
//! camctl: tries the camera bridge on the phone without xnuhost (root; One UI may be running).
//!
//! ```text
//!   camctl [options] list                     the cameras of the back end, with the role each one gets
//!   camctl [options] inventory                read-only oneios-camera-v1 records for native profile selection
//!   camctl [options] modes                    all advertised output sizes and control modes, without capture
//!   camctl [options] probe-video              opt-in bounded probe of one metadata-limited video mode
//!   camctl [options] capture                  opens a camera, takes frames out of the ring, writes one as a PNG
//!   camctl [options] helper PATH              the same through the helper process (PATH = oneios-camera), the
//!                                             way xnuhost uses it: socket, ring descriptor, frame notes
//! options:
//!   --backend auto|ndk|hal|test   auto: ndk while system_server runs, else hal
//!   --camera WHICH                wide (default), front, ultrawide, tele3, tele5, id:<camera id>, or a list index
//!   --size WxH                    default 1280x720 (at most 4096x2160)
//!   --fps N                       default 30
//!   --frames N                    default 60
//!   probe-video                   requires --camera, --size and --fps; emits one measured inventory record
//!   --out FILE.png                default /data/local/tmp/oneios-camera-<camera>.png
//!   --nv12 FILE                   also the same frame's raw NV12
//!   --zoom RATIO                  ndk only: a zoom ratio in the request (3 or 5 on the logical rear camera picks a telephoto)
//!   -v                            the steps, the session's and device's callbacks, the first captures and every 30th
//!   -vv                           every capture callback and every picture (the diagnostic run)
//! ```
//! Exit: 0 frames arrived and the picture was written; 1 not; 2 usage.
use crate::convert::{nv12_to_rgb, png_write};
use crate::core::Core;
use crate::link::{Camera, Event};
use crate::meta::{id_hex, CamInfo, CAM_TAG_SENSOR_PIXEL_MODE, FORMAT_YUV_420_888};
use crate::proto::{
    OcFrame, Role, CAM_HELPER_PREVIEW_MAX_HEIGHT, CAM_HELPER_PREVIEW_MAX_WIDTH, OC_FACING_BACK, OC_FACING_FRONT,
    OC_MAX_CAMERAS,
};
use crate::proto::{OC_MAX_HEIGHT, OC_MAX_WIDTH};
use crate::ring::RingReader;
use crate::util::{atof, atoi, now, parse_size, set_verbose, strerror, truncate, verbose};
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// The frame notes and the stream's end, from the core's or the bridge's thread to the reading loop.
#[derive(Default)]
struct Notes {
    state: Mutex<(u64, i32)>, // notes, ended
    wake: Condvar,
}

impl Notes {
    fn note(&self) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).0 += 1;
        self.wake.notify_one();
    }

    fn end(&self, error: i32) {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).1 = error;
        self.wake.notify_one();
    }

    fn ended(&self) -> i32 {
        self.state.lock().unwrap_or_else(PoisonError::into_inner).1
    }

    /// Waits for a note newer than `*seen`, at most `ms`. False on a time-out or when the stream ended.
    fn wait(&self, seen: &mut u64, ms: u64) -> bool {
        let guard = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let (guard, _) = self
            .wake
            .wait_timeout_while(guard, Duration::from_millis(ms), |(notes, ended)| *notes == *seen && *ended == 0)
            .unwrap_or_else(PoisonError::into_inner);
        let fresh = guard.0 != *seen;
        *seen = guard.0;
        fresh
    }
}

fn facing_name(facing: i32) -> &'static str {
    match facing {
        OC_FACING_FRONT => "front",
        OC_FACING_BACK => "back ",
        _ => "other",
    }
}

fn print_camera(index: usize, c: &CamInfo) {
    let flash = if c.flash_available {
        if c.flash_max_level > 1 {
            format!("flash(1..{}) ", c.flash_max_level)
        } else {
            "flash ".into()
        }
    } else {
        String::new()
    };
    let flags = format!(
        "{}{}{}{}{}",
        if c.logical { "logical " } else { "" },
        if c.hal_buffers { "hal-buffers " } else { "" },
        flash,
        if c.parent.is_empty() { "" } else { "physical camera of id " },
        c.parent
    );
    println!(
        "{index:2}  id {:<4} {:<9} {}  {:5.2} mm (35 mm equivalent {:3.0})  sensor {}x{}  turned {:3}  {flags}",
        c.id,
        c.role.name(),
        facing_name(c.facing),
        f64::from(c.focal_mm),
        f64::from(c.equiv35),
        c.pixel_w,
        c.pixel_h,
        c.orientation
    );
    let mut line = String::from("      YUV sizes:");
    let fitting: Vec<_> =
        c.sizes.iter().filter(|(w, h)| *w <= OC_MAX_WIDTH as i32 && *h <= OC_MAX_HEIGHT as i32).collect();
    for (w, h) in fitting.iter().take(12) {
        line += &format!(" {w}x{h}");
    }
    line += &format!("{} ({} in all)\n      fps ranges:", if fitting.len() > 12 { " ..." } else { "" }, c.sizes.len());
    for (lo, hi) in &c.fps {
        line += &format!(" {lo}-{hi}");
    }
    println!("{line}");
}

/// Preserve Android enum values, including future and vendor-specific values. A dash
/// distinguishes unavailable metadata from a zero enum or a fixed-focus lens.
fn mode_records(c: &CamInfo) -> String {
    use std::collections::BTreeMap;
    use std::fmt::{Display, Write};

    fn csv(values: impl IntoIterator<Item = impl Display>) -> String {
        let mut result = String::new();
        for value in values {
            if !result.is_empty() {
                result.push(',');
            }
            let _ = write!(result, "{value}");
        }
        if result.is_empty() {
            "-".into()
        } else {
            result
        }
    }
    fn dimensions(size: Option<(i32, i32)>) -> String {
        csv(size.map(|(w, h)| format!("{w}x{h}")))
    }
    let modes = &c.modes;
    let route = format!("role={} id_hex={}", c.role.name(), id_hex(&c.id));
    let mut result = format!(
        "oneios-camera-modes-v1 {route} parent_hex={} facing={} logical={} sensor={} maximum_sensor={} capabilities={} pixel_mode_key={} aperture_key={} apertures={} focal_mm={} min_focus_d={} manual_focus={} manual_exposure={} zoom={} iso={} exposure_ns={} fps={}",
        id_hex(&c.parent), facing_name(c.facing).trim(), u8::from(c.logical),
        dimensions((c.pixel_w > 0 && c.pixel_h > 0).then_some((c.pixel_w,c.pixel_h))), dimensions(modes.maximum_pixels),
        csv(&modes.capabilities), csv(modes.has_request_key(CAM_TAG_SENSOR_PIXEL_MODE).map(u8::from)),
        csv(modes.has_request_key(0x80000).map(u8::from)), csv(&modes.apertures), csv(&modes.focal_lengths),
        csv(c.min_focus_distance), csv(c.manual_focus_supported.map(u8::from)),
        csv(c.manual_exposure_supported.map(u8::from)), csv(c.zoom_range.map(|(a,b)| format!("{a},{b}"))),
        csv(c.iso_range.map(|(a,b)| format!("{a},{b}"))), csv(c.exposure_time_range.map(|(a,b)| format!("{a},{b}"))),
        csv(c.fps.iter().map(|(lo,hi)| format!("{lo}-{hi}"))),
    );
    for (name, values) in [
        ("af", &c.af_modes),
        ("ae", &modes.ae),
        ("awb", &modes.awb),
        ("ois", &modes.ois),
        ("video_stabilization", &modes.video_stabilization),
        ("noise_reduction", &modes.noise_reduction),
        ("edge", &modes.edge),
        ("aberration", &modes.aberration),
        ("hot_pixel", &modes.hot_pixel),
        ("shading", &modes.shading),
        ("tonemap", &modes.tonemap),
        ("distortion", &modes.distortion),
    ] {
        let _ = write!(result, " {name}={}", csv(values));
    }
    for (pixel_mode, outputs) in [("default", &modes.outputs), ("maximum", &modes.maximum_outputs)] {
        let mut groups = BTreeMap::<i32, Vec<(i32, i32)>>::new();
        for &(format, w, h) in outputs {
            groups.entry(format).or_default().push((w, h));
        }
        if pixel_mode == "default" && outputs.is_empty() && !c.sizes.is_empty() {
            // Synthetic test cameras provide only the regular YUV sizes.
            groups.insert(FORMAT_YUV_420_888, c.sizes.clone());
        }
        for (code, mut sizes) in groups {
            // Camera3 reports JPEG as BLOB. The NDK may instead return AIMAGE_FORMAT_JPEG.
            let format = match code {
                FORMAT_YUV_420_888 => "yuv",
                0x21 | 0x100 => "jpeg",
                0x20 => "raw16",
                0x22 => "private",
                0x24 => "raw_opaque",
                0x25 => "raw10",
                0x26 => "raw12",
                0x36 => "p010",
                _ => "other",
            };
            sizes.sort_unstable_by_key(|&(w, h)| std::cmp::Reverse((i64::from(w) * i64::from(h), w, h)));
            sizes.dedup();
            let _ = write!(
                result,
                "\noneios-camera-streams-v1 {route} pixel_mode={pixel_mode} format={format} sizes={} code={code:#x}",
                csv(sizes.into_iter().map(|(w, h)| format!("{w}x{h}")))
            );
        }
    }
    result
}

#[derive(Default)]
struct Stats {
    frames: u64,
    missed: u64,
    first_seq: u64,
    last_seq: u64,
    first_ns: u64,
    last_ns: u64,
    first_wall: f64,
    last_wall: f64,
}

impl Stats {
    fn count(&mut self, f: &OcFrame) {
        let wall = now();
        if self.frames == 0 {
            (self.first_seq, self.first_ns, self.first_wall) = (f.sequence, f.timestamp_ns, wall);
        } else if f.sequence > self.last_seq + 1 {
            self.missed += f.sequence - self.last_seq - 1;
        }
        (self.last_seq, self.last_ns, self.last_wall) = (f.sequence, f.timestamp_ns, wall);
        self.frames += 1;
    }
}

fn report(s: &Stats, f: &OcFrame, nv12: &[u8], out: &str, raw: Option<&str>, open_seconds: f64) -> i32 {
    if s.frames == 0 {
        println!("no frame arrived");
        return 1;
    }
    // The camera's rate: frames it made (read or missed) over the sensor's own time; ours: what was read.
    let made = s.last_seq - s.first_seq;
    let sensor = if s.last_ns > s.first_ns { (s.last_ns - s.first_ns) as f64 / 1e9 } else { 0.0 };
    let wall = s.last_wall - s.first_wall;
    println!(
        "frames: {} read, {} missed by the reader; first frame {:.0} ms after the start",
        s.frames,
        s.missed,
        open_seconds * 1000.0
    );
    let mut line = if made != 0 && sensor > 0.0 {
        format!("fps: {:.2} by the sensor's time", made as f64 / sensor)
    } else {
        "fps: no sensor time".into()
    };
    if s.frames > 1 && wall > 0.0 {
        line += &format!(", {:.2} read (wall clock)", (s.frames - 1) as f64 / wall);
    }
    println!("{line}");
    let (w, h, stride) = (f.width as usize, f.height as usize, f.stride as usize);
    let sum: u64 = (0..h).map(|row| nv12[row * stride..][..w].iter().map(|&v| u64::from(v)).sum::<u64>()).sum();
    println!(
        "picture: {}x{} NV12, sequence {}, mean luma {:.1}{}",
        f.width,
        f.height,
        f.sequence,
        sum as f64 / (w as f64 * h as f64),
        if sum < (w * h * 3) as u64 { " (black: a covered lens or no light?)" } else { "" }
    );
    let mut rgb = vec![0u8; w * h * 3];
    nv12_to_rgb(nv12, w, h, stride, &mut rgb);
    if let Err(e) = png_write(out, &rgb, w, h) {
        println!("{out}: {}", xh_core::sys::error_text(&e));
        return 1;
    }
    println!("wrote {out}");
    if let Some(raw) = raw {
        let written = std::fs::File::create(raw).and_then(|mut file| file.write_all(&nv12[..f.bytes as usize]));
        if let Err(e) = written {
            println!("{raw}: {}", xh_core::sys::error_text(&e));
            return 1;
        }
        println!("wrote {raw} ({} bytes, NV12 {}x{})", f.bytes, f.width, f.height);
    }
    0
}

const USAGE: &str = "usage: camctl [--backend auto|ndk|hal|test] [--camera wide|front|ultrawide|tele3|tele5|id:ID|INDEX] [--size WxH] [--fps N]\n              [--frames N] [--out FILE.png] [--nv12 FILE] [--zoom RATIO] [-v | -vv] list | inventory | modes | probe-video | capture | helper PATH-TO-oneios-camera | torch off|1..100";

struct Options {
    backend: String,
    which: String,
    out: Option<String>,
    raw: Option<String>,
    command: String,
    helper: Option<String>,
    torch_milli: u32,
    width: i32,
    height: i32,
    fps: i32,
    frames: i32,
    zoom: f64,
    explicit_size: bool,
    explicit_fps: bool,
}

fn parse_torch_arg(v: &str) -> Option<u32> {
    if v.eq_ignore_ascii_case("off") || v == "0" {
        return Some(0);
    }
    if v.eq_ignore_ascii_case("on") {
        return Some(1000);
    }
    if let Ok(pct) = v.parse::<u32>() {
        if pct <= 100 {
            return Some(pct * 10);
        }
        if pct <= 1000 {
            return Some(pct);
        }
        return None;
    }
    let f: f64 = v.parse().ok()?;
    if (0.0..=1.0).contains(&f) {
        Some((f * 1000.0).round() as u32)
    } else {
        None
    }
}

fn options(args: &[String]) -> Option<Options> {
    let mut o = Options {
        backend: "auto".into(),
        which: "wide".into(),
        out: None,
        raw: None,
        command: String::new(),
        helper: None,
        torch_milli: 0,
        width: 1280,
        height: 720,
        fps: 30,
        frames: 60,
        zoom: 0.0,
        explicit_size: false,
        explicit_fps: false,
    };
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let v = args.get(i + 1).map(String::as_str);
        match (a, v) {
            ("-v", _) => set_verbose(if verbose() < 1 { 1 } else { 2 }),
            ("-vv", _) => set_verbose(2),
            ("--zoom", Some(v)) => {
                o.zoom = atof(v);
                i += 1;
            }
            ("--backend", Some(v)) => {
                o.backend = v.to_owned();
                i += 1;
            }
            ("--camera", Some(v)) => {
                o.which = v.to_owned();
                i += 1;
            }
            ("--size", Some(v)) if parse_size(v).is_some() => {
                (o.width, o.height) = parse_size(v).unwrap();
                o.explicit_size = true;
                i += 1;
            }
            ("--fps", Some(v)) => {
                o.fps = atoi(v);
                o.explicit_fps = true;
                i += 1;
            }
            ("--frames", Some(v)) => {
                o.frames = atoi(v);
                i += 1;
            }
            ("--out", Some(v)) => {
                o.out = Some(v.to_owned());
                i += 1;
            }
            ("--nv12", Some(v)) => {
                o.raw = Some(v.to_owned());
                i += 1;
            }
            ("list" | "inventory" | "modes" | "probe-video" | "capture", _) if o.command.is_empty() => {
                o.command = a.to_owned()
            }
            ("helper", Some(v)) if o.command.is_empty() => {
                o.command = a.to_owned();
                o.helper = Some(v.to_owned());
                i += 1;
            }
            ("torch", Some(v)) if o.command.is_empty() => {
                o.torch_milli = parse_torch_arg(v)?;
                o.command = a.to_owned();
                i += 1;
            }
            _ => return None,
        }
        i += 1;
    }
    let bad = o.command.is_empty()
        || o.zoom < 0.0
        || o.zoom > 100.0
        || o.frames < 1
        || o.fps < 1
        || o.width < 2
        || o.height < 2
        || o.width > CAM_HELPER_PREVIEW_MAX_WIDTH as i32
        || o.height > CAM_HELPER_PREVIEW_MAX_HEIGHT as i32;
    let bad_probe =
        o.command == "probe-video" && (!o.explicit_size || !o.explicit_fps || o.helper.is_some() || o.fps > 1000);
    (!bad && !bad_probe).then_some(o)
}

/// Reads frames until `frames` came, the stream ended, a wait timed out or the time is up: (stats, the last frame,
/// seconds from the start to the first frame).
fn collect(
    o: &Options,
    notes: &Notes,
    started: f64,
    picture: &mut [u8],
    mut read: impl FnMut(&mut OcFrame, &mut [u8]) -> bool,
) -> (Stats, OcFrame, f64) {
    let (mut s, mut frame, mut kept, mut first, mut seen) =
        (Stats::default(), OcFrame::default(), OcFrame::default(), 0.0, 0);
    let limit = 20.0 + f64::from(o.frames) / f64::from(o.fps) * 3.0;
    while s.frames < o.frames as u64 && notes.ended() == 0 && now() - started < limit {
        if !notes.wait(&mut seen, if s.frames != 0 { 2000 } else { 15000 }) {
            break;
        }
        if !read(&mut frame, picture) {
            continue;
        }
        if s.frames == 0 {
            first = now() - started;
        }
        s.count(&frame);
        kept = frame;
    }
    (s, kept, first)
}

/// A mode is eligible only when advertised minimum duration is slower than the requested rate.
fn metadata_contradicts_fps(camera: &CamInfo, width: i32, height: i32, fps: i32) -> bool {
    let requested_duration = 1_000_000_000i64 / i64::from(fps);
    camera
        .modes
        .video_modes
        .iter()
        .any(|&(w, h, minimum_ns)| w == width && h == height && minimum_ns > requested_duration)
}

/// Collect 60 contiguous frames within a hard wall-clock bound and retain their sensor timestamps.
fn collect_probe(
    notes: &Notes,
    reader: &RingReader,
    picture: &mut [u8],
    width: i32,
    height: i32,
) -> Result<Vec<u64>, String> {
    use std::time::Instant;

    const SAMPLE_COUNT: usize = 60;
    const DEADLINE: Duration = Duration::from_secs(15);
    const MAX_SENSOR_SPAN_NS: u64 = 5_000_000_000;
    let deadline = Instant::now() + DEADLINE;
    let mut samples = Vec::with_capacity(SAMPLE_COUNT);
    let mut last_sequence = 0;
    let mut seen = 0;

    while samples.len() < SAMPLE_COUNT {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("probe timed out before 60 frames".into());
        }
        let wait_ms = remaining.as_millis().clamp(1, 2000) as u64;
        if !notes.wait(&mut seen, wait_ms) {
            if notes.ended() != 0 {
                return Err(format!("stream ended: {}", strerror(notes.ended())));
            }
            if Instant::now() >= deadline {
                return Err("probe timed out before 60 frames".into());
            }
            continue;
        }
        let mut frame = OcFrame::default();
        let previous_sequence = last_sequence;
        match reader.read(&mut last_sequence, &mut frame, picture) {
            Ok(()) => {}
            Err(crate::ring::ReadError::Again) => continue,
            Err(error) => return Err(format!("frame ring read failed: {error:?}")),
        }
        if previous_sequence != 0 && frame.sequence != previous_sequence + 1 {
            return Err(format!("missed frames in ring: sequence {} followed {}", previous_sequence, frame.sequence));
        }
        if frame.width != width as u32 || frame.height != height as u32 {
            return Err(format!("returned {}x{}, requested {width}x{height}", frame.width, frame.height));
        }
        if samples.last().is_some_and(|&previous| frame.timestamp_ns <= previous) {
            return Err("sensor timestamps are not strictly increasing".into());
        }
        if let Some(&first) = samples.first() {
            if frame.timestamp_ns.saturating_sub(first) > MAX_SENSOR_SPAN_NS {
                return Err("60 sensor timestamps span more than 5 seconds".into());
            }
        }
        samples.push(frame.timestamp_ns);
    }
    Ok(samples)
}

fn valid_probe_samples(timestamps: &[u64], fps: i32) -> bool {
    if !(60..=120).contains(&timestamps.len()) || fps <= 0 {
        return false;
    }
    let target_interval = 1_000_000_000u64.div_ceil(fps as u64);
    let max_interval = target_interval + target_interval / 2;
    if timestamps.windows(2).any(|pair| pair[1] <= pair[0] || pair[1] - pair[0] > max_interval) {
        return false;
    }
    let elapsed = timestamps[timestamps.len() - 1] - timestamps[0];
    u128::from(timestamps.len() as u64 - 1) * 1_000_000_000u128 * 100 >= u128::from(elapsed) * fps as u128 * 95
}

fn measured_inventory_line(camera: &CamInfo, width: i32, height: i32, fps: i32, timestamps: &[u64]) -> Option<String> {
    use std::fmt::Write;

    if !valid_probe_samples(timestamps, fps) {
        return None;
    }
    let mut line = camera.inventory_line()?;
    let _ = write!(
        line,
        r#" measuredVideoModes=[{{"requestedWidth":{width},"requestedHeight":{height},"width":{width},"height":{height},"fps":{fps},"frameTimestampsNs":["#
    );
    for (index, timestamp) in timestamps.iter().enumerate() {
        if index != 0 {
            line.push(',');
        }
        let _ = write!(line, "{timestamp}");
    }
    line.push_str(r#"],"missedFrames":0}]"#);
    Some(line)
}

fn helper_command(o: &Options, out: &str, picture: &mut [u8]) -> i32 {
    // As xnuhost does it: the helper process, its socket, the ring it passes.
    if verbose() != 0 {
        // the helper prints what camctl would
        std::env::set_var("ONEIOS_CAMERA_VERBOSE", if verbose() > 1 { "2" } else { "1" });
    }
    let Some(camera) = Camera::helper(o.helper.as_deref().unwrap(), Some(&o.backend)) else { return 1 };
    let notes = Arc::new(Notes::default());
    let n = Arc::clone(&notes);
    camera.listen(Some(Arc::new(move |event| match event {
        Event::Frame => n.note(),
        Event::StillFrame(_) => {}
        Event::State(status) if status != 0 => n.end(status),
        Event::State(_) => {}
    })));
    let list = camera.list(OC_MAX_CAMERAS as usize, Duration::from_millis(15000));
    println!("helper: {} cameras", list.len());
    for c in &list {
        println!(
            "  {:<9} {}  up to {}x{} at {} fps, {} mm equivalent, turned {}",
            Role::name_of(c.role),
            if c.facing == OC_FACING_FRONT as u32 { "front" } else { "back " },
            c.max_width,
            c.max_height,
            c.max_fps,
            c.equiv35_mm,
            c.orientation
        );
    }
    let role = Role::from_name(&o.which);
    if role == Role::None {
        println!("helper: --camera takes a role here (wide, front, ultrawide, tele3, tele5)");
        return 2;
    }
    let started = now();
    if let Err(e) = camera.start(role as u32, o.width as u32, o.height as u32, o.fps as u32) {
        println!("helper: start: {}", strerror(e));
        return 1;
    }
    let (s, kept, first) = collect(o, &notes, started, picture, |f, p| camera.frame(f, p).is_ok());
    if notes.ended() != 0 {
        println!("helper: the stream ended: {}", strerror(notes.ended()));
    }
    let _ = camera.stop();
    report(&s, &kept, picture, out, o.raw.as_deref(), first)
}

fn core_command(o: &Options, out: &str, picture: &mut [u8]) -> i32 {
    let notes = Arc::new(Notes::default());
    let (n, e) = (Arc::clone(&notes), Arc::clone(&notes));
    let mut core =
        match Core::new(Some(&o.backend), Some(Box::new(move |_| n.note())), Some(Box::new(move |err| e.end(err)))) {
            Ok(core) => core,
            Err(err) => {
                println!("{}: no camera list: {}", o.backend, strerror(err));
                return 1;
            }
        };
    if let Err(err) = core.list() {
        println!("{}: no camera list: {}", core.backend_name(), strerror(err));
        return 1;
    }
    if o.command == "probe-video" {
        if core.backend_name() != "ndk" {
            eprintln!("probe-video requires the NDK backend to verify sensor-origin timestamps");
            return 1;
        }
        let Some(index) = core.find(&o.which) else {
            eprintln!("probe-video: no camera '{}'", o.which);
            return 1;
        };
        let camera = core.cameras()[index].clone();
        if !metadata_contradicts_fps(&camera, o.width, o.height, o.fps) {
            eprintln!(
                "probe-video: {}x{} at {} fps is not contradicted by advertised minimum frame duration",
                o.width, o.height, o.fps
            );
            return 1;
        }
        let reader = match core.ring_fd().and_then(RingReader::attach) {
            Ok(reader) => reader,
            Err(err) => {
                println!("ring: {}", xh_core::sys::error_text(&err));
                return 1;
            }
        };
        if let Err(err) = core.start(index, o.width, o.height, o.fps) {
            println!("{}: camera {} did not start: {}", core.backend_name(), camera.id, strerror(err));
            return 1;
        }
        let result = collect_probe(&notes, &reader, picture, o.width, o.height);
        core.stop();
        match result {
            Ok(timestamps) => match measured_inventory_line(&camera, o.width, o.height, o.fps, &timestamps) {
                Some(line) => {
                    println!("{line}");
                    return 0;
                }
                None => {
                    println!("probe-video: measured sample could not be represented");
                    return 1;
                }
            },
            Err(error) => {
                println!("probe-video: {error}");
                return 1;
            }
        }
    }

    println!("back end: {}, {} cameras", core.backend_name(), core.cameras().len());
    if o.command == "list" {
        for (i, c) in core.cameras().iter().enumerate() {
            print_camera(i, c);
        }
        return if core.cameras().is_empty() { 1 } else { 0 };
    }
    if o.command == "torch" {
        let role = Role::from_name(&o.which) as u32;
        return match core.set_torch(role, o.torch_milli) {
            Ok(()) => {
                println!("torch: {} ({}/1000)", if o.torch_milli == 0 { "off" } else { "on" }, o.torch_milli);
                // Keep the requested state on exit when turning torch on via CLI? Core::drop turns off
                // automatically on session exit; for manual `camctl torch on` testing we leave the LED
                // alone only while held — or for safety, keep Core::drop's clean turn-off after printing.
                0
            }
            Err(err) => {
                println!("torch failed: {}", strerror(err));
                1
            }
        };
    }
    let Some(index) = core.find(&o.which) else {
        println!("no camera '{}' (camctl list shows them)", o.which);
        return 1;
    };
    // The reader's own mapping of the ring, as xnuhost has it.
    let reader = match core.ring_fd().and_then(RingReader::attach) {
        Ok(reader) => reader,
        Err(err) => {
            println!("ring: {}", xh_core::sys::error_text(&err));
            return 1;
        }
    };
    let mut last = 0;
    let started = now();
    if let Err(err) = core.start(index, o.width, o.height, o.fps) {
        println!("{}: camera {} did not start: {}", core.backend_name(), core.cameras()[index].id, strerror(err));
        return 1;
    }
    let (s, kept, first) = collect(o, &notes, started, picture, |f, p| reader.read(&mut last, f, p).is_ok());
    if notes.ended() != 0 {
        println!("{}: the stream ended: {}", core.backend_name(), strerror(notes.ended()));
    }
    core.stop();
    let c = &core.cameras()[index];
    println!(
        "camera: id {} ({}), asked {}x{} at {} fps, got {}x{} at {} fps",
        c.id,
        c.role.name(),
        o.width,
        o.height,
        o.fps,
        core.width(),
        core.height(),
        core.fps()
    );
    report(&s, &kept, picture, out, o.raw.as_deref(), first)
}

/// camctl's main: its exit code.
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().collect();
    let Some(o) = options(&args) else {
        eprintln!("{USAGE}");
        return 2;
    };
    if matches!(o.command.as_str(), "inventory" | "modes") {
        let cameras = match crate::core::inventory(&o.backend) {
            Ok(cameras) => cameras,
            Err(e) => {
                eprintln!("{}: no inventory: {}", o.backend, strerror(e));
                return 1;
            }
        };
        if o.command == "modes" {
            for camera in &cameras {
                println!("{}", mode_records(camera));
            }
            return i32::from(cameras.is_empty());
        }
        let mut emitted = false;
        for line in cameras.iter().filter_map(CamInfo::inventory_line) {
            println!("{line}");
            emitted = true;
        }
        return i32::from(!emitted);
    }
    let name = o.which.strip_prefix("id:").unwrap_or(&o.which);
    let default_out = truncate(&format!("/data/local/tmp/oneios-camera-{name}.png"), 127).to_owned();
    let out = o.out.clone().unwrap_or(default_out);
    let system_server_status = format!(
        "system_server: {}",
        if crate::core::system_server_running() {
            "running (One UI's framework is up)"
        } else {
            "not running (a session, or the framework is stopped)"
        }
    );
    if o.command == "probe-video" {
        eprintln!("{system_server_status}");
    } else {
        println!("{system_server_status}");
    }
    let mut picture = vec![0u8; (o.width as usize) * (o.height as usize) * 3 / 2];
    #[cfg(target_os = "android")]
    crate::backend_ndk::set_zoom(o.zoom as f32);
    if o.command == "helper" {
        helper_command(&o, &out, &mut picture)
    } else {
        core_command(&o, &out, &mut picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> Vec<String> {
        std::iter::once("camctl").chain(line.split_whitespace()).map(String::from).collect()
    }

    #[test]
    fn command_lines() {
        assert_eq!(options(&args("--backend hal modes")).unwrap().command, "modes");
        assert!(options(&args("--camera wide probe-video")).is_none());
        assert!(options(&args("--camera wide --size 3840x2160 probe-video")).is_none());
        assert!(options(&args("--camera wide --size 3840x2160 --fps 60 probe-video")).is_some());
        assert!(options(&args("probe-video")).is_none());
        assert!(options(&args("modes capture")).is_none());
        let uhd = options(&args("--camera wide --size 3840x2160 --fps 60 --frames 5 capture")).unwrap();
        assert_eq!((uhd.width, uhd.height, uhd.fps), (3840, 2160, 60));
        assert!(options(&args("--size 4098x2160 capture")).is_none());
        let o = options(&args("--camera front --size 640x480 --fps 60 --frames 5 capture")).unwrap();
        assert!(o.which == "front" && o.width == 640 && o.height == 480 && o.fps == 60 && o.frames == 5);
        assert_eq!(o.command, "capture");
        let o = options(&args("helper /bin/oneios-camera --zoom 3")).unwrap();
        assert!(o.helper.as_deref() == Some("/bin/oneios-camera") && o.zoom == 3.0);
        let o = options(&args("torch 50")).unwrap();
        assert!(o.command == "torch" && o.torch_milli == 500);
        let o = options(&args("torch off")).unwrap();
        assert!(o.command == "torch" && o.torch_milli == 0);
        let o = options(&args("torch on")).unwrap();
        assert!(o.command == "torch" && o.torch_milli == 1000);
        assert!(options(&args("torch 1500")).is_none());
        assert!(options(&args("")).is_none());
        assert!(options(&args("--size 4000x3000 capture")).is_none());
        assert!(options(&args("--size big capture")).is_none());
        assert!(options(&args("list capture")).is_none());
        assert!(options(&args("--frames 0 list")).is_none());
    }

    #[test]
    fn probe_requires_metadata_contradiction_and_emits_sensor_samples() {
        use crate::meta::CamInfo;
        let mut camera = CamInfo::named("0", "0");
        camera.role = Role::Wide;
        camera.facing = OC_FACING_BACK;
        camera.modes.video_modes = vec![(3840, 2160, 33_333_333)];
        assert!(metadata_contradicts_fps(&camera, 3840, 2160, 60));
        assert!(!metadata_contradicts_fps(&camera, 3840, 2160, 30));
        let line =
            measured_inventory_line(&camera, 3840, 2160, 60, &(1..=60).map(|n| n * 16_666_667).collect::<Vec<_>>())
                .unwrap();
        assert!(line.starts_with("oneios-camera-v1 role=wide "));
        assert!(line.contains(r#"measuredVideoModes=[{"requestedWidth":3840,"requestedHeight":2160,"width":3840,"height":2160,"fps":60,"frameTimestampsNs":["#));
        assert!(line.ends_with(r#""missedFrames":0}]"#));
        assert_eq!(line.matches("frameTimestampsNs").count(), 1);
        assert!(measured_inventory_line(&camera, 3840, 2160, 60, &[1, 1]).is_none());
        assert!(!valid_probe_samples(&(1..=60).map(|n| n * 33_333_333).collect::<Vec<_>>(), 60));
        assert!(valid_probe_samples(&(1..=60).map(|n| n * 16_666_667).collect::<Vec<_>>(), 60));
    }

    #[test]
    fn modes_separate_pixel_modes_and_keep_all_output_sizes() {
        use crate::meta::{tests::Builder, *};
        let mut camera = CamInfo::named("7", "0");
        camera.role = Role::Tele5;
        let m = Builder::new()
            .bytes(CAM_TAG_LENS_FACING, &[1])
            .i32s(
                CAM_TAG_STREAM_CONFIGURATIONS,
                &[
                    0x23, 1920, 1080, 0, 0x23, 8160, 6120, 0, 0x23, 1920, 1080, 0, 0x23, 240, 320, 1, 0x21, 8160, 6120,
                    0, 0x25, -1, 1, 0, 0x26, 123, 456,
                ],
            )
            .i32s(CAM_TAG_STREAM_CONFIGURATIONS_MAXIMUM_RESOLUTION, &[0x20, 16320, 12240, 0, 0x23, 16320, 12240, 0])
            .i32s(CAM_TAG_PIXEL_ARRAY_SIZE_MAXIMUM_RESOLUTION, &[16320, 12240])
            .bytes(CAM_TAG_CAPABILITIES, &[1, 3, 16])
            .i32s(CAM_TAG_AVAILABLE_REQUEST_KEYS, &[CAM_TAG_SENSOR_PIXEL_MODE as i32])
            .f32s(CAM_TAG_LENS_APERTURES, &[3.4, 4.0, f32::NAN])
            .bytes(CAM_TAG_AF_AVAILABLE_MODES, &[0, 1, 4])
            .bytes(0xa0002, &[0, 1, 2])
            .bytes(0x30002, &[0, 2])
            .bytes(0x00004, &[1, 2])
            .bytes(0x60001, &[1])
            .bytes(0x100002, &[0, 1, 2])
            .bytes(0x130005, &[0, 1, 2, 3])
            .finish();
        camera.read(&m[..]);
        let report = mode_records(&camera);
        assert!(report.starts_with("oneios-camera-modes-v1 role=tele5 id_hex=37 parent_hex=30 "));
        assert!(report.contains(
            "maximum_sensor=16320x12240 capabilities=1,3,16 pixel_mode_key=1 aperture_key=0 apertures=3.4,4"
        ));
        assert!(report.contains("af=0,1,4 ae=-"));
        assert!(
            report.contains("noise_reduction=0,1,2 edge=0,2 aberration=1,2 hot_pixel=1 shading=0,1,2 tonemap=0,1,2,3")
        );
        assert!(report.contains("pixel_mode=default format=yuv sizes=8160x6120,1920x1080 code=0x23"));
        assert!(report.contains("pixel_mode=default format=jpeg sizes=8160x6120"));
        assert!(report.contains("pixel_mode=maximum format=raw16 sizes=16320x12240"));
        assert!(report.contains("pixel_mode=maximum format=yuv sizes=16320x12240"));
        assert_eq!(report.lines().count(), 5);
        assert!(!camera.sizes.contains(&(16320, 12240)));
        assert!(camera.inventory_line().unwrap().contains("still_w=1920 still_h=1080"));
        camera.read(&[][..]);
        assert_eq!(camera.modes, CameraModes::default());
        assert_eq!(mode_records(&camera).lines().count(), 1);
    }
}
