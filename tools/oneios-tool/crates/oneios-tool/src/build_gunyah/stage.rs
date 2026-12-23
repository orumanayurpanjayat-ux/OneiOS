// SPDX-License-Identifier: Apache-2.0
//! `build gunyah stage`: the image set and the boot disk onto the phone, in the Gunyah session's folder.
//! From Cris's (crisazas) ios/scripts/stage-images.sh: a file whose size and SHA-256 on the phone match is not
//! pushed again (`--force` pushes it), and an empty data.img of `--data-gb` GiB is made when there is none.
//! The phone is the one `oneios_phone::adb` picks (`--serial`, ANDROID_SERIAL, or the only one attached).

use super::{need, sha256_file, Ctx, Result};
use oneios_common::job;
use oneios_phone::adb::Adb;
use std::fs;
use std::path::{Path, PathBuf};

/// The Gunyah session's folder on the phone (runtime/scripts/oneios_gunyah.sh, ONEIOS_GUNYAH_STAGE).
pub(crate) const STAGE: &str = "/data/local/tmp/oneos-ios";

/// The image set's files the session opens, in the order they are pushed.
const IMAGES: [&str; 4] = ["os.img", "systemos.img", "app.img", "data.seed"];

/// The boot disk's name in the session's folder.
const DISK: &str = "droidvm-disk.img";

/// What goes to the phone: (local file, its name in the session's folder).
fn files(ctx: &Ctx) -> Vec<(PathBuf, String)> {
    let mut list: Vec<(PathBuf, String)> = IMAGES.iter().map(|n| (ctx.images.join(n), (*n).to_owned())).collect();
    list.push((ctx.disk(), DISK.to_owned()));
    list
}

/// The guest's own files. The disk is last: without it the stage is not complete.
const GUEST: [&str; 5] = [IMAGES[0], IMAGES[1], IMAGES[2], IMAGES[3], DISK];

/// The CDHashes of the code the image's root tweaks put into its data seed, in an image set.
pub(super) const OWNER_TRUST: &str = "overlay/userland/owner-trust.json";

/// Whether a complete stage may be made again from `set`, the installed image: no iOS data was made on it yet, and its
/// system volume is not the installed image's. Data goes with the iOS version it was made on, so a stage with data stays.
pub(super) fn replaceable(destination: &Path, set: Option<&Path>) -> bool {
    use std::os::unix::fs::MetadataExt;
    let inode = |dir: &Path| dir.join(IMAGES[0]).symlink_metadata().ok().map(|m| (m.dev(), m.ino()));
    let data = destination.join("data.img").symlink_metadata();
    data.is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && set.is_some_and(|set| inode(set).is_some() && inode(set) != inode(destination))
}

/// Whether `destination` has every guest file (metadata only, as the root script's `gunyah_ready`).
pub(super) fn complete(destination: &Path) -> bool {
    GUEST.iter().all(|n| destination.join(n).symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
}

/// The stage is absent or a real directory. What is in it stays, the user's `data.img` first of all.
pub(super) fn check_destination(destination: &Path) -> Result<()> {
    match destination.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", destination.display())),
        Ok(meta) if meta.is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is not a real directory", destination.display())),
    }
}

pub(super) fn place(ctx: &Ctx, destination: &Path) -> Result<()> {
    check_destination(destination)?;
    let dir = ctx.out.join(format!("stage.{}.partial", std::process::id()));
    fs::create_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let temp = job::temp(dir);
    for (source, name) in files(ctx) {
        let meta = source.symlink_metadata().map_err(|e| format!("{}: {e}", source.display()))?;
        if !meta.is_file() || meta.len() == 0 {
            return Err(format!("{} is empty or not a real file", source.display()));
        }
        let file = temp.path().join(name);
        fs::hard_link(&source, &file).map_err(|e| format!("{}: {e}", file.display()))?;
        fs::File::open(&file).and_then(|f| f.sync_all()).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    for name in ["logs", "mods"] {
        fs::create_dir(temp.path().join(name)).map_err(|e| format!("create Gunyah {name}: {e}"))?;
    }
    fs::File::open(temp.path()).and_then(|f| f.sync_all()).map_err(|e| format!("sync Gunyah stage: {e}"))?;
    check_destination(destination)?;
    // POSIX rename cannot replace a nonempty directory: a stage with something in it gets the guest's files one by one.
    if fs::rename(temp.path(), destination).is_ok() {
        temp.keep();
        return Ok(());
    }
    fill(temp.path(), destination)
}

/// Puts the guest's files of `from` into a stage left incomplete. The five belong together, so all of them are
/// replaced: the old disk goes first and the new one comes last, and a fill cut short stays incomplete. Nothing else
/// in the stage is touched.
fn fill(from: &Path, destination: &Path) -> Result<()> {
    let disk = destination.join(DISK);
    match fs::remove_file(&disk) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", disk.display())),
        _ => {}
    }
    for name in GUEST {
        let to = destination.join(name);
        fs::rename(from.join(name), &to).map_err(|e| format!("{}: {e}", to.display()))?;
    }
    for name in ["logs", "mods"] {
        fs::create_dir_all(destination.join(name)).map_err(|e| format!("create Gunyah {name}: {e}"))?;
    }
    fs::File::open(destination).and_then(|f| f.sync_all()).map_err(|e| format!("sync Gunyah stage: {e}"))
}

