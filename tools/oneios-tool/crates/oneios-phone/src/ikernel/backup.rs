//! A small, private rollback set for an in-place native update.
//! Never traverse the guest Data tree or access app containers.
use super::prepare_v54::upgrade::{build_arg, directory, source_build, stopped};
use super::prepare_v54::{available_bytes, configured_root, optional, regular};
use super::{refuse_running, sha256_file_local};
use crate::adb::{Adb, STAGE};
use anyhow::{ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::path::{Component, PathBuf};
use std::process::{Command, Stdio};

// Fixed system paths only. Never follow a guest symlink or include private/var.
const FIRMWARE: &str = "System/Library/Frameworks System/Library/PrivateFrameworks private/preboot/Cryptexes/OS";

fn firmware_script() -> String {
    format!(
        r#"set -e
cd {STAGE}/ikernel-root
test "$(pwd -P)" = "{STAGE}/ikernel-root"
! pidof xnuhost ikernel >/dev/null 2>&1 || exit 3
test -f .system-volume
for d in {FIRMWARE}; do
    test -d "$d" && test "$(realpath "$d")" = "$PWD/$d" || exit 2
done
tar -cf - --numeric-owner {FIRMWARE}"#
    )
}

/// Compare the archive to an independent walk. Android tar can crash while
/// collecting SELinux labels and tar header ordering varies between reads.
pub(super) fn firmware(adb: &Adb, out: &Path) -> Result<()> {
    adb.refuse_in_session()?;
    refuse_running(adb)?;
    let archive = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(out)?;
    let script = firmware_script();
    let mut compressor = Command::new("zstd")
        .args(["-q", "-T0", "-2", "-c"])
        .stdin(Stdio::piped())
        .stdout(archive.try_clone()?)
        .spawn()
        .context("start zstd")?;
    let source = adb
        .adb()
        .args(["shell", "-T", &adb.root_cmd(&script)])
        .stdin(Stdio::null())
        .stdout(compressor.stdin.take().unwrap())
        .status();
    let compressed = compressor.wait()?;
    ensure!(source?.success() && compressed.success(), "firmware backup interrupted, keep guest intact");
    archive.sync_all()?;
    adb.refuse_in_session()?;
    compare(adb, &inspect(&archive_path(out)?)?)?;
    Ok(())
}

type Entries = BTreeMap<PathBuf, [u8; 32]>;

fn entry(kind: u8, mode: u32, uid: u64, gid: u64, mut data: impl Read) -> Result<[u8; 32]> {
    let mut hash = Sha256::new();
    hash.update([kind]);
    hash.update((mode & 0o7777).to_le_bytes());
    hash.update(uid.to_le_bytes());
    hash.update(gid.to_le_bytes());
    io::copy(&mut data, &mut hash)?;
    Ok(hash.finalize().into())
}

fn fingerprint(entries: Entries) -> String {
    let mut hash = Sha256::new();
    let count = entries.len();
    for (name, value) in entries {
        let bytes = name.as_os_str().as_bytes();
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
        hash.update(value);
    }
    format!("{count} {:x}", hash.finalize())
}

// The prepared System has no iKernel user.* attributes. Android tar does
// not carry them, so never discard a modified tree which needs them.
#[cfg(any(target_os = "linux", target_os = "android"))]
fn check_attributes(path: &Path) -> Result<()> {
    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut attrs = [0u8; 4096];
    // SAFETY: name is NUL-terminated and attrs is writable for its entire length.
    let n = unsafe { libc::llistxattr(name.as_ptr(), attrs.as_mut_ptr().cast(), attrs.len()) };
    if n < 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::ENOTSUP) {
            return Ok(());
        }
        return Err(err).context("checking firmware attributes");
    }
    ensure!(
        !attrs[..n as usize].split(|b| *b == 0).any(|key| key.starts_with(b"user.")),
        "guest attributes cannot be preserved by a system archive. Kept the original directories"
    );
    Ok(())
}

