// SPDX-License-Identifier: MIT
//! The `ikernel-*` settings, the ikernel command line made from them, and the start line that says what iOS gets.
//!
//! The owner's rule for this mode (2026-12-12): iOS gets the whole phone, as OneOS's Android GSI does. No guest RAM
//! block, no `ram=`/`ram-percent=`/`memory.max`, no lock, no prefault, no task trim, no pressure valve; every CPU,
//! no cpuset, no uclamp ceiling, no `clocks-top`; no GPU level caps. [`Resources`] is what the session applies and
//! the `ikernel: cpus=...` line the phone run is checked by.

use std::collections::BTreeSet;

/// The panel link's default port (iDroid's).
pub const DEFAULT_PANEL_PORT: u16 = 27042;
/// The S24 Ultra's panel density (1440 x 3120 on 6.8 inches).
pub const DEFAULT_PPI: u32 = 505;
/// Default macOS desktop density on landscape phones (2x HiDPI on 2560x1182 -> 1280x591 logical desktop).
pub const DEFAULT_MACOS_PPI: u32 = 416;
/// Maximum default macOS desktop width on landscape phones (preserving physical aspect ratio, matching iDroid).
pub const DEFAULT_MACOS_MAX_WIDTH: u32 = 2560;
/// The first program: iOS's / macOS's launchd.
pub const DEFAULT_PROGRAM: &str = "/sbin/launchd";
/// The GPU host's socket (abstract namespace) when one runs.
pub const GPU_SOCKET: &str = "@oneios-ikernel-gpu";

/// macOS WindowServer / CoreAnimation rendering environment passed via `ikernel --guest-env`
/// (matching iDroid `Gpu.java:740-753`; omits iOS-only `CA_DISABLE_PRECOMPILED_PIPELINES`,
/// `CA_DISABLE_COMPRESSED_CG_IMAGES`, and `CA_VIBRANT_CLAMP_LIMIT`).
pub const MACOS_GUEST_ENV: &[&str] = &[
    "RB_DISABLE_GPU=1",
    "CA_DISABLE_COMPUTE_BLUR=1",
    "CA_DISABLE_BACKDROP_COMPUTE=1",
    "CA_DISABLE_COMPUTE_COPY_BASE_MIP=1",
    "CA_DISABLE_COMPUTE_DOWNSAMPLE_BLUR=1",
];

/// Which Apple guest OS an `ikernel` root contains.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuestOs {
    #[default]
    Ios,
    MacOs,
}

impl GuestOs {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::MacOs => "macos",
        }
    }
}

/// Configured `ikernel-os=auto|ios|macos`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuestOsSetting {
    #[default]
    Auto,
    Ios,
    MacOs,
}

impl GuestOsSetting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Ios => "ios",
            Self::MacOs => "macos",
        }
    }
}

/// Configured `ikernel-input=auto|trackpad|touch-mouse` (`auto` -> `trackpad` on macOS, `touch` on iOS).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputModeSetting {
    #[default]
    Auto,
    Trackpad,
    TouchMouse,
}

impl InputModeSetting {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Trackpad => "trackpad",
            Self::TouchMouse => "touch-mouse",
        }
    }
}

/// Resolves whether an `ikernel` root boots iOS or macOS.
///
/// Honors explicit `GuestOsSetting::Ios` / `GuestOsSetting::MacOs`. Under `GuestOsSetting::Auto`, inspects
/// `<root>/System/Library/CoreServices/SystemVersion.plist` for `<string>macOS</string>` or
/// `<root>/System/Library/Caches/idroid/identity` for `machine=Mac`, defaulting to [`GuestOs::Ios`] otherwise.
pub fn detect_guest_os(root: &std::path::Path, setting: GuestOsSetting) -> GuestOs {
    match setting {
        GuestOsSetting::Ios => return GuestOs::Ios,
        GuestOsSetting::MacOs => return GuestOs::MacOs,
        GuestOsSetting::Auto => {}
    }
    if let Ok(bytes) = std::fs::read(root.join("System/Library/CoreServices/SystemVersion.plist")) {
        let text = String::from_utf8_lossy(&bytes);
        if text.contains("<string>macOS</string>") {
            return GuestOs::MacOs;
        }
    }
    if let Ok(text) = std::fs::read_to_string(root.join("System/Library/Caches/idroid/identity")) {
        if text.lines().any(|line| line.trim().starts_with("machine=Mac")) {
            return GuestOs::MacOs;
        }
    }
    GuestOs::Ios
}

/// A refused `ikernel-*` setting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyError {
    /// Not a key of ours.
    Unknown,
    /// Ours, with a value it does not take.
    Bad,
}

/// Where `ikernel-gpuhost` obtains the panel refresh cadence (`ikernel-refresh-source=kms|legacy`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RefreshSource {
    #[default]
    Kms,
    Legacy,
}

