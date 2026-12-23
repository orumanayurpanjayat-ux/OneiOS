//! Stage a new V54 firmware tree and disk, without changing the active root or
//! switching the phone. iKernel's private/var and private/xarts are directories
//! beside the extracted system, independent of the APFS metadata disk.

use super::{
    available_bytes, configure, configured_root, disk_space, guest, optional, publish, refuse_live_repair, regular,
    storage, verify_root, StageLock, GIB,
};
use anyhow::{ensure, Context, Result};
use oneios_fwprep::install;
use std::fs::{self, File};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::Path;
use std::process::Command;

mod cleanup;
mod data_check;
pub(super) mod exchange;
pub(in crate::ikernel) use cleanup::clean;
use exchange::exchange_pair;
mod old;
mod profile;
mod update;
pub(in crate::ikernel) use old::old;
pub(in crate::ikernel) use profile::build_arg;
use profile::{Member, Target};
pub(in crate::ikernel) use update::update;

pub(in crate::ikernel) fn source_build(stage: &Path, root: &Path) -> Result<String> {
    directory(root)?;
    ensure!(guest::v54(stage, root)?, "unrecognized V54 device tree or System version");
    let build = install::root_build(root).map_err(|e| anyhow::anyhow!("{e}"))?;
    build_arg(&build).map_err(anyhow::Error::msg)
}

pub(super) fn matches_tree(stage: &Path, root: &Path, size: u64, hash: &str) -> Result<bool> {
    let Ok(build) = install::root_build(root) else { return Ok(false) };
    if build_arg(&build).is_err() {
        return Ok(false);
    }
    Ok(profile::staged(stage, &build)?.is_some_and(|t| t.members[0].size == size && t.members[0].sha == hash))
}

const DATA: [&str; 2] = ["private/var", "private/xarts"];
const STORAGE: &str = "System/Library/Caches/idroid/oneios-storage";

pub(in crate::ikernel) fn directory(path: &Path) -> Result<fs::Metadata> {
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_dir() && path.canonicalize()? == path, "expected a direct directory at {}", path.display());
    Ok(meta)
}

fn verify_member(firmware: &Path, Member { name, size, sha }: &Member) -> Result<()> {
    ensure!(directory(firmware)?.mode() & 0o022 == 0, "refusing writable firmware directory");
    let path = firmware.join(name);
    ensure!(regular(&path)? == *size, "unexpected {name} size");
    ensure!(oneios_common::sha256_file(&path)?.1 == *sha, "unexpected {name} SHA-256");
    Ok(())
}

fn verify_members(firmware: &Path, target: &Target) -> Result<()> {
    for member in &target.members {
        verify_member(firmware, member)?;
        let name = &member.name;
        // fwprep can cache Apple's response beside its input.
        if name.ends_with(".aea") {
            let key = firmware.join(name).with_extension("aea.key");
            if let Some(m) = optional(&key)? {
                ensure!(m.is_file() && m.nlink() == 1, "refusing linked firmware key cache");
            }
        }
    }
    Ok(())
}

pub(in crate::ikernel) fn stopped(stage: &Path) -> Result<()> {
    refuse_live_repair(stage)?;
    #[cfg(target_os = "android")]
    {
        let result = Command::new("/system/bin/pidof").args(["xnuhost", "ikernel"]).output()?;
        ensure!(result.status.code() == Some(1) && result.stdout.is_empty(), "stop native iOS before staging");
    }
    Ok(())
}