fn source_entries(root: &Path) -> Result<Entries> {
    let dev = directory(root)?.dev();
    let mut pending = Vec::new();
    for dir in FIRMWARE.split_whitespace() {
        let p = root.join(dir);
        ensure!(p.canonicalize()? == p && p.is_dir(), "indirect or missing firmware directory");
        pending.push(PathBuf::from(dir));
    }
    let mut entries = Entries::new();
    while let Some(rel) = pending.pop() {
        let path = root.join(&rel);
        let m = path.symlink_metadata()?;
        ensure!(m.dev() == dev, "unexpected mount under firmware");
        #[cfg(any(target_os = "linux", target_os = "android"))]
        check_attributes(&path)?;
        let (mode, uid, gid) = (m.mode(), m.uid() as u64, m.gid() as u64);
        let digest = if m.is_dir() {
            for child in fs::read_dir(&path)? {
                pending.push(rel.join(child?.file_name()));
            }
            entry(b'd', mode, uid, gid, io::empty())?
        } else if m.is_symlink() {
            entry(b'l', mode, uid, gid, fs::read_link(path)?.as_os_str().as_bytes())?
        } else {
            ensure!(m.is_file(), "unexpected special file in firmware");
            entry(b'f', mode, uid, gid, archive_path(&path)?)?
        };
        entries.insert(rel, digest);
    }
    Ok(entries)
}

fn active_root(stage: &Path) -> Result<PathBuf> {
    let (root, _) = configured_root(stage)?;
    ensure!(root == stage.join("ikernel-root"), "firmware backup needs the default native root");
    directory(&root)?;
    regular(&root.join(".system-volume"))?;
    Ok(root)
}

fn stage_lock(stage: &Path) -> Result<fs::File> {
    directory(stage)?;
    let lock = fs::File::open(stage)?;
    lock.try_lock().context("another iKernel preparation is running")?;
    stopped(stage)?;
    Ok(lock)
}

pub(super) fn local_digest(stage: &Path) -> Result<()> {
    let _lock = stage_lock(stage)?;
    let root = active_root(stage)?;
    source_build(stage, &root)?;
    let entries = source_entries(&root)?;
    println!("{}", fingerprint(entries));
    Ok(())
}

fn archive_entries(reader: impl Read) -> Result<Entries> {
    let mut entries = Entries::new();
    for item in tar::Archive::new(reader).entries()? {
        let mut item = item?;
        let raw = item.path()?;
        ensure!(
            raw.components().all(|c| matches!(c, Component::Normal(_)))
                && FIRMWARE.split_whitespace().any(|d| raw.starts_with(d)),
            "unexpected archive path"
        );
        let name: PathBuf = raw.components().collect();
        let h = item.header();
        let (mode, uid, gid) = (h.mode()?, h.uid()?, h.gid()?);
        let kind = h.entry_type();
        let digest = if kind.is_dir() {
            entry(b'd', mode, uid, gid, io::empty())?
        } else if kind.is_symlink() {
            entry(b'l', mode, uid, gid, item.link_name_bytes().context("link target")?.as_ref())?
        } else if kind.is_hard_link() {
            *entries.get(item.link_name()?.context("hard link")?.as_ref()).context("missing linked firmware file")?
        } else {
            ensure!(kind.is_file(), "unexpected archived special file");
            entry(b'f', mode, uid, gid, &mut item)?
        };
        ensure!(entries.insert(name, digest).is_none(), "duplicate firmware path");
    }
    Ok(entries)
}

// Hash the exact bytes that produced the tree digest in a single pass.
// The digest also covers any padding after tar's end-of-archive blocks.
struct Hashed<R> {
    input: R,
    bytes: u64,
    hash: Sha256,
}

impl<R: Read> Read for Hashed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        self.bytes += n as u64;
        self.hash.update(&buf[..n]);
        Ok(n)
    }
}

impl<R: Read> Hashed<R> {
    fn new(input: R) -> Self {
        Self { input, bytes: 0, hash: Sha256::new() }
    }

    fn finish(mut self) -> Result<(u64, String)> {
        io::copy(&mut self, &mut io::sink())?;
        Ok((self.bytes, format!("{:x}", self.hash.finalize())))
    }
}

struct Verified {
    bytes: u64,
    sha: String,
    tree: String,
}

impl Verified {
    fn record(&self) -> String {
        format!("{}:{}:{}", self.bytes, self.sha, self.tree.replace(' ', ":"))
    }