/// The `ikernel-*` keys of xnuhost.conf (docs/booter.md "ikernel mode").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    given: BTreeSet<&'static str>,
    /// ikernel-bin=PATH: the executable ("" = `<runtime>/bin/ikernel`)
    pub bin: String,
    /// ikernel-root=DIR: the firmware root iOS's files are read from ("" = `<parent of image>/ikernel-root`)
    pub root: String,
    /// ikernel-scratch=DIR: POSIX shared memory and the link sockets ("" = `<data>/ikernel-scratch`)
    pub scratch: String,
    /// ikernel-program=PATH: the first program, a guest path
    pub program: String,
    /// ikernel-gpu-host=PATH|off|auto: the GPU host (auto = `<runtime>/bin/ikernel-gpuhost` when it is there)
    pub gpu_host: String,
    /// ikernel-gpu-driver=auto|off|DIR: Vulkan driver directory passed to `ikernel-gpuhost --driver DIR`
    /// (auto = `<runtime>/lib` or `<runtime>/lib/ikernel-gpu` when `libvulkan_freedreno.so` and
    /// `libidroid_vulkan.so` are staged)
    pub gpu_driver: String,
    /// ikernel-panel-port=N: the panel link's TCP port on 127.0.0.1 (the audio link is N + 1)
    pub panel_port: u16,
    /// ikernel-ppi=N: the panel density iOS is told
    pub ppi: u32,
    /// ikernel-realtime=0|1 (1): the realtime band for the threads iOS marks realtime (realtime.rs)
    pub realtime: bool,
    /// ikernel-log=MASK: ikernel's own --log mask ("" none: it logs only its links and its faults)
    pub log: String,
    /// ikernel-vsync=1|0 (1): vsync pacing in `ikernel` (`0` sets `IKERNEL_VSYNC=0`)
    pub vsync: bool,
    /// ikernel-swap-release=1|0 (1): swap-release pacing in `ikernel` (`0` sets `IKERNEL_SWAP_RELEASE=0`)
    pub swap_release: bool,
    /// ikernel-features=LIST: what ikernel took over from iDroid, `name` on and `-name` off, by commas (docs/booter.md)
    pub features: String,
    /// ikernel-swap-pacing=1|0 (1): limit compositor lead when the GPU host and staged GPU driver are active.
    pub swap_pacing: bool,
    /// ikernel-home-grid=1|0 (1): consumed by V54 guest preparation before takeover.
    pub home_grid: bool,
    /// ikernel-refresh-source=kms|legacy (kms): refresh cadence source in `ikernel-gpuhost` (`legacy` sets `IKERNEL_REFRESH_LEGACY=1`)
    pub refresh_source: RefreshSource,
    /// ikernel-gpu-deadline-submit=1|0 (1): deadline-paced GPU submission in `ikernel-gpuhost` (`0` sets `IKERNEL_GPU_DEADLINE_SUBMIT=0`)
    pub gpu_deadline_submit: bool,
    /// ikernel-scanout-ubwc=1|0 (1): UBWC scanout in `ikernel-gpuhost` (`0` sets `IKERNEL_SCANOUT_UBWC=0`)
    pub scanout_ubwc: bool,
    /// ikernel-hdr=1 enables negotiated BT.2020 scanout on supported DRM connectors.
    pub hdr: bool,
    /// ikernel-jailbreak=0|1 (0): opt-in Procursus rootless /var/jb support (`ONEIOS_IKERNEL_JAILBREAK`)
    pub jailbreak: bool,
    /// ikernel-tweaks=0|1 (0): opt-in ElleKit tweak injection (`ONEIOS_IKERNEL_TWEAKS`; requires ikernel-jailbreak=1)
    pub tweaks: bool,
    /// ikernel-carplay=0|1 (0): experimental wireless CarPlay bridge (default OFF)
    pub carplay: bool,
    /// ikernel-carplay-display-uuid=UUID: 36-byte display UUID for external-touchscreen HID matching
    pub carplay_display_uuid: String,
    /// ikernel-os=auto|ios|macos (auto): guest OS selection for `ikernel` roots
    pub os: GuestOsSetting,
    /// ikernel-panel=WxH (None): optional guest desktop resolution override (320..=7680 x 240..=4320)
    pub panel: Option<(u32, u32)>,
    /// ikernel-input=auto|trackpad|touch-mouse (auto): touchscreen input mode (`auto` -> trackpad on macOS, touch on iOS)
    pub input: InputModeSetting,
}

const KEYS: &[&str] = &[
    "ikernel-bin",
    "ikernel-root",
    "ikernel-scratch",
    "ikernel-program",
    "ikernel-gpu-host",
    "ikernel-gpu-driver",
    "ikernel-panel-port",
    "ikernel-ppi",
    "ikernel-realtime",
    "ikernel-log",
    "ikernel-vsync",
    "ikernel-swap-release",
    "ikernel-features",
    "ikernel-swap-pacing",
    "ikernel-home-grid",
    "ikernel-refresh-source",
    "ikernel-gpu-deadline-submit",
    "ikernel-scanout-ubwc",
    "ikernel-hdr",
    "ikernel-jailbreak",
    "ikernel-tweaks",
    "ikernel-carplay",
    "ikernel-carplay-display-uuid",
    "ikernel-os",
    "ikernel-panel",
    "ikernel-input",
];

impl Default for Settings {
    fn default() -> Self {
        Settings {
            given: BTreeSet::new(),
            bin: String::new(),
            root: String::new(),
            scratch: String::new(),
            program: DEFAULT_PROGRAM.to_owned(),
            gpu_host: "auto".to_owned(),
            gpu_driver: "auto".to_owned(),
            panel_port: DEFAULT_PANEL_PORT,
            ppi: DEFAULT_PPI,
            realtime: true,
            log: String::new(),
            vsync: true,
            swap_release: true,
            features: String::new(),
            swap_pacing: true,
            home_grid: true,
            refresh_source: RefreshSource::Kms,
            gpu_deadline_submit: true,
            scanout_ubwc: true,
            hdr: false,
            jailbreak: false,
            tweaks: false,
            carplay: false,
            carplay_display_uuid: String::new(),
            os: GuestOsSetting::Auto,
            panel: None,
            input: InputModeSetting::Auto,
        }
    }
}

