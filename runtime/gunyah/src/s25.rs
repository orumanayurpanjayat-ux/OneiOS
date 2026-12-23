// SPDX-License-Identifier: Apache-2.0
//! The Galaxy S25 Gunyah session's crosvm launch (the KMS session by Cris: crisazas/OneOS branch ios,
//! `ios/scripts/oneos-ios-kms.sh`): UEFI (`edk2-gunyah.fd`) boots DarwinBoot from the EFI disk, the iOS images are
//! virtio-mmio blocks, the guest's GPU scans out directly on the panel (`--kms-display`), and the host bridges of
//! `oneios-gunyah hw-bridge` and `wifi-bridge` are attached when they are ready.
//!
//! `runtime/scripts/oneios_gunyah.sh` prepares the phone (One UI stopped, the hugepage pool, zram, clocks), starts the
//! bridges and the KMS sentinel, and then runs `oneios-gunyah launch`, which plans the command line here and becomes
//! crosvm (`exec`), so the session's crosvm pid is the pid of `launch`. `oneios-gunyah profile` prints the thermal and
//! vCPU tables for the script, so each value has one home.

use std::path::{Path, PathBuf};

/// One thermal profile: crosvm's clock-hold environment and the session's CPU/GPU caps per thermal level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Thermal {
    pub nctx_pwr_constraint: u32,
    pub nctx_pwr_enter: u32,
    pub nctx_pwr_hold_ms: u32,
    pub drm2kgsl_pwr_min_rate: u32,
    pub drm2kgsl_uclamp_min: u32,
    /// Per level L0..L3: (policy0 max kHz, policy6 max kHz, GPU max MHz).
    pub levels: [(u32, u32, u32); 4],
    /// Battery temperatures (m°C) of levels 1, 2, 3 and of the clean stop.
    pub battery_mc: [u32; 4],
}

/// `auto` (full clocks, XNU CLPC by virt-cpufreq), `cool` or `max`.
pub fn thermal(name: &str) -> Option<Thermal> {
    Some(match name {
        "auto" => Thermal {
            nctx_pwr_constraint: 0,
            nctx_pwr_enter: 200,
            nctx_pwr_hold_ms: 95,
            drm2kgsl_pwr_min_rate: 12,
            drm2kgsl_uclamp_min: 768,
            levels: [
                (2918400, 3840000, 832),
                (2745600, 3513600, 734),
                (2227200, 2841600, 607),
                (1785600, 2246400, 443),
            ],
            battery_mc: [41500, 44500, 46500, 48500],
        },
        "cool" => Thermal {
            nctx_pwr_constraint: 0,
            nctx_pwr_enter: 350,
            nctx_pwr_hold_ms: 95,
            drm2kgsl_pwr_min_rate: 150,
            drm2kgsl_uclamp_min: 256,
            levels: [
                (2745600, 3283200, 832),
                (2400000, 2841600, 607),
                (1996800, 2438400, 443),
                (1555200, 1958400, 389),
            ],
            battery_mc: [41000, 44000, 46000, 48000],
        },
        "max" => Thermal {
            nctx_pwr_constraint: 0,
            nctx_pwr_enter: 130,
            nctx_pwr_hold_ms: 150,
            drm2kgsl_pwr_min_rate: 0,
            drm2kgsl_uclamp_min: 1024,
            levels: [
                (3532800, 4473600, 1200),
                (3321600, 4089600, 1050),
                (2918400, 3513600, 832),
                (1996800, 2438400, 525),
            ],
            battery_mc: [46000, 48000, 49500, 51000],
        },
        _ => return None,
    })
}

