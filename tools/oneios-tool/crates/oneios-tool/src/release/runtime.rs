use super::{Args, Lane};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
};

const REPO: &str = "akshaynexus/OneiOS";
const PROFILES: [&str; 3] = ["24B156", "24A446", "24C69"];
/// Builds that only the Gunyah guest kit carries (currently empty: 24C69 ships a hosted session kernel and add-on too).
const GUNYAH_ONLY: [&str; 0] = [];
const GUEST_TOOLS: &[&str] = &[
    "scripts/ios",
    "scripts/lib/oneios-tool.sh",
    "tools/oneios-tool/crates/oneios-ios",
    "tools/oneios-tool/crates/oneios-common",
    "tools/oneios-tool/crates/oneios-json",
    "tools/oneios-tool/crates/oneios-sym",
    "tools/oneios-tool/crates/oneios-image",
    "tools/oneios-tool/crates/oneios-tweaks",
];

fn path_error(path: &Path, e: impl std::fmt::Display) -> String {
    format!("{}: {e}", path.display())
}

fn mkdir(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(|e| path_error(path, e))
}

fn clear(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(path_error(path, e)),
    }
}

fn bytes(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| path_error(path, e))
}

fn nonempty(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn absolute(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let path = root.join(path);
    fs::canonicalize(&path).map_err(|e| path_error(&path, e))
}

fn verify_file(root: &Path, suffix: &str, allow_empty: bool) -> Result<(), String> {
    let f = root.join(suffix);
    if if allow_empty { f.is_file() } else { nonempty(&f) } {
        Ok(())
    } else {
        Err(format!("missing or empty release member: {}", f.display()))
    }
}

pub(super) fn metal_kind(root: &Path, args: &Args) -> String {
    if args.no_metal {
        return "none".into();
    }
    if let Some(dir) = &args.metal_dir {
        let read = |path: &Path| {
            fs::read_to_string(root.join(path).join("NativeAdrenoMetal.runtime"))
                .ok()
                .map(|s| s.split_whitespace().collect::<String>())
        };
        if args.metal_more_dir.iter().any(|p| read(p).as_deref() == Some("624bab3")) {
            return "624bab3".into();
        }
        return read(dir).unwrap_or_else(|| "unknown".into());
    }
    default_metal_kind(args.metal_rt, args.metal_legacy).into()
}

fn default_metal_kind(metal_rt: bool, legacy: bool) -> &'static str {
    if legacy {
        "624bab3"
    } else if metal_rt {
        "rt"
    } else {
        "nativemetal"
    }
}

fn may_stage_metal(kind: &str, build_only: bool, allow_legacy: Option<&str>) -> bool {
    kind != "624bab3" || build_only || allow_legacy == Some("1")
}

pub(super) fn validate(root: &Path, args: &Args) -> Result<(), String> {
    if !args.metal_more_dir.is_empty() && args.metal_dir.is_none() {
        return Err("--metal-more-dir requires --metal-dir".into());
    }
    if let Some(dir) = &args.metal_dir {
        verify_file(&absolute(root, dir)?, "NativeAdrenoMetal.bundle/NativeAdrenoMetal", true)?;
    }
    for dir in &args.metal_more_dir {
        verify_file(&absolute(root, dir)?, "NativeAdrenoMetal.bundle/oneios-target", true)?;
    }
    if let Some(dir) = &args.metal_amd_dir {
        let dir = absolute(root, dir)?;
        verify_file(&dir, "OneiOSRadeonMetal.bundle/OneiOSRadeonMetal", true)?;
        verify_file(&dir, "gl/OneiOSRadeonGL.bundle/OneiOSRadeonGL", true)?;
    }
    if let Some(dir) = &args.gunyah_host_dir {
        let dir = absolute(root, dir)?;
        verify_file(&dir, "crosvm", false)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if fs::metadata(dir.join("crosvm")).map_err(|e| path_error(&dir, e))?.permissions().mode() & 0o111 == 0 {
                return Err(format!("{}/crosvm is not executable", dir.display()));
            }
        }
        verify_file(&dir, "edk2-gunyah.fd", true)?;
    }
    let allow_legacy = env::var("ONEIOS_ALLOW_LEGACY_METAL").ok();
    if !may_stage_metal(&metal_kind(root, args), args.build_only, allow_legacy.as_deref()) {
        return Err("refusing to publish legacy 624bab3 without ONEIOS_ALLOW_LEGACY_METAL=1".into());
    }
    if !args.build_only && args.no_metal {
        return Err("use --build-only for a runtime built with --no-metal".into());
    }
    Ok(())
}