fn parse_panel_size(value: &str) -> Result<Option<(u32, u32)>, KeyError> {
    if value == "auto" {
        return Ok(None);
    }
    let Some((w, h)) = value.split_once('x') else { return Err(KeyError::Bad) };
    let (Ok(w), Ok(h)) = (w.parse::<u32>(), h.parse::<u32>()) else { return Err(KeyError::Bad) };
    if (320..=7680).contains(&w) && (240..=4320).contains(&h) {
        Ok(Some((w, h)))
    } else {
        Err(KeyError::Bad)
    }
}

fn parse_bool(value: &str) -> Result<bool, KeyError> {
    match value {
        "1" | "yes" | "true" => Ok(true),
        "0" | "no" | "false" => Ok(false),
        _ => Err(KeyError::Bad),
    }
}

fn path(value: &str) -> Result<String, KeyError> {
    if value.len() >= 512 || value.contains('\n') {
        Err(KeyError::Bad)
    } else {
        Ok(value.to_owned())
    }
}

/// Default `ikernel-root`: `<parent of image>/ikernel-root` (e.g. `/data/ikernel-root` for `/data/image`), keeping
/// writable guest state and `volume.sock` outside the read-only manifest-sealed `image/` mount.
fn default_root(image: &str) -> String {
    let trimmed = image.trim_end_matches('/');
    match std::path::Path::new(trimmed).parent().and_then(|p| p.to_str()) {
        Some(parent) if !parent.is_empty() => format!("{}/ikernel-root", parent.trim_end_matches('/')),
        _ => format!("{trimmed}/ikernel-root"),
    }
}

impl Settings {
    /// One `ikernel-*` KEY=VALUE.
    pub fn set(&mut self, key: &str, value: &str) -> Result<(), KeyError> {
        let Some(&known) = KEYS.iter().find(|k| **k == key) else { return Err(KeyError::Unknown) };
        match key {
            "ikernel-bin" => self.bin = path(value)?,
            "ikernel-root" => self.root = path(value)?,
            "ikernel-scratch" => self.scratch = path(value)?,
            "ikernel-program" => {
                if !value.starts_with('/') {
                    return Err(KeyError::Bad);
                }
                self.program = path(value)?;
            }
            "ikernel-gpu-host" => self.gpu_host = path(value)?,
            "ikernel-gpu-driver" => {
                if value.is_empty() {
                    return Err(KeyError::Bad);
                }
                self.gpu_driver = path(value)?;
            }
            "ikernel-panel-port" => {
                // the audio link takes the next port
                self.panel_port = value.parse().ok().filter(|p| (1024..65535).contains(p)).ok_or(KeyError::Bad)?;
            }
            "ikernel-ppi" => self.ppi = value.parse().ok().filter(|p| (120..=1000).contains(p)).ok_or(KeyError::Bad)?,
            "ikernel-realtime" => self.realtime = parse_bool(value)?,
            "ikernel-log" => {
                if !value.bytes().all(|b| b.is_ascii_alphanumeric() || b == b',') || value.len() > 128 {
                    return Err(KeyError::Bad);
                }
                self.log = value.to_owned();
            }
            "ikernel-vsync" => self.vsync = parse_bool(value)?,
            "ikernel-swap-release" => self.swap_release = parse_bool(value)?,
            "ikernel-features" => {
                if !value.is_empty() && !value.split(',').all(|w| oneios_switches::IKERNEL_FEATURES.contains(&w.trim()))
                {
                    return Err(KeyError::Bad);
                }
                self.features = value.to_owned();
            }
            "ikernel-swap-pacing" => self.swap_pacing = parse_bool(value)?,
            "ikernel-home-grid" => self.home_grid = parse_bool(value)?,
            "ikernel-refresh-source" => {
                self.refresh_source = match value {
                    "kms" => RefreshSource::Kms,
                    "legacy" => RefreshSource::Legacy,
                    _ => return Err(KeyError::Bad),
                }
            }
            "ikernel-gpu-deadline-submit" => self.gpu_deadline_submit = parse_bool(value)?,
            "ikernel-hdr" => self.hdr = parse_bool(value)?,
            "ikernel-scanout-ubwc" => self.scanout_ubwc = parse_bool(value)?,
            "ikernel-jailbreak" => self.jailbreak = parse_bool(value)?,
            "ikernel-tweaks" => self.tweaks = parse_bool(value)?,
            "ikernel-carplay" => self.carplay = parse_bool(value)?,
            "ikernel-carplay-display-uuid" => {
                if value.len() > 36 || value.contains('\n') {
                    return Err(KeyError::Bad);
                }
                self.carplay_display_uuid = value.to_owned();
            }
            "ikernel-os" => {
                self.os = match value {
                    "auto" => GuestOsSetting::Auto,
                    "ios" => GuestOsSetting::Ios,
                    "macos" => GuestOsSetting::MacOs,
                    _ => return Err(KeyError::Bad),
                };
            }
            "ikernel-panel" => self.panel = parse_panel_size(value)?,
            "ikernel-input" => {
                self.input = match value {
                    "auto" => InputModeSetting::Auto,
                    "trackpad" => InputModeSetting::Trackpad,
                    "touch-mouse" => InputModeSetting::TouchMouse,
                    _ => return Err(KeyError::Bad),
                };
            }
            _ => return Err(KeyError::Unknown),
        }
        self.given.insert(known);
        Ok(())
    }

