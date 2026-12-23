// SPDX-License-Identifier: GPL-3.0-or-later

//! Isolate saved Mercury pair previews to reproduce the first visit to Settings > Wallpaper.
//! One on-device directory per original is also the recovery journal. No configuration,
//! runtime snapshot or provider descriptor is moved.

use crate::adb::{Adb, STAGE};
use anyhow::Result;

pub(super) fn run(adb: &Adb, restore: bool) -> Result<()> {
    adb.refuse_in_session()?;
    let script = format!("stage={STAGE}\nrestore={}\n{SCRIPT}", u8::from(restore));
    println!("{}", adb.root_ok(&script, "switching Mercury preview caches")?.trim());
    Ok(())
}

const SCRIPT: &str = r#"
set -eu
umask 077
store="$stage/ikernel-root/private/var/mobile/Library/Application Support/PRBPosterExtensionDataStore/61/Extensions/com.apple.MercuryPoster/configurations"
saved="$stage/.oneios-mercury-previews"
sub=versions/0/scratch
name=SnapshotCache.cachedb
refuse() { echo "Mercury previews: $1"; exit 2; }
stopped() {
    if pidof xnuhost ikernel >/dev/null 2>&1; then refuse 'return to One UI first'; fi
}
real_dir() {
    [ "$(cd -P "$1" && pwd -P)" = "$1" ] || refuse 'missing directory or symlink'
}
check_cache() {
    real_dir "$1"
    links=$(find "$1" -type l) || refuse 'unreadable cache'
    [ -z "$links" ] || refuse 'symlink in cache'
}
move_cache() {
    stopped
    [ ! -e "$2" ] && [ ! -L "$2" ] || refuse 'destination already exists'
    mv "$1" "$2" || refuse 'move interrupted, run cold-mercury-cache --restore'
}
stopped
real_dir "$store"
if [ "$restore" = 1 ]; then
    real_dir "$saved"
    source_dir=$saved
else
    [ ! -e "$saved" ] && [ ! -L "$saved" ] || refuse 'restore the previous preview caches first'
    source_dir=$store
fi

# Validate every path before parking anything. Only existing caches need restoring.
set --
for item in "$source_dir"/*; do
    [ -e "$item" ] || [ -L "$item" ] || continue
    id=${item##*/}
    [ "${#id}" = 36 ] && printf '%s\n' "$id" | grep -Eq '^[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}$' ||
        refuse 'unexpected configuration name'
    path="$store/$id"
    real_dir "$path"
    for component in versions 0 scratch; do
        path="$path/$component"
        [ ! -L "$path" ] || refuse 'symlink in configuration'
        [ -d "$path" ] || break
    done
    cache="$store/$id/$sub/$name"
    [ ! -L "$cache" ] || refuse 'symlink at preview cache'
    if [ "$restore" = 1 ]; then
        real_dir "$store/$id/$sub"
        check_cache "$item"
    elif [ ! -e "$cache" ]; then
        continue
    fi
    if [ -e "$cache" ]; then check_cache "$cache"; fi
    set -- "$@" "$id"
done

trial=
if [ "$restore" = 0 ]; then
    [ "$#" -gt 0 ] || refuse 'no saved Mercury previews'
    mkdir "$saved"
fi
for id in "$@"; do
    cache="$store/$id/$sub/$name"
    if [ "$restore" = 0 ]; then
        move_cache "$cache" "$saved/$id"
    else
        if [ -d "$cache" ]; then
            if [ -z "$trial" ]; then
                trial=$(mktemp -d "$stage/mercury-trial.XXXXXXXX")
                echo "Regenerated previews retained in $trial"
            fi
            move_cache "$cache" "$trial/$id"
        fi
        move_cache "$saved/$id" "$cache"
    fi
done
if [ "$restore" = 1 ]; then
    rmdir "$saved"
    echo "Restored $# Mercury preview caches"
else
    echo "Parked $# Mercury preview caches. After return run phone ikernel cold-mercury-cache --restore"
fi
"#;

#[cfg(all(test, unix))]
mod tests {
    use super::SCRIPT;
    use oneios_common::job::{temp, Temp};
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::{Path, PathBuf};

    const EXTENSIONS: &str =
        "ikernel-root/private/var/mobile/Library/Application Support/PRBPosterExtensionDataStore/61/Extensions";
    const CACHE: &str = "versions/0/scratch/SnapshotCache.cachedb";
    const SNAPSHOT: &str = "PosterSnapshotCache.bundle/SnapshotBundles/test/Snapshot.pks/Resources/Composite.atx";