pub(in crate::ikernel) fn remote(adb: &crate::adb::Adb, firmware: &Path, profile: Option<&Path>) -> Result<()> {
    use crate::adb::STAGE;
    use std::process::Stdio;
    adb.refuse_in_session()?;
    crate::ikernel::refuse_running(adb)?;
    let firmware = firmware.canonicalize()?;
    let profile = match profile {
        Some(file) => file.canonicalize()?,
        None => profile::from_inputs(&firmware)?,
    };
    let target = profile::load(&profile)?;
    let build = &target.build;
    let (size, sha) = oneios_common::sha256_file(&profile)?;
    let manifest = Member { name: "profile.toml".into(), size, sha };
    verify_members(&firmware, &target)?;
    let slot = format!("{STAGE}/.v54-{build}");
    let setup = format!(
        r#"set -eu
umask 077
cd {STAGE}
test "$(pwd -P)" = "{STAGE}"
for d in {slot} {slot}/firmware; do
    test ! -L "$d"
    if test ! -d "$d"; then mkdir -m 700 "$d"; fi
    test "$(stat -c %u:%a "$d")" = 0:700
done
test ! -e {slot}/root
test ! -e {slot}/disks
test ! -e {slot}/.prepare
cd {slot}/firmware
"#
    );
    let capacity = adb.root_ok(&format!("{setup}df -k . | tail -1"), "checking the private upgrade slot")?;
    let free = capacity.split_ascii_whitespace().nth(3).and_then(|s| s.parse::<u64>().ok()).context("available KiB")?;
    let mut missing = Vec::new();
    for Member { name, size, sha } in std::iter::once(&manifest).chain(&target.members) {
        let check = format!("{setup}test ! -L {name}\nif test -e {name}; then sha256sum {name}; fi");
        let have = adb.root_ok(&check, "checking staged input")?;
        if have.trim().is_empty() {
            missing.push((name, *size));
        } else {
            ensure!(have.split_whitespace().next() == Some(sha.as_str()), "different existing {name}, preserving it");
        }
    }
    let need = missing
        .iter()
        .try_fold(24 * GIB, |total, (_, size)| total.checked_add(*size))
        .context("invalid aggregate firmware size")?;
    ensure!(free * 1024 >= need, "{build} staging needs {need} available bytes including the working space");
    for (name, size) in missing {
        println!("iKernel: transferring {name} ({size} bytes)");
        let send = format!(
            "{setup}set -C\ncat > {name}.part\ntest \"$(stat -c %s {name}.part)\" = {size}\nmv {name}.part {name}"
        );
        let src = if name == &manifest.name { profile.clone() } else { firmware.join(name) };
        let status = adb.adb().args(["shell", "-T", &adb.root_cmd(&send)]).stdin(File::open(src)?).status()?;
        ensure!(status.success(), "could not transfer {name}, inspect the private firmware slot");
    }
    adb.refuse_in_session()?;
    let prepare = format!("{setup}echo '{}  profile.toml' | sha256sum -c -\n{STAGE}/runtime/bin/oneios-tool phone ikernel upgrade-v54 --local {STAGE} --build {build}",manifest.sha);
    let status = adb.adb().args(["shell", "-T", &adb.root_cmd(&prepare)]).stdin(Stdio::null()).status()?;
    ensure!(status.success(), "phone firmware preparation failed, original guest Data preserved");
    // Publication has committed. A cleanup failure can be retried independently
    // and must not prompt the caller to repeat a completed installation.
    if let Err(error) = cleanup::published(adb, &firmware, &target, &manifest.sha, false) {
        eprintln!("iKernel: staged {build}, retry clean-v54 separately ({error:#})");
    }
    Ok(())
}

// Estimate space for a non-reflink copy. Include holes that cp might expand,
// never follow guest symlinks and never report names under the Data volume.
fn data_bytes(root: &Path) -> Result<u64> {
    let dev = directory(root)?.dev();
    let mut dirs = Vec::new();
    let mut size = 0u64;
    for name in DATA {
        let dir = root.join(name);
        ensure!(directory(&dir)?.dev() == dev, "unexpected guest data mount");
        dirs.push(dir);
    }
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let m = entry.metadata()?;
            ensure!(m.dev() == dev, "unexpected mount under guest data");
            if m.is_dir() {
                dirs.push(entry.path());
            }
            let bytes = m.blocks().saturating_mul(512).max(m.len());
            size = size.checked_add(bytes).context("invalid guest data size")?;
        }
    }
    Ok(size)
}

