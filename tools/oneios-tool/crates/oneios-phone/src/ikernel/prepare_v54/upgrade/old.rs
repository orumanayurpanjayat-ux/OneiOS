//! Report or delete the installation an upgrade replaced. After `exchange` the
//! older root and disk stay in the private V54 slot as a rollback copy. Only
//! that copy goes, and only while the newest supported build is active.
use super::{
    configured_root, directory, find_old_slots, lock_stage, optional, publishable, source_build, stopped, update, GIB,
};
use anyhow::{ensure, Context, Result};
use oneios_fwprep::install;
use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// A copy is renamed to one of these first. A stopped deletion therefore never
/// leaves half a copy under the name `select-v54` would start.
const REMOVING: [&str; 2] = [".removing-root", ".removing-disks"];

struct Old {
    slot: PathBuf,
    build: Option<String>,
    bytes: u64,
}

// Sizes on disk, each hard-linked file once. Refuses another file system, so a
// mount left in the copy is never measured or deleted.
fn measure(dir: &Path, dev: u64) -> Result<u64> {
    ensure!(directory(dir)?.dev() == dev, "unexpected mount in the old iOS copy");
    let mut seen = HashSet::new();
    let mut dirs = vec![dir.to_owned()];
    let mut bytes = 0u64;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let meta = entry.metadata()?;
            ensure!(meta.dev() == dev, "unexpected mount in the old iOS copy");
            if meta.is_dir() {
                dirs.push(entry.path());
            }
            if meta.is_dir() || meta.nlink() == 1 || seen.insert(meta.ino()) {
                bytes = bytes.saturating_add(meta.blocks().saturating_mul(512));
            }
        }
    }
    Ok(bytes)
}

