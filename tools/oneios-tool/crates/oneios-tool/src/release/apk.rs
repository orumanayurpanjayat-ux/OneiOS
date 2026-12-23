//! OneOS APK assembly and release host-test lanes.

use super::{Args, Lane};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
};

const BUILD_TOOLS: &str = "build-tools/37.0.0";
const FIRST_ONEIOS_CODE: u32 = 143;
const APK_SOURCE: &str = "app/app-android/app/build/outputs/apk/full/debug/app-full-debug.apk";

fn file_error(path: &Path, error: io::Error) -> String {
    format!("{}: {error}", path.display())
}

fn is_nonempty(path: &Path) -> bool {
    path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0)
}

fn normalize_digest(digest: &str) -> Option<String> {
    let digest = digest.trim().replace(':', "");
    (digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())).then(|| digest.to_ascii_lowercase())
}

// Build Tools can report a single certificate per scheme rather than a numbered signer.
fn verify_signers(certs: &str, expected: &str) -> Result<(), String> {
    let mut found = false;
    for line in certs.lines() {
        let Some((label, fingerprint)) = line.trim().split_once(" certificate SHA-256 digest: ") else {
            continue;
        };
        let numbered =
            label.strip_prefix("Signer #").is_some_and(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()));
        let scheme = label.strip_prefix('V').and_then(|label| label.strip_suffix(" Signer:"));
        if !numbered && !matches!(scheme, Some("1" | "2" | "3" | "3.1" | "4")) {
            continue;
        }
        if normalize_digest(fingerprint).as_deref() != Some(expected) {
            return Err("APK signer does not match the release debug keystore".into());
        }
        found = true;
    }
    if !found {
        return Err("APK verification did not report a signer certificate SHA-256 digest".into());
    }
    Ok(())
}

fn property<'a>(badging: &'a str, field: &str) -> Option<&'a str> {
    badging.split_once(&format!(" {field}='"))?.1.split_once('\'').map(|(value, _)| value)
}

fn apk_version(badging: &str) -> Result<(&str, u32), String> {
    let first = badging.lines().next().unwrap_or_default();
    let name = property(first, "versionName")
        .filter(|name| {
            !name.is_empty()
                && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_' | b'+'))
        })
        .ok_or("APK has no valid versionName")?;
    let code = property(first, "versionCode")
        .and_then(|code| code.parse::<u32>().ok())
        .ok_or("APK has no valid versionCode")?;
    if code <= FIRST_ONEIOS_CODE {
        return Err(format!("APK versionCode {code} did not grow past {FIRST_ONEIOS_CODE} (check OneOS Git history)"));
    }
    Ok((name, code))
}

fn contains_bytes(mut reader: impl Read, needle: &[u8]) -> io::Result<bool> {
    if needle.is_empty() {
        return Ok(false);
    }
    let mut buf = vec![0; 64 * 1024 + needle.len() - 1];
    let mut carry = 0;
    loop {
        let n = reader.read(&mut buf[carry..])?;
        if n == 0 {
            return Ok(false);
        }
        let found = &buf[..carry + n];
        if found.windows(needle.len()).any(|window| window == needle) {
            // Drain to EOF so unzip can report errors rather than a broken pipe.
            io::copy(&mut reader, &mut io::sink())?;
            return Ok(true);
        }
        let next = (needle.len() - 1).min(found.len());
        let end = found.len();
        buf.copy_within(end - next..end, 0);
        carry = next;
    }
}