fn sha(path: &Path) -> Result<String, String> {
    let mut file = fs::File::open(path).map_err(|e| path_error(path, e))?;
    let mut hash = Sha256::new();
    let mut buf = [0; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| path_error(path, e))?;
        if n == 0 {
            return Ok(format!("{:x}", hash.finalize()));
        }
        hash.update(&buf[..n]);
    }
}

fn untar(lane: &mut Lane, archive: &Path, dest: &Path) -> Result<(), String> {
    mkdir(dest)?;
    lane.run(lane.exec("tar", &["--use-compress-program", "zstd", "-xf"]).arg(archive).arg("-C").arg(dest))
}

fn packages(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|f| {
            f.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|n| n.starts_with("xnu-") && n.ends_with(".tar.zst"))
        })
        .collect();
    files.sort();
    files
}

fn kernel_inputs(lane: &mut Lane) -> Result<(PathBuf, Vec<PathBuf>), String> {
    let root = lane.ctx.root.clone();
    let out = lane.ctx.out.clone();
    let a = env::var_os("ONEIOS_RELEASE_KERNEL_24A446").filter(|v| !v.is_empty());
    let b = env::var_os("ONEIOS_RELEASE_KERNEL_24B156").filter(|v| !v.is_empty());
    match (a, b) {
        (None, None) => {}
        (Some(a), Some(b)) => {
            let a = absolute(&root, Path::new(&a))?;
            let b = absolute(&root, Path::new(&b))?;
            if a == b {
                return Err("expected two distinct local kernel directories".into());
            }
            for dir in [&a, &b] {
                verify_file(dir, "xnu.macho", false)?;
                verify_file(dir, "xnu.macho.build.json", false)?;
            }
            lane.phase("Using two local source-built kernels");
            return Ok((b, vec![a]));
        }
        _ => return Err("set both ONEIOS_RELEASE_KERNEL_24A446 and ONEIOS_RELEASE_KERNEL_24B156".into()),
    }
    let pin_path = root.join("kernel/release-kernel.txt");
    let pins = match fs::read_to_string(&pin_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(path_error(&pin_path, e)),
    };
    let mut dirs = Vec::new();
    for line in pins.lines().filter(|line| !line.trim().is_empty()) {
        let mut fields = line.split_whitespace();
        let tag = fields.next().unwrap();
        let Some(digest) = fields.next() else {
            return Err(format!("missing kernel checksum for {tag}"));
        };
        if fields.next().is_some()
            || !tag.starts_with("kernel-xnu-")
            || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(format!("invalid kernel pin: {line}"));
        }
        lane.phase(&format!("Checking kernel pin {tag}"));
        let cache = root.join("out/release-local/kernel/dl").join(tag);
        let valid = |f: &PathBuf| sha(f).is_ok_and(|s| s.eq_ignore_ascii_case(digest));
        let file = match packages(&cache).into_iter().find(valid) {
            Some(f) => f,
            None => {
                clear(&cache)?;
                mkdir(&cache)?;
                lane.run(
                    lane.exec(
                        "gh",
                        &["release", "download", tag, "--repo", REPO, "--pattern", "xnu-*.tar.zst", "--dir"],
                    )
                    .arg(&cache),
                )?;
                packages(&cache)
                    .into_iter()
                    .find(valid)
                    .ok_or_else(|| format!("kernel {tag}: no archive matches the pinned SHA-256"))?
            }
        };
        let dir = if dirs.is_empty() { out.join("kernel") } else { out.join(format!("kernel-{}", dirs.len())) };
        untar(lane, &file, &dir)?;
        dirs.push(dir);
    }
    if dirs.is_empty() {
        lane.phase("No kernel pinned; packaging runtime only");
        return Ok((out.join("no-kernel"), dirs));
    }
    Ok((dirs.remove(0), dirs))
}