/// The vCPU layout for 4, 6 or 8 vCPUs on SM8750 (two clusters, Prime cores first): crosvm's `--cpu-capacity`, its
/// `--cpu-cluster` groups, and the default `--cpu-affinity`.
pub fn topology(vcpus: u32) -> Option<(&'static str, &'static [&'static str], &'static str)> {
    Some(match vcpus {
        8 => (
            "0=512,1=512,2=512,3=512,4=1024,5=1024,6=1024,7=1024",
            &["0,1,2,3", "4,5,6,7"],
            "0=0:1=1:2=2:3=3:4=6:5=7:6=4:7=5",
        ),
        6 => ("0=512,1=512,2=512,3=1024,4=1024,5=1024", &["0,1,2", "3,4,5"], "0=0:1=1:2=2:3=6:4=7:5=4"),
        4 => ("0=512,1=512,2=1024,3=1024", &["0,1", "2,3"], "0=2:1=3:2=6:3=7"),
        _ => return None,
    })
}

/// What `launch` was given. The files under `stage` decide the optional devices (see [`plan`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    /// The session folder: images, boot disk, firmware, sockets and logs.
    pub stage: PathBuf,
    pub crosvm: PathBuf,
    /// The UEFI image. The runtime package carries it in lib/gunyah. None means `stage`/edk2-gunyah.fd.
    pub firmware: Option<PathBuf>,
    pub mem_mib: u64,
    pub vcpus: u32,
    /// `auto`, `none` or crosvm's `--cpu-affinity` value.
    pub cpu_affinity: String,
    pub thermal: String,
    /// `single` or `split` (the S25 Ultra's QHD+ panel).
    pub planes: String,
    pub guest_width: u32,
    pub guest_height: u32,
    pub parcel_mb: u32,
    pub media_pool_mb: u32,
    pub audio: bool,
    pub media: bool,
    pub direct_io: bool,
    pub io_uring: bool,
    pub touch: Option<String>,
    pub wifi_tap: String,
}

impl Default for Launch {
    fn default() -> Self {
        Launch {
            stage: PathBuf::from("/data/local/tmp/oneos-ios"),
            crosvm: PathBuf::from("/data/local/tmp/oneos-ios/crosvm"),
            firmware: None,
            mem_mib: 0,
            vcpus: 8,
            cpu_affinity: "auto".into(),
            thermal: "auto".into(),
            planes: "single".into(),
            guest_width: 1179,
            guest_height: 2556,
            parcel_mb: 512,
            media_pool_mb: 96,
            audio: true,
            media: true,
            direct_io: false,
            io_uring: false,
            touch: None,
            wifi_tap: "oneos0".into(),
        }
    }
}

