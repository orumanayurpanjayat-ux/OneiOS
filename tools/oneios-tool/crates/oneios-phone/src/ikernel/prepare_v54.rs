//! Prepare the takeover root before the switch drops Android services. This is
//! deliberately independent of the standalone developer root (ikernel/root).

mod guest;
mod repair;
pub(super) mod storage;
pub(super) mod upgrade;
use repair::{refuse_live_repair, repair_firmware};

use super::{enrich_identity_file, load_sync_identity_profile, sync_native_cellular, Adb};
use crate::adb::STAGE;
use anyhow::{ensure, Context, Result};
use oneios_fwprep::{install, launchd, registry};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

const TREE: &str = "DeviceTree.v54ap.im4p";
pub(super) const TREE_SHA: &str = "deca7bb0a630db97c48b11bfc52df1c08142ace26780ae91405afb54e6bbe4d6";
pub(super) const TREE_24C69_SIZE: u64 = 68_429;
pub(super) const TREE_24C69_SHA: &str = "4f64b1ba878e9192bdcbd139d33b1ac18d4b084148ecad0d29a9ccdc44aabdc2";
const PROFILE_24B156: &str = "runtime/lib/profiles/ios-27.2.1-iPhone18-2.toml";
const PROFILE_24C69: &str = "runtime/lib/profiles/ios-27.3-iPhone18-2.toml";
const BUNDLE: &str = "reims-graphics.bundle";
const GIB: u64 = 1 << 30;
// Known plain 24B156 images. Verify the actual inputs, even after a fast
// image ID check. Guest newfs will run from the resulting System volume.
const VOLUMES_24B156: [(&str, u64, &str); 2] = [
    ("os.img", 10_580_131_840, "dbd4bad7728c37d0ba727aa2001c9927d83f05aa8783837f63a70a1a6bff9be8"),
    ("systemos.img", 6_322_913_280, "351e055403cbdbc44f8908b8bb98d5104f3297a0054df21a875cdc4b48145bbb"),
];
// Pinned root_hash SHA-384 digests from profiles/ios-27.3-iPhone18,2.toml.
const ROOTHASH_24C69: [(&str, &str); 2] = [
    (
        "trust/os.root_hash",
        "73772adf5776727bc74c58eed48952383f5782c78aedc5bf7d58b6d7fd86118ffa586a0e2ce557e0b6a729b968379086",
    ),
    (
        "trust/system.root_hash",
        "bf2cdee3bfa49d697eb92c2d79e8d7c8ac14be2ae78d421ff3d420d654cce35c105fc2c36bd2f3bc6aa8a1f8ed896255",
    ),
];

#[derive(Clone, Copy)]
pub(super) struct V54Build {
    pub build: &'static str,
    pub profile: &'static str,
    pub tree_size: u64,
    pub tree_sha: &'static str,
}

pub(super) fn supported_build(build: &str) -> Option<V54Build> {
    match build {
        "24B156" => Some(V54Build { build: "24B156", profile: PROFILE_24B156, tree_size: 68_474, tree_sha: TREE_SHA }),
        "24C69" => Some(V54Build {
            build: "24C69",
            profile: PROFILE_24C69,
            tree_size: TREE_24C69_SIZE,
            tree_sha: TREE_24C69_SHA,
        }),
        _ => None,
    }
}

pub(super) fn staged_image_build(stage: &Path) -> Result<V54Build> {
    let info = stage.join("image.conf");
    regular(&info)?;
    let text = fs::read_to_string(&info)?;
    let build = text.lines().find_map(|line| line.strip_prefix("build=")).unwrap_or("");
    supported_build(build).ok_or_else(|| {
        anyhow::anyhow!(
            "automatic iKernel preparation needs iPhone18,2 build 24C69 or 24B156 (staged image is {}). Select XNU for other images",
            if build.is_empty() { "unknown" } else { build }
        )
    })
}