// Preserve the shell driver's cache keys so existing release caches remain useful.
fn plugin_key(ctx: &super::Context, inputs: &[&str]) -> String {
    let exec = |program: &str, args: &[&str]| {
        let mut command = ctx.command(program);
        command.args(args);
        command
    };
    let mut data = String::new();
    for p in inputs {
        if let Some(ext) = p.strip_prefix("ext:") {
            let dir = format!("external/{ext}");
            let sha = raw(exec("git", &["-C", &dir, "rev-parse", "HEAD"]));
            let dirty = raw(exec("git", &["-C", &dir, "status", "--porcelain"])).lines().count();
            data.push_str(&format!("{ext} {} {dirty}\n", sha.trim_end()));
        } else if p.contains(['/', '.']) {
            let sha = raw(exec("git", &["rev-parse", &format!("HEAD:{p}")]));
            data.push_str(&format!("{p} {}\n", sha.trim_end()));
        } else {
            data.push_str(&format!("{p}\n"));
        }
    }
    data.push_str(&raw(exec("rustc", &["+1.98.0", "--version"])));
    if let Some(first) = raw(exec("clang", &["--version"])).lines().next() {
        data.push_str(first);
        data.push('\n');
    }
    if let Some(home) = env::var_os("HOME") {
        let dir = PathBuf::from(home).join(".config/swiftpm/swift-sdks");
        let mut sdks: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|p| p.path().is_dir() && !p.file_name().to_string_lossy().starts_with('.'))
            .map(|e| e.path())
            .collect();
        sdks.sort();
        for sdk in sdks {
            data.push_str(&format!("{}/\n", sdk.display()));
        }
    }
    format!("{:x}", Sha256::digest(data.as_bytes()))[..16].to_owned()
}

fn raw(mut cmd: Command) -> String {
    cmd.output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

fn copy_tree(lane: &mut Lane, src: &Path, dst: &Path) -> Result<(), String> {
    mkdir(dst.parent().ok_or_else(|| path_error(dst, "missing parent"))?)?;
    let mut cmd = lane.exec("cp", &["-a"]);
    if cfg!(target_os = "linux") {
        cmd.arg("--reflink=auto");
    }
    lane.run(cmd.arg(src).arg(dst))
}

fn cached(
    lane: &mut Lane,
    name: &str,
    inputs: &[&str],
    dest: &Path,
    build: impl FnOnce(&mut Lane) -> Result<(), String>,
) -> Result<(), String> {
    let key = plugin_key(&lane.ctx, inputs);
    cached_with_key(lane, name, &key, dest, build)
}

fn cached_with_key(
    lane: &mut Lane,
    name: &str,
    key: &str,
    dest: &Path,
    build: impl FnOnce(&mut Lane) -> Result<(), String>,
) -> Result<(), String> {
    let dir = lane.ctx.root.join("out/release-cache").join(name);
    let entry = dir.join(key);
    if entry.is_dir() {
        lane.phase(&format!("{name}: cached ({key})"));
        clear(dest)?;
        return copy_tree(lane, &entry, dest);
    }
    lane.phase(&format!("Building {name}"));
    build(lane)?;
    let tmp = dir.join(format!("{key}.part-{}", std::process::id()));
    clear(&tmp)?;
    if let Err(err) = copy_tree(lane, dest, &tmp) {
        clear(&tmp)?;
        return Err(err);
    }
    if let Err(e) = fs::rename(&tmp, &entry) {
        clear(&tmp)?;
        if !entry.is_dir() {
            return Err(path_error(&entry, e));
        }
    }
    let mut entries: Vec<_> = fs::read_dir(&dir)
        .map_err(|e| path_error(&dir, e))?
        .flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|s| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.metadata().ok().and_then(|m| m.modified().ok())));
    for old in entries.iter().skip(3) {
        clear(&old.path())?;
    }
    Ok(())
}