/// crosvm's program, arguments and extra environment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Builds the command line. EXISTS answers whether a file, socket or device exists (the real file system on the phone,
/// a fake in the tests): the Wi-Fi bridge counts when `wifi.ready` and `wifi.mac` exist, the hardware bridge when
/// `hw-bridge.ready` and its socket exist, and the hardware video codec when `/dev/video32` or `/dev/video33` exists.
pub fn plan(
    l: &Launch,
    exists: &dyn Fn(&Path) -> bool,
    read: &dyn Fn(&Path) -> Option<String>,
) -> Result<Plan, String> {
    let st = |name: &str| l.stage.join(name);
    let s = |p: PathBuf| p.display().to_string();
    let th = thermal(&l.thermal).ok_or_else(|| format!("thermal '{}' is not auto, cool or max", l.thermal))?;
    let (capacity, clusters, default_affinity) =
        topology(l.vcpus).ok_or_else(|| format!("vCPUs {} is not 4, 6 or 8", l.vcpus))?;
    if l.mem_mib < 1024 {
        return Err(format!("guest RAM {} MiB is below 1024 MiB", l.mem_mib));
    }
    if !matches!(l.planes.as_str(), "single" | "split") {
        return Err(format!("planes '{}' is not single or split", l.planes));
    }
    let firmware = l.firmware.clone().unwrap_or_else(|| st("edk2-gunyah.fd"));
    let needs = [firmware.clone(), st("droidvm-disk.img"), st("os.img"), st("systemos.img"), st("app.img")];
    for need in needs {
        if !exists(&need) {
            return Err(format!("the session is not staged: no {}", s(need)));
        }
    }

    let mut blk = String::new();
    if l.direct_io {
        blk.push_str(",direct=true,block-size=4096");
    }
    if l.io_uring {
        blk.push_str(",async-executor=uring");
    }
    let mut args: Vec<String> = vec![
        "run".into(),
        "--hypervisor".into(),
        "gunyah".into(),
        "--disable-sandbox".into(),
        "--protected-vm-pseudo-unprotected".into(),
        "--prepare-lend-mthp-mode".into(),
        "chunked".into(),
        "--mem".into(),
        l.mem_mib.to_string(),
        "--cpus".into(),
        l.vcpus.to_string(),
        "--cpu-capacity".into(),
        capacity.into(),
    ];
    for c in clusters {
        args.extend(["--cpu-cluster".into(), (*c).into()]);
    }
    let affinity = match l.cpu_affinity.as_str() {
        "auto" => Some(default_affinity.to_owned()),
        "none" | "" => None,
        other => Some(other.to_owned()),
    };
    if let Some(a) = affinity {
        args.extend(["--cpu-affinity".into(), a]);
    }
    args.extend([
        "--virt-cpufreq-upstream".into(),
        "--bios".into(),
        s(firmware),
        "--block".into(),
        format!("path={},ro=true", s(st("droidvm-disk.img"))),
    ]);
    for (img, ro) in [("os.img", true), ("systemos.img", true), ("app.img", true), ("data.img", false)] {
        args.extend(["--virtio-mmio-block".into(), format!("{},ro={ro}{blk}", s(st(img)))]);
    }
    args.extend([
        "--virtio-mmio-block".into(),
        format!("{},ro=true", s(st("data.seed"))),
        "--virtio-mmio-edge-irq".into(),
        "--simplefb".into(),
        format!("width={},height={}", l.guest_width, l.guest_height),
        "--virtio-mmio-gpu".into(),
        "--gpu".into(),
        format!(
            "backend=virglrenderer,context-types=drm,udmabuf=true,displays=[[mode=windowed[{},{}],refresh-rate=120]]",
            l.guest_width, l.guest_height
        ),
    ]);

    let media: Vec<&str> = if l.media {
        [("/dev/video32", "decoder"), ("/dev/video33", "encoder")]
            .iter()
            .filter(|(dev, _)| exists(Path::new(dev)))
            .map(|(_, kind)| *kind)
            .collect()
    } else {
        Vec::new()
    };
    let mut pre_alloc = "drm-host-mb=8".to_owned();
    if !media.is_empty() {
        pre_alloc.push_str(&format!(",media-host-mb={}", l.media_pool_mb));
    }
    args.extend([
        "--pre-alloc".into(),
        pre_alloc,
        "--kms-display".into(),
        format!("card=/dev/dri/card0,screen=gpu-0,takeover=external,planes={}", l.planes),
        "--virtio-mmio-input".into(),
    ]);

    let hw = exists(&st("hw-bridge.ready")) && exists(&st("hw-bridge.sock"));
    if let Some(t) = &l.touch {
        args.extend(["--input".into(), format!("evdev[path={t}]")]);
    }
    if hw {
        for (sock, cfg) in [("buttons.sock", "buttons-input.json"), ("motion.sock", "motion-input.json")] {
            if exists(&st(sock)) && exists(&st(cfg)) {
                args.extend(["--input".into(), format!("custom[path={},config-path={}]", s(st(sock)), s(st(cfg)))]);
            }
        }
    }
    let mac = exists(&st("wifi.ready"))
        .then(|| read(&st("wifi.mac")))
        .flatten()
        .map(|m| m.chars().filter(|c| !c.is_whitespace()).collect::<String>())
        .filter(|m| m.len() == 17 && m.bytes().all(|b| b.is_ascii_hexdigit() || b == b':'));
    if let Some(mac) = mac {
        args.extend(["--virtio-mmio-net".into(), "--net".into(), format!("tap-name={},mac={mac}", l.wifi_tap)]);
    }
    if hw && l.audio && exists(&st("audio.sock")) {
        args.extend([
            "--virtio-mmio-snd".into(),
            "--virtio-snd".into(),
            format!("backend=socket,playback_path={},capture=true,num_output_streams=2", s(st("audio.sock"))),
        ]);
    }
    if !media.is_empty() {
        args.push("--virtio-mmio-media".into());
        for kind in media {
            args.extend(["--virtio-media".into(), format!("kind={kind},backend=msm-vidc")]);
        }
    }
    if hw {
        args.extend(["--virtio-mmio-bridge".into(), s(st("hw-bridge.sock"))]);
    }
    args.extend([
        "--dump-device-tree-blob".into(),
        s(st("logs/guest-fdt.dtb")),
        "--serial".into(),
        format!("type=file,path={},hardware=serial,num=1,console=true", s(st("logs/console.log"))),
        "--serial".into(),
        format!("type=file,path={},hardware=sbsa,num=1", s(st("logs/sbsa.log"))),
        "--socket".into(),
        s(st("crosvm.sock")),
    ]);

    let env = vec![
        ("DROIDVM_SHIM_PARCEL_MB".into(), l.parcel_mb.to_string()),
        ("NCTX_PWR_CONSTRAINT".into(), th.nctx_pwr_constraint.to_string()),
        ("NCTX_PWR_ENTER".into(), th.nctx_pwr_enter.to_string()),
        ("NCTX_PWR_HOLD_MS".into(), th.nctx_pwr_hold_ms.to_string()),
        ("DRM2KGSL_PWR_HOLD_MS".into(), th.nctx_pwr_hold_ms.to_string()),
        ("DRM2KGSL_VCPU_UCLAMP_MIN".into(), th.drm2kgsl_uclamp_min.to_string()),
        ("DRM2KGSL_PWR_CONSTRAINT_MIN_RATE".into(), th.drm2kgsl_pwr_min_rate.to_string()),
        ("ONEOS_KMS_DIM_SOCK".into(), s(st("kms-dim.sock"))),
    ];
    Ok(Plan { program: l.crosvm.clone(), args, env })
}