    fn parse(record: &str) -> Result<Self> {
        let mut fields = record.split(':');
        let bytes = fields.next().context("missing archive size")?.parse::<u64>()?;
        let sha = fields.next().context("missing archive SHA")?;
        let count = fields.next().context("missing entry count")?.parse::<usize>()?;
        let tree = fields.next().context("missing tree SHA")?;
        ensure!(
            fields.next().is_none()
                && bytes > 0
                && bytes % 512 == 0
                && count >= 3
                && [sha, tree].iter().all(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())),
            "invalid verified firmware record"
        );
        Ok(Self { bytes, sha: sha.into(), tree: format!("{count} {tree}") })
    }
}

fn inspect(file: &fs::File) -> Result<Verified> {
    let mut reader = decompress(file)?;
    let mut stream = Hashed::new(io::BufReader::new(reader.stdout.take().unwrap()));
    let entries = archive_entries(&mut stream);
    let raw = stream.finish();
    ensure!(reader.wait()?.success(), "firmware archive damaged");
    let (bytes, sha) = raw?;
    Ok(Verified { bytes, sha, tree: fingerprint(entries?) })
}

fn compare(adb: &Adb, verified: &Verified) -> Result<()> {
    let command = format!("{STAGE}/runtime/bin/oneios-tool phone ikernel firmware-backup --local {STAGE}");
    let reference = adb.root_ok(&command, "reading the installed firmware")?;
    ensure!(verified.tree == reference.trim(), "firmware mismatch. Kept source");
    println!("Verified firmware entries and tree SHA-256: {}", verified.tree);
    Ok(())
}

fn archive_path(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(path)?;
    ensure!(file.metadata()?.is_file(), "expected a regular firmware archive");
    Ok(file)
}

fn decompress(file: &fs::File) -> Result<std::process::Child> {
    use std::io::Seek;
    let mut input = file.try_clone()?;
    input.rewind()?;
    Ok(Command::new("zstd").arg("-qdc").stdin(input).stdout(Stdio::piped()).spawn()?)
}

const MARKER: &str = ".oneios-offloaded";
const LEGACY: &str = ".oneios-offloaded-24B156";

// The slot name describes its original target. After selection it holds
// the previous build. Find the unique root marked for this exact archive.
fn find_marker(stage: &Path, expected: &Verified) -> Result<Option<(PathBuf, String)>> {
    let owner = stage.metadata()?.uid();
    let mut roots = vec![stage.join("ikernel-root")];
    for item in fs::read_dir(stage)? {
        let item = item?;
        if !item.file_name().to_str().and_then(|s| s.strip_prefix(".v54-")).is_some_and(|s| build_arg(s).is_ok()) {
            continue;
        }
        let slot = item.path();
        let meta = directory(&slot)?;
        ensure!(meta.mode() & 0o077 == 0 && meta.uid() == owner, "not a private firmware slot");
        roots.push(slot.join("root"));
    }
    let mut found = None;
    for root in roots {
        if optional(&root)?.is_none() {
            continue;
        }
        directory(&root)?;
        let mut has_marker = false;
        for name in [MARKER, LEGACY] {
            let marker = root.join(name);
            if optional(&marker)?.is_none() {
                continue;
            }
            ensure!(!has_marker && regular(&marker)? <= 512, "invalid or conflicting firmware markers");
            has_marker = true;
            let text = fs::read_to_string(&marker)?;
            let (build, matches) = if name == LEGACY {
                ("24B156", text.trim() == expected.sha)
            } else {
                let (build, record) = text.trim().split_once(' ').context("invalid firmware marker")?;
                (build, record == expected.record())
            };
            if matches {
                ensure!(found.is_none(), "multiple roots match the same firmware archive");
                found = Some((marker, build.to_string()));
            }
        }
    }
    Ok(found)
}

fn restore_into(work: &Path, expected: &Verified, input: impl Read) -> Result<()> {
    let mut stream = Hashed::new(io::BufReader::new(input.take(expected.bytes + 1)));
    let mut tar = tar::Archive::new(&mut stream);
    tar.set_preserve_permissions(true);
    tar.set_preserve_ownerships(true);
    tar.set_overwrite(false);
    tar.unpack(work)?;
    let (bytes, sha) = stream.finish()?;
    ensure!(bytes == expected.bytes && sha == expected.sha, "firmware transfer mismatch");
    ensure!(fingerprint(source_entries(work)?) == expected.tree, "restored tree differs from archive");
    Ok(())
}