fn sha384_hex(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha384};
    let bytes = fs::read(path).with_context(|| path.display().to_string())?;
    let digest = Sha384::digest(&bytes);
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn manifest_file_entry(manifest: &serde_json::Value, rel: &str) -> Result<(u64, String)> {
    let files = manifest["files"].as_array().context("image/manifest.json has no files list")?;
    let entry = files
        .iter()
        .find(|item| item["path"].as_str() == Some(rel))
        .with_context(|| format!("image/manifest.json is missing {rel}"))?;
    let size = entry["size"].as_u64().with_context(|| format!("image/manifest.json: invalid size for {rel}"))?;
    let sha = entry["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .with_context(|| format!("image/manifest.json: invalid sha256 for {rel}"))?;
    Ok((size, sha.to_ascii_lowercase()))
}

fn sums_file_sha(sums: &str, rel: &str) -> Option<String> {
    let mut matches = sums.lines().filter_map(|line| {
        let mut parts = line.splitn(2, "  ");
        let sha = parts.next()?;
        let path = parts.next()?;
        (path == rel && sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit())).then(|| sha.to_ascii_lowercase())
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// Resolve the expected (name, size, sha256) pins for a staged hosted image volume (`os.img` or `systemos.img`).
/// 24B156 uses hardcoded plain volume digests; 24C69 verifies manifest.json, image.sha256 and Apple's pinned root_hash SHA-384s.
pub(super) fn staged_volume_pins(stage: &Path, spec: V54Build) -> Result<[(String, u64, String); 2]> {
    if spec.build == "24B156" {
        return Ok(VOLUMES_24B156.map(|(n, s, h)| (n.to_owned(), s, h.to_owned())));
    }
    let image = stage.join("image");
    let manifest_path = image.join("manifest.json");
    regular(&manifest_path)?;
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest_path)?).context("parsing staged image/manifest.json")?;
    ensure!(
        manifest["name"].as_str() == Some("oneios-image") && manifest["format"].as_u64() == Some(1),
        "unexpected staged image manifest format"
    );
    ensure!(
        manifest["build"].as_str() == Some(spec.build) && manifest["device"].as_str() == Some("iPhone18,2"),
        "staged image manifest is not iPhone18,2 {}",
        spec.build
    );
    let sums_path = stage.join("image.sha256");
    regular(&sums_path)?;
    let sums = fs::read_to_string(&sums_path)?;
    for (rel, want_sha384) in ROOTHASH_24C69 {
        let path = image.join(rel);
        let (exp_size, exp_sha) = manifest_file_entry(&manifest, rel)?;
        ensure!(regular(&path)? == exp_size, "unexpected {rel} size in staged {} image", spec.build);
        ensure!(
            sums_file_sha(&sums, rel).as_deref() == Some(exp_sha.as_str()),
            "image.sha256 does not match manifest.json for {rel}"
        );
        ensure!(
            oneios_common::sha256_file(&path)?.1 == exp_sha,
            "unexpected {rel} SHA-256 in staged {} image",
            spec.build
        );
        ensure!(
            sha384_hex(&path)? == want_sha384,
            "staged {} image {rel} does not match Apple's pinned digest",
            spec.build
        );
    }
    let mut out = Vec::with_capacity(2);
    for name in ["os.img", "systemos.img"] {
        let (size, sha) = manifest_file_entry(&manifest, name)?;
        ensure!(
            sums_file_sha(&sums, name).as_deref() == Some(sha.as_str()),
            "image.sha256 does not match manifest.json for {name}"
        );
        out.push((name.to_owned(), size, sha));
    }
    Ok([out.remove(0), out.remove(0)])
}

pub(super) fn remote(adb: &Adb, check: bool, repair: bool) -> Result<()> {
    adb.refuse_in_session()?;
    let option = if check {
        " --check"
    } else if repair {
        " --repair"
    } else {
        ""
    };
    let text = adb.root_ok(
        &format!("{STAGE}/runtime/bin/oneios-tool phone ikernel prepare-v54 --local {STAGE}{option}"),
        "preparing the native iKernel root",
    )?;
    print!("{text}");
    Ok(())
}

pub(super) fn optional(path: &Path) -> Result<Option<fs::Metadata>> {
    match path.symlink_metadata() {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| path.display().to_string()),
    }
}