fn copy_data(old: &Path, root: &Path, work: &Path) -> Result<()> {
    // Configure only the pristine firmware. Replace the installer defaults
    // with independent copies of the existing volumes, including the actual
    // migration history, app containers, preferences and launchd overrides.
    for name in DATA {
        let src = old.join(name);
        let dst = root.join(name);
        directory(&src)?;
        directory(&dst)?;
        fs::rename(&dst, work.join(dst.file_name().unwrap()))?;
        let mut cp = Command::new(if cfg!(target_os = "android") { "/system/bin/cp" } else { "cp" });
        cp.arg("-a");
        if !cfg!(target_os = "macos") {
            cp.arg("--preserve=xattr");
        }
        // xattrs carry guest owners and modes. Keep diagnostics free of
        // names of guest files and fail the whole stage on partial copies.
        let copied = cp.arg(src).arg(&dst).output().context("starting local Data copy")?;
        ensure!(copied.status.success(), "could not preserve guest {name} ({})", copied.status);
        directory(&dst)?;
    }
    regular(&root.join("private/var/.data-volume"))?;
    let record = old.join(STORAGE);
    if optional(&record)?.is_some() {
        ensure!(regular(&record)? <= 256, "invalid prior storage record");
        let target = root.join(STORAGE);
        directory(target.parent().unwrap())?;
        ensure!(optional(&target)?.is_none(), "unexpected storage record in new firmware");
        fs::copy(record, target)?;
    }
    Ok(())
}

fn lock_stage(stage: &Path, check: bool) -> Result<StageLock> {
    directory(stage)?;
    let fd = File::open(stage)?;
    fd.try_lock().context("another iKernel preparation is running")?;
    let lock = StageLock(fd);
    exchange::recover(stage, check)?;
    Ok(lock)
}

pub(in crate::ikernel) fn prepare(stage: &Path, build: &str) -> Result<()> {
    prepare_locked(stage, build, &lock_stage(stage, false)?)
}

fn prepare_locked(stage: &Path, build: &str, lock: &StageLock) -> Result<()> {
    stopped(stage)?;
    let (old, config) = configured_root(stage)?;
    ensure!(old == stage.join("ikernel-root"), "an upgrade requires the default native root");
    directory(&old)?;
    regular(&old.join(".system-volume"))?;
    regular(&old.join("private/var/.data-volume"))?;
    let source = source_build(stage, &old)?;
    let target = profile::staged(stage, build)?.context("missing V54 upgrade profile")?;
    ensure!(source != build, "already running {build}");
    let slot = stage.join(format!(".v54-{build}"));
    let m = directory(&slot)?;
    ensure!(
        m.mode() & 0o077 == 0 && m.dev() == lock.0.metadata()?.dev(),
        "expected a private {build} staging directory"
    );
    for name in ["root", "disks", ".prepare"] {
        ensure!(optional(&slot.join(name))?.is_none(), "a previous {build} {name} exists. Preserve it before retrying");
    }
    let kernel = stage.join("runtime/bin/ikernel");
    regular(&kernel)?;
    let model = guest::android_model()?;
    let payload = guest::Payload::load(stage, &config, &model, build)?;
    payload.check_upgrade_kit(stage, &old)?;
    let firmware = slot.join("firmware");
    disk_space(&lock.0, 24)?;
    let need = data_bytes(&old)?;
    println!("iKernel: verifying {build} System, OS cryptex and device tree");
    verify_members(&firmware, &target)?;
    stopped(stage)?;
    let work = slot.join(".prepare");
    fs::DirBuilder::new().mode(0o700).create(&work)?;
    let _cleanup = oneios_common::job::temp(&work);
    let root = work.join("root");
    fs::create_dir(&root)?;
    install::install_v54_upgrade(&firmware, &root, &kernel, build, target.members.each_ref().map(|m| m.name.as_str()))
        .map_err(|e| anyhow::anyhow!("preparing {build}: {e}"))?;
    ensure!(source_build(stage, &root)? == build, "unexpected {build} system identity");
    configure(&root, &config)?;
    payload.install(stage, &root, &config)?;
    verify_root(&kernel, &root)?;
    stopped(stage)?;
    ensure!(
        available_bytes(&lock.0)?.saturating_sub(2 * GIB) >= need,
        "insufficient room for a separate Data copy and the One UI reserve"
    );
    println!("iKernel: preserving native data in the separate {build} root");
    copy_data(&old, &root, &work)?;
    println!("iKernel: checking copied iOS data");
    data_check::verify_and_restore_links(&old, &root)
        .context("could not verify the iOS data copy. Original installation kept")?;
    payload.verify_migrated_companion(stage, &old, &root)?;
    guest::register_migrated_companion(&old, &root, &work)?;
    // Only the verified private copy is mutable. The new root's initial Data was replaced.
    oneios_fwprep::data::seed_screen_recording(&root);
    storage::prepare(&root)?;
    verify_root(&kernel, &root)?;
    disk_space(&lock.0, 2)?;
    stopped(stage)?;
    // Both paths are inside the private slot. Never publish over the
    // installed root or point takeover at this candidate automatically.
    publish(&work, &slot.join("root"))?;
    println!("iKernel: staged {build}, existing session configuration unchanged");
    Ok(())
}

