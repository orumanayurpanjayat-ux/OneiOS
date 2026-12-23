//! Only exact, disposable files in OneOS's fixed 24B156 stage. No recursive deletion.
use crate::adb::{Adb, STAGE};
use anyhow::{ensure, Result};
use std::collections::BTreeSet;

// The decrypted members from profiles/ios-27.2.1-iPhone18,2.toml.
const INPUTS: [(&str, &str); 3] = [
    ("make/inputs/141-10103-223.dmg", "image/os.img"),
    ("make/inputs/141-10617-235.dmg", "image/systemos.img"),
    ("make/inputs/141-08824-252.dmg", "image/app.img"),
];

const RECORD: &str = "kernel-build/xnu-12377.121.6-ios-27.2.1-24B156-";

pub(crate) fn parse_name(name: &str) -> Result<String, String> {
    let record = name
        .strip_prefix(RECORD)
        .is_some_and(|id| id.len() == 12 && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    if record || matches!(name, "kernel.prev" | "tmp-bundle") || INPUTS.iter().any(|(path, _)| *path == name) {
        Ok(name.to_owned())
    } else {
        Err("use an exact name listed by phone prune".into())
    }
}

pub(crate) fn run(adb: &Adb, names: &[String], apply: bool) -> Result<()> {
    let script = script(names, apply)?;
    adb.need_root()?;
    adb.refuse_in_session()?;
    crate::phone::image_check(adb)?;
    print!("{}", adb.root_ok(&script, "checking obsolete stage files")?);
    Ok(())
}

fn script(names: &[String], apply: bool) -> Result<String> {
    ensure!(!apply || !names.is_empty(), "--apply needs exact names from phone prune");
    let mut unique = BTreeSet::new();
    for name in names {
        ensure!(parse_name(name).is_ok() && unique.insert(name), "invalid or duplicate prune target");
    }
    let mut s = format!("set -eu\nS={STAGE}\nexplicit={}\n", !names.is_empty() as u8);
    s += GUARDS;
    // Only compiled-in words and validated identifiers reach the phone shell.
    s += "counterpart() {\ncase \"$1\" in\n";
    for (input, live) in INPUTS {
        s += &format!("{input}) echo {live} ;;\n");
    }
    s += "*) exit 1 ;;\nesac\n}\nset -- ";
    if names.is_empty() {
        s += &format!("kernel.prev tmp-bundle {RECORD}{}", "[0-9a-f]".repeat(12));
        for (input, _) in INPUTS {
            s += &format!(" {input}");
        }
    } else {
        s += &names.join(" ");
    }
    s += VALIDATE;
    if apply {
        s += REMOVE;
    }
    Ok(s)
}

const GUARDS: &str = r#"
fail() { echo "Refused: $*" >&2; exit 1; }
cd -P "$S" && [ "$(pwd -P)" = "$S" ] || fail "missing or linked stage"
owned() {
    [ ! -L "$1" ] && [ -e "$1" ] || fail "missing or linked $1"
    case "$(stat -c '%u %A' "$1")" in
        '0 '?????w*|'0 '????????w*) fail "writable by others: $1" ;;
        '0 '*) ;;
        *) fail "unexpected owner: $1" ;;
    esac
}
file() { owned "$1"; [ -f "$1" ] || fail "expected file $1"; }
dir() { owned "$1"; [ -d "$1" ] || fail "expected directory $1"; }
idle() {
    for m in /proc/1/mountinfo /proc/self/mountinfo; do
        awk -v s="$S" '$5 == s || index($5, s "/") == 1 { exit 1 }' "$m" || fail "stage mounted or unreadable $m"
    done
    for n in runtime.new image.new; do
        [ ! -e "$n" ] && [ ! -L "$n" ] || fail "import in progress"
    done
    if pidof xnuhost ikernel >/dev/null 2>&1; then fail "iOS still running"; fi
    cg=/sys/fs/cgroup/oneios_ikernel/cgroup.procs
    if [ -e "$cg" ]; then
        pids=$(cat "$cg") && [ -z "$pids" ] || fail "iKernel cgroup busy"
    fi
    state=$(sh bin/oneios_root.sh status </dev/null) || fail "OneOS status unavailable"
    printf '%s\n' "$state" | grep -q '^@@RESULT session none ' || fail "OneOS session active"
    printf '%s\n' "$state" | grep -qx '@@RESULT ready 1' || fail "OneOS preflight failed"
    printf '%s\n' "$state" | grep -qx '@@RESULT engine ikernel 1 1' || fail "iKernel unavailable"
}
dir .
dir bin
file bin/oneios_root.sh
idle
for d in image runtime runtime/bin; do dir "$d"; done
# The prepared guest belongs to the session uid on Android. Never traverse
# or remove it. Only the root-owned staging directories are cleanup targets.
[ -d ikernel-root ] && [ ! -L ikernel-root ] || fail "missing or linked guest"
case "$(stat -c '%u %A' ikernel-root)" in
    *' '?????w*|*' '????????w*) fail "guest writable by others" ;;
    '0 '*|'1000 '*) ;;
    *) fail "unexpected guest owner" ;;