pub(super) fn regular(path: &Path) -> Result<u64> {
    let m = path.symlink_metadata().with_context(|| path.display().to_string())?;
    ensure!(m.is_file() && path.canonicalize()? == path, "expected an ordinary file at {}", path.display());
    Ok(m.len())
}

pub(super) fn configured_root(stage: &Path) -> Result<(PathBuf, String)> {
    let mut configured = "";
    let mut config = String::new();
    for name in ["image/xnuhost.conf", "image/overlay/userland/xnuhost.conf", "config/xnuhost.conf"] {
        let path = stage.join(name);
        if optional(&path)?.is_some() {
            regular(&path)?;
            config.push_str(&fs::read_to_string(&path)?);
            config.push('\n');
        }
    }
    for line in config.lines() {
        if let Some(value) = line.trim_ascii().strip_prefix("ikernel-root=") {
            configured = value;
        }
    }
    // oneios_switch.sh binds the stage at /data in the session namespace.
    let path = Path::new(if configured.is_empty() { "/data/ikernel-root" } else { configured });
    ensure!(
        path.is_absolute() && !path.components().any(|part| part == Component::ParentDir),
        "ikernel-root must be an absolute guest path without '..'"
    );
    let root = match path.strip_prefix("/data") {
        Ok(rel) => stage.join(rel),
        Err(_) => path.to_owned(),
    };
    Ok((root, config))
}

fn verify_root(kernel: &Path, root: &Path) -> Result<()> {
    let status = Command::new(kernel)
        .arg("--root")
        .arg(root)
        .arg("--check-root")
        .output()
        .context("running iKernel's native root check")?;
    ensure!(
        status.status.success(),
        "incomplete iKernel root {}: {}. Preserve it and repair the installation or select XNU",
        root.display(),
        String::from_utf8_lossy(&status.stderr).trim()
    );
    Ok(())
}

pub(super) fn available_bytes(dir: &File) -> Result<u64> {
    let mut vfs = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: dir owns the descriptor and the writable struct is used only on success.
    let stat = unsafe {
        if libc::fstatvfs(dir.as_raw_fd(), vfs.as_mut_ptr()) != 0 {
            return Err(std::io::Error::last_os_error()).context("checking free space for iKernel");
        }
        vfs.assume_init()
    };
    u64::from(stat.f_bavail).checked_mul(u64::from(stat.f_frsize)).context("invalid volume size")
}

fn disk_space(dir: &File, gib: u64) -> Result<()> {
    let available = available_bytes(dir)?;
    ensure!(available >= gib * GIB, "iKernel needs {gib} GiB free on /data ({} GiB available)", available / GIB);
    Ok(())
}

fn tree_source(stage: &Path, spec: V54Build) -> Result<Option<PathBuf>> {
    // On-phone image builds retain this member. Older IPSWs used the same name.
    let cached = stage.join("make/inputs").join(TREE);
    if optional(&cached)?.is_some()
        && regular(&cached)? == spec.tree_size
        && oneios_common::sha256_file(&cached)?.1 == spec.tree_sha
    {
        return Ok(Some(cached));
    }
    let profile = stage.join(spec.profile);
    regular(&profile)
        .with_context(|| format!("no cached V54 tree or bundled {} profile. Update the runtime", spec.build))?;
    ensure!(
        oneios_image::profile_os(profile.to_str().context("profile path")?)
            .is_some_and(|os| os.build == spec.build && os.device == "iPhone18,2"),
        "wrong V54 firmware profile"
    );
    Ok(None)
}

fn fetch_tree(stage: &Path, work: &Path, spec: V54Build) -> Result<PathBuf> {
    println!("iKernel: fetching the {} device tree from Apple's IPSW", spec.build);
    let dest = work.join("inputs");
    oneios_image::fetch(
        stage.join(spec.profile).to_str().context("profile path")?,
        dest.to_str().context("inputs path")?,
        1,
        Some("devicetree"),
        None,
        false,
    )
    .map_err(|e| anyhow::anyhow!("V54 device tree fetch: {e}"))?;
    let path = dest.join(TREE);
    ensure!(
        regular(&path)? == spec.tree_size && oneios_common::sha256_file(&path)?.1 == spec.tree_sha,
        "wrong {} device tree",
        spec.build
    );
    Ok(path)
}