fn check_destinations(to: &Path) -> Result<()> {
    for dir in FIRMWARE.split_whitespace() {
        let dst = to.join(dir);
        directory(dst.parent().unwrap())?;
        ensure!(optional(&dst)?.is_none(), "destination already exists, keeping firmware");
    }
    Ok(())
}

// Publish or withdraw all three trees, undoing any completed renames if
// another fails. No replacement of an existing directory is permitted.
fn move_trees(from: &Path, to: &Path) -> Result<()> {
    check_destinations(to)?;
    let mut moves = Vec::new();
    for dir in FIRMWARE.split_whitespace() {
        let src = from.join(dir);
        let dst = to.join(dir);
        directory(&src)?;
        moves.push((src, dst));
    }
    for (n, (src, dst)) in moves.iter().enumerate() {
        if let Err(err) = fs::rename(src, dst) {
            for (a, b) in moves[..n].iter().rev() {
                fs::rename(b, a).context("could not undo interrupted firmware move, preserve both directories")?;
            }
            return Err(err).context("moving firmware directories");
        }
    }
    Ok(())
}

pub(super) fn local_offload(stage: &Path, record: &str, restore: bool) -> Result<()> {
    let expected = Verified::parse(record)?;
    let lock = stage_lock(stage)?;
    let found = find_marker(stage, &expected)?;
    if restore {
        let (marker, build) = found.context("no installation matches this firmware archive")?;
        let root = marker.parent().unwrap();
        ensure!(source_build(stage, root)? == build, "different firmware at the marked root");
        regular(&root.join(".system-volume"))?;
        check_destinations(root)?;
        ensure!(
            available_bytes(&lock)?.saturating_sub(3 << 30) >= expected.bytes,
            "insufficient space to restore firmware"
        );
        let work = root.join(".firmware-restore");
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        let _cleanup = oneios_common::job::temp(&work);
        restore_into(&work, &expected, io::stdin().lock())?;
        stopped(stage)?;
        move_trees(&work, root)?;
        fs::remove_file(marker)?;
        println!("Restored and verified {build} firmware");
    } else {
        ensure!(found.is_none(), "firmware archive already in use");
        let root = active_root(stage)?;
        let build = source_build(stage, &root)?;
        ensure!(
            optional(&root.join(LEGACY))?.is_none() && optional(&root.join(MARKER))?.is_none(),
            "already offloaded"
        );
        ensure!(fingerprint(source_entries(&root)?) == expected.tree, "firmware mismatch. Kept source");
        println!("Verified firmware entries and tree SHA-256: {}", expected.tree);
        stopped(stage)?;
        let work = root.join(".firmware-offload");
        fs::DirBuilder::new().mode(0o700).create(&work)?;
        for dir in FIRMWARE.split_whitespace() {
            fs::create_dir_all(work.join(dir).parent().unwrap())?;
        }
        let marker = root.join(MARKER);
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&marker)?;
        writeln!(file, "{build} {}", expected.record())?;
        file.sync_all()?;
        fs::File::open(&root)?.sync_all()?;
        move_trees(&root, &work)?;
        fs::remove_dir_all(work)?;
        println!("Offloaded {build} firmware. Restore its archive before starting this guest");
    }
    Ok(())
}

pub(super) fn offload(adb: &Adb, path: &Path, restore: bool, check: bool) -> Result<()> {
    adb.refuse_in_session()?;
    refuse_running(adb)?;
    let file = archive_path(path)?;
    let verified = inspect(&file)?;
    adb.refuse_in_session()?;
    if check {
        return compare(adb, &verified);
    }
    let cmd = format!(
        "{STAGE}/runtime/bin/oneios-tool phone ikernel firmware-offload --archive - --local {STAGE} --verified {}",
        verified.record()
    );
    if !restore {
        print!("{}", adb.root_ok(&cmd, "moving verified firmware to the archive")?);
        return Ok(());
    }
    let mut reader = decompress(&file)?;
    let target = format!("{cmd} --restore");
    let restore = adb.adb().args(["shell", "-T", &adb.root_cmd(&target)]).stdin(reader.stdout.take().unwrap()).status();
    let read = reader.wait()?;
    ensure!(restore?.success() && read.success(), "restore incomplete, retain the original firmware archive");
    Ok(())
}