    pub fn was_set(&self, key: &str) -> bool {
        self.given.contains(key)
    }

    /// Takes each key `lower` gave that this one did not (the image set and the session config under the command
    /// line).
    pub fn merge_under(&mut self, lower: &Settings) {
        for &key in &lower.given {
            if self.given.contains(key) {
                continue;
            }
            match key {
                "ikernel-bin" => self.bin.clone_from(&lower.bin),
                "ikernel-root" => self.root.clone_from(&lower.root),
                "ikernel-scratch" => self.scratch.clone_from(&lower.scratch),
                "ikernel-program" => self.program.clone_from(&lower.program),
                "ikernel-gpu-host" => self.gpu_host.clone_from(&lower.gpu_host),
                "ikernel-gpu-driver" => self.gpu_driver.clone_from(&lower.gpu_driver),
                "ikernel-panel-port" => self.panel_port = lower.panel_port,
                "ikernel-ppi" => self.ppi = lower.ppi,
                "ikernel-realtime" => self.realtime = lower.realtime,
                "ikernel-log" => self.log.clone_from(&lower.log),
                "ikernel-vsync" => self.vsync = lower.vsync,
                "ikernel-swap-release" => self.swap_release = lower.swap_release,
                "ikernel-features" => self.features.clone_from(&lower.features),
                "ikernel-swap-pacing" => self.swap_pacing = lower.swap_pacing,
                "ikernel-home-grid" => self.home_grid = lower.home_grid,
                "ikernel-refresh-source" => self.refresh_source = lower.refresh_source,
                "ikernel-gpu-deadline-submit" => self.gpu_deadline_submit = lower.gpu_deadline_submit,
                "ikernel-hdr" => self.hdr = lower.hdr,
                "ikernel-scanout-ubwc" => self.scanout_ubwc = lower.scanout_ubwc,
                "ikernel-jailbreak" => self.jailbreak = lower.jailbreak,
                "ikernel-tweaks" => self.tweaks = lower.tweaks,
                "ikernel-carplay" => self.carplay = lower.carplay,
                "ikernel-carplay-display-uuid" => self.carplay_display_uuid.clone_from(&lower.carplay_display_uuid),
                "ikernel-os" => self.os = lower.os,
                "ikernel-panel" => self.panel = lower.panel,
                "ikernel-input" => self.input = lower.input,
                _ => continue,
            }
            self.given.insert(key);
        }
    }

    /// Fills the paths left empty from the runtime, image and data folders. `exists` says whether a file is there
    /// (the GPU host's and GPU driver's `auto`).
    pub fn resolve(&mut self, runtime: &str, image: &str, data: &str, exists: &dyn Fn(&str) -> bool) {
        let rt = runtime.trim_end_matches('/');
        if self.bin.is_empty() {
            self.bin = format!("{rt}/bin/ikernel");
        }
        if self.root.is_empty() {
            self.root = default_root(image);
        }
        if self.scratch.is_empty() {
            self.scratch = if data.is_empty() {
                "/data/local/tmp/oneios-ikernel".to_owned()
            } else {
                format!("{data}/ikernel-scratch")
            };
        }
        if self.gpu_host == "auto" {
            let p = format!("{rt}/bin/ikernel-gpuhost");
            self.gpu_host = if exists(&p) { p } else { "off".to_owned() };
        }
        if self.gpu_driver == "auto" {
            let has_shim = self
                .gpu_host()
                .and_then(|p| std::path::Path::new(p).parent())
                .map(|p| format!("{}/libidroid_vulkan.so", p.display()))
                .is_some_and(|p| exists(&p))
                || exists(&format!("{rt}/bin/libidroid_vulkan.so"))
                || exists(&format!("{rt}/lib/libidroid_vulkan.so"))
                || exists(&format!("{rt}/lib/ikernel-gpu/libidroid_vulkan.so"));
            if has_shim {
                let candidates = [format!("{rt}/lib"), format!("{rt}/lib/ikernel-gpu")];
                self.gpu_driver = candidates
                    .into_iter()
                    .find(|dir| exists(&format!("{dir}/libvulkan_freedreno.so")))
                    .unwrap_or_else(|| "off".to_owned());
            } else {
                self.gpu_driver = "off".to_owned();
            }
        }
    }

    /// Whether `ikernel-features` leaves a feature on: the last word on it counts, and no word is on.
    pub fn feature_on(&self, name: &str) -> bool {
        let mut words = self.features.rsplit(',').map(str::trim);
        words.find(|w| w.strip_prefix('-').unwrap_or(w) == name).is_none_or(|w| w == name)
    }

    pub fn gpu_host(&self) -> Option<&str> {
        (self.gpu_host != "off" && !self.gpu_host.is_empty() && self.gpu_host != "auto")
            .then_some(self.gpu_host.as_str())
    }

    pub fn gpu_driver(&self) -> Option<&str> {
        (self.gpu_driver != "off" && !self.gpu_driver.is_empty() && self.gpu_driver != "auto")
            .then_some(self.gpu_driver.as_str())
    }

    pub fn battery_socket(&self) -> String {
        format!("{}/battery.sock", self.scratch)
    }

    pub fn torch_socket(&self) -> String {
        format!("{}/torch.sock", self.scratch)
    }

    /// Host-served H4 Bluetooth HCI socket (`<scratch>/bt.sock`).
    pub fn bt_socket(&self) -> String {
        format!("{}/bt.sock", self.scratch)
    }

