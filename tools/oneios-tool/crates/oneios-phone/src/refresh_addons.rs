//! Install the staged release's boot add-on and refresh an existing SAPD kit from local public files.
use crate::adb::{Adb, STAGE};
use anyhow::{ensure, Context, Result};
use std::path::Path;

const FILES: [&str; 10] = [
    "NOTICE",
    "lib/libhakios-mescal.dylib",
    "lib/libhakios-store.dylib",
    "lib/liboneios-activation.dylib",
    "lib/liboneios-appleid.dylib",
    "lib/liboneios-fairplay.dylib",
    "lib/liboneios-location.dylib",
    "oneios-init",
    "oneios-oslog",
    "sapd-ios",
];

fn inventory(dir: &Path) -> Result<Vec<String>> {
    for folder in [dir.to_owned(), dir.join("lib")] {
        ensure!(folder.symlink_metadata()?.is_dir(), "not a kit directory: {}", folder.display());
    }
    FILES
        .iter()
        .map(|name| {
            let path = dir.join(name);
            let meta = path.symlink_metadata().with_context(|| format!("missing {}", path.display()))?;
            ensure!(meta.is_file() && (1..=64 * 1024 * 1024).contains(&meta.len()), "invalid kit file {name}");
            Ok(oneios_common::sha256_hex(&std::fs::read(path)?))
        })
        .collect()
}

const REFRESH: &str = r#"
set -eu
cd -P "$stage"
[ "$(pwd -P)" = "$stage" ] && [ -d sapd-kit ] && [ ! -L sapd-kit ] && [ -d sapd-kit/lib ] && [ ! -L sapd-kit/lib ] || exit 1
umask 077
kit=$(mktemp -d "$stage/sapd-refresh.XXXXXX")
trap 'rm -rf "$kit"' EXIT
assets=sapd-home/Library/Caches/ipatool/sap/apple-assets-v2
[ "$(realpath "sapd-kit/$assets")" = "$stage/sapd-kit/$assets" ] || exit 1
mkdir -p "$kit/lib" "$kit/$assets"
for f in CommerceKit CommerceCore CoreFP CoreFP.icxs; do
    src="sapd-kit/$assets/$f"
    [ -f "$src" ] && [ ! -L "$src" ] || exit 1
    cp "$src" "$kit/$assets/$f"
done
"#;

fn action(tmp: &str, sums: &[String]) -> String {
    assert_eq!(sums.len(), FILES.len());
    let mut script = format!("stage={STAGE}\n{REFRESH}");
    for (i, (path, hash)) in FILES.iter().zip(sums).enumerate() {
        let mode = if *path == "NOTICE" { "0644" } else { "0755" };
        script += &format!(
            "[ ! -d sapd-kit/{path} ] || exit 1\ncp {tmp}/{i} \"$kit/{path}\"\nchmod {mode} \"$kit/{path}\"\n\
             echo \"{hash}  $kit/{path}\" | sha256sum -c -\n"
        );
    }
    // Use the same verified image, trust and manifest updates as the OneOS app.
    script += "sh bin/oneios_root.sh addon-merge replace </dev/null\n";
    script += "sh bin/oneios_root.sh sapd-place \"$kit\" </dev/null\n";
    for path in FILES {
        script += &format!("mv -f \"$kit/{path}\" sapd-kit/{path}\n");
    }
    script
}

pub(crate) fn refresh(adb: &Adb, dir: &str) -> Result<()> {
    let root = Path::new(dir);
    let sums = inventory(root)?;
    adb.need_root()?;
    adb.refuse_in_session()?;
    crate::phone::image_check(adb)?;
    const PREFIX: &str = "/data/local/tmp/oneios-sapd.";
    let temp = adb.shell(&format!("mktemp -d {PREFIX}XXXXXX"))?;
    let tmp = temp.out.trim();
    ensure!(
        temp.ok()
            && tmp.strip_prefix(PREFIX).is_some_and(|s| s.len() == 6 && s.bytes().all(|b| b.is_ascii_alphanumeric())),
        "cannot create an adb transfer directory"
    );
    let result = (|| -> Result<String> {
        for (i, path) in FILES.iter().enumerate() {
            adb.push(&format!("{dir}/{path}"), &format!("{tmp}/{i}"))?;
        }
        adb.root_ok(&action(tmp, &sums), "refreshing runtime and SAPD add-ons")
    })();
    let cleanup = adb.shell(&format!("rm -rf {tmp}"));
    print!("{}", result?);
    ensure!(cleanup?.ok(), "remove the transfer files in {tmp}");
    let n = crate::phone::image_check(adb)?;
    println!("image: manifest.json agrees with all {n} files");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::process::Command;

    #[test]
    fn refresh_only_stages_public_files_and_preserves_private_materials() {
        let base = std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-kit-{}", std::process::id()));
        fs::create_dir(&base).unwrap();
        let _cleanup = oneios_common::job::temp(&base);
        let assets = base.join("sapd-kit/sapd-home/Library/Caches/ipatool/sap/apple-assets-v2");
        fs::create_dir_all(&assets).unwrap();
        for name in ["CommerceKit", "CommerceCore", "CoreFP", "CoreFP.icxs"] {
            fs::write(assets.join(name), "private").unwrap();
        }
        for dir in ["lib", "bin", "sapd-kit/lib", "transfer"] {
            fs::create_dir_all(base.join(dir)).unwrap();
        }
        fs::write(
            base.join("bin/oneios_root.sh"),
            "echo \"$1\" >> actions\nif [ \"$1\" = sapd-place ]; then test -s \"$2/sapd-ios\"; fi\n",
        )
        .unwrap();
        for (i, name) in FILES.iter().enumerate() {
            fs::write(base.join(name), name).unwrap();
            fs::write(base.join(format!("transfer/{i}")), name).unwrap();
            fs::write(base.join("sapd-kit").join(name), "old").unwrap();
        }
        let script = action("transfer", &inventory(&base).unwrap()).replace(STAGE, base.to_str().unwrap());
        let run = || Command::new("sh").args(["-c", &script]).output().unwrap();
        fs::write(base.join("transfer/0"), "corrupted").unwrap();
        assert!(!run().status.success());
        assert!(!base.join("actions").exists());
        fs::write(base.join("transfer/0"), FILES[0]).unwrap();
        let out = run();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(base.join("actions")).unwrap(), "addon-merge\nsapd-place\n");
        assert_eq!(inventory(&base).unwrap(), inventory(&base.join("sapd-kit")).unwrap());
        assert_eq!(fs::read_to_string(assets.join("CommerceKit")).unwrap(), "private");
        fs::remove_file(base.join("NOTICE")).unwrap();
        symlink("sapd-ios", base.join("NOTICE")).unwrap();
        assert!(inventory(&base).is_err());
    }
}