pub(super) fn run(lane: &mut Lane, args: &Args) -> Result<(), String> {
    lane.phase("Check Android SDK, OneOS commit and signing key");
    let home = PathBuf::from(env::var_os("HOME").ok_or("HOME is not set")?);
    let sdk = lane.ctx.sdk.as_deref().ok_or("no Android SDK with build-tools 37.0.0 (set ANDROID_HOME)")?;
    let sdk = sdk.canonicalize().map_err(|error| file_error(sdk, error))?;
    let bt = sdk.join(BUILD_TOOLS);
    let keystore = lane.ctx.root.join("secrets/oneios-debug.keystore");
    if !keystore.is_file() {
        return Err(format!("missing {} (see docs/releases.md, The debug key)", keystore.display()));
    }

    if !lane.ctx.root.join("app/.git").exists() {
        return Err("app/ is not initialized; run git submodule update --init --recursive".into());
    }
    let mut verify = lane.exec("git", &["-C", "app", "diff", "--quiet", "HEAD"]);
    lane.run(&mut verify)
        .map_err(|_| "app/ has uncommitted changes or is not available; initialize the submodule".to_owned())?;
    let mut branch = lane.exec("git", &["config", "-f", ".gitmodules", "submodule.app.branch"]);
    let branch = lane.capture(&mut branch)?.trim().to_owned();
    let mut app_head = lane.exec("git", &["-C", "app", "rev-parse", "HEAD"]);
    let app_head = lane.capture(&mut app_head)?.trim().to_owned();
    let mut fetch = lane.exec("git", &["-C", "app", "fetch", "-q", "origin", &branch]);
    lane.run(&mut fetch)?;
    let mut upstream = lane.exec("git", &["-C", "app", "merge-base", "--is-ancestor", &app_head, "FETCH_HEAD"]);
    lane.run(&mut upstream)
        .map_err(|_| format!("app/ at {app_head} is not on the fork's origin/{branch}: push it first"))?;

    lane.line(false, &format!("OneOS app commit: {app_head}"))?;

    let mut keytool =
        lane.exec("keytool", &["-list", "-v", "-storepass", "android", "-alias", "androiddebugkey", "-keystore"]);
    keytool.arg(&keystore).env("LC_ALL", "C");
    let key = lane.capture(&mut keytool)?;
    let digest = key.lines().find_map(|line| line.trim().strip_prefix("SHA256: ").and_then(normalize_digest));
    let digest = digest.ok_or("debug keystore has no androiddebugkey with the expected password")?;

    let tracker_key = env::var("ONEIOS_TRACKER_KEY").ok().filter(|value| !value.is_empty()).unwrap_or_else(|| {
        fs::read_to_string(home.join(".oneios-tracker-key"))
            .map(|key| key.chars().filter(|ch| !ch.is_whitespace()).collect())
            .unwrap_or_default()
    });
    if tracker_key.is_empty() {
        let mut cmd = lane.exec("hostname", &["-s"]);
        let host = lane.capture(&mut cmd).or_else(|_| {
            let mut cmd = lane.exec("hostname", &[]);
            lane.capture(&mut cmd)
        })?;
        let host = host.trim().trim_end_matches(".local");
        if matches!(host, "rogstrixlaptop" | "Akshays-MacBook-Air")
            && env::var("ONEIOS_ALLOW_NO_TRACKER_KEY").as_deref() != Ok("1")
        {
            return Err(format!(
                "no tracker key on {host}; set ONEIOS_TRACKER_KEY or put the report:write key in ~/.oneios-tracker-key"
            ));
        }
        lane.phase("No tracker key; APK offers only Copy & open GitHub");
    }

    lane.phase("Build guest manager");
    let mut guest = lane.exec("app/scripts/build-guest-manager.sh", &["--debug"]);
    guest.env("ANDROID_HOME", &sdk);
    lane.run(&mut guest)?;
    let src = lane.ctx.root.join(APK_SOURCE);
    match fs::remove_file(&src) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(file_error(&src, error)),
    }

    lane.phase("Assemble signed APK");
    let workers = lane.jobs();
    let mut gradle = lane.exec("./gradlew", &["--no-daemon"]);
    gradle
        .current_dir(lane.ctx.root.join("app/app-android"))
        .env("ANDROID_HOME", &sdk)
        .env("ONEIOS_TRACKER_KEY", &tracker_key)
        .arg(format!("--max-workers={workers}"));
    if !args.skip_tests {
        gradle.arg("test");
    }
    gradle.arg("assembleFullDebug");
    let mut store = std::ffi::OsString::from("-Pandroid.injected.signing.store.file=");
    store.push(&keystore);
    gradle.arg(store).args([
        "-Pandroid.injected.signing.store.password=android",
        "-Pandroid.injected.signing.key.alias=androiddebugkey",
        "-Pandroid.injected.signing.key.password=android",
    ]);
    // Keep the signing settings and tracker key in the child only.
    lane.run_redacted(&mut gradle, &tracker_key)?;
    if !is_nonempty(&src) {
        return Err(format!("missing {}", src.display()));
    }

    lane.phase("Verify APK contents, signer and version");
    if !tracker_key.is_empty() {
        // No secret in argv or subprocess output passed to the lane logger.
        let mut cmd = lane.exec("unzip", &["-p"]);
        let mut unzip = cmd
            .arg(&src)
            .arg("classes*.dex")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("run unzip for APK verification: {error}"))?;
        let found = contains_bytes(unzip.stdout.take().expect("stdout piped"), tracker_key.as_bytes());
        if found.is_err() {
            let _ = unzip.kill();
        }
        let status = unzip.wait().map_err(|error| format!("wait for APK verification: {error}"))?;
        if !status.success() || !found.map_err(|error| format!("read APK DEX entries: {error}"))? {
            return Err("the APK does not carry the tracker key".into());
        }
    }

    let mut aapt = std::process::Command::new(bt.join("aapt2"));
    let badging = lane.capture(aapt.args(["dump", "badging"]).arg(&src))?;
    let (name, code) = apk_version(&badging)?;
    let mut cert = std::process::Command::new(bt.join("apksigner"));
    let certs = lane.capture(cert.args(["verify", "--print-certs"]).arg(&src))?;
    verify_signers(&certs, &digest)?;

    let filename = format!("OneOS-oneios-{name}-debug.apk");
    let path = lane.ctx.files.join(&filename);
    fs::copy(&src, &path).map_err(|error| file_error(&path, error))?;
    let mut hash = Sha256::new();
    let mut file = fs::File::open(&path).map_err(|error| file_error(&path, error))?;
    io::copy(&mut file, &mut hash).map_err(|error| file_error(&path, error))?;
    let sum = lane.ctx.files.join(format!("{filename}.sha256"));
    fs::write(&sum, format!("{:x}  {filename}\n", hash.finalize())).map_err(|error| file_error(&sum, error))?;
    let mut checks = lane.exec(".github/scripts/check-apk.sh", &[]);
    checks.arg(&path).arg("app/app-android/packages").env("ANDROID_HOME", &sdk);
    lane.run(&mut checks)?;
    let receipt = lane.ctx.out.join("apk.txt");
    fs::write(&receipt, format!("{filename}\n{name}\n{code}\n")).map_err(|error| file_error(&receipt, error))?;
    lane.phase(&format!("OneOS {name} ({code}) verified"));
    Ok(())
}