#[cfg(test)]
#[test]
fn archive_comparison_checks_contents_links_permissions_and_paths() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let root = std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-v54-files-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let _guard = oneios_common::job::temp(&root);
    let file = root.join("System/Library/Frameworks/framework");
    let link = root.join("System/Library/PrivateFrameworks/link");
    for dir in FIRMWARE.split_whitespace() {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    fs::write(&file, b"fixture").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    symlink("/guest/target", &link).unwrap();
    let mut archive = tar::Builder::new(Vec::new());
    archive.follow_symlinks(false);
    for dir in FIRMWARE.split_whitespace().rev() {
        archive.append_dir_all(dir, root.join(dir)).unwrap();
    }
    let raw = archive.into_inner().unwrap();
    let expected = fingerprint(archive_entries(&raw[..]).unwrap());
    let actual = || fingerprint(source_entries(&root).unwrap());
    assert_eq!(actual(), expected);
    let verified =
        Verified { bytes: raw.len() as u64, sha: format!("{:x}", Sha256::digest(&raw)), tree: expected.clone() };
    let work = root.join(".restore");
    fs::create_dir(&work).unwrap();
    restore_into(&work, &verified, &raw[..]).unwrap();
    let data = root.join("private/var/keep");
    fs::create_dir(data.parent().unwrap()).unwrap();
    fs::write(&data, "safe").unwrap();
    assert!(move_trees(&work, &root).is_err());
    let withdrawn = root.join(".withdrawn");
    for dir in FIRMWARE.split_whitespace() {
        fs::create_dir_all(withdrawn.join(dir).parent().unwrap()).unwrap();
    }
    move_trees(&root, &withdrawn).unwrap();
    move_trees(&work, &root).unwrap();
    assert_eq!(fs::read(data).unwrap(), b"safe");
    assert_eq!(actual(), expected);
    let damaged = root.join(".damaged");
    fs::create_dir(&damaged).unwrap();
    let mut altered = raw;
    // Corrupt only the final padding, leaving the tar entries intact.
    *altered.last_mut().unwrap() = 7;
    assert!(restore_into(&damaged, &verified, &altered[..]).unwrap_err().to_string().contains("transfer mismatch"));
    fs::write(&file, b"changed").unwrap();
    assert_ne!(actual(), expected);
    fs::write(&file, b"fixture").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_ne!(actual(), expected);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    fs::remove_file(&link).unwrap();
    assert_ne!(actual(), expected);
    symlink("/different", &link).unwrap();
    assert_ne!(actual(), expected);
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let f = fs::File::open(&file).unwrap();
        // SAFETY: the fd and two-byte buffer are live and the name is NUL-terminated.
        if unsafe { libc::fsetxattr(f.as_raw_fd(), c"user.idroid.mode".as_ptr(), b"ab".as_ptr().cast(), 2, 0) } == 0 {
            assert!(source_entries(&root).unwrap_err().to_string().contains("guest attributes"));
        }
    }
}