// The downloaded archives beside a published copy. profile.toml stays: it
// identifies the installation that is in use.
fn transfers(slot: &Path) -> Result<Vec<PathBuf>> {
    let firmware = slot.join("firmware");
    if optional(&firmware)?.is_none() {
        return Ok(Vec::new());
    }
    directory(&firmware)?;
    let mut found = Vec::new();
    for entry in fs::read_dir(firmware)? {
        let entry = entry?;
        if entry.file_name() != "profile.toml" && entry.metadata()?.is_file() {
            found.push(entry.path());
        }
    }
    Ok(found)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn no_mounts(stage: &Path) -> Result<()> {
    let stage = stage.to_str().context("stage path")?;
    let mounts = fs::read_to_string("/proc/self/mountinfo")?;
    let inside = mounts
        .lines()
        .filter_map(|l| l.split(' ').nth(4))
        .any(|m| m.strip_prefix(stage).is_some_and(|rest| rest.starts_with('/')));
    ensure!(!inside, "something is mounted in the OneiOS stage. Restart the phone first");
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn no_mounts(_: &Path) -> Result<()> {
    Ok(())
}

fn old_copies(stage: &Path, active: &str) -> Result<Vec<Old>> {
    let dev = directory(stage)?.dev();
    let owner = stage.metadata()?.uid();
    let mut found = Vec::new();
    for slot in find_old_slots(stage)? {
        let meta = directory(&slot)?;
        ensure!(meta.mode() & 0o077 == 0 && meta.uid() == owner && meta.dev() == dev, "not a private V54 slot");
        ensure!(optional(&slot.join(".prepare"))?.is_none(), "an unfinished iOS preparation is in {}", slot.display());
        let root = slot.join("root");
        let mut build = None;
        let mut bytes = 0;
        if optional(&root)?.is_some() {
            let name = install::root_build(&root).map_err(|e| anyhow::anyhow!("old iOS copy: {e}"))?;
            // A copy of the active build, or a newer one prepared and not selected, is no leftover.
            ensure!(name != active, "the copy in {} is the installed build {active}", slot.display());
            ensure!(update::SOURCES.contains(&name.as_str()), "{} holds iOS {name}, not an older copy", slot.display());
            build = Some(name);
        }
        for name in ["root", "disks", REMOVING[0], REMOVING[1]] {
            let dir = slot.join(name);
            if optional(&dir)?.is_some() {
                bytes += measure(&dir, dev)?;
            }
        }
        for file in transfers(&slot)? {
            bytes += file.symlink_metadata()?.blocks().saturating_mul(512);
        }
        if bytes > 0 {
            found.push(Old { slot, build, bytes });
        }
    }
    Ok(found)
}

fn delete(old: &Old) -> Result<()> {
    let slot = File::open(&old.slot)?;
    for (name, removing) in ["root", "disks"].into_iter().zip(REMOVING) {
        let (dir, gone) = (old.slot.join(name), old.slot.join(removing));
        if optional(&gone)?.is_some() {
            directory(&gone)?;
            fs::remove_dir_all(&gone)?;
        }
        if optional(&dir)?.is_some() {
            directory(&dir)?;
            fs::rename(&dir, &gone)?;
            slot.sync_all()?;
        }
    }
    for file in transfers(&old.slot)? {
        fs::remove_file(file)?;
    }
    for name in REMOVING {
        let gone = old.slot.join(name);
        if optional(&gone)?.is_some() {
            // Does not follow symbolic links, so a guest link never leads out of the copy.
            fs::remove_dir_all(&gone)?;
        }
    }
    slot.sync_all()?;
    Ok(())
}

pub(in crate::ikernel) fn old(stage: &Path, remove: bool) -> Result<()> {
    let stage = &stage.canonicalize().context("opening OneiOS stage")?;
    let _lock = lock_stage(stage, !remove)?;
    stopped(stage)?;
    let (root, _) = configured_root(stage)?;
    ensure!(root == stage.join("ikernel-root"), "this requires the default native root");
    let active = source_build(stage, &root)?;
    ensure!(active == update::BUILD, "iOS {active} is in use. Its other copy is kept until {} is", update::BUILD);
    // The installation that stays must be whole before its only fallback goes.
    publishable(stage, &root, &stage.join("disks"), &active)?;
    no_mounts(stage)?;
    let found = old_copies(stage, &active)?;
    let bytes: u64 = found.iter().map(|o| o.bytes).sum();
    if found.is_empty() {
        println!("iKernel: no old iOS copy");
        return Ok(());
    }
    let build = found.iter().find_map(|o| o.build.as_deref()).unwrap_or("partial");
    if !remove {
        println!("iKernel: old iOS {build} {bytes}");
        return Ok(());
    }
    for old in &found {
        delete(old).with_context(|| format!("deleting the old iOS copy in {}. Try again", old.slot.display()))?;
    }
    eprintln!("iKernel: freed about {} GiB", bytes / GIB);
    println!("iKernel: deleted old iOS {build} {bytes}");
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::super::tests::fixture;
    use super::*;
    use std::os::unix::fs::{symlink, DirBuilderExt};

    fn tree(root: &Path, build: &str) {
        fs::create_dir_all(root.join("System/Library/CoreServices")).unwrap();
        fs::write(
            root.join("System/Library/CoreServices/SystemVersion.plist"),
            format!(
                r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ProductBuildVersion</key><string>{build}</string></dict></plist>"#
            ),
        )
        .unwrap();
    }

    fn slot(stage: &Path) -> PathBuf {
        let slot = stage.join(".v54-24C69");
        for dir in [&slot, &slot.join("firmware")] {
            fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        tree(&slot.join("root"), "24B156");
        fs::create_dir(slot.join("disks")).unwrap();
        fs::write(slot.join("disks/disk0s1"), vec![1; 8192]).unwrap();
        fs::write(slot.join("firmware/profile.toml"), "profile").unwrap();
        fs::write(slot.join("firmware/transfer.dmg.aea"), vec![1; 8192]).unwrap();
        slot
    }

    #[test]
    fn deletes_only_the_old_copy_and_finishes_an_interrupted_deletion() {
        let (stage, _guard) = fixture();
        let slot = slot(&stage);
        let keep = stage.join("ikernel-root");
        tree(&keep, "24C69");
        fs::write(keep.join("photo"), "keep").unwrap();
        // Guest links to the outside are removed as links.
        symlink(&keep, slot.join("root/link")).unwrap();
        let found = old_copies(&stage, "24C69").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].build.as_deref(), Some("24B156"));
        assert!(found[0].bytes >= 16384);

        // Stopped after the rename: the leftover is still reported, and a new run ends it.
        fs::rename(slot.join("root"), slot.join(REMOVING[0])).unwrap();
        let found = old_copies(&stage, "24C69").unwrap();
        assert_eq!(found[0].build, None);
        delete(&found[0]).unwrap();
        for gone in ["root", "disks", REMOVING[0], REMOVING[1], "firmware/transfer.dmg.aea"] {
            assert!(optional(&slot.join(gone)).unwrap().is_none(), "{gone}");
        }
        assert_eq!(fs::read_to_string(slot.join("firmware/profile.toml")).unwrap(), "profile");
        assert_eq!(fs::read_to_string(keep.join("photo")).unwrap(), "keep");
        assert!(old_copies(&stage, "24C69").unwrap().is_empty());
    }

    #[test]
    fn refuses_the_active_build_a_newer_copy_and_unfinished_or_shared_slots() {
        use std::os::unix::fs::PermissionsExt;
        let (stage, _guard) = fixture();
        let slot = slot(&stage);
        for build in ["24C69", "24D99"] {
            tree(&slot.join("root"), build);
            assert!(old_copies(&stage, "24C69").is_err(), "{build}");
        }
        tree(&slot.join("root"), "24B156");
        fs::create_dir(slot.join(".prepare")).unwrap();
        assert!(old_copies(&stage, "24C69").is_err());
        fs::remove_dir(slot.join(".prepare")).unwrap();
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(old_copies(&stage, "24C69").is_err());
    }

    #[test]
    fn keeps_the_copy_while_the_older_build_is_in_use() {
        let (stage, _guard) = fixture();
        let slot = slot(&stage);
        assert!(old(&stage, true).is_err());
        tree(&stage.join("ikernel-root"), "24B156");
        assert!(old(&stage, true).is_err());
        assert!(slot.join("root").is_dir() && slot.join("disks/disk0s1").is_file());
    }
}