/// `oneios-gunyah profile THERMAL VCPUS`: the tables as shell assignments for `oneios_gunyah.sh`.
pub fn profile_vars(thermal_name: &str, vcpus: u32) -> Result<String, String> {
    let th = thermal(thermal_name).ok_or_else(|| format!("thermal '{thermal_name}' is not auto, cool or max"))?;
    let (capacity, clusters, affinity) = topology(vcpus).ok_or_else(|| format!("vCPUs {vcpus} is not 4, 6 or 8"))?;
    let mut out = String::new();
    for (i, (p0, p6, gpu)) in th.levels.iter().enumerate() {
        out.push_str(&format!("CPU_L{i}_P0={p0}\nCPU_L{i}_P6={p6}\nGPU_L{i}_MHZ={gpu}\n"));
    }
    let [b1, b2, b3, bs] = th.battery_mc;
    out.push_str(&format!("BATT_L1_MC={b1}\nBATT_L2_MC={b2}\nBATT_L3_MC={b3}\nBATT_SHUTDOWN_MC={bs}\n"));
    out.push_str(&format!(
        "NCTX_PWR_CONSTRAINT={}\nNCTX_PWR_ENTER={}\nNCTX_PWR_HOLD_MS={}\nDRM2KGSL_PWR_MIN_RATE={}\nDRM2KGSL_UCLAMP_MIN={}\n",
        th.nctx_pwr_constraint, th.nctx_pwr_enter, th.nctx_pwr_hold_ms, th.drm2kgsl_pwr_min_rate, th.drm2kgsl_uclamp_min
    ));
    out.push_str(&format!(
        "CPU_CAP='{capacity}'\nCPU_CLUSTERS='{}'\nCPU_AFFINITY_AUTO='{affinity}'\n",
        clusters.join(" ")
    ));
    Ok(out)
}

fn usage() -> &'static str {
    "usage: oneios-gunyah launch --stage DIR --crosvm FILE [--firmware FILE] --mem MIB [--cpus 4|6|8] [--cpu-affinity auto|none|SPEC]\n\
     \x20      [--thermal auto|cool|max] [--planes single|split] [--guest-size WxH] [--parcel-mb N] [--media-pool-mb N]\n\
     \x20      [--no-audio] [--no-media] [--direct-io] [--io-uring] [--touch DEV] [--wifi-tap NAME] [--dry-run]\n\
     \x20      oneios-gunyah profile THERMAL VCPUS\n"
}