pub(super) fn tests(lane: &mut Lane) -> Result<(), String> {
    lane.phase("Check tracked files and repository invariants");
    for script in [".github/scripts/check-tracked-files.sh", ".github/scripts/check-invariants.sh"] {
        let mut command = lane.exec(script, &[]);
        lane.run(&mut command)?;
    }
    lane.phase("Check shell syntax");
    let mut list = lane.exec("git", &["ls-files", "-z", "--", "*.sh"]);
    let files = lane.capture(&mut list)?;
    for path in files.split('\0').filter(|path| !path.is_empty()) {
        let mut command = lane.exec("bash", &["-n", "--", path]);
        lane.run(&mut command)?;
    }
    let mut check = lane.exec("shellcheck", &["--version"]);
    if check.output().is_ok_and(|out| out.status.success()) {
        let mut list = lane.exec(
            "git",
            &["ls-files", "-z", "--", "kernel/*.sh", "runtime/*.sh", ".github/*.sh", "scripts/release/*.sh"],
        );
        let files = lane.capture(&mut list)?;
        let mut command = lane.exec("shellcheck", &["-S", "error", "--"]);
        command.args(files.split('\0').filter(|path| !path.is_empty()));
        lane.run(&mut command)?;
    } else {
        lane.phase("ShellCheck not installed; CI will run it");
    }

    lane.phase("Run release host tests");
    for script in ["runtime/package/elf-check-test.sh", "runtime/package/test.sh", "kernel/tests/host.sh"] {
        let mut command = lane.exec(script, &[]);
        lane.run(&mut command)?;
    }
    let mut list = lane.exec("git", &["ls-files", "-z", "--", "*/tests/host.sh"]);
    let files = lane.capture(&mut list)?;
    for path in files.split('\0').filter(|path| !path.is_empty() && !path.starts_with("kernel/")) {
        lane.phase(path);
        let mut command = lane.exec(path, &[]);
        lane.run(&mut command)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apk_version_requires_an_upgrade_and_a_safe_name() {
        assert_eq!(
            apk_version("package: name='oneios' versionCode='327' versionName='0.5.198'\n"),
            Ok(("0.5.198", 327))
        );
        assert!(apk_version("package: versionCode='143' versionName='0.5.14'").is_err());
        assert!(apk_version("package: versionCode='327' versionName='../bad'").is_err());
    }

    #[test]
    fn tracker_search_detects_a_match_across_chunk_boundaries() {
        let mut bytes = vec![0; 64 * 1024 + b"example".len() - 2];
        bytes.extend_from_slice(b"example");
        assert!(contains_bytes(bytes.as_slice(), b"example").unwrap());
        assert!(!contains_bytes(bytes.as_slice(), b"absent").unwrap());
    }

    #[test]
    fn accepts_numbered_and_scheme_signers_but_rejects_ambiguous_certificates() {
        let expected = "8b3be966893342e8ca63cbb9b2097e038cfb30c7bccb1296c2baa25654217599";
        let numbered = format!("Signer #1 certificate SHA-256 digest: {expected}");
        let v2 = format!("V2 Signer: certificate SHA-256 digest: {expected}");
        assert!(verify_signers(&numbered, expected).is_ok());
        assert!(verify_signers(&v2, expected).is_ok());
        assert!(verify_signers(&format!("{numbered}\n{v2}"), expected).is_ok());
        for line in [
            format!("V2 Signer: certificate SHA-256 digest: {}", "00".repeat(32)),
            "Signer #2 certificate SHA-256 digest: malformed".into(),
        ] {
            assert!(verify_signers(&line, expected).is_err());
            assert!(verify_signers(&format!("{numbered}\n{line}"), expected).is_err());
        }
        assert!(
            verify_signers(&format!("Source Stamp Signer certificate SHA-256 digest: {expected}"), expected).is_err()
        );
        assert!(verify_signers("", expected).is_err());
    }

    #[test]
    fn keytool_and_apksigner_digests_are_comparable() {
        assert_eq!(normalize_digest(&["AB"; 32].join(":")), Some("ab".repeat(32)));
        assert!(normalize_digest(&"zz".repeat(32)).is_none());
    }
}
