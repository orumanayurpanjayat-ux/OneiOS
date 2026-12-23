// SPDX-License-Identifier: MIT

//! `oneios-tool phone ikernel prepare-macos`: install and prepare a standalone macOS 27.2.1
//! (`MacBookAir10,1`, build `26B131`) root on the phone without touching `/data/local/tmp/oneios/ikernel-root`
//! or `/data/local/tmp/oneios/image/`.

use crate::adb::{last_lines, Adb, STAGE};
use crate::ikernel::{word, IK_DIR, PUSH};
use anyhow::{anyhow, bail, Context, Result};
use oneios_package::pack;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};

pub const MAC_DEVICE: &str = "MacBookAir10,1";
pub const MAC_BUILD: &str = "26B131";
pub const DEFAULT_MAC_ROOT: &str = "/data/ikernel-macos-root";
pub const DEFAULT_MAC_SCRATCH: &str = "/data/ikernel-macos-scratch";
pub const MAC_IPSW_URL: &str = "https://updates.cdn-apple.com/2026FallFCS/c202a724-db7e-4d56-917b-110aa0226507/UniversalMac_27.2.1_26B131_Restore.ipsw";
/// IPSW members `fwprep install -device MacBookAir10,1` reads (DeviceTree, App cryptex, OS cryptex, SystemOS).
pub const MAC_IPSW_MEMBERS: [&str; 4] = [
    "Firmware/all_flash/DeviceTree.j313ap.im4p",
    "141-12233-179.dmg",
    "141-12293-176.dmg.aea",
    "141-12228-174.dmg.aea",
];
/// Minimum free space on `/data` before a fresh macOS install (GB).
pub const MAC_MIN_FREE_GB: u64 = 65;