    fn configuration(root: &Path, id: u8) -> PathBuf {
        root.join(EXTENSIONS).join(format!("com.apple.MercuryPoster/configurations/00000000-0000-0000-0000-{id:012}"))
    }

    fn snapshot(cache: &Path, value: &[u8]) {
        let image = cache.join(SNAPSHOT);
        fs::create_dir_all(image.parent().unwrap()).unwrap();
        fs::write(image, value).unwrap();
    }

    fn fixture(name: &str) -> Temp {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("mercury-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let dir = temp(root);
        for id in 1..=3 {
            let config = configuration(dir.path(), id);
            snapshot(&config.join(CACHE), &[id]);
            fs::write(config.join("providerInfo.plist"), b"provider").unwrap();
        }
        dir
    }

    fn run(root: &Path, restore: bool, fault: &str) -> bool {
        // Faults here interrupt the actual move sequence, without needing adb or a phone.
        let script = format!("pidof() {{ return 1; }}\n{fault}\n{SCRIPT}");
        std::process::Command::new("sh")
            .args(["-c", &script])
            .env("stage", root)
            .env("restore", if restore { "1" } else { "0" })
            .output()
            .unwrap()
            .status
            .success()
    }

    #[test]
    fn parks_only_mercury_configuration_previews_and_keeps_both_runs() {
        let dir = fixture("roundtrip");
        let root = dir.path();
        let ext = root.join(EXTENSIONS);
        let other = ext.join("com.apple.Other/configurations/test").join(CACHE);
        let descriptor = ext.join("com.apple.MercuryPoster/descriptors/test").join(CACHE);
        snapshot(&other, b"other");
        snapshot(&descriptor, b"descriptor");
        assert!(run(root, false, ""));
        assert!(!run(root, false, ""));
        assert_eq!(fs::read(other.join(SNAPSHOT)).unwrap(), b"other");
        assert_eq!(fs::read(descriptor.join(SNAPSHOT)).unwrap(), b"descriptor");
        for id in 1..=3 {
            let config = configuration(root, id);
            assert!(!config.join(CACHE).exists());
            assert_eq!(fs::read(config.join("providerInfo.plist")).unwrap(), b"provider");
        }
        let first = configuration(root, 1);
        snapshot(&first.join(CACHE), b"trial");
        snapshot(&configuration(root, 4).join(CACHE), b"new config");
        assert!(run(root, true, ""));
        assert!(!run(root, true, ""));
        assert_eq!(fs::read(configuration(root, 4).join(CACHE).join(SNAPSHOT)).unwrap(), b"new config");
        let trial = fs::read_dir(root)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("mercury-trial."))
            .unwrap();
        assert_eq!(fs::read(trial.path().join(first.file_name().unwrap()).join(SNAPSHOT)).unwrap(), b"trial");
        for id in 1..=3 {
            assert_eq!(fs::read(configuration(root, id).join(CACHE).join(SNAPSHOT)).unwrap(), [id]);
        }
    }

    #[test]
    fn resumes_after_interrupted_park_and_restore() {
        let dir = fixture("partial");
        let root = dir.path();
        let fail_second = "n=0; mv() { n=$((n+1)); [ $n -ne 2 ] && command mv \"$@\"; }";
        let first = configuration(root, 1).join(CACHE);
        assert!(!run(root, false, fail_second));
        assert!(!first.exists());
        assert!(configuration(root, 2).join(CACHE).is_dir());
        assert!(run(root, true, ""));
        assert!(run(root, false, ""));
        snapshot(&first, b"trial");
        assert!(!run(root, true, fail_second));
        assert!(!first.exists());
        assert!(run(root, true, ""));
        for id in 1..=3 {
            assert_eq!(fs::read(configuration(root, id).join(CACHE).join(SNAPSHOT)).unwrap(), [id]);
        }
    }

    #[test]
    fn refuses_live_session_and_symlinks_before_moving_anything() {
        let dir = fixture("refuse");
        let root = dir.path();
        assert!(!run(root, false, "pidof() { return 0; }"));
        let config = configuration(root, 3);
        let bad = config.join(CACHE).join("link");
        symlink(root, &bad).unwrap();
        assert!(!run(root, false, ""));
        fs::remove_file(bad).unwrap();
        fs::rename(config.join("versions"), root.join("outside")).unwrap();
        symlink(root.join("outside"), config.join("versions")).unwrap();
        assert!(!run(root, false, ""));
        assert!(configuration(root, 1).join(CACHE).is_dir());
    }
}