fn parse(args: Vec<String>) -> Result<(Launch, bool), String> {
    let mut l = Launch::default();
    let mut dry = false;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut v = || it.next().ok_or_else(|| format!("{a} needs a value"));
        let num = |s: String| s.parse::<u64>().map_err(|_| format!("'{s}' is not a number"));
        match a.as_str() {
            "--stage" => l.stage = PathBuf::from(v()?),
            "--crosvm" => l.crosvm = PathBuf::from(v()?),
            "--firmware" => l.firmware = Some(PathBuf::from(v()?)),
            "--mem" => l.mem_mib = num(v()?)?,
            "--cpus" => l.vcpus = num(v()?)? as u32,
            "--cpu-affinity" => l.cpu_affinity = v()?,
            "--thermal" => l.thermal = v()?,
            "--planes" => l.planes = v()?,
            "--guest-size" => {
                let s = v()?;
                let (w, h) = s.split_once('x').ok_or_else(|| format!("'{s}' is not WxH"))?;
                l.guest_width = num(w.into())? as u32;
                l.guest_height = num(h.into())? as u32;
            }
            "--parcel-mb" => l.parcel_mb = num(v()?)? as u32,
            "--media-pool-mb" => l.media_pool_mb = num(v()?)? as u32,
            "--no-audio" => l.audio = false,
            "--no-media" => l.media = false,
            "--direct-io" => l.direct_io = true,
            "--io-uring" => l.io_uring = true,
            "--touch" => l.touch = Some(v()?).filter(|t| !t.is_empty()),
            "--wifi-tap" => l.wifi_tap = v()?,
            "--dry-run" => dry = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok((l, dry))
}

/// `oneios-gunyah launch`: plans crosvm's command line and becomes crosvm.
pub fn run_launch(args: Vec<String>) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{}", usage());
        return 0;
    }
    let (l, dry) = match parse(args) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("oneios-gunyah launch: {e}");
            eprint!("{}", usage());
            return crate::EXIT_REFUSED;
        }
    };
    let plan = match plan(&l, &|p| p.exists(), &|p| std::fs::read_to_string(p).ok()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("oneios-gunyah launch: {e}");
            return crate::EXIT_REFUSED;
        }
    };
    for (k, v) in &plan.env {
        eprint!("{k}={v} ");
    }
    eprintln!("{} {}", plan.program.display(), plan.args.join(" "));
    if dry {
        return crate::EXIT_OK;
    }
    let mut cmd = std::process::Command::new(&plan.program);
    cmd.args(&plan.args).envs(plan.env.iter().map(|(k, v)| (k, v)));
    // exec keeps this pid, the one the session script records as crosvm's.
    let err = std::os::unix::process::CommandExt::exec(&mut cmd);
    eprintln!("oneios-gunyah launch: exec {}: {err}", plan.program.display());
    crate::EXIT_ERROR
}

