//! Reclaim only the encrypted SystemOS transfer copy after both the extracted
//! root and its disk were published. The host can do this on older phone CLIs.

use super::{profile, verify_member, Member, Target};
use crate::adb::{Adb, STAGE};
use anyhow::Result;
use std::path::Path;

pub(in crate::ikernel) fn clean(adb: &Adb, firmware: &Path, profile: Option<&Path>, check: bool) -> Result<()> {
    let firmware = firmware.canonicalize()?;
    let profile = match profile {
        Some(file) => file.canonicalize()?,
        None => profile::from_inputs(&firmware)?,
    };
    let target = profile::load(&profile)?;
    published(adb, &firmware, &target, &oneios_common::sha256_file(&profile)?.1, check)
}

pub(super) fn published(adb: &Adb, firmware: &Path, target: &Target, profile_sha: &str, check: bool) -> Result<()> {
    verify_member(firmware, &target.members[2])?;
    let cmd = script(target, profile_sha, check);
    print!("{}", adb.root_ok(&cmd, "verifying the published V54 SystemOS transfer")?);
    Ok(())
}

// Build, member names and hashes use the strict token checks in profile::load.
// Only the private transfer directory is writable here. Publication prevents
// staging again in the same slot even after select-v54 exchanges the roots.
fn script(target: &Target, profile_sha: &str, check: bool) -> String {
    let build = &target.build;
    let tree = &target.members[0];
    let Member { name, size, sha } = &target.members[2];
    let action = if check { "echo Reclaimable" } else { "rm -- \"$archive\"\necho Reclaimed" };
    format!(
        r#"set -eu
cd -P {STAGE}
test "$(pwd -P)" = "{STAGE}"
slot=.v54-{build}
for d in "$slot" "$slot/firmware"; do
    test ! -L "$d" && test -d "$d" || exit 2
    test "$(stat -c %u:%a "$d")" = 0:700
done
test ! -e "$slot/.prepare"
test ! -L "$slot/.prepare"
for d in "$slot/root" "$slot/disks"; do
    test ! -L "$d" && test -d "$d" || exit 2
done
test ! -L "$slot/disks/disk0s1"
test -s "$slot/disks/disk0s1"
matches() {{
    test ! -L "$1" && test -f "$1" || return 1
    sum=$(sha256sum "$1") || return 1
    test "${{sum%% *}}" = "$2"
}}
file="$slot/firmware/profile.toml"
if test -e "$file" || test -L "$file"; then
    matches "$file" {profile_sha} || exit 3
else
    # Early slots were identified by the bundled runtime profile.
    test "$(cd -P runtime/lib/profiles && pwd -P)" = "{STAGE}/runtime/lib/profiles"
    found=no
    for file in runtime/lib/profiles/*.toml; do
        if matches "$file" {profile_sha}; then found=yes; break; fi
    done
    test "$found" = yes
fi
if ! matches "$slot/root/{tree_name}" {tree_sha}; then
    test ! -L ikernel-root
    matches "ikernel-root/{tree_name}" {tree_sha} || exit 4
fi
cd -P "$slot/firmware"
test "$(pwd -P)" = "{STAGE}/$slot/firmware"
archive={name}
test ! -L "$archive"
if test ! -e "$archive"; then echo "No {build} SystemOS transfer to reclaim"; exit 0; fi
test -f "$archive"
identity=$(stat -c %d:%i:%u:%h:%s "$archive")
test "$(stat -c %u:%h:%s "$archive")" = 0:1:{size}
matches "$archive" {sha} || exit 5
test ! -L "$archive"
test "$(stat -c %d:%i:%u:%h:%s "$archive")" = "$identity"
{action} "{size} bytes from the {build} SystemOS transfer"
"#,
        // The installed name is different from the IPSW member name.
        tree_name = super::guest::TREE,
        tree_sha = tree.sha,
    )
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::super::tests::fixture;
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, DirBuilderExt, MetadataExt};
    use std::process::Command;

    #[test]
    fn clean_only_removes_the_matching_encrypted_copy_after_publication() {
        let (stage, _guard) = fixture();
        let slot = stage.join(".v54-99A1");
        let fw = slot.join("firmware");
        let root = slot.join("root");
        for dir in [&slot, &fw, &root, &slot.join("disks"), &stage.join("ikernel-root")] {
            fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
        }
        let tree = root.join("System/Library/Caches/idroid/DeviceTree");
        fs::create_dir_all(tree.parent().unwrap()).unwrap();
        let archive = fw.join("transfer.dmg.aea");
        let profile = fw.join("profile.toml");
        let untouched = fw.join("system.dmg.aea");
        let member = |path: &Path| {
            let (size, sha) = oneios_common::sha256_file(path).unwrap();
            Member { name: path.file_name().unwrap().to_str().unwrap().to_owned(), size, sha }
        };
        fs::write(&tree, "tree").unwrap();
        fs::write(&archive, "copy").unwrap();
        fs::write(&profile, "profile").unwrap();
        fs::write(&untouched, "retained").unwrap();
        let target = Target { build: "99A1".into(), members: [member(&tree), member(&untouched), member(&archive)] };
        let sha = member(&profile).sha;
        let run = |check| {
            let cmd = script(&target, &sha, check)
                .replace(STAGE, stage.to_str().unwrap())
                .replace(" = 0:", &format!(" = {}:", stage.metadata().unwrap().uid()));
            Command::new("sh").arg("-c").arg(cmd).output().unwrap().status.success()
        };
        assert!(!run(false)); // missing published disk
        fs::write(slot.join("disks/disk0s1"), "disk").unwrap();
        let original = root.join("DeviceTree.v54ap.im4p");
        fs::rename(&tree, &original).unwrap();
        assert!(!run(false));
        fs::rename(&original, &tree).unwrap();
        fs::create_dir(slot.join(".prepare")).unwrap();
        assert!(!run(false));
        fs::remove_dir(slot.join(".prepare")).unwrap();
        assert!(run(true));
        assert_eq!(fs::read(&archive).unwrap(), b"copy");
        fs::write(&archive, "fake").unwrap();
        assert!(!run(false));
        assert!(verify_member(&fw, &target.members[2]).is_err());
        fs::rename(&archive, fw.join("side")).unwrap();
        fs::write(fw.join("side"), "copy").unwrap();
        symlink("side", &archive).unwrap();
        assert!(!run(false));
        fs::remove_file(&archive).unwrap();
        fs::hard_link(fw.join("side"), &archive).unwrap();
        assert!(!run(false));
        fs::remove_file(fw.join("side")).unwrap();
        fs::write(&profile, "wrong").unwrap();
        assert!(!run(false));
        fs::write(&profile, "profile").unwrap();
        assert!(run(false));
        assert!(!archive.exists());
        assert!(run(false)); // idempotent

        // A slot prepared before profile.toml and exchanged with the live root.
        fs::create_dir_all(stage.join("runtime/lib/profiles")).unwrap();
        fs::rename(&profile, stage.join("runtime/lib/profiles/v54.toml")).unwrap();
        let active = stage.join("ikernel-root/System/Library/Caches/idroid/DeviceTree");
        fs::create_dir_all(active.parent().unwrap()).unwrap();
        fs::rename(&tree, active).unwrap();
        fs::write(&tree, "prior").unwrap();
        fs::write(&archive, "copy").unwrap();
        assert!(run(false));
        assert!(!archive.exists());
        assert_eq!(fs::read(&untouched).unwrap(), b"retained");
        assert_eq!(fs::read(&tree).unwrap(), b"prior");
    }
}
