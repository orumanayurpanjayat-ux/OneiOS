//! Explicit, non-destructive recovery of the staged V54 firmware.

use super::{disk_space, optional, regular, staged_volume_pins, supported_build, verify_root};
use anyhow::{bail, ensure, Context, Result};
use oneios_fwprep::install;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub(super) fn refuse_live_repair(stage: &Path) -> Result<()> {
    ensure!(!live(stage)?, "an iOS session is running: return to One UI before repairing iKernel");
    Ok(())
}

pub(super) fn live(stage: &Path) -> Result<bool> {
    let path = stage.join("session/xnuhost.pid");
    if optional(&path)?.is_none() {
        return Ok(false);
    }
    regular(&path)?;
    if let Ok(pid) = fs::read_to_string(path)?.trim().parse::<u32>() {
        match fs::read(format!("/proc/{pid}/cmdline")) {
            Ok(cmd) => return Ok(cmd.split(|&b| b == 0).any(|arg| arg.ends_with(b"xnuhost"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e).context("checking whether iOS is running"),
        }
    }
    Ok(false)
}

pub(super) fn repair_firmware(
    stage: &Path,
    stage_fd: &File,
    kernel: &Path,
    root: &Path,
    problem: &anyhow::Error,
) -> Result<()> {
    ensure!(root == stage.join("ikernel-root"), "{problem}. Automatic repair does not change a custom iKernel root");
    let message = problem.to_string();
    if message.contains("/sbin/launchd: No such file or directory") {
        return repair_launchd(stage, stage_fd, kernel, root);
    }
    ensure!(
        message.contains("cache directory ") || message.contains("dyld_shared_cache_arm64e"),
        "{problem}. This repair can restore a missing launchd or the dyld cache; other system files were not changed"
    );
    let (build, image) = verified_image(stage, root, stage_fd, 1, 10)?;

    let work = stage.join(".ikernel-cryptex-repair");
    fs::DirBuilder::new().mode(0o700).create(&work).context(
        "cannot start iKernel repair; check for a previous .ikernel-cryptex-repair backup (never removed automatically)",
    )?;
    let cleanup = oneios_common::job::temp(&work);
    let candidate = work.join("OS");
    fs::create_dir(&candidate)?;
    println!("iKernel: restoring the {build} cryptex and shared cache");
    install::extract_v54_os_cryptex(&image, &candidate)
        .map_err(|e| anyhow::anyhow!("restoring the OS cryptex: {e}"))?;
    disk_space(stage_fd, 2)?;

    // Never follow a redirected directory or go near private/var or the native APFS disk.
    let mut parent = root.to_owned();
    for part in ["private", "preboot", "Cryptexes"] {
        parent.push(part);
        if optional(&parent)?.is_none() {
            fs::create_dir(&parent)?;
        }
        require_direct_dir(&parent)?;
    }
    let live = parent.join("OS");
    let had_old = optional(&live)?.is_some();
    refuse_live_repair(stage)?;
    if had_old {
        require_direct_dir(&live)?;
    }

    // From this point the work folder may hold the old firmware. Never let cleanup remove it,
    // even if the process is interrupted or the rollback fails.
    cleanup.keep();
    publish_cryptex(&candidate, &live, had_old, || verify_root(kernel, root))?;
    if had_old {
        println!("iKernel: original OS cryptex preserved at {}", candidate.display());
    } else {
        fs::remove_dir(&work).ok();
    }
    println!("iKernel: repaired the OS cryptex; iOS data was not changed");
    Ok(())
}

fn verified_image(stage: &Path, root: &Path, stage_fd: &File, index: usize, min_gib: u64) -> Result<(String, PathBuf)> {
    regular(&root.join(".system-volume")).context("no standard firmware install marker; existing files kept")?;
    let build = install::root_build(root).map_err(|e| anyhow::anyhow!("checking the installed iKernel build: {e}"))?;
    let spec = supported_build(&build).ok_or_else(|| {
        anyhow::anyhow!("automatic iKernel repair needs a 24C69 or 24B156 root; found {build}. Existing files kept")
    })?;
    let info = stage.join("image.conf");
    regular(&info)?;
    ensure!(
        fs::read_to_string(&info)?.lines().any(|line| line == format!("build={build}")),
        "automatic iKernel repair needs the matching {build} image; existing files kept"
    );
    let volumes = staged_volume_pins(stage, spec)?;
    let (name, len, hash) = &volumes[index];
    let image = stage.join("image").join(name);
    ensure!(regular(&image)? == *len, "unexpected {name} size; existing files kept");
    disk_space(stage_fd, min_gib)?;
    println!("iKernel: checking the original {build} {name}");
    ensure!(oneios_common::sha256_file(&image)?.1 == *hash, "unexpected {build} {name} SHA-256; existing files kept");

    Ok((build, image))
}

fn check_sbin(path: &Path) -> Result<()> {
    require_direct_dir(path)?;
    ensure!(fs::symlink_metadata(path)?.mode() & 0o022 == 0, "refusing group- or world-writable sbin");
    Ok(())
}

fn repair_launchd(stage: &Path, stage_fd: &File, kernel: &Path, root: &Path) -> Result<()> {
    let sbin = root.join("sbin");
    let launchd_only = optional(&sbin)?.is_some();
    if launchd_only {
        check_sbin(&sbin)?;
        ensure!(optional(&sbin.join("launchd"))?.is_none(), "refusing to replace an existing /sbin/launchd");
    }
    let (build, image) = verified_image(stage, root, stage_fd, 0, 1)?;
    let work = stage.join(".ikernel-launchd-repair");
    fs::DirBuilder::new().mode(0o700).create(&work).context("creating a private launchd repair directory")?;
    let _cleanup = oneios_common::job::temp(&work);
    let target = if launchd_only { "sbin/launchd" } else { "sbin" };
    let staged = work.join("sbin");
    fs::create_dir(&staged)?;
    println!("iKernel: restoring /{target} from the verified {build} system image");
    install::extract_v54_sbin(&image, &staged, launchd_only)
        .map_err(|e| anyhow::anyhow!("restoring /{target}: {e}"))?;
    let launchd = staged.join("launchd");
    ensure!(regular(&launchd)? > 0, "refusing to install an empty launchd");
    ensure!(fs::metadata(&launchd)?.permissions().mode() & 0o111 != 0, "launchd is not executable");
    File::open(&launchd)?.sync_all().context("syncing restored launchd")?;
    // The switch runs with umask 077. Publish a traversable firmware directory
    // in one no-replace rename, never unpack into a partly installed root.
    if !launchd_only {
        fs::set_permissions(&staged, fs::Permissions::from_mode(0o755))?;
    }
    refuse_live_repair(stage)?;
    if launchd_only {
        check_sbin(&sbin)?;
    } else {
        require_direct_dir(root)?;
    }
    publish_launchd(&work.join(target), &root.join(target), || verify_root(kernel, root))?;
    println!("iKernel: restored /{target}; iOS data was not changed");
    Ok(())
}

fn publish_launchd(candidate: &Path, live: &Path, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    let original = fs::symlink_metadata(candidate)?;
    rename_without_replacing(candidate, live)
        .with_context(|| format!("could not restore {} without replacing an existing entry", live.display()))?;
    if let Err(problem) = verify() {
        let current = fs::symlink_metadata(live).context("launchd changed before repair could roll back")?;
        ensure!(
            (current.dev(), current.ino()) == (original.dev(), original.ino()),
            "{problem:#}; refusing to roll back a launchd changed by another process"
        );
        fs::rename(live, candidate).with_context(|| format!("{problem:#}; could not roll back the new launchd"))?;
        bail!("{problem:#}; launchd repair rolled back and iOS data was not changed");
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_without_replacing(a: &Path, b: &Path) -> std::io::Result<()> {
    rename_atomic(a, b, libc::RENAME_NOREPLACE as libc::c_uint)
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn rename_without_replacing(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("launchd repair needs atomic no-replace rename on the phone"))
}

fn require_direct_dir(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == path,
        "refusing to change linked or non-directory firmware path {}",
        path.display()
    );
    Ok(())
}

const ICON_CACHE: &str = "private/var/containers/Shared/SystemGroup/systemgroup.com.apple.lsd.iconscache/Library/Caches/com.apple.IconsCache";

// The index and its bitmap store must be moved together. Never walk inside
// the cache or copy it across filesystems, even for rollback.
pub(super) fn move_icons(stage: &Path, root: &Path, restore: bool) -> Result<()> {
    let cache = root.join(ICON_CACHE);
    let backup = stage.join("icon-recovery");
    let saved = backup.join("com.apple.IconsCache");
    let mut dir = root.to_owned();
    for part in Path::new(ICON_CACHE).parent().unwrap().components() {
        dir.push(part);
        require_direct_dir(&dir)?;
    }
    let present = optional(&cache)?.is_some();
    if present {
        require_direct_dir(&cache)?;
    }
    if restore {
        require_direct_dir(&backup)?;
        require_direct_dir(&saved)?;
        refuse_live_repair(stage)?;
        if present {
            exchange(&saved, &cache)?;
            println!("iKernel: restored icon cache, replacement saved at {}", saved.display());
        } else {
            rename_without_replacing(&saved, &cache)?;
            println!("iKernel: restored icon cache");
        }
    } else if present {
        if optional(&backup)?.is_none() {
            fs::DirBuilder::new().mode(0o700).create(&backup)?;
        }
        require_direct_dir(&backup)?;
        refuse_live_repair(stage)?;
        rename_without_replacing(&cache, &saved)
            .with_context(|| format!("cannot move icon cache, check for an earlier backup at {}", saved.display()))?;
        println!("iKernel: saved icon cache at {} for next-boot rebuild", saved.display());
    } else {
        println!("iKernel: no icon cache to rebuild");
    }
    Ok(())
}

fn publish_cryptex(candidate: &Path, live: &Path, had_old: bool, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    if had_old {
        exchange(candidate, live).context("could not swap in the repaired cryptex; original left in place")?;
    } else {
        fs::rename(candidate, live).context("could not install the missing cryptex")?;
    }
    if let Err(problem) = verify() {
        let restored = if had_old { exchange(live, candidate) } else { fs::rename(live, candidate) };
        if let Err(err) = restored {
            bail!(
                "{problem:#}; rollback failed ({err}). Firmware copies kept at {} and {}",
                live.display(),
                candidate.display()
            );
        }
        bail!("{problem:#}; previous firmware restored and the iOS data was not changed");
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
pub(super) fn exchange(a: &Path, b: &Path) -> std::io::Result<()> {
    rename_atomic(a, b, libc::RENAME_EXCHANGE as libc::c_uint)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn rename_atomic(a: &Path, b: &Path, flags: libc::c_uint) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: two live, NUL-terminated path strings. On error the exchange changes neither path.
    let rc =
        unsafe { libc::syscall(libc::SYS_renameat2, libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), flags) };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
pub(super) fn exchange(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("repair needs atomic directory exchange on the phone"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn icon_recovery_moves_the_store_as_a_unit_and_keeps_both_copies_on_restore() {
        use std::os::unix::fs::symlink;
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        let cache = root.join(ICON_CACHE);
        let saved = stage.join("icon-recovery/com.apple.IconsCache");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("index"), "one").unwrap();
        fs::write(cache.join("bitmap"), "two").unwrap();
        let ino = cache.metadata().unwrap().ino();
        assert!(super::super::icons(&stage, false).is_err()); // no V54 identity
        symlink(&root, stage.join("icon-recovery")).unwrap();
        assert!(move_icons(&stage, &root, false).is_err());
        fs::remove_file(stage.join("icon-recovery")).unwrap();
        move_icons(&stage, &root, false).unwrap();
        assert!(!cache.exists());
        assert_eq!(saved.metadata().unwrap().ino(), ino);
        symlink(&saved, &cache).unwrap();
        assert!(move_icons(&stage, &root, true).is_err());
        fs::remove_file(&cache).unwrap();
        move_icons(&stage, &root, true).unwrap();
        assert_eq!(fs::read(cache.join("bitmap")).unwrap(), b"two");
        move_icons(&stage, &root, false).unwrap();
        fs::create_dir(&cache).unwrap();
        fs::write(cache.join("index"), "new").unwrap();
        assert!(move_icons(&stage, &root, false).is_err());
        move_icons(&stage, &root, true).unwrap();
        assert_eq!(fs::read(cache.join("index")).unwrap(), b"one");
        assert_eq!(fs::read(saved.join("index")).unwrap(), b"new");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn repair_swaps_only_the_firmware_and_rolls_back_a_bad_replacement() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        let live = root.join("private/preboot/Cryptexes/OS");
        let candidate = stage.join(".ikernel-cryptex-repair/OS");
        fs::create_dir_all(root.join("private/var")).unwrap();
        fs::create_dir_all(&live).unwrap();
        fs::create_dir_all(&candidate).unwrap();
        fs::create_dir(stage.join("disks")).unwrap();
        fs::write(root.join("private/var/keep"), b"user data").unwrap();
        fs::write(stage.join("disks/disk0s1"), b"native disk").unwrap();
        fs::write(live.join("cache"), b"old").unwrap();
        fs::write(candidate.join("cache"), b"new").unwrap();

        let err = publish_cryptex(&candidate, &live, true, || {
            assert_eq!(fs::read(live.join("cache")).unwrap(), b"new");
            bail!("bad replacement")
        })
        .unwrap_err();
        assert!(err.to_string().contains("previous firmware restored"));
        assert_eq!(fs::read(live.join("cache")).unwrap(), b"old");

        publish_cryptex(&candidate, &live, true, || Ok(())).unwrap();
        assert_eq!(fs::read(live.join("cache")).unwrap(), b"new");
        assert_eq!(fs::read(candidate.join("cache")).unwrap(), b"old");
        assert_eq!(fs::read(root.join("private/var/keep")).unwrap(), b"user data");
        assert_eq!(fs::read(stage.join("disks/disk0s1")).unwrap(), b"native disk");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn launchd_repair_is_no_clobber_and_reverts_failed_validation() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        fs::create_dir_all(root.join("sbin")).unwrap();
        fs::create_dir_all(root.join("private/var")).unwrap();
        fs::create_dir(stage.join("disks")).unwrap();
        fs::write(root.join("private/var/keep"), b"data").unwrap();
        fs::write(stage.join("disks/disk0s1"), b"disk").unwrap();
        let live = root.join("sbin/launchd");
        let candidate = stage.join("staged-launchd");
        fs::write(&candidate, b"stock").unwrap();
        fs::write(&live, b"existing").unwrap();
        assert!(publish_launchd(&candidate, &live, || panic!("must not validate")).is_err());
        assert_eq!(fs::read(&live).unwrap(), b"existing");
        fs::remove_file(&live).unwrap();
        let err = publish_launchd(&candidate, &live, || {
            assert_eq!(fs::read(&live).unwrap(), b"stock");
            bail!("another missing component")
        })
        .unwrap_err();
        assert!(err.to_string().contains("rolled back"));
        assert!(!live.exists());
        assert!(candidate.exists());
        publish_launchd(&candidate, &live, || Ok(())).unwrap();
        assert_eq!(fs::read(&live).unwrap(), b"stock");
        assert_eq!(fs::read(root.join("private/var/keep")).unwrap(), b"data");
        assert_eq!(fs::read(stage.join("disks/disk0s1")).unwrap(), b"disk");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn missing_sbin_is_published_as_a_unit_and_never_clobbers_a_racing_install() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        let live = root.join("sbin");
        let staged = stage.join(".ikernel-launchd-repair/sbin");
        fs::create_dir_all(root.join("private/var")).unwrap();
        fs::write(root.join("private/var/keep"), "saved").unwrap();
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("launchd"), "stock").unwrap();
        fs::write(staged.join("another"), "sibling").unwrap();
        fs::create_dir(&live).unwrap();
        assert!(publish_launchd(&staged, &live, || panic!("must not validate")).is_err());
        fs::remove_dir(&live).unwrap();
        assert!(publish_launchd(&staged, &live, || bail!("bad root")).is_err());
        assert!(!live.exists());
        assert!(staged.join("another").is_file());
        publish_launchd(&staged, &live, || Ok(())).unwrap();
        assert_eq!(fs::read(live.join("launchd")).unwrap(), b"stock");
        assert_eq!(fs::read(live.join("another")).unwrap(), b"sibling");
        assert_eq!(fs::read(root.join("private/var/keep")).unwrap(), b"saved");
    }

    #[test]
    fn missing_sbin_checks_identity_first_and_rejects_unsafe_paths() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        let sbin = root.join("sbin");
        let kernel = stage.join("runtime/bin/ikernel");
        let fd = File::open(&stage).unwrap();
        fs::create_dir(&root).unwrap();
        let problem = anyhow::anyhow!("/sbin/launchd: No such file or directory (os error 2)");
        let refused = || repair_firmware(&stage, &fd, &kernel, &root, &problem).unwrap_err().to_string();
        assert!(refused().contains("no standard firmware install marker"));
        assert!(!sbin.exists());
        std::os::unix::fs::symlink(stage.join("runtime"), &sbin).unwrap();
        assert!(refused().contains("linked or non-directory"));
        assert!(!stage.join("runtime/launchd").exists());
        fs::remove_file(&sbin).unwrap();
        fs::write(&sbin, "keep").unwrap();
        assert!(refused().contains("linked or non-directory"));
        assert_eq!(fs::read(&sbin).unwrap(), b"keep");
        fs::remove_file(&sbin).unwrap();
        fs::create_dir(&sbin).unwrap();
        fs::set_permissions(&sbin, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(refused().contains("writable sbin"));
        fs::set_permissions(&sbin, fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink("missing", sbin.join("launchd")).unwrap();
        assert!(refused().contains("existing /sbin/launchd"));
    }

    #[test]
    fn missing_launchd_uses_system_repair_and_refuses_unidentified_roots() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let root = stage.join("ikernel-root");
        fs::create_dir_all(root.join("sbin")).unwrap();
        fs::set_permissions(root.join("sbin"), fs::Permissions::from_mode(0o755)).unwrap();
        let kernel = stage.join("runtime/bin/ikernel");
        fs::write(
            &kernel,
            "#!/bin/sh
printf '%s\n' '/sbin/launchd: No such file or directory (os error 2)' >&2
exit 2
",
        )
        .unwrap();
        let err = super::super::local_with_repair(&stage, false, true).unwrap_err();
        assert!(err.to_string().contains("no standard firmware install marker"), "{err:#}");
        assert!(!root.join("sbin/launchd").exists());
        assert!(!stage.join(".ikernel-launchd-repair").exists());
        assert!(!stage.join(".ikernel-cryptex-repair").exists());
    }

    #[test]
    fn missing_firmware_is_installed_and_failed_check_reverts_it() {
        let (stage, _cleanup) = super::super::tests::fixture();
        let live = stage.join("missing");
        let candidate = stage.join("staged");
        fs::create_dir(&candidate).unwrap();
        assert!(publish_cryptex(&candidate, &live, false, || bail!("bad replacement")).is_err());
        assert!(!live.exists());
        assert!(candidate.exists());
        publish_cryptex(&candidate, &live, false, || Ok(())).unwrap();
        assert!(live.is_dir());
        assert!(!candidate.exists());
    }
}