fn space_list(paths: &[PathBuf]) -> Result<String, String> {
    paths
        .iter()
        .map(|p| {
            p.to_str()
                .filter(|s| !s.chars().any(char::is_whitespace))
                .ok_or_else(|| path_error(p, "this package input list cannot contain whitespace"))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(|v| v.join(" "))
}

fn addon(lane: &mut Lane, dest: &Path, compat: &Path) -> Result<(), String> {
    lane.run(
        lane.tool(&["ios", "addon"])
            .arg(dest.join("NativeAdrenoMetal.gpuaddon"))
            .arg("--metal")
            .arg(dest.join("NativeAdrenoMetal.bundle"))
            .arg("--camera")
            .arg(dest.join("camera/H9ISP.mediacapture"))
            .arg("--compat")
            .arg(compat),
    )
}

fn allowed_member(name: &str) -> bool {
    if name.is_empty() || name.split('/').any(|c| c.is_empty() || c == "." || c == "..") {
        return false;
    }
    if matches!(name, "runtime.json" | "NOTICE" | "LICENSE" | "LICENSE.ikernel") {
        return true;
    }
    let Some((dir, inner)) = name.split_once('/') else {
        return false;
    };
    if matches!(dir, "bin" | "lib" | "scripts") {
        return true;
    }
    if dir != "kernel" {
        return false;
    }
    let file = match inner.split_once('/') {
        Some((profile, file)) if profile.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_uppercase()) => file,
        Some(_) => return false,
        None => inner,
    };
    matches!(file, "xnu.macho" | "xnu.macho.build.json" | "gpuaddon" | "gpuaddon.cdhashes")
}

const GUNYAH_HOST_INPUTS: &[&str] = &[
    "gunyah-host",
    "runtime/gunyah",
    "tools/oneios-tool/crates/oneios-tool/src/build_gunyah",
    "tools/oneios-tool/crates/oneios-tool/src/build_ikernel.rs",
];

pub(super) fn warm_gunyah_host_key(ctx: &super::Context) -> Option<String> {
    let key = plugin_key(ctx, GUNYAH_HOST_INPUTS);
    ctx.root.join("out/release-cache/gunyah-host").join(&key).is_dir().then_some(key)
}

pub(super) fn prepare_gunyah(lane: &mut Lane, args: &Args) -> Result<(), String> {
    let gunyah = lane.ctx.root.join("out/gunyah");
    if args.gunyah_host_dir.is_none() {
        let dir = lane.ctx.out.join("gunyah-host");
        let key = lane.ctx.gunyah_host_cache_key.clone().unwrap_or_else(|| plugin_key(&lane.ctx, GUNYAH_HOST_INPUTS));
        cached_with_key(lane, "gunyah-host", &key, &dir, |l| {
            l.run(l.tool(&["build", "gunyah", "host"]).env("ONEIOS_GUNYAH_OUT", &gunyah))?;
            copy_tree(l, &gunyah.join("host"), &dir)
        })?;
    }
    if args.gunyah_loaders || args.gunyah_guest_kit {
        let target = if args.gunyah_guest_kit { "guest-kit" } else { "loaders" };
        lane.run(lane.tool(&["build", "gunyah", target]).env("ONEIOS_GUNYAH_OUT", &gunyah))?;
    }
    Ok(())
}

fn await_gunyah(ready: std::sync::mpsc::Receiver<Result<(), String>>) -> Result<(), String> {
    ready
        .recv()
        .map_err(|_| format!("{}: no result", super::GUNYAH_BLOCKED))?
        .map_err(|error| format!("{}: {error}", super::GUNYAH_BLOCKED))
}

pub(super) fn run(
    lane: &mut Lane,
    args: &Args,
    gunyah_ready: Option<std::sync::mpsc::Receiver<Result<(), String>>>,
) -> Result<(), String> {
    let root = lane.ctx.root.clone();
    let out = lane.ctx.out.clone();
    let files = lane.ctx.files.clone();
    let version = lane.ctx.version.clone();
    let amd_enabled = !args.no_metal_amd;
    let gunyah_enabled = !args.no_gunyah;
    let loaders_enabled = args.gunyah_loaders || args.gunyah_guest_kit;
    let (kernel, more_kernels) = kernel_inputs(lane)?;
    verify_file(&root, "external/virglrenderer/src/drm/drm2kgsl/drm2kgsl_renderer.c", true)
        .map_err(|e| format!("{e}; run scripts/setup/get-references.sh virglrenderer"))?;

    let mut package_args = Vec::<(&str, PathBuf)>::new();
    let mut more_metal = Vec::new();
    if !args.no_metal {
        if let Some(path) = &args.metal_dir {
            let guest = absolute(&root, path)?;
            package_args.push(("METAL_DIR", guest.clone()));
            if guest.join("camera/H9ISP.mediacapture").is_file() {
                package_args.push(("CAMERA_DIR", guest.join("camera")));
            }
            if guest.join("NativeAdrenoMetal.gpuaddon").is_file() {
                package_args.push(("METAL_BOOT_ADDON", "1".into()));
            }
            more_metal = args.metal_more_dir.iter().map(|p| absolute(&root, p)).collect::<Result<_, _>>()?;
        } else {
            let guest = out.join("guest");
            let compat = guest.join("compat");
            let metal_kind = default_metal_kind(args.metal_rt, args.metal_legacy);
            let dir_flavor = match metal_kind {
                "624bab3" => "default",
                "rt" => "rt",
                _ => "nativemetal",
            };
            let gunyah_only = if args.gunyah_guest_kit { &GUNYAH_ONLY[..] } else { &[] };
            for (index, target) in PROFILES.iter().chain(gunyah_only).copied().enumerate() {
                let dir = if index == 0 { guest.clone() } else { out.join(format!("guest-{target}")) };
                let key_target = format!("iPhone18,2 {target}");
                let mut inputs = vec![key_target.as_str(), metal_kind, "userland/metal", "drivers/brightness"];
                inputs.extend_from_slice(GUEST_TOOLS);
                if metal_kind == "nativemetal" {
                    inputs.extend_from_slice(&["ext:UniXNU-NativeMetal", "ext:mesa-unixnu"]);
                } else {
                    inputs.extend_from_slice(&[
                        "ext:NativeMetal",
                        "ext:metal2vulkan",
                        "ext:mesa-droidvm",
                        "ext:Droid-VM-UniXNU",
                        "ext:NativeAdreno",
                        "ext:AdrenoPM4",
                        "ext:NativeMobileDisplay",
                    ]);
                }
                cached(lane, &format!("metal-{dir_flavor}-{target}"), &inputs, &dir, |l| {
                    let mut cmd = l.tool(&["build", "guest", "metal", "--build", target, "--out"]);
                    cmd.arg(&dir);
                    match metal_kind {
                        "624bab3" => {
                            cmd.arg("--no-metal-rt");
                        }
                        "rt" => {
                            cmd.arg("--metal-rt");
                        }
                        _ => {}
                    }
                    l.run(&mut cmd)
                })?;
                if index == 0 {
                    let mut camera_inputs = vec!["camera", "userland/camera"];
                    camera_inputs.extend_from_slice(GUEST_TOOLS);
                    cached(lane, "camera", &camera_inputs, &guest.join("camera"), |l| {
                        l.run(l.tool(&["build", "guest", "camera", "--build", target, "--out"]).arg(&guest))
                    })?;
                    let mut compat_inputs = vec![
                        "compat",
                        "tools/sapd/compat",
                        "tools/sapd/fairplay_serve.c",
                        "tools/oneios-tool/crates/oneios-tool/src/build_sapd.rs",
                    ];
                    compat_inputs.extend_from_slice(GUEST_TOOLS);
                    cached(lane, "compat", &compat_inputs, &compat, |l| {
                        l.run(l.tool(&["build", "guest", "compat", "--out"]).arg(&compat))
                    })?;
                } else {
                    clear(&dir.join("camera"))?;
                    copy_tree(lane, &guest.join("camera"), &dir.join("camera"))?;
                    if index < PROFILES.len() {
                        more_metal.push(dir.clone());
                    }
                }
                addon(lane, &dir, &compat)?;
                if index >= PROFILES.len() {
                    let to = out.join("gunyah-addon").join(target);
                    clear(&to)?;
                    fs::create_dir_all(&to).map_err(|e| path_error(&to, e))?;
                    for suffix in ["", ".cdhashes"] {
                        let from = dir.join(format!("NativeAdrenoMetal.gpuaddon{suffix}"));
                        fs::copy(&from, to.join(format!("gpuaddon{suffix}"))).map_err(|e| path_error(&from, e))?;
                    }
                }
            }
            package_args.extend([
                ("CAMERA_DIR", guest.join("camera")),
                ("METAL_DIR", guest),
                ("METAL_BOOT_ADDON", "1".into()),
            ]);
        }
    }
    if amd_enabled {
        let dir = if let Some(d) = &args.metal_amd_dir {
            absolute(&root, d)?
        } else {
            let dir = out.join("guest-a56");
            let mut inputs =
                vec!["a56", "userland/metal-amd", "tools/oneios-tool/crates/oneios-tool/src/build_guest.rs"];
            inputs.extend_from_slice(GUEST_TOOLS);
            inputs.push("ext:mesa-droidvm");
            cached(lane, "metal-a56", &inputs, &dir, |l| {
                l.run(l.tool(&["build", "guest", "radeon", "--out"]).arg(&dir))
            })?;
            dir
        };
        package_args.push(("METAL_AMD_DIR", dir));
    }
    let gunyah = root.join("out/gunyah");
    if let Some(ready) = gunyah_ready {
        lane.phase("Waiting for Gunyah outputs");
        await_gunyah(ready)?;
    }
    // Construct the command after its producers finish so it gets the current CPU share.
    let mut package = lane.tool(&["build", "package", "--with-ikernel"]);
    package
        .env("OUT_DIR", &files)
        .env("KERNEL_DIR", &kernel)
        .env("KERNEL_MORE_DIRS", space_list(&more_kernels)?)
        .env("METAL_MORE_DIRS", space_list(&more_metal)?)
        .env_remove("WITH_GUNYAH")
        .env_remove("GUNYAH_LOADERS_DIR")
        .env_remove("GUNYAH_KERNEL_SEED_DIR")
        .env_remove("GUNYAH_ADDON_DIR")
        .envs(package_args);
    if !args.no_metal {
        package.env("REQUIRE_METAL", "1");
    }
    if amd_enabled {
        package.env("REQUIRE_METAL_AMD", "1");
    }
    if gunyah_enabled {
        let dir = if let Some(d) = &args.gunyah_host_dir { absolute(&root, d)? } else { out.join("gunyah-host") };
        package.arg("--with-gunyah").env("GUNYAH_HOST_DIR", dir);
        if loaders_enabled {
            package.env("GUNYAH_LOADERS_DIR", gunyah.join("loaders"));
            if args.gunyah_guest_kit {
                package.env("GUNYAH_KERNEL_SEED_DIR", gunyah.join("kernel-seed"));
                package.env("GUNYAH_ADDON_DIR", out.join("gunyah-addon"));
            }
        }
    }
    lane.phase("Assembling runtime package");
    lane.run(package.arg(&version))?;
    lane.phase("Verifying runtime package");
    check_package(lane, args, &gunyah, loaders_enabled)?;
    lane.run(lane.exec(".github/scripts/check-phone-tool.sh", &[&version]).env("OUT_DIR", &files))
}

fn check_package(lane: &mut Lane, args: &Args, gunyah: &Path, loaders_enabled: bool) -> Result<(), String> {
    let root = lane.ctx.root.clone();
    let out = lane.ctx.out.clone();
    let archive = lane.ctx.files.join(format!("oneios-runtime-{}-arm64.tar.zst", lane.ctx.version));
    let unpacked = out.join("runtime-unpacked");
    let members = lane.capture(lane.exec("tar", &["--use-compress-program", "zstd", "-tf"]).arg(&archive))?;
    if members.lines().next() != Some("runtime.json") {
        return Err("runtime.json is not the first member".into());
    }
    if let Some(bad) = members.lines().find(|n| !allowed_member(n)) {
        return Err(format!("unexpected runtime archive member: {bad}"));
    }
    fs::write(out.join("members.txt"), members).map_err(|e| path_error(&out, e))?;
    untar(lane, &archive, &unpacked)?;
    for f in ["bin/xnuhost", "bin/gpuctl"] {
        let contents = bytes(&unpacked.join(f))?;
        let needle = b"this build has no drm2kgsl";
        if contents.windows(needle.len()).any(|w| w == needle) {
            return Err(format!("{f} was built without drm2kgsl"));
        }
    }
    let checks = root.join("scripts/release/ikernel-members.txt");
    for f in fs::read_to_string(&checks).map_err(|e| path_error(&checks, e))?.lines() {
        verify_file(&unpacked, f, f.ends_with("/wire-version-3"))?;
    }
    let manifest = unpacked.join("runtime.json");
    let json: Value = serde_json::from_slice(&bytes(&manifest)?).map_err(|e| path_error(&manifest, e))?;
    if !args.no_gunyah {
        for f in [
            "bin/oneios-gunyah",
            "lib/gunyah/crosvm",
            "lib/gunyah/edk2-gunyah.fd",
            "lib/gunyah/mods/gunyah-host-share-gki-6.6.ko",
            "lib/gunyah/mods/gh-unmovable-gki-6.6.ko",
            "lib/gunyah/mods/udmabuf-gki-6.6.ko",
            "lib/gunyah/mods/gunyah-host-share-gki-6.1.ko",
            "lib/gunyah/mods/gunyah-kvcalloc-gki-6.1.ko",
            "lib/gunyah/mods/gh-unmovable-gki-6.1.ko",
            "lib/gunyah/mods/udmabuf-gki-6.1.ko",
            "lib/gunyah/mods/gunyah-host-share-gki-6.12.ko",
            "lib/gunyah/mods/gh-unmovable-gki-6.12.ko",
            "lib/gunyah/mods/udmabuf-gki-6.12.ko",
            "lib/gunyah/ksu/gh-hugepage-reserve/gh_hugepage_reserve.ko",
            "lib/gunyah/ksu/gh-hugepage-reserve/gh_hugepage_reserve-gki-6.1.ko",
            "lib/gunyah/ksu/gh-hugepage-reserve/gh_hugepage_reserve-gki-6.12.ko",
        ] {
            verify_file(&unpacked, f, false)?;
        }
        if json["gunyah_runner"].as_str() != Some("bin/oneios-gunyah") {
            return Err("runtime.json names no Gunyah runner".into());
        }
        let compare = |f: &str| {
            if bytes(&gunyah.join(f))? == bytes(&unpacked.join("lib/gunyah").join(f))? {
                Ok(())
            } else {
                Err(format!("Gunyah package member changed: {f}"))
            }
        };
        if loaders_enabled {
            for f in ["UniXNU.efi", "DarwinBoot.efi", "unixnu.toml", "LICENSES.txt", "manifest.json"] {
                compare(&format!("loaders/{f}"))?;
            }
        }
        if args.gunyah_guest_kit {
            compare("kernel-seed/manifest.json")?;
        }
    }
    lane.run(lane.exec("runtime/package/elf-check.sh", &[]).arg(&unpacked))?;
    if !args.no_metal {
        lane.run(lane.tool(&["ios", "check-release-addons"]).arg(&unpacked).arg("--source").arg(&root))?;
        let target = json["metal"]["target"].as_str().ok_or("runtime.json names no Metal plugin")?;
        let hashes = json["metal"].get("cdhashes").ok_or("runtime.json names no Metal hashes")?;
        let camera = json["camera"]["cdhash"].as_str().unwrap_or("none");
        let kind = match metal_kind(&root, args).as_str() {
            "rt" => "metal2vulkan-rt".to_owned(),
            "624bab3" => "624bab3 (legacy)".to_owned(),
            other => other.to_owned(),
        };
        fs::write(out.join("metal.txt"), format!("{target}\n{hashes}\n{camera}\n{kind}\n"))
            .map_err(|e| path_error(&out, e))?;
    }
    if !args.no_metal_amd {
        let target = json["metal_a56"]["target"].as_str().ok_or("runtime.json names no A56 GPU plugins")?;
        let hashes = json["metal_a56"].get("cdhashes").ok_or("runtime.json names no A56 GPU hashes")?;
        fs::write(out.join("metal-a56.txt"), format!("{target}\n{hashes}\n")).map_err(|e| path_error(&out, e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gunyah_failure_or_missing_result_blocks_packaging() {
        use std::sync::mpsc;
        for result in [Some(Ok(())), Some(Err("firmware failed".into())), None] {
            let (send, receive) = mpsc::channel();
            let expected = matches!(&result, Some(Ok(())));
            if let Some(result) = result {
                send.send(result).unwrap();
            }
            drop(send);
            assert_eq!(await_gunyah(receive).is_ok(), expected);
        }
    }

    #[test]
    fn checks_package_member_allowlist_before_unpacking() {
        for file in [
            "runtime.json",
            "LICENSE.ikernel",
            "bin/gpuctl",
            "lib/gunyah/loaders/UniXNU.efi",
            "kernel/xnu.macho",
            "kernel/24B156/gpuaddon.cdhashes",
            "scripts/oneios_return.sh",
        ] {
            assert!(allowed_member(file), "{file}");
        }
        for file in [
            "../runtime.json",
            "bin/../../outside",
            "lib//escape",
            "lib/",
            "kernel/xnu.macho/extra",
            "kernel/24b156/gpuaddon",
            "inputs/Apple.ipsw",
            "runtime.json.bak",
        ] {
            assert!(!allowed_member(file), "{file}");
        }
    }

    #[test]
    fn default_metal_is_nativemetal_and_legacy_publication_requires_explicit_approval() {
        assert_eq!(default_metal_kind(false, false), "nativemetal");
        assert_eq!(default_metal_kind(true, false), "rt");
        assert_eq!(default_metal_kind(false, true), "624bab3");
        assert!(may_stage_metal("nativemetal", false, None));
        assert!(may_stage_metal("rt", false, None));
        assert!(may_stage_metal("624bab3", true, None));
        assert!(!may_stage_metal("624bab3", false, None));
        assert!(!may_stage_metal("624bab3", false, Some("0")));
        assert!(may_stage_metal("624bab3", false, Some("1")));
    }

    #[test]
    fn package_lists_refuse_ambiguous_paths() {
        assert_eq!(space_list(&[PathBuf::from("/a"), PathBuf::from("/b")]).unwrap(), "/a /b");
        assert!(space_list(&[PathBuf::from("/has spaces")]).is_err());
    }
}