pub(crate) fn push(ctx: &Ctx) -> Result<()> {
    let list = files(ctx);
    for (path, _) in &list {
        need(path, "build the image set with `oneios-tool build image --vm-backend gunyah` and the disk with `build gunyah disk`")?;
    }
    let adb = Adb::connect(ctx.serial.as_deref()).map_err(|e| e.to_string())?;
    adb.root_ok(&format!("mkdir -p {STAGE}/logs {STAGE}/mods"), "making the session's folder")
        .map_err(|e| e.to_string())?;
    job::step("stage on the phone");
    let progress = job::Progress::new("stage on the phone", "files", list.len() as u64);
    for (path, name) in &list {
        let remote = format!("{STAGE}/{name}");
        let size = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.len();
        if !ctx.force && same(&adb, &remote, size, &sha256_file(path)?)? {
            eprintln!("stage: {name} on the phone matches, not pushed");
        } else {
            let local = path.to_str().ok_or_else(|| format!("{}: not UTF-8", path.display()))?;
            adb.push(local, &remote).map_err(|e| e.to_string())?;
        }
        progress.add(1);
    }
    progress.finish();
    let gb = ctx.data_gb;
    adb.root_ok(&format!("[ -f {STAGE}/data.img ] || truncate -s {gb}G {STAGE}/data.img"), "making data.img")
        .map_err(|e| e.to_string())?;
    eprintln!("stage: {} files in {STAGE} (start with runtime/scripts/oneios_gunyah.sh)", list.len());
    Ok(())
}

/// True when the phone's copy has this size and SHA-256.
fn same(adb: &Adb, remote: &str, size: u64, sha: &str) -> Result<bool> {
    let ran = adb
        .root(&format!("stat -c %s {remote} 2>/dev/null && sha256sum {remote} 2>/dev/null"))
        .map_err(|e| e.to_string())?;
    Ok(ran.ok() && matches(&ran.out, size, sha))
}

/// Reads `stat -c %s` and `sha256sum` output.
fn matches(out: &str, size: u64, sha: &str) -> bool {
    let mut lines = out.lines();
    let remote_size = lines.next().and_then(|l| l.trim().parse::<u64>().ok());
    let remote_sha = lines.next().and_then(|l| l.split_whitespace().next());
    remote_size == Some(size) && remote_sha == Some(sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_phone_copy_matches_only_on_size_and_hash() {
        let sha = "ab".repeat(32);
        let out = format!("1024\n{sha}  /data/local/tmp/oneos-ios/os.img\n");
        assert!(matches(&out, 1024, &sha));
        assert!(!matches(&out, 1025, &sha));
        assert!(!matches(&out, 1024, &"cd".repeat(32)));
        assert!(!matches("", 1024, &sha));
    }

    #[test]
    fn a_stage_left_incomplete_is_filled_and_its_data_disk_kept() {
        let root = std::env::temp_dir().join(format!("oneios-gunyah-stage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let (work, to) = (root.join("work"), root.join("stage"));
        fs::create_dir_all(work.join("images")).unwrap();
        fs::create_dir_all(to.join("logs")).unwrap();
        let ctx = Ctx {
            root: root.clone(),
            out: work.clone(),
            build: "24B156".into(),
            seeds: Vec::new(),
            images: work.join("images"),
            kernel_kc: work.join("kernel.kc"),
            addon: work.join("addon"),
            serial: None,
            data_gb: 16,
            force: false,
            jobs: 1,
        };
        for (path, name) in files(&ctx) {
            fs::write(path, format!("new {name}")).unwrap();
        }
        for (name, text) in [("data.img", "mine"), ("os.img", "old"), (DISK, "old"), ("logs/console.log", "log")] {
            fs::write(to.join(name), text).unwrap();
        }
        assert!(!complete(&to));
        place(&ctx, &to).unwrap();
        assert!(complete(&to));
        for name in GUEST {
            assert_eq!(fs::read_to_string(to.join(name)).unwrap(), format!("new {name}"));
        }
        assert_eq!(fs::read_to_string(to.join("data.img")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(to.join("logs/console.log")).unwrap(), "log");
        assert_eq!(fs::read_dir(&work).unwrap().count(), 2, "no partial stage stays");
        // A first installation is one rename.
        place(&ctx, &root.join("fresh")).unwrap();
        assert!(complete(&root.join("fresh")) && root.join("fresh/mods").is_dir());
        // The installed image's own files stay as they are, and share their blocks with the stage.
        let set = work.join("images");
        assert!(!replaceable(&root.join("fresh"), Some(&set)) && !replaceable(&root.join("fresh"), None));
        fs::remove_file(set.join("os.img")).unwrap();
        fs::write(set.join("os.img"), "newer iOS").unwrap();
        assert!(replaceable(&root.join("fresh"), Some(&set)));
        assert!(!replaceable(&to, Some(&set)), "a stage with data stays");
        // Not a directory, or a link to one: refused.
        std::os::unix::fs::symlink(&to, root.join("link")).unwrap();
        assert!(place(&ctx, &root.join("link")).is_err() && place(&ctx, &to.join("os.img")).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_stage_is_the_session_folder_and_holds_what_the_launch_opens() {
        let script = include_str!("../../../../../../runtime/scripts/oneios_gunyah.sh");
        assert!(script.contains(&format!("ONEIOS_GUNYAH_STAGE:-{STAGE}")));
        let launch = include_str!("../../../../../../runtime/gunyah/src/s25.rs");
        assert!(launch.contains(STAGE));
        for name in IMAGES.iter().chain(["droidvm-disk.img"].iter()) {
            assert!(launch.contains(name), "the S25 launch does not open {name}");
        }
    }
}