    /// Host-served brightness & ALS socket (`<scratch>/brightness.sock`).
    pub fn brightness_socket(&self) -> String {
        format!("{}/brightness.sock", self.scratch)
    }

    /// Host-served GNSS/GPS HAL socket (`<scratch>/gnss.sock`).
    pub fn gnss_socket(&self) -> String {
        format!("{}/gnss.sock", self.scratch)
    }

    /// Host-served Cellular Baseband QMUX/QRTR socket (`<scratch>/baseband.sock`).
    pub fn baseband_socket(&self) -> String {
        format!("{}/baseband.sock", self.scratch)
    }

    /// Host-served VideoToolbox paravirtualization codec socket (`<scratch>/codec.sock`).
    pub fn codec_socket(&self) -> String {
        format!("{}/codec.sock", self.scratch)
    }

    /// Host-served experimental CarPlay session/LAN relay socket (`<scratch>/carplay.sock`).
    pub fn carplay_socket(&self) -> String {
        format!("{}/carplay.sock", self.scratch)
    }

    /// Host-served experimental CarPlay hardware AVC encoder socket (`<scratch>/avc.sock`).
    pub fn avc_socket(&self) -> String {
        format!("{}/avc.sock", self.scratch)
    }

    /// Host-updated thermal pressure level file (`<scratch>/thermal.level`).
    pub fn thermal_level_file(&self) -> String {
        format!("{}/thermal.level", self.scratch)
    }

    /// Where ikernel serves the volume link: `volume.sock` beside the root.
    pub fn volume_socket(&self) -> String {
        let parent = std::path::Path::new(&self.root).parent().map_or_else(|| ".".into(), |p| p.display().to_string());
        format!("{parent}/volume.sock")
    }

    /// Where xnuhost serves the haptic waveform link (`/dev/idroid-haptic`): `haptic.sock` beside the root.
    pub fn haptic_socket(&self) -> String {
        let parent = std::path::Path::new(&self.root).parent().map_or_else(|| ".".into(), |p| p.display().to_string());
        format!("{parent}/haptic.sock")
    }

    /// Where xnuhost serves the camera stream link (`/dev/idroid-camera*-stream`): `camera.sock` beside the root.
    pub fn camera_socket(&self) -> String {
        let parent = std::path::Path::new(&self.root).parent().map_or_else(|| ".".into(), |p| p.display().to_string());
        format!("{parent}/camera.sock")
    }
}

/// The panel as xnuhost drives it: what ikernel tells iOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
}

/// ikernel's command line (the C reference's options, which the Rust port keeps): no RAM size, no CPU set, no GPU
/// level; the guest's processes take what they use.
pub fn argv(s: &Settings, panel: Panel) -> Vec<String> {
    argv_for_guest(s, panel, s.ppi, GuestOs::Ios, 0)
}

/// Guest-OS-aware `ikernel` command line: preserves the exact iOS invocation for [`GuestOs::Ios`], and for
/// [`GuestOs::MacOs`] passes `--panel WxH@PPI`, `--touch-rotate DEG` (when non-zero), macOS `--guest-env` rendering
/// flags, and omits iOS-only sockets (`torch`, `gnss`, `baseband`, `carplay`, `avc`) and jailbreak switches.
pub fn argv_for_guest(s: &Settings, panel: Panel, ppi: u32, guest_os: GuestOs, touch_rotate: u32) -> Vec<String> {
    let mut a = vec![
        s.bin.clone(),
        "--root".into(),
        s.root.clone(),
        "--scratch".into(),
        s.scratch.clone(),
        "--panel-port".into(),
        s.panel_port.to_string(),
        "--panel".into(),
        format!("{}x{}@{}", panel.width, panel.height, ppi),
        "--refresh".into(),
        panel.hz.to_string(),
        "--battery-socket".into(),
        s.battery_socket(),
    ];
    match guest_os {
        GuestOs::Ios => {
            a.extend([
                "--torch-socket".into(),
                s.torch_socket(),
                "--bt-socket".into(),
                s.bt_socket(),
                "--brightness-socket".into(),
                s.brightness_socket(),
                "--gnss-socket".into(),
                s.gnss_socket(),
                "--baseband-socket".into(),
                s.baseband_socket(),
                "--codec-socket".into(),
                s.codec_socket(),
            ]);
            if s.carplay {
                a.push("--carplay-socket".into());
                a.push(s.carplay_socket());
                a.push("--avc-socket".into());
                a.push(s.avc_socket());
            }
            if s.jailbreak {
                a.push("--jailbreak".into());
                if s.tweaks {
                    a.push("--tweaks".into());
                }
            }
        }
        GuestOs::MacOs => {
            a.extend([
                "--bt-socket".into(),
                s.bt_socket(),
                "--brightness-socket".into(),
                s.brightness_socket(),
                "--codec-socket".into(),
                s.codec_socket(),
            ]);
            if touch_rotate != 0 {
                a.push("--touch-rotate".into());
                a.push(touch_rotate.to_string());
            }
            for &kv in MACOS_GUEST_ENV {
                a.push("--guest-env".into());
                a.push(kv.into());
            }
        }
    }
    if s.gpu_host().is_some() {
        a.push("--gpu".into());
        a.push(GPU_SOCKET.into());
    }
    if !s.log.is_empty() {
        a.push("--log".into());
        a.push(s.log.clone());
    }
    a.push(s.program.clone());
    a
}