const PROTECTED_PREFIXES: [&str; 5] = [
    "/data/local/tmp/oneios/ikernel-root",
    "/data/local/tmp/oneios/image",
    "/data/local/tmp/oneios/ikernel/root",
    "/data/local/tmp/oneios/runtime",
    "/data/local/tmp/oneios/data",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacIpsw {
    Url(String),
    OnPhone(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacOverlayFile {
    pub local: PathBuf,
    pub rel: String,
    pub sha256: String,
    pub mode: &'static str,
}

pub fn parse_mac_ipsw(given: Option<&str>) -> Result<MacIpsw> {
    match given {
        None => Ok(MacIpsw::Url(MAC_IPSW_URL.to_string())),
        Some(u) if u.starts_with("https://") => {
            if u.bytes().any(|b| b == b'\'' || b.is_ascii_whitespace() || b.is_ascii_control()) {
                bail!("--ipsw: the URL has a quote or a space");
            }
            Ok(MacIpsw::Url(u.to_string()))
        }
        Some(p) if p.starts_with('/') => {
            if p.split('/').any(|part| part == "..") {
                bail!("--ipsw \"{p}\": path must not contain '..'");
            }
            word(p, "--ipsw")?;
            Ok(MacIpsw::OnPhone(p.to_string()))
        }
        Some(other) => {
            bail!("--ipsw {other}: pass an https URL or an absolute path to a macOS IPSW already on the phone")
        }
    }
}

fn normalize_phone_path(path: &str, flag: &str) -> Result<String> {
    if !path.starts_with('/') || path.split('/').any(|part| part == "..") {
        bail!("{flag} \"{path}\" must be a normalized absolute path without '..'");
    }
    word(path, flag)?;
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || matches!(trimmed, "/data" | "/data/local" | "/data/local/tmp" | "/data/local/tmp/oneios") {
        bail!("{flag} \"{path}\" cannot target a top-level system or OneiOS stage directory");
    }
    Ok(trimmed.to_string())
}

fn is_same_or_nested(path: &str, prefix: &str) -> bool {
    path == prefix || path.starts_with(&format!("{prefix}/"))
}

/// Validates target `--root` and `--scratch` paths and refuses any path that could touch
/// the iOS 27 takeover root (`/data/local/tmp/oneios/ikernel-root`), `image/`, or `runtime/`.
pub fn validate_mac_paths(root: &str, scratch: &str) -> Result<(String, String)> {
    let root = normalize_phone_path(root, "--root")?;
    let scratch = normalize_phone_path(scratch, "--scratch")?;
    for (flag, candidate) in [("--root", root.as_str()), ("--scratch", scratch.as_str())] {
        for protected in PROTECTED_PREFIXES {
            if is_same_or_nested(candidate, protected) || is_same_or_nested(protected, candidate) {
                bail!(
                    "{flag} \"{candidate}\" overlaps protected iOS path \"{protected}\": prepare-macos must keep macOS isolated from iOS 27"
                );
            }
        }
    }
    if is_same_or_nested(&root, &scratch) || is_same_or_nested(&scratch, &root) {
        bail!("--root \"{root}\" and --scratch \"{scratch}\" must be separate directories");
    }
    Ok((root, scratch))
}

/// Collects local macOS guest bundle files from `--guest-mac DIR` (either a raw `guest-mac/`
/// layout or a runtime-staged `lib/guest-mac/` layout), validating each file with `pack::check_mac_guest`.
pub fn collect_local_guest_mac(dir: &Path) -> Result<Vec<MacOverlayFile>> {
    if !dir.is_dir() {
        bail!("--guest-mac {}: directory does not exist", dir.display());
    }
    pack::check_mac_guest(dir).map_err(|e| match e {
        pack::Stop::Refused(msg) | pack::Stop::Failed(msg) => anyhow!("--guest-mac {}: {msg}", dir.display()),
    })?;
    let entries = pack::mac_guest_files_in(dir);
    // macOS needs all three: Reims graphics (the GPU), iDroidAudio (sound) and idroid-dns (name lookup).
    // idroid-mac-input stays optional.
    let missing: Vec<&str> = [
        (pack::MAC_GPU_BIN, "reims-graphics.bundle"),
        (pack::MAC_AUDIO_BIN, "iDroidAudio.driver"),
        (pack::MAC_DNS_BIN, "idroid-dns"),
    ]
    .into_iter()
    .filter(|(rel, _)| !entries.iter().any(|(have, _)| have == rel))
    .map(|(_, name)| name)
    .collect();
    if !missing.is_empty() {
        bail!(
            "--guest-mac {} has no {} (macOS needs reims-graphics.bundle, iDroidAudio.driver and idroid-dns)",
            dir.display(),
            missing.join(", ")
        );
    }
    let mut out = Vec::with_capacity(entries.len());
    for (rel, mode) in entries {
        let local = dir.join(rel);
        let bytes = fs::read(&local).with_context(|| local.display().to_string())?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        out.push(MacOverlayFile {
            local,
            rel: rel.to_string(),
            sha256,
            mode: if mode & 0o111 != 0 { "0755" } else { "0644" },
        });
    }
    Ok(out)
}

/// Builds the phone-side root shell script that installs macOS 27.2.1 (`MacBookAir10,1`),
/// overlays macOS guest bundles, runs `fwprep job`, `fwprep registry`, and `ikernel --check-root`.
/// Never touches `<stage>/ikernel-root` or `<stage>/image/`.
pub fn prepare_macos_script(
    ipsw: &MacIpsw,
    root: &str,
    scratch: &str,
    pushed_guest_dir: Option<&str>,
    pushed_files: &[MacOverlayFile],
    force: bool,
) -> String {
    prepare_macos_script_for_stage(STAGE, ipsw, root, scratch, pushed_guest_dir, pushed_files, force)
}

pub fn prepare_macos_script_for_stage(
    stage: &str,
    ipsw: &MacIpsw,
    root: &str,
    scratch: &str,
    pushed_guest_dir: Option<&str>,
    pushed_files: &[MacOverlayFile],
    force: bool,
) -> String {
    let stage = stage.trim_end_matches('/');
    let phone_tool = format!("{stage}/runtime/bin/oneios-tool");
    let mut s = format!(
        "set -eu\n\
         S='{stage}'\n\
         I={IK_DIR}\n\
         ROOT='{root}'\n\
         SCRATCH='{scratch}'\n\
         T='{phone_tool}'\n"
    );
    s += "if pidof xnuhost ikernel >/dev/null 2>&1; then echo '@@REFUSED stop the active iOS/macOS session first'; exit 3; fi\n";
    s += "FWPREP=\n\
          for cand in \"$I/bin/fwprep\" \"$S/runtime/bin/fwprep\"; do\n\
            if [ -x \"$cand\" ]; then FWPREP=\"$cand\"; break; fi\n\
          done\n\
          if [ -z \"$FWPREP\" ]; then\n\
            [ -x \"$T\" ] || { echo '@@REFUSED no staged bin/fwprep and no runtime oneios-tool (run `oneios-tool build ikernel fwprep` and `phone ikernel stage`)'; exit 3; }\n\
            if \"$T\" fwprep 2>&1 | grep -q 'unrecognized subcommand'; then echo '@@REFUSED the runtime oneios-tool has no fwprep: update the runtime'; exit 3; fi\n\
          fi\n\
          fwprep() { if [ -n \"$FWPREP\" ]; then \"$FWPREP\" \"$@\"; else \"$T\" fwprep \"$@\"; fi; }\n";
    s += "IK=\n\
          for cand in \"$S/runtime/bin/ikernel\" \"$I/bin/ikernel\"; do\n\
            if [ -x \"$cand\" ]; then IK=\"$cand\"; break; fi\n\
          done\n\
          [ -n \"$IK\" ] || { echo '@@REFUSED no staged bin/ikernel found (stage runtime or ikernel first)'; exit 3; }\n";
    if pushed_guest_dir.is_none() {
        // Before the download: macOS without Reims graphics, audio and DNS starts with no GPU, sound or name lookup.
        // A runtime without them is refused here, not after the download from Apple and the install.
        s += "GMAC=\n\
              for cand in \"$S/runtime/lib/guest-mac\" \"$I/guest-mac\"; do\n\
                if [ -d \"$cand\" ]; then GMAC=\"$cand\"; break; fi\n\
              done\n\
              missing=\n\
              [ -n \"$GMAC\" ] && [ -f \"$GMAC/System/Library/Extensions/reims-graphics.bundle/Contents/MacOS/reims-graphics\" ] || missing=\"$missing reims-graphics.bundle\"\n\
              [ -n \"$GMAC\" ] && [ -f \"$GMAC/Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Contents/MacOS/iDroidAudio\" ] || missing=\"$missing iDroidAudio.driver\"\n\
              [ -n \"$GMAC\" ] && [ -f \"$GMAC/usr/libexec/idroid-dns\" ] || missing=\"$missing idroid-dns\"\n\
              if [ -n \"$missing\" ]; then echo \"@@REFUSED this runtime has no macOS guest files (lib/guest-mac:$missing): stage a runtime built with them, or pass --guest-mac from a computer\"; exit 3; fi\n";
    }
    s += "mkdir -p \"$SCRATCH\"\n";
    if force {
        s += "NEED_INSTALL=1\n";
    } else {
        s += "if [ -e \"$ROOT/sbin/launchd\" ]; then NEED_INSTALL=0; else NEED_INSTALL=1; fi\n";
    }
    s += "if [ \"$NEED_INSTALL\" = 1 ]; then\n";
    s += &format!(
        "  free=$(df -k /data | tail -n 1 | awk '{{print $4}}')\n\
         [ -n \"$free\" ] && [ \"$free\" -ge {} ] || {{ echo \"@@REFUSED /data has $free KB free, less than {MAC_MIN_FREE_GB} GB needed for macOS {MAC_BUILD}\"; exit 3; }}\n",
        MAC_MIN_FREE_GB * 1_000_000
    );
    if force {
        s += "  rm -rf \"$ROOT\"\n";
    }
    s += "  FW=\"$SCRATCH/fw\"\n\
          mkdir -p \"$FW\"\n";
    match ipsw {
        MacIpsw::Url(url) => {
            s += "  [ -x \"$T\" ] || { echo '@@REFUSED no staged runtime oneios-tool for remotezip download'; exit 3; }\n";
            s += "  echo '@@STEP download macOS 27.2.1 (26B131) IPSW members'\n";
            s += &format!(
                "  \"$T\" remotezip get '{url}' \"$FW\" -j 8 {}\n",
                MAC_IPSW_MEMBERS.iter().map(|m| format!("'{m}'")).collect::<Vec<_>>().join(" ")
            );
            s += &format!(
                "  echo '@@STEP fwprep install ({MAC_DEVICE})'\n\
                   fwprep install -firmware \"$FW\" -root \"$ROOT\" -ikernel \"$IK\" -device {MAC_DEVICE}\n"
            );
        }
        MacIpsw::OnPhone(path) => {
            s += &format!("  [ -f '{path}' ] || {{ echo '@@REFUSED macOS IPSW not found at {path}'; exit 3; }}\n");
            s += &format!(
                "  echo '@@STEP fwprep install ({MAC_DEVICE} from {path})'\n\
                   fwprep install -local-ipsw -firmware \"$FW\" -root \"$ROOT\" -ikernel \"$IK\" -device {MAC_DEVICE} < '{path}'\n"
            );
        }
    }
    s += "  rm -rf \"$FW\"\n\
          [ -e \"$ROOT/sbin/launchd\" ] || { echo '@@REFUSED fwprep install did not create sbin/launchd'; exit 3; }\n\
        else\n\
          echo '@@STEP existing macOS root found; refreshing overlays and metadata'\n\
        fi\n";

    // Overlay macOS guest bundles (either pushed from --guest-mac or staged in runtime/lib/guest-mac).
    if let Some(push_dir) = pushed_guest_dir {
        s += &format!("echo '@@STEP overlay macOS guest bundles from --guest-mac'\nP='{push_dir}'\n");
        for (idx, file) in pushed_files.iter().enumerate() {
            s += &format!(
                "got=$(sha256sum \"$P/f{idx}\" | cut -d' ' -f1)\n\
                 [ \"$got\" = \"{sha}\" ] || {{ echo \"@@REFUSED checksum mismatch for {rel}\"; exit 3; }}\n\
                 mkdir -p \"$(dirname \"$ROOT/{rel}\")\"\n\
                 cp \"$P/f{idx}\" \"$ROOT/{rel}.part\"\n\
                 chmod {mode} \"$ROOT/{rel}.part\"\n\
                 mv -f \"$ROOT/{rel}.part\" \"$ROOT/{rel}\"\n\
                 echo '@@OVERLAY {rel}'\n",
                sha = file.sha256,
                rel = file.rel,
                mode = file.mode,
            );
        }
        s += "rm -rf \"$P\"\n";
    } else {
        // $GMAC was found, and its three required parts checked, before the download.
        s += "echo \"@@STEP overlay macOS guest bundles from $GMAC\"\n\
              for bundle in System/Library/Extensions/reims-graphics.bundle Library/Audio/Plug-Ins/HAL/iDroidAudio.driver; do\n\
                mkdir -p \"$(dirname \"$ROOT/$bundle\")\"\n\
                rm -rf \"$ROOT/$bundle\"\n\
                cp -R \"$GMAC/$bundle\" \"$ROOT/$bundle\"\n\
                echo \"@@OVERLAY $bundle\"\n\
              done\n\
              for bin in usr/libexec/idroid-dns usr/libexec/idroid-mac-input; do\n\
                if [ -f \"$GMAC/$bin\" ]; then\n\
                  mkdir -p \"$(dirname \"$ROOT/$bin\")\"\n\
                  cp \"$GMAC/$bin\" \"$ROOT/$bin.part\"\n\
                  chmod 0755 \"$ROOT/$bin.part\"\n\
                  mv -f \"$ROOT/$bin.part\" \"$ROOT/$bin\"\n\
                  echo \"@@OVERLAY $bin\"\n\
                fi\n\
              done\n";
    }

    s += "echo '@@STEP fwprep job'\n\
          fwprep job -root \"$ROOT\"\n\
          echo '@@STEP fwprep registry'\n\
          fwprep registry -root \"$ROOT\"\n\
          echo '@@STEP ikernel --check-root'\n\
          \"$IK\" --root \"$ROOT\" --check-root\n\
          echo '@@DONE macOS root ready'\n";
    s
}

/// Prints the exact `oneios-tool phone conf` commands to switch to macOS and back to iOS 27.
pub fn switch_instructions(root: &str, scratch: &str) -> String {
    format!(
        "macOS 27.2.1 ({MAC_DEVICE}, {MAC_BUILD}) root is ready at {root}.\n\
         \n\
         Switch the next native takeover session to macOS:\n\
           oneios-tool phone conf set ikernel-root={root}\n\
           oneios-tool phone conf set ikernel-scratch={scratch}\n\
           oneios-tool phone switch\n\
         \n\
         Switch back to iOS 27:\n\
           oneios-tool phone conf unset ikernel-root\n\
           oneios-tool phone conf unset ikernel-scratch\n"
    )
}

pub fn run_local(
    stage: &Path,
    ipsw: Option<&str>,
    root: Option<&str>,
    scratch: Option<&str>,
    guest_mac: Option<&Path>,
    force: bool,
) -> Result<()> {
    let stage_str = stage.to_str().context("--local path must be valid UTF-8")?;
    let stage_clean = stage_str.trim_end_matches('/');
    if stage_clean.is_empty() || !stage_clean.starts_with('/') || stage_clean.split('/').any(|p| p == "..") {
        bail!("--local \"{stage_str}\" must be a normalized absolute path without '..'");
    }
    word(stage_clean, "--local")?;
    let default_root = format!("{stage_clean}/ikernel-macos-root");
    let default_scratch = format!("{stage_clean}/ikernel-macos-scratch");
    let root_arg = root.unwrap_or(&default_root);
    let scratch_arg = scratch.unwrap_or(&default_scratch);
    let ipsw = parse_mac_ipsw(ipsw)?;
    let (root, scratch) = validate_mac_paths(root_arg, scratch_arg)?;
    let guest_dir_str = match guest_mac {
        Some(dir) => {
            let _ = collect_local_guest_mac(dir)?;
            let s = dir.to_str().context("--guest-mac path must be valid UTF-8")?;
            word(s, "--guest-mac")?;
            Some(s.to_string())
        }
        None => None,
    };
    let mut script = prepare_macos_script_for_stage(stage_clean, &ipsw, &root, &scratch, None, &[], force);
    if let Some(dir) = guest_dir_str {
        script = script.replace(
            "for cand in \"$S/runtime/lib/guest-mac\" \"$I/guest-mac\"; do",
            &format!("for cand in '{dir}' \"$S/runtime/lib/guest-mac\" \"$I/guest-mac\"; do"),
        );
    }
    // Each line of the script (@@STEP, @@REFUSED, the download's progress) goes to this process's output as it comes,
    // so the OneOS app shows each step while the long download and fwprep run. A refusal is also the error's text.
    let mut child = std::process::Command::new("sh")
        .args(["-eu", "-c", &script])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .context("running sh")?;
    let mut refused = None;
    if let Some(stdout) = child.stdout.take() {
        use std::io::{BufRead, Write};
        let mut out = std::io::stdout();
        for line in std::io::BufReader::new(stdout).lines() {
            let line = line.context("reading the script's output")?;
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
            if let Some(why) = line.strip_prefix("@@REFUSED ") {
                refused = Some(why.to_string());
            }
        }
    }
    let status = child.wait().context("waiting for sh")?;
    if !status.success() {
        match refused {
            Some(why) => bail!("prepare-macos --local: {why}"),
            None => bail!("prepare-macos --local failed (status {:?}): see the lines above", status.code()),
        }
    }
    print!("{}", switch_instructions(&root, &scratch));
    Ok(())
}

pub fn run(
    adb: &Adb,
    ipsw: Option<&str>,
    root: &str,
    scratch: &str,
    guest_mac: Option<&Path>,
    force: bool,
) -> Result<()> {
    let ipsw = parse_mac_ipsw(ipsw)?;
    let (root, scratch) = validate_mac_paths(root, scratch)?;
    let local_files = match guest_mac {
        Some(dir) => collect_local_guest_mac(dir)?,
        None => Vec::new(),
    };

    adb.refuse_in_session()?;

    let push_dir = format!("{PUSH}-macos");
    let pushed_dir_opt = if !local_files.is_empty() {
        let setup = adb.shell(&format!("umask 077; rm -rf {push_dir} && mkdir -p {push_dir}"))?;
        if !setup.ok() {
            bail!(
                "creating push directory {push_dir} failed: {}",
                last_lines(&format!("{}{}", setup.out, setup.err), 3)
            );
        }
        for (idx, file) in local_files.iter().enumerate() {
            let dst = format!("{push_dir}/f{idx}");
            adb.push(&file.local.display().to_string(), &dst)
                .with_context(|| format!("push {} -> {dst}", file.local.display()))?;
        }
        Some(push_dir.as_str())
    } else {
        None
    };

    let script = prepare_macos_script(&ipsw, &root, &scratch, pushed_dir_opt, &local_files, force);
    let r = adb.root(&script)?;
    let out = format!("{}{}", r.out, r.err);
    if !r.ok() {
        if pushed_dir_opt.is_some() {
            let _ = adb.shell(&format!("rm -rf {push_dir}"));
        }
        if let Some(why) = out.lines().find_map(|l| l.strip_prefix("@@REFUSED ")) {
            bail!("{why}");
        }
        bail!("phone ikernel prepare-macos failed:\n{}", last_lines(&out, 20));
    }
    for line in out.lines() {
        if line.starts_with("@@STEP ")
            || line.starts_with("@@OVERLAY ")
            || line.starts_with("@@NOTE ")
            || line.starts_with("@@DONE ")
        {
            println!("{line}");
        }
    }
    println!();
    print!("{}", switch_instructions(&root, &scratch));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_mac_paths_isolates_ios_root_and_image() {
        let (r, s) = validate_mac_paths(DEFAULT_MAC_ROOT, DEFAULT_MAC_SCRATCH).unwrap();
        assert_eq!(r, DEFAULT_MAC_ROOT);
        assert_eq!(s, DEFAULT_MAC_SCRATCH);

        // Must refuse iOS takeover root, image/, runtime/, data/, and standalone root.
        for forbidden in [
            "/data/local/tmp/oneios/ikernel-root",
            "/data/local/tmp/oneios/ikernel-root/sub",
            "/data/local/tmp/oneios/image",
            "/data/local/tmp/oneios/image/macos",
            "/data/local/tmp/oneios/ikernel/root",
            "/data/local/tmp/oneios/runtime",
            "/data/local/tmp/oneios/data",
            "/data/local/tmp/oneios",
            "/data",
            "/",
            "/data/ikernel-macos-root/../ikernel-root",
            "relative/path",
        ] {
            assert!(validate_mac_paths(forbidden, DEFAULT_MAC_SCRATCH).is_err(), "accepted root {forbidden}");
            assert!(validate_mac_paths(DEFAULT_MAC_ROOT, forbidden).is_err(), "accepted scratch {forbidden}");
        }

        // Overlapping root and scratch must be refused.
        assert!(validate_mac_paths("/data/mac", "/data/mac").is_err());
        assert!(validate_mac_paths("/data/mac", "/data/mac/scratch").is_err());
        assert!(validate_mac_paths("/data/mac/root", "/data/mac").is_err());
    }

    #[test]
    fn parse_mac_ipsw_accepts_default_https_and_phone_paths() {
        assert_eq!(parse_mac_ipsw(None).unwrap(), MacIpsw::Url(MAC_IPSW_URL.into()));
        assert_eq!(
            parse_mac_ipsw(Some("/data/local/tmp/UniversalMac.ipsw")).unwrap(),
            MacIpsw::OnPhone("/data/local/tmp/UniversalMac.ipsw".into())
        );
        assert!(parse_mac_ipsw(Some("relative.ipsw")).is_err());
        assert!(parse_mac_ipsw(Some("http://insecure.example/mac.ipsw")).is_err());
        assert!(parse_mac_ipsw(Some("https://example.com/a b.ipsw")).is_err());
        assert!(parse_mac_ipsw(Some("/data/../etc/passwd")).is_err());
    }

    #[test]
    fn prepare_macos_script_runs_install_overlay_job_registry_and_check_root() {
        let script = prepare_macos_script(
            &MacIpsw::Url(MAC_IPSW_URL.into()),
            DEFAULT_MAC_ROOT,
            DEFAULT_MAC_SCRATCH,
            None,
            &[],
            false,
        );
        assert!(script.contains("remotezip get 'https://updates.cdn-apple.com/"));
        assert!(script.contains("'141-12228-174.dmg.aea'"));
        assert!(script.contains("-device MacBookAir10,1"));
        assert!(script.contains("fwprep job -root \"$ROOT\""));
        assert!(script.contains("fwprep registry -root \"$ROOT\""));
        assert!(script.contains("\"$IK\" --root \"$ROOT\" --check-root"));
        assert!(script.contains("$S/runtime/lib/guest-mac"));
        assert!(!script.contains("ikernel-root"), "must never touch iOS ikernel-root");
        assert!(!script.contains("$S/image"), "must never touch iOS image/");

        let local_script = prepare_macos_script(
            &MacIpsw::OnPhone("/sdcard/mac.ipsw".into()),
            DEFAULT_MAC_ROOT,
            DEFAULT_MAC_SCRATCH,
            Some("/data/local/tmp/oneios-ikernel-push-macos"),
            &[MacOverlayFile {
                local: PathBuf::from("/tmp/idroid-dns"),
                rel: "usr/libexec/idroid-dns".into(),
                sha256: "0".repeat(64),
                mode: "0755",
            }],
            true,
        );
        assert!(local_script.contains("-local-ipsw"));
        assert!(local_script.contains("< '/sdcard/mac.ipsw'"));
        assert!(local_script.contains("rm -rf \"$ROOT\""));
        assert!(local_script.contains("@@OVERLAY usr/libexec/idroid-dns"));
    }

    /// A phone runtime has `bin/oneios-tool` and `bin/ikernel` but no `bin/fwprep`: the script runs fwprep through the
    /// runtime's oneios-tool (`oneios-tool fwprep ...`), so the OneOS app can set macOS up on the phone.
    #[cfg(unix)]
    #[test]
    fn prepare_macos_script_uses_the_runtime_tool_when_there_is_no_fwprep() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("oneios-prepare-macos-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let stage = dir.join("stage");
        let bin = stage.join("runtime/bin");
        let root = dir.join("mac-root");
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(root.join("sbin")).unwrap();
        fs::write(root.join("sbin/launchd"), b"").unwrap();
        let calls = dir.join("calls");
        for name in ["oneios-tool", "ikernel"] {
            let path = bin.join(name);
            fs::write(&path, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n", calls.display())).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        stage_guest_mac(&stage.join("runtime/lib/guest-mac"), true);
        let root_s = root.to_str().unwrap();
        let script = prepare_macos_script_for_stage(
            stage.to_str().unwrap(),
            &MacIpsw::Url(MAC_IPSW_URL.into()),
            root_s,
            dir.join("mac-scratch").to_str().unwrap(),
            None,
            &[],
            false,
        );
        let out = std::process::Command::new("sh").args(["-eu", "-c", &script]).output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
        assert!(stdout.contains("@@DONE macOS root ready"), "{stdout}");
        let calls = fs::read_to_string(&calls).unwrap();
        assert!(calls.contains(&format!("oneios-tool fwprep job -root {root_s}")), "{calls}");
        assert!(calls.contains(&format!("oneios-tool fwprep registry -root {root_s}")), "{calls}");
        assert!(calls.contains(&format!("ikernel --root {root_s} --check-root")), "{calls}");
        assert!(stdout.contains("@@OVERLAY System/Library/Extensions/reims-graphics.bundle"), "{stdout}");
        assert!(stdout.contains("@@OVERLAY usr/libexec/idroid-dns"), "{stdout}");
        assert!(root.join("Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Contents/MacOS/iDroidAudio").is_file());
        let _ = fs::remove_dir_all(&dir);
    }

    /// Writes the files of a `lib/guest-mac/` tree; [dns] false leaves out idroid-dns.
    #[cfg(unix)]
    fn stage_guest_mac(dir: &Path, dns: bool) {
        for rel in
            [pack::MAC_GPU_BIN, pack::MAC_GPU_PLIST, pack::MAC_GPU_WIRE, pack::MAC_AUDIO_BIN, pack::MAC_AUDIO_PLIST]
                .into_iter()
                .chain(dns.then_some(pack::MAC_DNS_BIN))
        {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, b"x").unwrap();
        }
    }

    /// A runtime without the macOS guest files (a Linux-only build) is refused before anything is downloaded, with
    /// the missing parts named, and nothing is installed without them.
    #[cfg(unix)]
    #[test]
    fn prepare_macos_script_refuses_a_runtime_without_guest_mac_before_the_download() {
        use std::os::unix::fs::PermissionsExt;
        for partial in [false, true] {
            let dir =
                std::env::temp_dir().join(format!("oneios-prepare-macos-noguest-{}-{partial}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            let stage = dir.join("stage");
            let bin = stage.join("runtime/bin");
            fs::create_dir_all(&bin).unwrap();
            let calls = dir.join("calls");
            for name in ["oneios-tool", "ikernel"] {
                let path = bin.join(name);
                fs::write(&path, format!("#!/bin/sh\necho \"{name} $*\" >> '{}'\n", calls.display())).unwrap();
                fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            if partial {
                stage_guest_mac(&stage.join("runtime/lib/guest-mac"), false);
            }
            let script = prepare_macos_script_for_stage(
                stage.to_str().unwrap(),
                &MacIpsw::Url(MAC_IPSW_URL.into()),
                dir.join("mac-root").to_str().unwrap(),
                dir.join("mac-scratch").to_str().unwrap(),
                None,
                &[],
                false,
            );
            let out = std::process::Command::new("sh").args(["-eu", "-c", &script]).output().unwrap();
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert_eq!(out.status.code(), Some(3), "{stdout}");
            assert!(stdout.contains("@@REFUSED this runtime has no macOS guest files"), "{stdout}");
            assert!(stdout.contains("idroid-dns"), "{stdout}");
            assert_eq!(stdout.contains("reims-graphics.bundle"), !partial, "{stdout}");
            let calls = fs::read_to_string(&calls).unwrap_or_default();
            assert!(!calls.contains("remotezip"), "downloaded before refusing: {calls}");
            assert!(!calls.contains("fwprep install"), "installed before refusing: {calls}");
            assert!(!dir.join("mac-scratch").exists(), "made scratch before refusing");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn guest_mac_from_a_computer_needs_reims_audio_and_dns() {
        let dir = std::env::temp_dir().join(format!("oneios-guest-mac-partial-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let error = collect_local_guest_mac(&dir).unwrap_err().to_string();
        assert!(error.contains("has no reims-graphics.bundle, iDroidAudio.driver, idroid-dns"), "{error}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// `--local` with an empty stage: the script's refusal is the error the app shows, not a bare exit status.
    #[cfg(unix)]
    #[test]
    fn run_local_returns_the_scripts_refusal() {
        let stage = std::env::temp_dir().join(format!("oneios-prepare-macos-empty-{}", std::process::id()));
        let _ = fs::remove_dir_all(&stage);
        fs::create_dir_all(&stage).unwrap();
        let error = run_local(&stage, None, None, None, None, false).unwrap_err().to_string();
        assert!(error.contains("no staged bin/fwprep and no runtime oneios-tool"), "{error}");
        let _ = fs::remove_dir_all(&stage);
    }

    #[test]
    fn switch_instructions_show_set_and_unset_commands() {
        let text = switch_instructions(DEFAULT_MAC_ROOT, DEFAULT_MAC_SCRATCH);
        assert!(text.contains("oneios-tool phone conf set ikernel-root=/data/ikernel-macos-root"));
        assert!(text.contains("oneios-tool phone conf set ikernel-scratch=/data/ikernel-macos-scratch"));
        assert!(text.contains("oneios-tool phone conf unset ikernel-root"));
        assert!(text.contains("oneios-tool phone conf unset ikernel-scratch"));
    }
}