/// `oneios-gunyah profile THERMAL VCPUS`.
pub fn run_profile(args: Vec<String>) -> i32 {
    let thermal_name = args.first().map(String::as_str).unwrap_or("auto");
    let vcpus = args.get(1).and_then(|v| v.parse().ok()).unwrap_or(8);
    match profile_vars(thermal_name, vcpus) {
        Ok(text) => {
            print!("{text}");
            crate::EXIT_OK
        }
        Err(e) => {
            eprintln!("oneios-gunyah profile: {e}");
            crate::EXIT_REFUSED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn staged(extra: &[&str]) -> HashSet<PathBuf> {
        let base = ["edk2-gunyah.fd", "droidvm-disk.img", "os.img", "systemos.img", "app.img"];
        base.iter()
            .chain(extra)
            .map(|n| if n.starts_with('/') { PathBuf::from(n) } else { Path::new("/st").join(n) })
            .collect()
    }

    fn launch() -> Launch {
        Launch { stage: "/st".into(), crosvm: "/st/crosvm".into(), mem_mib: 8192, ..Default::default() }
    }

    fn joined(p: &Plan) -> String {
        p.args.join(" ")
    }

    #[test]
    fn plain_session_matches_cris_launcher() {
        let files = staged(&[]);
        let p = plan(&launch(), &|f| files.contains(f), &|_| None).unwrap();
        let a = joined(&p);
        assert!(a.starts_with("run --hypervisor gunyah --disable-sandbox --protected-vm-pseudo-unprotected"));
        assert!(a.contains("--mem 8192 --cpus 8 --cpu-capacity 0=512,1=512,2=512,3=512,4=1024,5=1024,6=1024,7=1024"));
        assert!(
            a.contains("--cpu-cluster 0,1,2,3 --cpu-cluster 4,5,6,7 --cpu-affinity 0=0:1=1:2=2:3=3:4=6:5=7:6=4:7=5")
        );
        assert!(a.contains("--bios /st/edk2-gunyah.fd --block path=/st/droidvm-disk.img,ro=true"));
        assert!(a.contains("--virtio-mmio-block /st/data.img,ro=false --virtio-mmio-block /st/data.seed,ro=true"));
        assert!(a.contains(
            "--pre-alloc drm-host-mb=8 --kms-display card=/dev/dri/card0,screen=gpu-0,takeover=external,planes=single"
        ));
        assert!(a.ends_with("--socket /st/crosvm.sock"));
        for absent in ["--virtio-mmio-net", "--virtio-mmio-snd", "--virtio-mmio-bridge", "--virtio-mmio-media"] {
            assert!(!a.contains(absent), "{absent}");
        }
        let env: HashMap<_, _> = p.env.iter().cloned().collect();
        assert_eq!(env["NCTX_PWR_ENTER"], "200");
        assert_eq!(env["DRM2KGSL_VCPU_UCLAMP_MIN"], "768");
        assert_eq!(env["DROIDVM_SHIM_PARCEL_MB"], "512");
    }

    #[test]
    fn ready_bridges_and_codecs_are_attached() {
        let files = staged(&[
            "hw-bridge.ready",
            "hw-bridge.sock",
            "buttons.sock",
            "buttons-input.json",
            "motion.sock",
            "motion-input.json",
            "audio.sock",
            "wifi.ready",
            "/dev/video32",
        ]);
        let l = Launch { touch: Some("/dev/input/event3".into()), ..launch() };
        let p = plan(&l, &|f| files.contains(f), &|_| Some("02:aa:bb:cc:dd:ee\n".into())).unwrap();
        let a = joined(&p);
        assert!(a.contains("--input evdev[path=/dev/input/event3] --input custom[path=/st/buttons.sock,config-path=/st/buttons-input.json]"));
        assert!(a.contains("--virtio-mmio-net --net tap-name=oneos0,mac=02:aa:bb:cc:dd:ee"));
        assert!(
            a.contains("--virtio-snd backend=socket,playback_path=/st/audio.sock,capture=true,num_output_streams=2")
        );
        assert!(a.contains("--pre-alloc drm-host-mb=8,media-host-mb=96"));
        assert!(a.contains("--virtio-mmio-media --virtio-media kind=decoder,backend=msm-vidc --virtio-mmio-bridge"));
        assert!(!a.contains("kind=encoder"));
    }

    #[test]
    fn refusals() {
        let files = staged(&[]);
        let ok = |l: &Launch| plan(l, &|f| files.contains(f), &|_| None);
        assert!(ok(&Launch { vcpus: 5, ..launch() }).is_err());
        assert!(ok(&Launch { thermal: "hot".into(), ..launch() }).is_err());
        assert!(ok(&Launch { planes: "auto".into(), ..launch() }).is_err());
        assert!(ok(&Launch { mem_mib: 512, ..launch() }).is_err());
        assert!(plan(&launch(), &|_| false, &|_| None).unwrap_err().contains("not staged"));
        // A malformed MAC leaves the network out.
        let files = staged(&["wifi.ready"]);
        let p = plan(&launch(), &|f| files.contains(f), &|_| Some("not-a-mac".into())).unwrap();
        assert!(!joined(&p).contains("--net"));
    }

    #[test]
    fn profile_prints_one_table() {
        let v = profile_vars("cool", 6).unwrap();
        assert!(
            v.contains("CPU_L0_P0=2745600\n")
                && v.contains("GPU_L3_MHZ=389\n")
                && v.contains("BATT_SHUTDOWN_MC=48000\n")
        );
        assert!(
            v.contains("CPU_CLUSTERS='0,1,2 3,4,5'\n") && v.contains("CPU_AFFINITY_AUTO='0=0:1=1:2=2:3=6:4=7:5=4'\n")
        );
        assert!(profile_vars("x", 8).is_err() && profile_vars("auto", 7).is_err());
    }

    #[test]
    fn parse_flags() {
        let (l, dry) = parse(
            ["--stage", "/s", "--mem", "4096", "--cpus", "4", "--guest-size", "1320x2868", "--no-audio", "--dry-run"]
                .map(String::from)
                .to_vec(),
        )
        .unwrap();
        assert!(
            dry && !l.audio && l.vcpus == 4 && l.guest_width == 1320 && l.guest_height == 2868 && l.mem_mib == 4096
        );
        assert!(parse(vec!["--bogus".into()]).is_err());
    }
}
