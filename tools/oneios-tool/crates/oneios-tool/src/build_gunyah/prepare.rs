//! Prepare the Gunyah guest from the release's assembly kit and the iOS image that is already on the phone.
//!
//! The guest reads the installed image set (STAGE/image, what Hosted XNU and iKernel were installed from). Its files get
//! a second name in the Gunyah folder (a hard link), so nothing of iOS is downloaded or stored twice. Only the kernelcache
//! and the device tree (24 MB) come from Apple's IPSW. A phone without a usable image set gets the newest iOS the kit has
//! a kernel for.

use super::{adt, firmware, ios_build, policies, says::Says, seed, sha256_file, stage, workers, Ctx, IosBuild, Result};
use oneios_common::job;
use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const USAGE: &str =
    "usage: oneios-tool build gunyah prepare --runtime DIR [--images DIR] [--source IPSW] [--stage DIR]";

fn checked_path(path: &Path) -> Result<&str> {
    path.to_str().ok_or_else(|| format!("path is not UTF-8: {}", path.display()))
}

fn read_json(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn verify_loaders(dir: &Path) -> Result<()> {
    let doc = read_json(&dir.join("manifest.json"))?;
    if doc["format"] != 1 || doc["architecture"] != "aarch64" {
        return Err("unsupported Gunyah EFI loader manifest".into());
    }
    for name in firmware::LOADER_FILES {
        let file = dir.join(name);
        let meta = file.symlink_metadata().map_err(|e| format!("{}: {e}", file.display()))?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > 32 << 20 {
            return Err(format!("{}: invalid Gunyah loader file", file.display()));
        }
        if doc["files"][name].as_str() != Some(sha256_file(&file)?.as_str()) {
            return Err(format!("{}: Gunyah loader checksum mismatch", file.display()));
        }
    }
    Ok(())
}

fn lock_workspace(dir: &Path) -> Result<File> {
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("{}: {e}", dir.display())),
    }
    use std::os::unix::fs::MetadataExt;
    let meta = dir.symlink_metadata().map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o022 != 0 {
        return Err(format!("{} must be a real directory owned by the installer", dir.display()));
    }
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(dir.join("prepare.lock"))
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let error = std::io::Error::last_os_error();
        if error.kind() == std::io::ErrorKind::WouldBlock {
            return Err("Gunyah setup is already running on this phone. Wait for it to finish, then check again".into());
        }
        return Err(format!("could not lock {}: {error}", dir.display()));
    }
    Ok(lock)
}

/// The file `image fetch` keeps a member in: its IPSW path's last part (`members`: ROLE TAB PATH TAB ...).
fn fetched_name<'a>(members: &'a str, role: &str) -> Result<&'a str> {
    members
        .lines()
        .map(|line| line.split('\t'))
        .find_map(|mut fields| (fields.next() == Some(role)).then(|| fields.next())?)
        .and_then(|path| path.rsplit('/').next())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| format!("IPSW profile has no {role} member"))
}