#[cfg(test)]
#[test]
fn unique_marker_follows_the_guest_across_upgrades() {
    use std::os::unix::fs::symlink;
    let stage = std::env::temp_dir().canonicalize().unwrap().join(format!("oneios-slots-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&stage).unwrap();
    let _guard = oneios_common::job::temp(&stage);
    let current = stage.join("ikernel-root");
    let first = stage.join(".v54-55Q12/root");
    let second = stage.join(".v54-56X123/root");
    for root in [&current, &first, &second] {
        fs::DirBuilder::new().mode(0o700).recursive(true).create(root).unwrap();
    }
    let record = format!("2048:{}:3:{}", "a".repeat(64), "b".repeat(64));
    let verified = Verified::parse(&record).unwrap();
    assert_eq!(verified.record(), record);
    for bad in ["", "0:xyz", &record.replace("2048", "3"), &record.replace(":3:", ":0:"), &format!("{record}:0")] {
        assert!(Verified::parse(bad).is_err());
    }
    let lookup = || find_marker(&stage, &verified);
    assert!(lookup().unwrap().is_none());
    fs::write(first.join(LEGACY), format!("{}\n", verified.sha)).unwrap();
    assert_eq!(lookup().unwrap().unwrap(), (first.join(LEGACY), "24B156".into()));
    fs::write(second.join(MARKER), format!("55Q12 {record}\n")).unwrap();
    assert!(lookup().is_err());
    fs::write(first.join(LEGACY), "c".repeat(64)).unwrap();
    assert_eq!(lookup().unwrap().unwrap(), (second.join(MARKER), "55Q12".into()));
    fs::rename(second.join(MARKER), current.join(MARKER)).unwrap();
    assert_eq!(lookup().unwrap().unwrap(), (current.join(MARKER), "55Q12".into()));
    symlink(current.join(MARKER), second.join(MARKER)).unwrap();
    assert!(lookup().is_err());
}

#[cfg(test)]
#[test]
fn firmware_archive_is_stopped_and_system_only() {
    let script = firmware_script();
    assert!(script.contains("pidof xnuhost ikernel"));
    assert!(script.contains("realpath"));
    assert!(script.ends_with("tar -cf - --numeric-owner System/Library/Frameworks System/Library/PrivateFrameworks private/preboot/Cryptexes/OS"));
    assert!(!script.contains("private/var"));
    assert!(Command::new("sh").args(["-n", "-c", &script]).status().unwrap().success());
}

const VGPU: &str = "runtime/lib/libreims_vgpu.so";
const PARTS: &[&str] = &[
    "runtime/bin/oneios-tool",
    "runtime/bin/ikernel",
    "runtime/bin/ikernel-gpuhost",
    VGPU,
    "runtime/bin/reims-vgpu-compile",
    "runtime/bin/libidroid_vulkan.so",
    "runtime/bin/libfile_redirect_hook.so",
    "runtime/bin/libgsl_alloc_hook.so",
    "runtime/bin/libhook_impl.so",
    "runtime/bin/libmain_hook.so",
    "runtime/lib/libvulkan_freedreno.so",
    "runtime/lib/LICENSES.ikernel-gpu.txt",
    "runtime/lib/guest/reims-graphics.bundle/Info.plist",
    "runtime/lib/guest/ikernel/24B156/usr/local/lib/liboneios-ultra-island.dylib",
    "runtime/lib/guest/ikernel/24B156/usr/local/lib/liboneios-camera-zoom.dylib",
    "runtime/lib/guest/ikernel/24B156/Applications/OneiOS.app/OneiOS",
    "runtime/lib/guest/ikernel/24B156/Applications/OneiOS.app/Info.plist",
    "runtime/lib/guest/ikernel/24B156/Applications/OneiOS.app/AppIcon60x60-2x.png",
    "runtime/lib/guest/ikernel/24B156/Applications/OneiOS.app/AppIcon60x60-3x.png",
    "runtime/bin/xnuhost",
    "runtime/bin/oneios-audio",
    "runtime/bin/oneios-camera",
    "runtime/bin/oneios-encoder",
    "runtime/bin/camctl",
    "ikernel-root/Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/iDroidAudio",
    "ikernel-root/Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Info.plist",
    "runtime/lib/guest/reims-graphics.bundle/reims-graphics",
    "runtime/lib/guest/reims-graphics.build.json",
    "ikernel-root/System/Library/Extensions/reims-graphics.bundle/reims-graphics",
    "ikernel-root/System/Library/PrivateFrameworks/CMCapture.framework/V54/AVCaptureSession.plist",
    "ikernel-root/System/Library/MediaCapture/ISP.mediacapture",
    "ikernel-root/System/Library/xpc/launchd.plist",
    "ikernel-root/private/var/db/com.apple.xpc.launchd/disabled.plist",
    "ikernel-root/usr/libexec/idroid-dns",
    "ikernel-root/usr/local/lib/liboneios-ultra-island.dylib",
    "ikernel-root/usr/local/lib/liboneios-camera-zoom.dylib",
    "ikernel-root/Applications/OneiOS.app/OneiOS",
    "ikernel-root/Applications/OneiOS.app/Info.plist",
    "ikernel-root/Applications/OneiOS.app/AppIcon60x60@2x.png",
    "ikernel-root/Applications/OneiOS.app/AppIcon60x60@3x.png",
];
const MAX: u64 = 64 << 20;

fn manifest() -> String {
    format!(
        r#"set -e
cd {STAGE}
if pidof xnuhost ikernel >/dev/null 2>&1; then echo 'stop iOS before backup'; exit 3; fi
for f in {}; do
    [ -e "$f" ] || continue
    [ -f "$f" ] && [ ! -L "$f" ] && [ "$(realpath "$f")" = "{STAGE}/$f" ] || exit 2
    sha256sum "$f"
done
"#,
        PARTS.join(" ")
    )
}

pub(super) fn run(adb: &Adb, out: &Path) -> Result<()> {
    adb.refuse_in_session()?;
    refuse_running(adb)?;
    let script = manifest();
    let files = adb.root_ok(&script, "reading rollback manifest")?;
    ensure!(files.lines().any(|line| line.ends_with("  runtime/bin/ikernel")), "missing native runtime");
    fs::DirBuilder::new().mode(0o700).create(out).context("select a new private output directory")?;
    let mut count = 0;
    for line in files.lines() {
        let (sha, rel) = line.split_once("  ").context("unexpected manifest format")?;
        ensure!(
            PARTS.contains(&rel) && sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid rollback entry"
        );
        let file = out.join(rel);
        fs::create_dir_all(file.parent().unwrap())?;
        let mut dest = fs::OpenOptions::new().create_new(true).write(true).mode(0o600).open(&file)?;
        let mut child = adb.exec_out(&adb.root_cmd(&format!("cat {STAGE}/{rel}")))?;
        let limit = if matches!(rel, VGPU | "runtime/lib/libvulkan_freedreno.so" | "runtime/bin/reims-vgpu-compile") {
            256 << 20
        } else {
            MAX
        };
        let n = io::copy(&mut child.stdout.take().context("missing adb output")?.take(limit + 1), &mut dest);
        let status = child.wait()?;
        ensure!(n? <= limit && status.success() && sha256_file_local(&file)? == sha, "backup failed for {rel}");
        count += 1;
    }
    adb.refuse_in_session()?;
    ensure!(adb.root_ok(&script, "verifying rollback manifest")? == files, "staged files changed during backup");
    // A failed or interrupted backup never gets a completion manifest.
    fs::write(out.join("SHA256SUMS"), files)?;
    println!("Verified {count} native files in {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_fixed_components_and_never_user_content() {
        let script = manifest();
        assert!(script.contains("iDroidAudio.driver/iDroidAudio"));
        assert!(script.contains("iDroidAudio.driver/Info.plist"));
        assert!(script.contains("runtime/bin/oneios-camera"));
        assert!(script.contains("runtime/bin/oneios-encoder"));
        assert!(script.contains("runtime/bin/camctl"));
        assert!(script.contains("runtime/bin/ikernel-gpuhost"));
        assert!(script.contains(VGPU));
        for (path, _) in oneios_package::pack::IKERNEL_APP_FILES {
            assert!(PARTS.contains(&format!("runtime/{}/{path}", oneios_package::pack::IKERNEL_GUEST).as_str()));
            let dest = oneios_package::pack::ikernel_guest_destination(path);
            assert!(PARTS.contains(&format!("ikernel-root/{dest}").as_str()));
        }
        for file in [
            "runtime/bin/oneios-tool",
            "ikernel-root/System/Library/xpc/launchd.plist",
            "ikernel-root/private/var/db/com.apple.xpc.launchd/disabled.plist",
            "runtime/bin/reims-vgpu-compile",
            "runtime/bin/libidroid_vulkan.so",
            "runtime/lib/libvulkan_freedreno.so",
            "runtime/lib/LICENSES.ikernel-gpu.txt",
            "runtime/lib/guest/reims-graphics.bundle/Info.plist",
            "runtime/lib/guest/ikernel/24B156/usr/local/lib/liboneios-ultra-island.dylib",
            "runtime/lib/guest/ikernel/24B156/usr/local/lib/liboneios-camera-zoom.dylib",
        ] {
            assert!(PARTS.contains(&file));
        }
        assert!(script.find("pidof").unwrap() < script.find("sha256sum").unwrap());
        for p in PARTS {
            assert!(p.starts_with("runtime/") || p.starts_with("ikernel-root/"));
            assert!(!p.contains("..") && !p.contains("/mobile/"));
            assert!(p.bytes().all(|b| b.is_ascii_alphanumeric() || b"@._/-".contains(&b)));
        }
    }
}