fn find_old_slots(stage: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        if entry.file_name().to_str().and_then(|s| s.strip_prefix(".v54-")).is_some_and(|s| build_arg(s).is_ok()) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

// Slot names identify the original target. After one or more exchanges the
// root they contain can be an entirely different build.
fn find_slot(stage: &Path, build: &str) -> Result<std::path::PathBuf> {
    let mut found = None;
    for entry in fs::read_dir(stage)? {
        let entry = entry?;
        if !entry.file_name().to_str().and_then(|s| s.strip_prefix(".v54-")).is_some_and(|s| build_arg(s).is_ok()) {
            continue;
        }
        let slot = entry.path();
        ensure!(directory(&slot)?.mode() & 0o077 == 0, "not a private slot");
        let root = slot.join("root");
        if optional(&root)?.is_none() {
            continue;
        }
        directory(&root)?;
        if install::root_build(&root).is_ok_and(|s| s == build) {
            ensure!(found.is_none(), "ambiguous V54 slots for {build}");
            found = Some(slot);
        }
    }
    found.with_context(|| format!("no staged V54 root for {build}"))
}

/// A whole, startable pair of exactly `build`.
fn publishable(stage: &Path, root: &Path, disks: &Path, build: &str) -> Result<()> {
    use std::os::unix::fs::FileExt;
    directory(root)?;
    directory(disks)?;
    let disk = disks.join("disk0s1");
    regular(&disk)?;
    let mut magic = [0u8; 4];
    File::open(disk)?.read_exact_at(&mut magic, 32)?;
    ensure!(&magic == b"NXSB", "invalid native APFS disk");
    ensure!(source_build(stage, root)? == build, "wrong V54 build");
    regular(&root.join("private/var/.data-volume"))?;
    for path in ["System/Library/Frameworks", "System/Library/PrivateFrameworks", "private/preboot/Cryptexes/OS"] {
        directory(&root.join(path)).context("restore the firmware backup before selecting this slot")?;
    }
    verify_root(&stage.join("runtime/bin/ikernel"), root)
}

/// Select a specific build, never toggle blindly on retries. The stage lock is
/// shared with takeover preparation. Neither slot is removed during publication.
pub(in crate::ikernel) fn select(stage: &Path, build: &str) -> Result<()> {
    build_arg(build).map_err(anyhow::Error::msg)?;
    select_locked(stage, build, &lock_stage(stage, false)?)
}

fn select_locked(stage: &Path, build: &str, lock: &StageLock) -> Result<()> {
    stopped(stage)?;
    let (active, _) = configured_root(stage)?;
    ensure!(active == stage.join("ikernel-root"), "selection requires the default native root");
    let kernel = stage.join("runtime/bin/ikernel");
    regular(&kernel)?;
    let check = |root: &Path, disks: &Path| publishable(stage, root, disks, build);
    directory(&active)?;
    let current = source_build(stage, &active)?;
    if current != build {
        let slot = find_slot(stage, build)?;
        ensure!(directory(&slot)?.mode() & 0o077 == 0, "not a private slot");
        directory(&stage.join("disks"))?;
        check(&slot.join("root"), &slot.join("disks"))?;
        disk_space(&lock.0, 2)?;
        stopped(stage)?;
        exchange_pair(stage, &slot, || check(&active, &stage.join("disks")))?;
    } else {
        check(&active, &stage.join("disks"))?;
    }
    println!("iKernel: selected and verified iPhone18,2 build {build}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::symlink;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn selection_keeps_both_pairs_and_undoes_failed_validation() {
        let (stage, _guard) = fixture();
        let slot = stage.join(".v54-24C69");
        fs::DirBuilder::new().mode(0o700).create(&slot).unwrap();
        for (name, label) in
            [("ikernel-root", "a"), ("disks", "a"), (".v54-24C69/root", "b"), (".v54-24C69/disks", "b")]
        {
            fs::create_dir_all(stage.join(name)).unwrap();
            fs::write(stage.join(name).join("id"), label).unwrap();
        }
        let read = |dir: &str| fs::read_to_string(stage.join(dir).join("id")).unwrap();
        assert!(exchange_pair(&stage, &slot, || anyhow::bail!("bad pair")).is_err());
        assert_eq!((read("ikernel-root"), read("disks")), ("a".into(), "a".into()));
        exchange_pair(&stage, &slot, || Ok(())).unwrap();
        assert_eq!((read("ikernel-root"), read("disks")), ("b".into(), "b".into()));
        assert_eq!((read(".v54-24C69/root"), read(".v54-24C69/disks")), ("a".into(), "a".into()));
    }

    #[test]
    fn upgrade_rejects_custom_or_linked_roots_and_competing_preparations() {
        let (stage, _guard) = fixture();
        let held = File::open(&stage).unwrap();
        held.try_lock().unwrap();
        assert!(prepare(&stage, "99X2").unwrap_err().to_string().contains("another iKernel preparation"));
        held.unlock().unwrap();
        fs::create_dir(stage.join("config")).unwrap();
        let conf = stage.join("config/xnuhost.conf");
        fs::write(&conf, "ikernel-root=/data/custom").unwrap();
        assert!(prepare(&stage, "99X2").unwrap_err().to_string().contains("default native root"));
        fs::write(conf, "").unwrap();
        symlink("runtime", stage.join("ikernel-root")).unwrap();
        assert!(prepare(&stage, "99X2").unwrap_err().to_string().contains("direct directory"));
        assert!(!stage.join(".v54-24C69").exists());
    }

    fn fixture_profile() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../../profiles/ios-27.3-iPhone18,2.toml")
            .canonicalize()
            .unwrap()
    }

    #[test]
    fn upgrade_uses_the_profile_for_future_builds_and_rejects_missing_pins() {
        let (stage, _guard) = fixture();
        let path = stage.join("test.toml");
        let text = fs::read_to_string(fixture_profile())
            .unwrap()
            .replace("24C69", "99Z77")
            .replace("141-82188-100.dmg.aea", "future.dmg.aea");
        fs::write(&path, &text).unwrap();
        let target = profile::load(&path).unwrap();
        assert_eq!(target.build, "99Z77");
        assert_eq!(target.members[1].name, "future.dmg.aea");
        for broken in [
            text.replace("v54ap", "v53ap"),
            text.replace("99Z77", "99Z77/.."),
            text.replace("future.dmg.aea", "uh;oh.dmg.aea"),
            text.replace("sha256 =", "otherhash ="),
        ] {
            fs::write(&path, broken).unwrap();
            assert!(profile::load(&path).is_err());
        }
        fs::write(stage.join("inputs.json"), r#"{"profile":"../other.toml"}"#).unwrap();
        assert!(profile::from_inputs(&stage).is_err());
    }

    #[test]
    fn a_moved_slot_is_found_by_system_version_and_duplicates_are_rejected() {
        let (stage, _guard) = fixture();
        for name in [".v54-99A1", ".v54-99B2"] {
            let slot = stage.join(name);
            fs::DirBuilder::new().mode(0o700).create(&slot).unwrap();
            let dir = slot.join("root/System/Library/CoreServices");
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("SystemVersion.plist"),r#"<?xml version="1.0"?><plist version="1.0"><dict><key>ProductBuildVersion</key><string>99C3</string></dict></plist>"#).unwrap();
            if name.ends_with('1') {
                assert_eq!(find_slot(&stage, "99C3").unwrap(), slot);
                assert!(find_slot(&stage, "99A1").is_err());
            }
        }
        assert!(find_slot(&stage, "99C3").unwrap_err().to_string().contains("ambiguous"));
    }

    #[test]
    fn upgrade_rejects_a_wrong_or_redirected_tree_before_installing() {
        let (stage, _guard) = fixture();
        let target = profile::load(&fixture_profile()).unwrap();
        let dt = stage.join(super::super::TREE);
        fs::write(&dt, vec![0u8; target.members[0].size as usize]).unwrap();
        assert!(verify_members(&stage, &target).unwrap_err().to_string().contains("SHA-256"));
        fs::remove_file(&dt).unwrap();
        symlink("runtime/bin/ikernel", &dt).unwrap();
        assert!(verify_members(&stage, &target).unwrap_err().to_string().contains("ordinary file"));
    }

    #[test]
    fn redirected_data_directory_is_refused_without_touching_rollback_files() {
        let (stage, _guard) = fixture();
        let old = stage.join("ikernel-root");
        fs::create_dir_all(old.join("private/var")).unwrap();
        let marker = old.join("private/var/.data-volume");
        fs::write(&marker, b"keep").unwrap();
        symlink("var", old.join("private/xarts")).unwrap();
        assert!(data_bytes(&old).is_err());
        assert_eq!(fs::read(marker).unwrap(), b"keep");
    }

    #[test]
    fn data_copy_preserves_links_capacity_and_history_without_sharing_writable_files() {
        let (stage, _guard) = fixture();
        let old = stage.join("ikernel-root");
        let work = stage.join(".prepare");
        let new = work.join("root");
        for root in [&old, &new] {
            for name in DATA {
                fs::create_dir_all(root.join(name)).unwrap();
            }
            fs::create_dir_all(root.join(STORAGE).parent().unwrap()).unwrap();
        }
        let var = old.join("private/var");
        fs::write(var.join(".data-volume"), "").unwrap();
        fs::write(var.join("history"), b"24B156").unwrap();
        fs::hard_link(var.join("history"), var.join("alias")).unwrap();
        #[cfg(target_os = "linux")]
        let tagged = {
            let file = File::open(var.join("history")).unwrap();
            // SAFETY: live file, NUL-terminated key and two bytes of input.
            unsafe {
                libc::fsetxattr(file.as_raw_fd(), c"user.idroid.mode".as_ptr(), b"\x80\x01".as_ptr().cast(), 2, 0) == 0
            }
        };
        fs::write(old.join("private/xarts/marker"), b"old").unwrap();
        symlink("/does/not/exist", var.join("symlink")).unwrap();
        fs::write(old.join(STORAGE), "v1 1 2 34359738368\n").unwrap();
        fs::write(new.join("private/var/history"), b"24C69").unwrap();
        assert!(data_bytes(&old).unwrap() >= 9);
        copy_data(&old, &new, &work).unwrap();
        data_check::verify(&old, &new).unwrap();
        let copied = new.join("private/var");
        assert_eq!(fs::read(copied.join("history")).unwrap(), b"24B156");
        assert_eq!(fs::read_link(copied.join("symlink")).unwrap(), Path::new("/does/not/exist"));
        assert_eq!(fs::read(new.join("private/xarts/marker")).unwrap(), b"old");
        #[cfg(target_os = "linux")]
        if tagged {
            let file = File::open(copied.join("history")).unwrap();
            let mut mode = [0u8; 2];
            // SAFETY: live file, NUL-terminated key and two writable bytes.
            let len =
                unsafe { libc::fgetxattr(file.as_raw_fd(), c"user.idroid.mode".as_ptr(), mode.as_mut_ptr().cast(), 2) };
            assert_eq!(len, 2);
            assert_eq!(mode, [0x80, 0x01]);
        }
        fs::write(copied.join("history"), b"updated").unwrap();
        assert_eq!(fs::read(copied.join("alias")).unwrap(), b"updated");
        assert_eq!(fs::read(var.join("history")).unwrap(), b"24B156");
        storage::prepare(&new).unwrap();
        let record = fs::read_to_string(new.join(STORAGE)).unwrap();
        assert_eq!(record.split_whitespace().nth(3), Some("34359738368"));
        assert_eq!(fs::read_to_string(old.join(STORAGE)).unwrap(), "v1 1 2 34359738368\n");
    }
}