/// The iOS build of the installed image set, when there is a set and the kit has a kernel for it.
fn installed(dir: &Path, seeds: &[(&'static IosBuild, PathBuf)]) -> Result<Option<&'static IosBuild>> {
    let path = dir.join("manifest.json");
    if !path.is_file() {
        return Ok(None);
    }
    let manifest = read_json(&path)?;
    let (build, device) = (manifest["build"].as_str().unwrap_or("?"), manifest["device"].as_str().unwrap_or("?"));
    let ios = ios_build(build).filter(|ios| device == "iPhone18,2" && seeds.iter().any(|(b, _)| b == ios));
    let Some(ios) = ios else {
        println!("gunyah prepare: The installed iOS image ({device} {build}) has no Gunyah kernel");
        return Ok(None);
    };
    // The three volumes are hashed whole when their verified root is signed (policies). The rest is checked here.
    let files = manifest["files"].as_array().ok_or("the installed iOS image's manifest lists no files")?;
    let mut seen = 0;
    for entry in files {
        let (name, role) = (entry["path"].as_str().unwrap_or(""), entry["role"].as_str().unwrap_or(""));
        if !role.starts_with("trust-") && role != "data-seed" && name != stage::OWNER_TRUST {
            continue;
        }
        if Path::new(name).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
            return Err(format!("the installed iOS image names a file outside itself: {name}"));
        }
        if role == "data-seed" && (name != "data.seed" || entry["format"] != "tar") {
            return Err("the installed iOS image's data seed has another form".into());
        }
        if entry["sha256"].as_str() != Some(sha256_file(&dir.join(name))?.as_str()) {
            return Err(format!("the installed iOS image's {name} is damaged"));
        }
        seen += usize::from(role == "data-seed" || role.starts_with("trust-"));
    }
    if seen != 4 {
        return Err("the installed iOS image lacks its data seed or a trust cache".into());
    }
    Ok(Some(ios))
}

/// Deletes what an earlier setup left in its private work folder (several gigabytes after a setup that stopped), but for
/// the lock, the owner key and the signed roots, and what `keep` names.
fn sweep(work: &Path, keep: &[&str]) -> Result<()> {
    for entry in fs::read_dir(work).map_err(|e| format!("{}: {e}", work.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", work.display()))?;
        let name = entry.file_name();
        if ["prepare.lock", "verified-root"].iter().chain(keep).any(|k| name == *k) {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type().map_err(|e| format!("{}: {e}", path.display()))?;
        if kind.is_dir() { fs::remove_dir_all(&path) } else { fs::remove_file(&path) }
            .map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

/// After a setup: only the owner key stays. The signed roots are on the boot disk.
fn tidy(work: &Path) -> Result<()> {
    sweep(work, &[])?;
    let roots = work.join("verified-root");
    if roots.is_dir() {
        sweep(&roots, &["keys"])?;
    }
    Ok(())
}

fn prepare(runtime: &Path, images: &Path, destination: &Path, source: Option<&str>) -> Result<()> {
    let parent = destination.parent().filter(|p| p.is_dir()).ok_or("Gunyah stage parent is missing")?;
    let stage_name = destination.file_name().and_then(|n| n.to_str()).ok_or("invalid Gunyah stage name")?;
    let work = parent.join(format!(".{stage_name}.prepare"));
    let _lock = lock_workspace(&work)?;
    stage::check_destination(destination)?;
    let says = Says::start("Checking the Gunyah setup kit");
    let progress = |message: &str| says.step(message);
    let installed_set = images.join("manifest.json").is_file().then_some(images);
    // A setup the app stopped listening to may have finished by itself. One with its own copy of iOS, or with files of an
    // image that was replaced since, is made again from the installed image as long as no iOS data was made on it.
    if stage::complete(destination) && !stage::replaceable(destination, installed_set) {
        tidy(&work)?;
        progress("Gunyah guest is ready");
        return Ok(());
    }

    let loaders = runtime.join("lib/gunyah/loaders");
    let kernel = runtime.join("lib/gunyah/kernel-seed");
    verify_loaders(&loaders)?;
    let seeds = seed::seeds(&kernel)?;
    let found = installed(images, &seeds)?;
    let reuse = found.is_some();
    let ios = found.unwrap_or(seeds[0].0);
    says.version(ios.version);
    let kernel = kernel.join(ios.id);
    let profile = runtime.join("lib/profiles").join(ios.ipsw_profile);
    let profile = checked_path(&profile)?;
    if oneios_image::profile_os(profile).is_none_or(|os| os.build != ios.id || os.device != "iPhone18,2") {
        return Err("the runtime lacks the pinned Gunyah IPSW profile".into());
    }
    seed::verify(&kernel, ios)?;
    let addon = firmware::guest_addon(runtime, ios)?;
    // Leftovers of another setup: with the installed image nothing of them is needed, else a download can resume.
    let mark = work.join("ios-build");
    let same = !reuse && fs::read_to_string(&mark).is_ok_and(|b| b == ios.id);
    sweep(&work, if same { &["ipsw", "images", "ios-build"] } else { &[] })?;
    fs::write(&mark, ios.id).map_err(|e| format!("{}: {e}", mark.display()))?;
    let ctx = Ctx {
        root: runtime.to_path_buf(),
        out: work.clone(),
        build: ios.id.to_owned(),
        seeds: Vec::new(),
        images: if reuse { images.to_path_buf() } else { work.join("images") },
        kernel_kc: work.join("prelink/kernel.kc"),
        addon,
        serial: None,
        data_gb: 16,
        force: false,
        jobs: workers(),
    };
    let indir = work.join("ipsw");
    let inputs = checked_path(&indir)?;
    if reuse {
        progress(&format!("Using the installed iOS {} image", ios.version));
    } else if ctx.images.exists() {
        let manifest = read_json(&ctx.images.join("manifest.json"))?;
        if manifest["build"] != ios.id
            || manifest["device"] != "iPhone18,2"
            || manifest["profile"]["sha256"].as_str() != Some(sha256_file(Path::new(profile))?.as_str())
        {
            return Err("cached guest images use a different IPSW profile".into());
        }
        progress("Verifying the prepared guest images");
        oneios_image::verify_set(checked_path(&ctx.images)?, false)
            .map_err(|e| format!("cached guest images failed verification: {e}"))?;
    } else {
        progress(&format!("Downloading and preparing iOS {}", ios.version));
        let mut args = [
            profile,
            "--indir",
            inputs,
            "--out",
            checked_path(&ctx.images)?,
            "--vm-backend",
            "gunyah",
            "--no-kernel",
            "--no-tweaks",
            "--no-fairplay",
            "--no-sapd",
            "--resume",
        ]
        .map(str::to_owned)
        .to_vec();
        if let Some(source) = source {
            args.extend(["--source".into(), source.into()]);
        }
        if oneios_imagebuild::main(&args) != 0 {
            return Err("iOS guest image preparation failed; the resumable download was kept".into());
        }
    }

    progress("Verifying the kernelcache and device tree from the IPSW");
    oneios_image::fetch(profile, inputs, ctx.jobs, Some("kernelcache,devicetree,buildmanifest"), source, true)
        .map_err(|e| e.to_string())?;
    let members = oneios_image::profile_text(profile, "members").map_err(|e| e.to_string())?;
    let cache = work.join("kernelcache.macho");
    let identity = work.join("devicetree.bin");
    for (role, dest) in [("kernelcache", &cache), ("devicetree", &identity)] {
        oneios_image::im4p::cmd(checked_path(&indir.join(fetched_name(&members, role)?))?, checked_path(dest)?)
            .map_err(|e| e.to_string())?;
    }

    progress("Signing the guest's verified root");
    policies::build(&ctx)?;
    let owner_path = ctx.verified_root().join("trusted-key.bin");
    let owner = fs::read(&owner_path).map_err(|e| format!("{}: {e}", owner_path.display()))?;
    let template = fs::read(kernel.join("xnu.macho")).map_err(|e| format!("Gunyah kernel seed: {e}"))?;
    let xnu = work.join("xnu.macho");
    fs::write(&xnu, policies::bind_kernel(&template, &owner)?).map_err(|e| format!("{}: {e}", xnu.display()))?;

    progress("Prelinking the Gunyah kernel");
    let kb = kernel.join("kb");
    let pl = oneios_imagebuild::Prelink::from_kb(checked_path(&xnu)?, checked_path(&kb)?);
    oneios_prelink::build::build(&oneios_prelink::build::Args {
        kernel: pl.xnu,
        kernelcache: checked_path(&cache)?.into(),
        profile: pl.profile,
        reviewed: pl.reviewed,
        more_reviewed: pl.more_reviewed,
        pairs: pl.pairs,
        stubs: pl.stubs,
        xnuprelink: pl.xnuprelink,
        reference: None,
        out: checked_path(&work.join("prelink"))?.into(),
        repo: None,
        no_git: true,
        oneios_commit: None,
        xnuprelink_commit: None,
        remove_work: true,
        native: true,
    })
    .map_err(|e| format!("prelink Gunyah kernel: {e:#}"))?;

    progress("Assembling the Gunyah boot disk");
    let efi = ctx.efi();
    fs::create_dir_all(&efi).map_err(|e| format!("{}: {e}", efi.display()))?;
    for name in ["UniXNU.efi", "DarwinBoot.efi"] {
        fs::copy(loaders.join(name), efi.join(name)).map_err(|e| format!("copy {name}: {e}"))?;
    }
    adt::build_local(&ctx, &kernel.join("base.adt"), &identity)?;
    firmware::disk_with_config(&ctx, &loaders.join("unixnu.toml"))?;

    job::check().map_err(|_| "Gunyah setup stopped before installing the guest".to_owned())?;
    progress("Installing the Gunyah guest");
    stage::place(&ctx, destination)?;
    // The guest has its files. The download, the prelink and the loose boot files would only take space.
    tidy(&work)?;
    progress("Gunyah guest is ready");
    Ok(())
}

pub(super) fn run(args: &[String]) -> Result<()> {
    let (mut runtime, mut images, mut source) = (None, None, None);
    let mut destination = PathBuf::from(stage::STAGE);
    let mut words = args.iter();
    while let Some(option) = words.next() {
        let value = words.next().ok_or(USAGE)?;
        match option.as_str() {
            "--runtime" => runtime = Some(PathBuf::from(value)),
            "--images" => images = Some(PathBuf::from(value)),
            "--source" => source = Some(value.as_str()),
            "--stage" => destination = PathBuf::from(value),
            _ => return Err(USAGE.into()),
        }
    }
    let runtime = runtime.ok_or(USAGE)?;
    // The image set is beside the runtime in the OneiOS stage.
    let images = images.or_else(|| runtime.parent().map(|stage| stage.join("image"))).ok_or(USAGE)?;
    prepare(&runtime, &images, &destination, source)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build_gunyah::BUILDS;

    fn set(dir: &Path, build: &str, seed: &str) {
        fs::create_dir_all(dir.join("trust")).unwrap();
        let mut files = Vec::new();
        for (path, role) in [
            ("trust/static.trustcache", "trust-static"),
            ("trust/system.trustcache", "trust-system"),
            ("trust/app.trustcache", "trust-app"),
            ("data.seed", "data-seed"),
        ] {
            fs::write(dir.join(path), role).unwrap();
            let sha = sha256_file(&dir.join(path)).unwrap();
            files.push(serde_json::json!({"path": path, "role": role, "sha256": sha, "format": seed}));
        }
        let doc = serde_json::json!({"build": build, "device": "iPhone18,2", "files": files});
        fs::write(dir.join("manifest.json"), doc.to_string()).unwrap();
    }

    #[test]
    fn a_member_in_a_folder_of_the_ipsw_is_read_where_fetch_puts_it() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        for ios in &BUILDS {
            // The runtime's copy has another name than the repository's: the last dash is a comma there.
            let (name, model) = ios.ipsw_profile.rsplit_once('-').unwrap();
            let profile = root.join("profiles").join(format!("{name},{model}"));
            let members = oneios_image::profile_text(profile.to_str().unwrap(), "members").unwrap();
            assert_eq!(fetched_name(&members, "devicetree").unwrap(), "DeviceTree.v54ap.im4p", "{}", ios.id);
            assert_eq!(fetched_name(&members, "kernelcache").unwrap(), "kernelcache.release.v54", "{}", ios.id);
            assert!(fetched_name(&members, "none").is_err());
        }
    }

    #[test]
    fn the_installed_image_is_used_for_a_build_with_a_kernel() {
        let dir = std::env::temp_dir().join(format!("gunyah-installed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let seeds: Vec<_> = BUILDS[..2].iter().map(|b| (b, PathBuf::new())).collect();
        assert_eq!(installed(&dir, &seeds), Ok(None), "no image");
        set(&dir, "24B156", "tar");
        assert_eq!(installed(&dir, &seeds).unwrap().unwrap().id, "24B156");
        set(&dir, "24A446", "tar");
        assert_eq!(installed(&dir, &seeds), Ok(None), "the kit has no kernel for it");
        set(&dir, "24B156", "apfs-raw");
        assert!(installed(&dir, &seeds).is_err());
        set(&dir, "24B156", "tar");
        fs::write(dir.join("data.seed"), "changed").unwrap();
        assert!(
            installed(&dir, &seeds).unwrap_err().contains("damaged"),
            "never a second download for a damaged image"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_finished_setup_keeps_only_the_owner_key() {
        let dir = std::env::temp_dir().join(format!("gunyah-tidy-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for sub in ["ipsw", "images", "verified-root/keys", "verified-root/24B156/OS"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
            fs::write(dir.join(sub).join("file"), "x").unwrap();
        }
        fs::write(dir.join("prepare.lock"), "").unwrap();
        tidy(&dir).unwrap();
        let mut left: Vec<_> = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        left.sort();
        assert_eq!(left, ["prepare.lock", "verified-root"]);
        assert!(dir.join("verified-root/keys/file").is_file() && !dir.join("verified-root/24B156").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