/// What iOS gets in this mode, resolved from the config: the line `ikernel: cpus=8 ram=all gpu=uncapped ...` and the
/// facts the session acts on. Nothing here can cap: the fields say there is no cap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resources {
    /// Online CPUs, all of them iOS's (no cpuset, no affinity, no uclamp.max).
    pub cpus: usize,
    /// No guest RAM block: iOS's processes allocate like any Linux process.
    pub ram_block: Option<u64>,
    /// No memory.max of ours on the ikernel processes.
    pub memory_max: Option<u64>,
    /// No lock, no prefault, no task trim, no pressure valve.
    pub ram_lock: bool,
    /// No GPU level caps (gpu-down, budgets, devfreq limits) of ours.
    pub gpu_capped: bool,
    /// No `clocks-top` / CPU frequency ceilings of ours.
    pub cpu_freq_capped: bool,
    /// The OneOS return path's reserve, which the switch keeps (MiB; ram-session-reserve).
    pub return_reserve_mib: u64,
    pub realtime: bool,
}

impl Resources {
    pub fn of(s: &Settings, cpus: usize, return_reserve_bytes: u64) -> Resources {
        Resources {
            cpus,
            ram_block: None,
            memory_max: None,
            ram_lock: false,
            gpu_capped: false,
            cpu_freq_capped: false,
            return_reserve_mib: return_reserve_bytes >> 20,
            realtime: s.realtime,
        }
    }