fn check_bundle(stage: &Path) -> Result<PathBuf> {
    let bundle = stage.join("runtime/lib/guest").join(BUNDLE);
    for name in ["Info.plist", "reims-graphics", "wire-version-3"] {
        let len = regular(&bundle.join(name)).context("missing native Reims files. Update the runtime")?;
        ensure!(len > 0 || name == "wire-version-3", "empty Reims {name}");
    }
    Ok(bundle)
}

fn configure(root: &Path, config: &str) -> Result<()> {
    let baseband = Command::new("/system/bin/getprop")
        .arg("gsm.version.baseband")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok());
    let profile = load_sync_identity_profile(Some(config), baseband.as_deref());
    let dir = root.join(registry::REGISTRY_DIR);
    let (dt, _) = registry::read_device_tree(&dir.join(registry::REGISTRY_TREE)).map_err(|e| anyhow::anyhow!("{e}"))?;
    let reg = registry::build_registry_with_identity(&dt, true, &profile);
    fs::write(dir.join("registry.bin"), registry::serialize_registry(&registry::node_value(&reg)))?;
    enrich_identity_file(&dir.join("identity"), &profile)?;
    launchd::sync_ikernel_daemons(root, sync_native_cellular(config)?)
        .map_err(|e| anyhow::anyhow!("native daemons: {e}"))?;
    Ok(())
}

fn publish(work: &Path, root: &Path) -> Result<()> {
    // The disk lives beside the guest root. Publish the root last. Directory
    // rename cannot replace a nonempty directory, including an older Data tree.
    let disks = root.parent().context("no stage")?.join("disks");
    fs::rename(work.join("disks"), &disks).context("publishing the native APFS disk")?;
    if let Err(err) = fs::rename(work.join("root"), root) {
        fs::rename(&disks, work.join("disks")).context("rolling back native disk publication")?;
        return Err(err).context("publishing the native root");
    }
    Ok(())
}

// A concurrent fork can inherit the locked file description until its exec.
// Closing our descriptor alone would then leave the next check falsely busy.
struct StageLock(File);

impl Drop for StageLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

pub(super) fn icons(stage: &Path, restore: bool) -> Result<()> {
    ensure!(stage.canonicalize()? == stage, "refusing linked stage");
    let fd = File::open(stage)?;
    fd.try_lock().context("another iKernel preparation is running")?;
    let _lock = StageLock(fd);
    refuse_live_repair(stage)?;
    ensure!(!upgrade::exchange::pending(stage)?, "complete interrupted V54 selection first");
    let (root, _) = configured_root(stage)?;
    ensure!(root == stage.join("ikernel-root") && root.canonicalize()? == root, "refusing custom or linked root");
    ensure!(guest::v54(stage, &root)?, "icon recovery requires a verified V54 root");
    repair::move_icons(stage, &root, restore)
}