esac
for d in config image/overlay image/overlay/userland make make/inputs kernel-build; do
    [ ! -e "$d" ] && [ ! -L "$d" ] || dir "$d"
done
for f in oneios_switch.sh oneios_return.sh image.conf runtime.conf image.sha256 runtime.sha256 \
         image/manifest.json image/kernel.kc image/kernel.kc.hashes runtime/runtime.json runtime/bin/oneios-tool \
         image/os.img image/systemos.img image/app.img; do
    file "$f"
    [ -s "$f" ] || fail "empty $f"
done
for f in image/xnuhost.conf image/overlay/userland/xnuhost.conf config/xnuhost.conf; do
    [ -e "$f" ] || [ -L "$f" ] || continue
    file "$f"
    awk '/^[[:space:]]*ikernel-root[[:space:]]*=/ && !/^[[:space:]]*ikernel-root=(\/data\/ikernel-root)?[[:space:]]*$/ {exit 1}' "$f" ||
        fail "custom iKernel root in $f"
done
ready=$(runtime/bin/oneios-tool phone ikernel prepare-v54 --local "$S" --check </dev/null) || fail "guest check failed"
[ "$ready" = "iKernel root ready" ] || fail "guest needs preparation"
"#;

const VALIDATE: &str = r#"
previous='image.conf image.sha256 image.ids manifest.json kernel.kc kernel.kc.hashes'
optional='gpu.kept kernel.kc.gpuaddon owner-trust.json'
records='kernel.kc.binds.json kernel.kc.build.json kernel.kc.prelink.json'
# A flat directory may contain only the known regular files, including hidden entries.
flat() {
    dir "$1"
    for leaf in $2; do file "$1/$leaf"; done
    for entry in "$1"/* "$1"/.[!.]* "$1"/..?*; do
        [ -e "$entry" ] || [ -L "$entry" ] || continue
        file "$entry"
        known=0
        for leaf in $2 $3; do
            if [ "${entry##*/}" = "$leaf" ]; then known=1; fi
        done
        [ "$known" = 1 ] || fail "unexpected entry in $1"
    done
}
build_id() { sed -n 's/^kernel_build_id=//p' "$1"; }
image_id=$(build_id image.conf)
runtime_id=$(build_id runtime.conf)
stamp() { stat -c '%d:%i:%s:%Y:%Z' "$@"; }
live_stamp() { stamp image.conf runtime.conf image/manifest.json image/os.img image/systemos.img image/app.img "$@"; }
if [ "$explicit" = 1 ]; then snapshot=$(live_stamp "$@"); fi
for p do
    if [ ! -e "$p" ] && [ ! -L "$p" ]; then
        [ "$explicit" = 0 ] || fail "missing $p"
        continue
    fi
    case "$p" in
        kernel.prev) flat "$p" "$previous" "$optional" ;;
        tmp-bundle) flat "$p" "" "" ;;
        kernel-build/*)
            id=${p#kernel-build/}
            case "$id" in ''|[!a-zA-Z0-9]*|*[!a-zA-Z0-9_.-]*) fail "unexpected kernel record name" ;; esac
            case "$image_id:$runtime_id" in :*|*:|*[!a-zA-Z0-9_.:-]*) fail "missing or ambiguous live kernel IDs" ;; esac
            if [ "$id" = "$image_id" ] || [ "$id" = "$runtime_id" ]; then
                [ "$explicit" = 0 ] || fail "current kernel record $p"
                continue
            fi
            flat "$p" "$records" "" ;;
        make/inputs/*)
            file "$p"
            live=$(counterpart "$p")
            if ! cmp -s "$p" "$live"; then
                [ "$explicit" = 0 ] || fail "$p differs from $live or cannot be compared"
                echo "Kept $p (no verified duplicate)"
                continue
            fi ;;
        *) fail "unknown target" ;;
    esac
    echo "Candidate $p"
done
"#;

const REMOVE: &str = r#"
# Comparisons can take a while. Recheck OneOS and the selected files before the first unlink.
idle
after=$(live_stamp "$@")
[ "$snapshot" = "$after" ] || fail "stage changed during checks"
for p do
    case "$p" in
        make/inputs/*) rm "$p" ;;
        kernel.prev|tmp-bundle|kernel-build/*)
            case "$p" in
                kernel.prev) files="$previous $optional" ;;
                tmp-bundle) files='' ;;
                kernel-build/*) files="$records" ;;
            esac
            for f in $files; do
                [ ! -e "$p/$f" ] || rm "$p/$f"
            done
            rmdir "$p" ;;
        *) fail "unknown target" ;;
    esac
    echo "Removed $p"
done
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::Command;

    #[test]
    fn exact_names_only() {
        assert!(script(&[], true).is_err());
        assert!(script(&["kernel.prev".into(), "kernel.prev".into()], true).is_err());
        for name in [
            "",
            "image",
            "runtime",
            "data",
            "disks",
            "ikernel-root",
            "config",
            "../kernel.prev",
            "tmp-bundle/*",
            "kernel-build/..",
            "kernel.prev; id",
            "make/inputs/other.dmg",
            "kernel-build/owner",
        ] {
            assert!(script(&[name.to_owned()], true).is_err(), "{name}");
        }
        assert!(!script(&[], false).unwrap().contains("rm "));
    }

    #[test]
    fn preview_and_apply_check_every_target_before_removing_any() {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-prune-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let _cleanup = oneios_common::job::temp(&root);
        let current = format!("{RECORD}529782de4370");
        let stale = format!("{RECORD}abcdef123456");
        for d in [
            "image",
            "runtime/bin",
            "bin",
            "ikernel-root",
            "config",
            "make/inputs",
            "tmp-bundle",
            "kernel.prev",
            &current,
            &stale,
        ] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        let put = |name: &str, data: &str| fs::write(root.join(name), data).unwrap();
        for f in [
            "oneios_switch.sh",
            "oneios_return.sh",
            "image.sha256",
            "runtime.sha256",
            "runtime/runtime.json",
            "image/manifest.json",
            "image/kernel.kc",
            "image/kernel.kc.hashes",
            "image/os.img",
            "image/systemos.img",
            "image/app.img",
            "kernel.prev/image.conf",
            "kernel.prev/image.ids",
            "kernel.prev/image.sha256",
            "kernel.prev/manifest.json",
            "kernel.prev/kernel.kc",
            "kernel.prev/kernel.kc.hashes",
        ] {
            put(f, "live");
        }
        for f in ["kernel.kc.binds.json", "kernel.kc.prelink.json", "kernel.kc.build.json"] {
            put(&format!("{stale}/{f}"), "record");
        }
        for conf in ["image.conf", "runtime.conf"] {
            put(conf, &format!("kernel_build_id={}\n", current.strip_prefix("kernel-build/").unwrap()));
        }
        put(
            "bin/oneios_root.sh",
            "echo '@@RESULT session none returned'\necho '@@RESULT ready 1'\necho '@@RESULT engine ikernel 1 1'\n",
        );
        put("runtime/bin/oneios-tool", "#!/bin/sh\necho 'iKernel root ready'\n");
        fs::set_permissions(root.join("runtime/bin/oneios-tool"), fs::Permissions::from_mode(0o700)).unwrap();
        put("mounts", "1 2 3 / / rw");
        let run = |names: &[String], apply| {
            let s = script(names, apply)
                .unwrap()
                .replace(STAGE, root.to_str().unwrap())
                .replace("'0 '", &format!("'{} '", unsafe { libc::getuid() }))
                .replace("/proc/1/mountinfo /proc/self/mountinfo", "mounts")
                .replace("/sys/fs/cgroup/oneios_ikernel/cgroup.procs", "procs")
                .replace("pidof xnuhost ikernel", "false");
            Command::new("sh").args(["-c", &s]).output().unwrap()
        };
        let dmg = INPUTS[0].0;
        put(dmg, "live");
        let names = ["kernel.prev".to_string(), stale.clone(), "tmp-bundle".into(), dmg.into()];
        let preview = run(&[], false);
        assert!(preview.status.success(), "{preview:?}");
        let list = String::from_utf8(preview.stdout).unwrap();
        assert!(names.iter().all(|n| list.contains(n)) && !list.contains(&current), "{list}");
        assert!(!run(std::slice::from_ref(&current), true).status.success());
        fs::set_permissions(root.join("ikernel-root"), fs::Permissions::from_mode(0o777)).unwrap();
        assert!(!run(&names, true).status.success());
        fs::set_permissions(root.join("ikernel-root"), fs::Permissions::from_mode(0o755)).unwrap();
        put(dmg, "diff");
        assert!(!run(&names, true).status.success());
        put(dmg, "live");
        put("mounts", &format!("1 2 3 / {}/kernel.prev rw", root.display()));
        assert!(!run(&names, true).status.success());
        put("mounts", "1 2 3 / / rw");
        put("config/xnuhost.conf", "ikernel-root=/data/other");
        assert!(!run(&names, true).status.success());
        put("config/xnuhost.conf", "ikernel-root=/data/ikernel-root");
        put("procs", "1234\n");
        assert!(!run(&names, true).status.success());
        put("procs", "");
        symlink("../image", root.join("tmp-bundle/.hidden")).unwrap();
        assert!(!run(&names, true).status.success());
        fs::remove_file(root.join("tmp-bundle/.hidden")).unwrap();
        assert!(names.iter().all(|n| root.join(n).exists()));
        let applied = run(&names, true);
        assert!(applied.status.success(), "{applied:?}");
        assert!(names.iter().all(|n| !root.join(n).exists()));
        assert!(
            root.join(current).is_dir()
                && root.join("image/os.img").is_file()
                && root.join("config/xnuhost.conf").is_file()
        );
    }
}