    pub fn line(&self) -> String {
        format!(
            "ikernel: cpus={} ram=all gpu=uncapped cpufreq=uncapped memory.max=none lock=off return-reserve={}MiB realtime={}",
            self.cpus,
            self.return_reserve_mib,
            if self.realtime { "on" } else { "off" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_values_and_merge() {
        let mut s = Settings::default();
        assert_eq!(s.set("ikernel-nope", "1"), Err(KeyError::Unknown));
        assert_eq!(s.set("ikernel-panel-port", "80"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel-port", "65535"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-program", "sbin/launchd"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-realtime", "maybe"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-log", "trap;rm"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-gpu-driver", ""), Err(KeyError::Bad));
        assert_eq!(s, Settings::default(), "a refused value changes nothing");
        s.set("ikernel-panel-port", "28000").unwrap();
        s.set("ikernel-realtime", "0").unwrap();
        s.set("ikernel-gpu-driver", "off").unwrap();
        let mut lower = Settings::default();
        lower.set("ikernel-panel-port", "29000").unwrap();
        lower.set("ikernel-root", "/x/root").unwrap();
        lower.set("ikernel-gpu-driver", "/lower/driver").unwrap();
        s.merge_under(&lower);
        assert_eq!(s.panel_port, 28000, "the higher layer wins");
        assert_eq!(s.root, "/x/root", "the lower layer fills what the higher did not give");
        assert!(!s.realtime);
        assert_eq!(s.gpu_driver, "off", "the higher layer's gpu-driver override wins");
    }

    #[test]
    fn gpu_driver_auto_detection_and_overrides() {
        // Default <runtime>/lib/libvulkan_freedreno.so + <runtime>/bin/libidroid_vulkan.so.
        let mut s = Settings::default();
        s.resolve("/rt", "/img", "/data", &|p| {
            matches!(p, "/rt/bin/ikernel-gpuhost" | "/rt/bin/libidroid_vulkan.so" | "/rt/lib/libvulkan_freedreno.so")
        });
        assert_eq!(s.gpu_driver(), Some("/rt/lib"));

        // Alternate <runtime>/lib/ikernel-gpu/libvulkan_freedreno.so + <runtime>/lib/libidroid_vulkan.so.
        let mut alt = Settings::default();
        alt.resolve("/rt/", "/img", "/data", &|p| {
            matches!(
                p,
                "/rt/bin/ikernel-gpuhost"
                    | "/rt/lib/libidroid_vulkan.so"
                    | "/rt/lib/ikernel-gpu/libvulkan_freedreno.so"
            )
        });
        assert_eq!(alt.gpu_driver(), Some("/rt/lib/ikernel-gpu"));

        let mut nested = Settings::default();
        nested.resolve("/rt", "/img", "/data", &|p| {
            matches!(
                p,
                "/rt/bin/ikernel-gpuhost"
                    | "/rt/lib/ikernel-gpu/libidroid_vulkan.so"
                    | "/rt/lib/ikernel-gpu/libvulkan_freedreno.so"
            )
        });
        assert_eq!(nested.gpu_driver(), Some("/rt/lib/ikernel-gpu"));

        // Missing shim disables auto driver even when Turnip is present.
        let mut no_shim = Settings::default();
        no_shim.resolve("/rt", "/img", "/data", &|p| {
            matches!(p, "/rt/bin/ikernel-gpuhost" | "/rt/lib/libvulkan_freedreno.so")
        });
        assert_eq!(no_shim.gpu_driver(), None);

        // Missing Turnip disables auto driver even when shim is present.
        let mut no_turnip = Settings::default();
        no_turnip.resolve("/rt", "/img", "/data", &|p| {
            matches!(p, "/rt/bin/ikernel-gpuhost" | "/rt/bin/libidroid_vulkan.so")
        });
        assert_eq!(no_turnip.gpu_driver(), None);

        // Explicit off override suppresses auto-detection even when both libraries exist.
        let mut off = Settings::default();
        off.set("ikernel-gpu-driver", "off").unwrap();
        off.resolve("/rt", "/img", "/data", &|_| true);
        assert_eq!(off.gpu_driver(), None);

        // Explicit directory override is preserved verbatim.
        let mut custom = Settings::default();
        custom.set("ikernel-gpu-driver", "/vendor/turnip").unwrap();
        custom.resolve("/rt", "/img", "/data", &|_| false);
        assert_eq!(custom.gpu_driver(), Some("/vendor/turnip"));
    }

    #[test]
    fn resolve_and_command_line() {
        let mut s = Settings::default();
        s.resolve("/rt", "/data/image", "/data", &|p| p == "/rt/bin/ikernel-gpuhost");
        assert_eq!(s.bin, "/rt/bin/ikernel");
        assert_eq!(s.root, "/data/ikernel-root");
        assert_eq!(s.scratch, "/data/ikernel-scratch");
        assert_eq!(s.gpu_host(), Some("/rt/bin/ikernel-gpuhost"));
        assert_eq!(s.volume_socket(), "/data/volume.sock");
        let a = argv(&s, Panel { width: 1440, height: 3120, hz: 120 });
        let line = a.join(" ");
        assert_eq!(
            line,
            "/rt/bin/ikernel --root /data/ikernel-root --scratch /data/ikernel-scratch --panel-port 27042 \
             --panel 1440x3120@505 --refresh 120 --battery-socket /data/ikernel-scratch/battery.sock \
             --torch-socket /data/ikernel-scratch/torch.sock --bt-socket /data/ikernel-scratch/bt.sock \
             --brightness-socket /data/ikernel-scratch/brightness.sock --gnss-socket /data/ikernel-scratch/gnss.sock \
             --baseband-socket /data/ikernel-scratch/baseband.sock \
             --codec-socket /data/ikernel-scratch/codec.sock \
             --gpu @oneios-ikernel-gpu /sbin/launchd"
        );
        for cap in ["--ram", "--cpus", "--memory", "--gpu-level", "mlock", "taskset"] {
            assert!(!line.contains(cap), "no cap of ours on the command line: {cap}");
        }
        // Trailing slash on `image` still resolves to `<parent>/ikernel-root`.
        assert_eq!(default_root("/data/image/"), "/data/ikernel-root");
        assert_eq!(default_root("image"), "image/ikernel-root");
        let mut off = Settings::default();
        off.resolve("/rt", "/data/image", "", &|_| false);
        assert_eq!(off.gpu_host(), None);
        assert!(!argv(&off, Panel { width: 1, height: 1, hz: 60 }).iter().any(|a| a == "--gpu"));
    }

    #[test]
    fn resources_never_cap() {
        let r = Resources::of(&Settings::default(), 8, 512 << 20);
        assert_eq!(r.cpus, 8);
        assert_eq!(
            (r.ram_block, r.memory_max, r.ram_lock, r.gpu_capped, r.cpu_freq_capped),
            (None, None, false, false, false)
        );
        assert_eq!(
            r.line(),
            "ikernel: cpus=8 ram=all gpu=uncapped cpufreq=uncapped memory.max=none lock=off return-reserve=512MiB realtime=on"
        );
    }

    #[test]
    fn rollback_120fps_switches_validation_and_merge() {
        let mut s = Settings::default();
        assert!(s.vsync);
        assert!(s.swap_release);
        assert!(s.swap_pacing);
        assert!(s.home_grid);
        assert_eq!(s.refresh_source, RefreshSource::Kms);
        assert!(s.gpu_deadline_submit);
        assert!(s.scanout_ubwc);
        assert!(!s.hdr);
        assert_eq!(s.set("ikernel-hdr", "auto"), Err(KeyError::Bad));

        // Invalid values are rejected without mutating defaults.
        assert_eq!(s.set("ikernel-vsync", "2"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-swap-release", "maybe"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-swap-pacing", "2"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-home-grid", "2"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-refresh-source", "vrr"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-gpu-deadline-submit", ""), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-scanout-ubwc", "auto"), Err(KeyError::Bad));
        assert_eq!(s, Settings::default());

        // Higher layer sets explicit overrides; lower layer fills the rest.
        s.set("ikernel-hdr", "0").unwrap();
        s.set("ikernel-vsync", "0").unwrap();
        s.set("ikernel-refresh-source", "legacy").unwrap();
        s.set("ikernel-scanout-ubwc", "1").unwrap();

        let mut lower = Settings::default();
        lower.set("ikernel-vsync", "1").unwrap();
        lower.set("ikernel-swap-release", "0").unwrap();
        lower.set("ikernel-swap-pacing", "0").unwrap();
        lower.set("ikernel-home-grid", "0").unwrap();
        lower.set("ikernel-refresh-source", "kms").unwrap();
        lower.set("ikernel-gpu-deadline-submit", "0").unwrap();
        lower.set("ikernel-hdr", "1").unwrap();
        lower.set("ikernel-scanout-ubwc", "0").unwrap();

        s.merge_under(&lower);
        assert!(!s.vsync, "higher layer vsync=0 wins");
        assert!(!s.swap_release, "lower layer swap-release=0 fills unset higher key");
        assert!(!s.swap_pacing && s.was_set("ikernel-swap-pacing"));
        assert!(!s.home_grid && s.was_set("ikernel-home-grid"));
        assert_eq!(s.refresh_source, RefreshSource::Legacy, "higher layer refresh-source=legacy wins");
        assert!(!s.gpu_deadline_submit, "lower layer gpu-deadline-submit=0 fills unset higher key");
        assert!(!s.hdr);
        assert!(s.scanout_ubwc, "higher layer explicit scanout-ubwc=1 beats lower layer 0");
    }

    #[test]
    fn macos_settings_validation_merge_and_detection() {
        let mut s = Settings::default();
        assert_eq!(s.os, GuestOsSetting::Auto);
        assert_eq!(s.panel, None);
        assert_eq!(s.input, InputModeSetting::Auto);

        assert_eq!(s.set("ikernel-os", "linux"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel", "319x240"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel", "7681x240"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel", "320x239"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel", "320x4321"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-panel", "2560"), Err(KeyError::Bad));
        assert_eq!(s.set("ikernel-input", "stylus"), Err(KeyError::Bad));
        assert_eq!(s, Settings::default());

        s.set("ikernel-os", "macos").unwrap();
        s.set("ikernel-panel", "2560x1182").unwrap();
        s.set("ikernel-input", "touch-mouse").unwrap();
        assert_eq!(s.os, GuestOsSetting::MacOs);
        assert_eq!(s.panel, Some((2560, 1182)));
        assert_eq!(s.input, InputModeSetting::TouchMouse);

        let mut lower = Settings::default();
        lower.set("ikernel-os", "ios").unwrap();
        lower.set("ikernel-panel", "1920x1080").unwrap();
        lower.set("ikernel-input", "trackpad").unwrap();
        s.merge_under(&lower);
        assert_eq!(s.os, GuestOsSetting::MacOs);
        assert_eq!(s.panel, Some((2560, 1182)));
        assert_eq!(s.input, InputModeSetting::TouchMouse);

        let mut empty = Settings::default();
        empty.merge_under(&lower);
        assert_eq!(empty.os, GuestOsSetting::Ios);
        assert_eq!(empty.panel, Some((1920, 1080)));
        assert_eq!(empty.input, InputModeSetting::Trackpad);

        // detect_guest_os: SystemVersion.plist, identity fallback, and explicit overrides.
        let base = std::env::temp_dir().join(format!("xnuhost-guest-os-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ios_root = base.join("ios");
        let mac_plist = base.join("mac-plist");
        let mac_ident = base.join("mac-ident");
        std::fs::create_dir_all(ios_root.join("System/Library/CoreServices")).unwrap();
        std::fs::write(
            ios_root.join("System/Library/CoreServices/SystemVersion.plist"),
            "<plist><dict><key>ProductName</key><string>iPhone OS</string></dict></plist>",
        )
        .unwrap();
        std::fs::create_dir_all(mac_plist.join("System/Library/CoreServices")).unwrap();
        std::fs::write(
            mac_plist.join("System/Library/CoreServices/SystemVersion.plist"),
            "<plist><dict><key>ProductName</key><string>macOS</string></dict></plist>",
        )
        .unwrap();
        std::fs::create_dir_all(mac_ident.join("System/Library/Caches/idroid")).unwrap();
        std::fs::write(mac_ident.join("System/Library/Caches/idroid/identity"), "machine=MacBookAir10,1\n").unwrap();

        assert_eq!(detect_guest_os(&ios_root, GuestOsSetting::Auto), GuestOs::Ios);
        assert_eq!(detect_guest_os(&ios_root, GuestOsSetting::MacOs), GuestOs::MacOs);
        assert_eq!(detect_guest_os(&mac_plist, GuestOsSetting::Auto), GuestOs::MacOs);
        assert_eq!(detect_guest_os(&mac_plist, GuestOsSetting::Ios), GuestOs::Ios);
        assert_eq!(detect_guest_os(&mac_ident, GuestOsSetting::Auto), GuestOs::MacOs);
        assert_eq!(detect_guest_os(&base.join("missing"), GuestOsSetting::Auto), GuestOs::Ios);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn macos_argv_sets_guest_env_touch_rotate_and_omits_ios_only_flags() {
        let mut s = Settings::default();
        s.set("ikernel-carplay", "1").unwrap();
        s.set("ikernel-jailbreak", "1").unwrap();
        s.set("ikernel-tweaks", "1").unwrap();
        s.resolve("/rt", "/data/image", "/data", &|p| p == "/rt/bin/ikernel-gpuhost");

        let a =
            argv_for_guest(&s, Panel { width: 2560, height: 1182, hz: 120 }, DEFAULT_MACOS_PPI, GuestOs::MacOs, 270);
        let line = a.join(" ");
        assert!(line.contains("--panel 2560x1182@416"), "{line}");
        assert!(line.contains("--touch-rotate 270"), "{line}");
        for kv in MACOS_GUEST_ENV {
            assert!(line.contains(&format!("--guest-env {kv}")), "missing {kv} in {line}");
        }
        for forbidden in [
            "CA_DISABLE_PRECOMPILED_PIPELINES",
            "CA_DISABLE_COMPRESSED_CG_IMAGES",
            "CA_VIBRANT_CLAMP_LIMIT",
            "--torch-socket",
            "--gnss-socket",
            "--baseband-socket",
            "--carplay-socket",
            "--avc-socket",
            "--jailbreak",
            "--tweaks",
        ] {
            assert!(!line.contains(forbidden), "unexpected iOS-only arg {forbidden} in {line}");
        }
        assert!(line.contains("--battery-socket /data/ikernel-scratch/battery.sock"), "{line}");
        assert!(line.contains("--bt-socket /data/ikernel-scratch/bt.sock"), "{line}");
        assert!(line.contains("--brightness-socket /data/ikernel-scratch/brightness.sock"), "{line}");
        assert!(line.contains("--codec-socket /data/ikernel-scratch/codec.sock"), "{line}");
        assert!(line.contains("--gpu @oneios-ikernel-gpu /sbin/launchd"), "{line}");
    }
}