pub(super) fn local_with_repair(stage: &Path, check: bool, repair: bool) -> Result<()> {
    let stage = &stage.canonicalize().context("opening OneiOS stage")?;
    if repair {
        refuse_live_repair(stage)?;
    }
    let kernel = stage.join("runtime/bin/ikernel");
    regular(&kernel)?;
    let stage_fd = File::open(stage)?;
    stage_fd.try_lock().context("another iKernel preparation is running")?;
    let lock = StageLock(stage_fd);
    if check && upgrade::exchange::pending(stage)? {
        println!("iKernel root needs preparation before takeover (interrupted V54 selection)");
        return Ok(());
    }
    upgrade::exchange::recover(stage, check)?;
    let (root, config) = configured_root(stage)?;
    if repair {
        ensure!(root == stage.join("ikernel-root"), "automatic repair does not change a custom iKernel root");
    }
    if let Some(m) = optional(&root)? {
        ensure!(
            m.is_dir() && root.canonicalize()? == root,
            "refusing linked or non-directory iKernel root {}",
            root.display()
        );
        if fs::read_dir(&root)?.next().is_some() {
            if let Err(problem) = verify_root(&kernel, &root) {
                if !repair {
                    return Err(problem);
                }
                repair_firmware(stage, &lock.0, &kernel, &root, &problem)?;
            }
            if root == stage.join("ikernel-root") && guest::v54(stage, &root)? {
                let model = guest::android_model()?;
                let os_build = install::root_build(&root).map_err(|e| anyhow::anyhow!("{e}"))?;
                let payload = guest::Payload::load(stage, &config, &model, &os_build)?;
                if !payload.current(&root)? {
                    if check {
                        println!("iKernel root needs preparation before takeover (V54 guest update)");
                        return Ok(());
                    }
                    payload.install(stage, &root, &config)?;
                    println!("iKernel guest updated");
                }
                if check && storage::stale(stage, &root)? {
                    println!("iKernel root needs preparation before takeover (refresh iOS storage)");
                    return Ok(());
                }
                if !check {
                    storage::prepare(&root)?;
                    // A reported or uncertain live session keeps its old trees.
                    if matches!(repair::live(stage), Ok(false)) {
                        oneios_fwprep::data::clear_set_aside(&root);
                    }
                }
            }
            println!("iKernel root ready");
            return Ok(());
        }
    }
    ensure!(!repair, "iKernel root is missing or empty; use normal first-time preparation instead of repair");
    ensure!(
        root == stage.join("ikernel-root"),
        "custom ikernel-root {} is missing or empty. Prepare it or clear the override",
        root.display()
    );
    ensure!(
        optional(&stage.join("disks"))?.is_none(),
        "a previous native disks directory exists. Preserve it and repair the original iKernel root"
    );
    let work = stage.join(".ikernel-prepare");
    ensure!(
        optional(&work)?.is_none(),
        "an interrupted .ikernel-prepare directory exists. Inspect and move it aside before retrying"
    );
    let image = stage.join("image");
    let spec = staged_image_build(stage)?;
    let volumes = staged_volume_pins(stage, spec)?;
    for (name, size, _) in &volumes {
        ensure!(
            regular(&image.join(name))? == *size,
            "unexpected {name} size. Install the original iPhone18,2 {} image",
            spec.build
        );
    }
    let model = guest::android_model()?;
    let payload = guest::Payload::load(stage, &config, &model, spec.build)?;
    let tree = tree_source(stage, spec)?;
    disk_space(&lock.0, 24)?;
    if check {
        println!(
            "iKernel root needs preparation before takeover ({})",
            if tree.is_some() { "local image" } else { "Apple device tree download required" }
        );
        return Ok(());
    }
    println!("iKernel: verifying the {} system and OS cryptex", spec.build);
    for (name, _, hash) in &volumes {
        ensure!(
            oneios_common::sha256_file(image.join(name))?.1 == *hash,
            "unexpected {} {name} SHA-256. Restore the original image",
            spec.build
        );
    }

    fs::DirBuilder::new()
        .mode(0o700)
        .create(&work)
        .context("creating .ikernel-prepare (check for an interrupted preparation)")?;
    let _cleanup = oneios_common::job::temp(&work);
    let tree = match tree {
        Some(path) => path,
        None => fetch_tree(stage, &work, spec)?,
    };
    let tmp = work.join("root");
    fs::create_dir(&tmp)?;
    install::install_v54_image(&image, &tree, &tmp, &kernel).map_err(|e| anyhow::anyhow!("preparing V54: {e}"))?;
    ensure!(
        install::root_build(&tmp).map_err(|e| anyhow::anyhow!("{e}"))? == spec.build,
        "unexpected System build extracted from {} image",
        spec.build
    );
    configure(&tmp, &config)?;
    payload.install(stage, &tmp, &config)?;
    verify_root(&kernel, &tmp)?;
    disk_space(&lock.0, 2)?;
    storage::prepare(&tmp)?;
    publish(&work, &root)?;
    println!("iKernel root prepared");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::sync::atomic::{AtomicUsize, Ordering};

    pub(super) fn fixture() -> (PathBuf, oneios_common::job::Temp) {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "oneios-v54-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let cleanup = oneios_common::job::temp(&path);
        fs::create_dir_all(path.join("runtime/bin")).unwrap();
        let kernel = path.join("runtime/bin/ikernel");
        fs::write(
            &kernel,
            r#"#!/bin/sh
[ "$#" = 3 ] && [ "$1" = --root ] && [ "$3" = --check-root ] && [ -s "$2/fixture.cache" ] || exit 2
"#,
        )
        .unwrap();
        fs::set_permissions(&kernel, fs::Permissions::from_mode(0o700)).unwrap();
        (path, cleanup)
    }

    fn local(stage: &Path, check: bool) -> Result<()> {
        local_with_repair(stage, check, false)
    }

    #[test]
    fn stage_unlocks_even_when_a_child_keeps_a_duplicate_descriptor() {
        let (stage, _cleanup) = fixture();
        let file = File::open(&stage).unwrap();
        file.try_lock().unwrap();
        let lock = StageLock(file);
        let inherited = lock.0.try_clone().unwrap();
        let next = File::open(&stage).unwrap();
        assert!(matches!(next.try_lock(), Err(std::fs::TryLockError::WouldBlock)));
        drop(lock);
        next.try_lock().unwrap();
        drop(inherited);
    }

    #[test]
    fn prepared_guest_needs_no_inputs_and_partial_data_is_preserved() {
        let (stage, _cleanup) = fixture();
        let root = stage.join("ikernel-root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("user-data"), b"keep").unwrap();
        for check in [true, false] {
            assert!(local(&stage, check).unwrap_err().to_string().contains("incomplete iKernel root"));
            assert_eq!(fs::read(root.join("user-data")).unwrap(), b"keep");
        }
        fs::write(root.join("fixture.cache"), b"valid").unwrap();
        local(&stage, true).unwrap();
        local(&stage, false).unwrap();
        assert_eq!(fs::read(root.join("user-data")).unwrap(), b"keep");
        assert!(!stage.join(".ikernel-prepare").exists());
    }

    #[test]
    fn checks_effective_session_root_and_never_installs_to_overrides_or_links() {
        let (stage, _cleanup) = fixture();
        fs::create_dir_all(stage.join("image/overlay/userland")).unwrap();
        fs::create_dir(stage.join("config")).unwrap();
        fs::write(stage.join("image/xnuhost.conf"), "ikernel-root=/data/old").unwrap();
        fs::write(stage.join("image/overlay/userland/xnuhost.conf"), "ikernel-root=/data/other").unwrap();
        let config = stage.join("config/xnuhost.conf");
        fs::write(&config, "ikernel-root=/data/custom\n").unwrap();
        assert!(local(&stage, false).unwrap_err().to_string().contains("custom ikernel-root"));
        assert!(!stage.join("custom").exists());
        fs::create_dir(stage.join("custom")).unwrap();
        fs::write(stage.join("custom/fixture.cache"), b"valid").unwrap();
        local(&stage, true).unwrap();
        fs::write(&config, "ikernel-root=/data/../custom").unwrap();
        assert!(local(&stage, false).is_err());
        fs::write(&config, "ikernel-root=/data/ikernel-root").unwrap();
        symlink("custom", stage.join("ikernel-root")).unwrap();
        assert!(local(&stage, false).unwrap_err().to_string().contains("linked"));
    }

    #[test]
    fn first_install_refuses_interrupted_work_existing_disks_or_wrong_image() {
        let (stage, _cleanup) = fixture();
        fs::create_dir(stage.join("ikernel-root")).unwrap();
        for dir in [".ikernel-prepare", "disks"] {
            fs::create_dir(stage.join(dir)).unwrap();
            assert!(local(&stage, true).unwrap_err().to_string().contains(dir));
            fs::remove_dir(stage.join(dir)).unwrap();
        }
        fs::write(stage.join("image.conf"), "build=24A446\n").unwrap();
        assert!(local(&stage, false).unwrap_err().to_string().contains("24B156"));
        assert!(!stage.join(".ikernel-prepare").exists());
    }

    #[test]
    fn publication_rolls_back_if_someone_created_guest_data() {
        let (stage, _cleanup) = fixture();
        let work = stage.join(".ikernel-prepare");
        let root = stage.join("ikernel-root");
        fs::create_dir_all(work.join("disks")).unwrap();
        fs::write(work.join("disks/disk0s1"), b"new").unwrap();
        fs::create_dir(work.join("root")).unwrap();
        fs::create_dir(&root).unwrap();
        fs::write(root.join("user-data"), b"keep").unwrap();
        assert!(publish(&work, &root).is_err());
        assert_eq!(fs::read(root.join("user-data")).unwrap(), b"keep");
        assert_eq!(fs::read(work.join("disks/disk0s1")).unwrap(), b"new");
        assert!(!stage.join("disks").exists());
    }

    #[test]
    fn staged_24c69_image_is_accepted_with_verified_manifest_and_sums() {
        let (stage, _cleanup) = fixture();
        fs::write(stage.join("image.conf"), "build=24C69\n").unwrap();
        let spec = staged_image_build(&stage).unwrap();
        assert_eq!(spec.build, "24C69");
        assert_eq!(spec.tree_size, TREE_24C69_SIZE);
        assert_eq!(spec.tree_sha, TREE_24C69_SHA);
        assert_eq!(spec.profile, PROFILE_24C69);

        // Without manifest.json or pinned root_hash files, 24C69 pins are refused.
        assert!(staged_volume_pins(&stage, spec).is_err());

        let image = stage.join("image");
        fs::create_dir_all(image.join("trust")).unwrap();
        fs::write(image.join("os.img"), b"os-bytes").unwrap();
        fs::write(image.join("systemos.img"), b"sys-bytes").unwrap();
        fs::write(image.join("trust/os.root_hash"), b"wrong").unwrap();
        fs::write(image.join("trust/system.root_hash"), b"wrong").unwrap();
        let os_sha = oneios_common::sha256_file(image.join("os.img")).unwrap().1;
        let sys_sha = oneios_common::sha256_file(image.join("systemos.img")).unwrap().1;
        let rh_os_sha = oneios_common::sha256_file(image.join("trust/os.root_hash")).unwrap().1;
        let rh_sys_sha = oneios_common::sha256_file(image.join("trust/system.root_hash")).unwrap().1;
        let files = serde_json::json!([
            { "path": "os.img", "size": 8, "sha256": os_sha },
            { "path": "systemos.img", "size": 9, "sha256": sys_sha },
            { "path": "trust/os.root_hash", "size": 5, "sha256": rh_os_sha },
            { "path": "trust/system.root_hash", "size": 5, "sha256": rh_sys_sha }
        ]);
        fs::write(
            stage.join("image.sha256"),
            format!(
                "{os_sha}  os.img\n{sys_sha}  systemos.img\n{rh_os_sha}  trust/os.root_hash\n{rh_sys_sha}  trust/system.root_hash\n"
            ),
        )
        .unwrap();

        // A manifest missing top-level build/device (e.g. nested under "os" like a TOML profile) is refused.
        let bad_schema = serde_json::json!({
            "format": 1,
            "name": "oneios-image",
            "os": { "build": "24C69", "device": "iPhone18,2" },
            "files": files,
        });
        fs::write(image.join("manifest.json"), serde_json::to_vec(&bad_schema).unwrap()).unwrap();
        assert!(staged_volume_pins(&stage, spec).unwrap_err().to_string().contains("not iPhone18,2 24C69"));

        // Real oneios-image manifest.json schema: string "os" and top-level "build" / "device".
        // Wrong root_hash SHA-384 is refused even when manifest.json and image.sha256 match each other.
        let manifest = serde_json::json!({
            "format": 1,
            "name": "oneios-image",
            "os": "iOS",
            "version": "27.3",
            "build": "24C69",
            "device": "iPhone18,2",
            "files": files,
        });
        fs::write(image.join("manifest.json"), serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert!(staged_volume_pins(&stage, spec).unwrap_err().to_string().contains("pinned digest"));
    }
}
