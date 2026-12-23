//! Checks and manifest of the OneiOS runtime package (called by runtime/package.sh; was runtime/package/pack.py,
//! retired 2026-11-13).
//!
//!   package check STAGE              refuse Apple files and anything the OneOS fork's unpacker rejects
//!   package manifest STAGE VERSION GIT_COMMIT GIT_DIRTY MIN_FORK PLACEHOLDER   write STAGE/runtime.json
//!   package archive STAGE MEMBERS MTIME OUT.tar   a ustar archive of the files MEMBERS lists, in that order, owner
//!                                    0:0, time MTIME: what GNU tar --format=ustar --owner=0 --group=0
//!                                    --numeric-owner --mtime=@MTIME --no-recursion -T MEMBERS writes (package.sh
//!                                    uses it where tar is not GNU tar, as on macOS)
//!
//! The manifest is the one oneos/interface.md section 1 defines (format 1), with these keys added:
//! git, min_oneos_fork, placeholder, kernel, metal, camera (the default target's guest plug-ins of lib/guest/, below; null
//! without them), metals, cameras (every target's: the default's, then each lib/guest/<build>/; empty lists without them),
//! kernels (every kernel, the default's then each kernel/<build>/xnu.macho, as "kernel" plus its "build"; empty without).
//!
//! Apple rule (README "Rules"): a release carries nothing of Apple's. Refused by name: kernelcaches, cryptexes,
//! .ipsw, .dmg, .aea, .img and the other firmware names of .gitignore. Refused by content: IMG4/IM4P containers,
//! AEA archives, disk images, and every Mach-O. The one exception is the XNU that kernel/ builds from Apple's
//! open source: a Mach-O with a build record NAME.build.json next to it that names this builder, carries the
//! file's SHA-256, says no kernelcache kexts were added and lists no source whose licence forbids redistribution.
//! A kernel collection (MH_FILESET) is refused with or without a record: it holds Apple's kexts and belongs to the
//! image set.
//! The other exception is the guest's own code under lib/guest/, built from source against the SDK's stubs.
//! Each hosted plug-in (METAL_DIR and CAMERA_DIR) must be a thin arm64 library or bundle,
//! signed ad hoc for iOS with an identifier that is not com.apple.* (Apple's own code is never ad hoc signed), and a
//! file of NAME.bundle must have the CDHash that NAME.build.json beside the bundle lists for it. The Metal bundle
//! (lib/guest/NativeAdrenoMetal.bundle) goes whole, with its oneios-target and a record of the same target; the
//! capture plug-in (lib/guest/camera/H9ISP.mediacapture) only with it. Another iOS build of the device (24A446 beside the
//! default 24B156) has the same three in lib/guest/<build>/ (runtime/package.sh's METAL_MORE_DIRS), the folder named after
//! its bundle's build, and only beside the default's. The native 24B156 helpers have a separate, closed list of
//! paths, Mach-O types and signing identities. Only the OneiOS GPS bridge uses an Apple service identifier.
//!
//! Every rule of the script is here in the script's order, with its message (`package: refused: ...`, status 3).
//! Where the script ended with a traceback instead (a Mach-O magic with no header behind it, a record that is no
//! JSON object: status 1, no package either), this refuses with a message of its own.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;

use oneios_common::json::{self, Value};
use oneios_common::pyrepr::{repr_str, repr_value, str_value, truthy};

/// The firmware names (fnmatch patterns over the lower-case file name; `*` is the only wildcard in them).
const APPLE_NAMES: [&str; 19] = [
    "kernelcache*",
    "*cryptex*",
    "*.ipsw",
    "*.dmg",
    "*.aea",
    "*.img",
    "*.simg",
    "*.erofs",
    "*.im4p",
    "*.img4",
    "*.im4m",
    "*.kc",
    "*.trustcache",
    "buildmanifest.plist",
    "restore.plist",
    "*.shsh*",
    "dyld_shared_cache*",
    "*.kext",
    "*.dext",
];
/// Optional opt-in Gunyah/crosvm runner binary (emitted as "gunyah_runner" in runtime.json only when staged).
pub const GUNYAH_RUNNER: &str = "bin/oneios-gunyah";
/// The guest kit's native kernel templates (`build gunyah kernel-seed`), one folder per iOS build, beside the session
/// kernels.
const GUNYAH_SEEDS: &str = "lib/gunyah/kernel-seed/";
/// Thin (both widths, both byte orders) and fat (both widths, both byte orders).
const MACHO_MAGICS: [[u8; 4]; 8] = [
    [0xcf, 0xfa, 0xed, 0xfe],
    [0xce, 0xfa, 0xed, 0xfe],
    [0xfe, 0xed, 0xfa, 0xcf],
    [0xfe, 0xed, 0xfa, 0xce],
    [0xca, 0xfe, 0xba, 0xbe],
    [0xbe, 0xba, 0xfe, 0xca],
    [0xca, 0xfe, 0xba, 0xbf],
    [0xbf, 0xba, 0xfe, 0xca],
];
const MH_EXECUTE: u32 = 2;
const MH_FILESET: u32 = 12;
const BUILDER: &str = "oneios-kernel";
const RECORD_SUFFIX: &str = ".build.json";
const MANIFEST: &str = "runtime.json";

/// Why a command stopped: a refusal (the package may not be made: status 3), or something else (status 1).
#[derive(Debug)]
pub enum Stop {
    Refused(String),
    Failed(String),
}

type Result<T> = std::result::Result<T, Stop>;

fn refused<T>(message: String) -> Result<T> {
    Err(Stop::Refused(message))
}

/// An operating system error on a path: no refusal, the command just fails (the script: a traceback).
fn io<T>(result: std::io::Result<T>, path: &Path) -> Result<T> {
    result.map_err(|e| Stop::Failed(format!("{}: {e}", path.display())))
}

pub fn sha256(path: &Path) -> Result<String> {
    oneios_common::sha256_file(path).map(|(_, hash)| hash).map_err(|e| Stop::Failed(format!("{e:#}")))
}

/// `SEGMENT.match(segment)` for `^[A-Za-z0-9_][A-Za-z0-9._+-]*$`. Python's `$` also matches before a newline that
/// ends the text, so a name that ends with one newline passes there, and here.
fn segment_ok(segment: &str) -> bool {
    let body = segment.strip_suffix('\n').unwrap_or(segment);
    let mut bytes = body.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

/// Relative paths of every regular file below stage, in `os.walk`'s order with the names sorted (a folder's own
/// entries first, then its folders one after the other); refuses links, special files and names the fork's
/// unpacker rejects.
pub fn files_of(stage: &Path) -> Result<Vec<String>> {
    let mut result = Vec::new();
    walk(stage, "", &mut result)?;
    Ok(result)
}

fn walk(stage: &Path, below: &str, result: &mut Vec<String>) -> Result<()> {
    let directory = stage.join(below);
    let mut names = Vec::new();
    for entry in io(std::fs::read_dir(&directory), &directory)? {
        let name = io(entry, &directory)?.file_name();
        // (a name that is not UTF-8 is outside the allowed characters anyway: its lossy form says so)
        names.push(name.to_string_lossy().into_owned());
    }
    names.sort();
    let mut folders = Vec::new();
    for name in names {
        let relative = if below.is_empty() { name.clone() } else { format!("{below}/{name}") };
        let path = stage.join(&relative);
        let kind = io(std::fs::symlink_metadata(&path), &path)?.file_type();
        if !(kind.is_file() || kind.is_dir()) {
            return refused(format!("{relative}: not a regular file or directory"));
        }
        if let Some(segment) = relative.split('/').find(|s| !segment_ok(s)) {
            return refused(format!(
                "{relative}: path segment {} is outside [A-Za-z0-9_][A-Za-z0-9._+-]*",
                repr_str(segment)
            ));
        }
        if kind.is_file() {
            result.push(relative);
        } else {
            folders.push(relative);
        }
    }
    folders.iter().try_for_each(|folder| walk(stage, folder, result))
}

/// What Apple container or binary the file is, or None.
fn content_kind(path: &Path) -> Result<Option<&'static str>> {
    let mut file = io(File::open(path), path)?;
    let size = io(file.metadata(), path)?.len();
    let mut head = Vec::new();
    io(Read::by_ref(&mut file).take(64).read_to_end(&mut head), path)?;
    let mut tail = Vec::new();
    if size >= 512 {
        io(file.seek(SeekFrom::Start(size - 512)), path)?;
        io(Read::by_ref(&mut file).take(4).read_to_end(&mut tail), path)?;
    }
    let at = |from: usize, to: usize| head.get(from..to.min(head.len())).unwrap_or(&[]);
    let holds = |tag: &[u8]| at(0, 24).windows(4).any(|w| w == tag);
    Ok(if head.len() >= 4 && MACHO_MAGICS.iter().any(|m| m == at(0, 4)) {
        Some("Mach-O")
    } else if at(0, 1) == [0x30] && [b"IM4P", b"IMG4", b"IM4M", b"IM4R"].iter().any(|tag| holds(*tag)) {
        // a DER sequence with an Image4 tag in its first bytes
        Some("IMG4 container")
    } else if at(0, 4) == b"AEA1" {
        Some("AEA archive")
    } else if tail == b"koly" || at(0, 4) == b"koly" {
        // the UDIF trailer, 512 bytes before the end (or a file that is the trailer)
        Some("disk image (UDIF)")
    } else if at(0, 4) == b"dyld" || at(0, 4) == b"NXSB" || at(32, 36) == b"NXSB" {
        Some("dyld cache or APFS container")
    } else {
        None
    })
}

/// The build record of a Mach-O that is the XNU kernel/ built: an arm64 MH_EXECUTE with a matching record.
/// Everything else of a Mach-O is refused.
fn own_kernel(path: &Path, relative: &str) -> Result<Value> {
    let mut header = Vec::new();
    io(io(File::open(path), path)?.take(32).read_to_end(&mut header), path)?;
    if header.get(..4) != Some(&[0xcf, 0xfa, 0xed, 0xfe]) {
        return refused(format!("{relative}: a Mach-O that is not a 64-bit little-endian image"));
    }
    if header.len() < 16 {
        return refused(format!("{relative}: a Mach-O magic with no header behind it"));
    }
    let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap());
    let (cputype, filetype) = (word(4), word(12));
    if filetype == MH_FILESET {
        return refused(format!(
            "{relative}: a kernel collection (MH_FILESET) holds Apple's kexts; it belongs to the image set"
        ));
    }
    if cputype != 0x0100_000c || filetype != MH_EXECUTE {
        return refused(format!("{relative}: a Mach-O that is not an arm64 kernel executable"));
    }
    let record_path = format!("{}{RECORD_SUFFIX}", path.display());
    let record_name = Path::new(&record_path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !Path::new(&record_path).is_file() {
        return refused(format!("{relative}: a Mach-O without a build record ({record_name})"));
    }
    let text = io(std::fs::read(&record_path), Path::new(&record_path))?;
    let record = match String::from_utf8(text).map_err(|e| e.to_string()).and_then(|text| json::parse(&text)) {
        Ok(record) => record,
        Err(error) => return refused(format!("{relative}: unreadable build record: {error}")),
    };
    if record.as_dict().is_none() {
        return refused(format!("{relative}: unreadable build record: not a JSON object"));
    }
    let get = |key: &str| record.get(key);
    let shown = |key: &str| get(key).map_or("None".to_string(), str_value);
    if get("builder").and_then(Value::as_str) != Some(BUILDER) {
        return refused(format!(
            "{relative}: the build record is not from kernel/ (builder {})",
            get("builder").map_or("None".to_string(), repr_value)
        ));
    }
    if get("sha256").and_then(Value::as_str) != Some(sha256(path)?.as_str()) {
        return refused(format!("{relative}: the build record is for another file (SHA-256 differs)"));
    }
    // (`is not False`: the JSON value false and nothing else)
    if get("kernelcache_kexts_added") != Some(&Value::Bool(false)) || get("prelinked") != Some(&Value::Bool(false)) {
        return refused(format!("{relative}: the build record does not say \"no kernelcache kexts, not prelinked\""));
    }
    let empty_list = |key: &str| get(key).and_then(Value::as_list).is_some_and(<[Value]>::is_empty);
    if !empty_list("apple_binary_inputs") {
        return refused(format!(
            "{relative}: the build record lists Apple binary inputs: {}",
            shown("apple_binary_inputs")
        ));
    }
    if !empty_list("restricted_sources") {
        return refused(format!(
            "{relative}: the kernel links sources that may not be redistributed: {}",
            shown("restricted_sources")
        ));
    }
    if !truthy(get("build_id")) {
        return refused(format!("{relative}: the build record has no build_id"));
    }
    Ok(record)
}

/// Optional macOS guest bundles staged beside `lib/guest/` without touching iOS guest slots.
pub const MAC_GUEST: &str = "lib/guest-mac";
const MAC_GUEST_PREFIX: &str = "lib/guest-mac/";
pub const MAC_GPU_BUNDLE: &str = "System/Library/Extensions/reims-graphics.bundle";
pub const MAC_GPU_BIN: &str = "System/Library/Extensions/reims-graphics.bundle/Contents/MacOS/reims-graphics";
pub const MAC_GPU_PLIST: &str = "System/Library/Extensions/reims-graphics.bundle/Contents/Info.plist";
pub const MAC_GPU_WIRE: &str = "System/Library/Extensions/reims-graphics.bundle/wire-version-3";
pub const MAC_AUDIO_BUNDLE: &str = "Library/Audio/Plug-Ins/HAL/iDroidAudio.driver";
pub const MAC_AUDIO_BIN: &str = "Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Contents/MacOS/iDroidAudio";
pub const MAC_AUDIO_PLIST: &str = "Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Contents/Info.plist";
pub const MAC_DNS_BIN: &str = "usr/libexec/idroid-dns";
pub const MAC_INPUT_BIN: &str = "usr/libexec/idroid-mac-input";

const MAC_GUEST_ALLOWED: [&str; 7] =
    [MAC_GPU_BIN, MAC_GPU_PLIST, MAC_GPU_WIRE, MAC_AUDIO_BIN, MAC_AUDIO_PLIST, MAC_DNS_BIN, MAC_INPUT_BIN];

/// Returns all present macOS guest files under `dir` (an optional `guest-mac/` or `lib/guest-mac/` tree).
/// Each bundle component is included whole if its directory exists so partial bundles fail validation.
pub fn mac_guest_files_in(dir: &Path) -> Vec<(&'static str, u32)> {
    let exists =
        |name: &str| !dir.join(name).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let mut files = Vec::new();
    if exists(MAC_GPU_BUNDLE) {
        files.extend([(MAC_GPU_BIN, 0o755), (MAC_GPU_PLIST, 0o644), (MAC_GPU_WIRE, 0o644)]);
    }
    if exists(MAC_AUDIO_BUNDLE) {
        files.extend([(MAC_AUDIO_BIN, 0o755), (MAC_AUDIO_PLIST, 0o644)]);
    }
    if exists(MAC_DNS_BIN) {
        files.push((MAC_DNS_BIN, 0o755));
    }
    if exists(MAC_INPUT_BIN) {
        files.push((MAC_INPUT_BIN, 0o755));
    }
    files
}

fn macho_slice_filetype(data: &[u8]) -> Result<Vec<u32>> {
    if data.len() < 32 {
        return refused("Mach-O header is truncated".into());
    }
    let be32 = |at: usize| u32::from_be_bytes(data[at..at + 4].try_into().unwrap());
    let le32 = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let magic_be = be32(0);
    if magic_be == 0xcafe_babe || magic_be == 0xcafe_babf {
        let count = be32(4) as usize;
        if count == 0 || count > 16 {
            return refused(format!("invalid fat Mach-O slice count {count}"));
        }
        let mut types = Vec::with_capacity(count);
        for i in 0..count {
            let off = if magic_be == 0xcafe_babe {
                let at = 8 + 20 * i;
                if at + 20 > data.len() {
                    return refused("fat Mach-O table out of range".into());
                }
                be32(at + 8) as usize
            } else {
                let at = 8 + 32 * i;
                if at + 32 > data.len() {
                    return refused("fat64 Mach-O table out of range".into());
                }
                u64::from_be_bytes(data[at + 8..at + 16].try_into().unwrap()) as usize
            };
            if off + 32 > data.len() || data.get(off..off + 4) != Some(&[0xcf, 0xfa, 0xed, 0xfe]) {
                return refused("fat Mach-O slice is not a 64-bit little-endian image".into());
            }
            types.push(le32(off + 12));
        }
        return Ok(types);
    }
    if data.get(..4) != Some(&[0xcf, 0xfa, 0xed, 0xfe]) {
        return refused("not a 64-bit little-endian or universal Mach-O".into());
    }
    Ok(vec![le32(12)])
}

fn own_mac_guest_code(dir: &Path, relative: &str, kind: u32, expected_id: Option<&str>) -> Result<()> {
    let path = dir.join(relative);
    let data = io(std::fs::read(&path), &path)?;
    let filetypes = macho_slice_filetype(&data).map_err(|e| match e {
        Stop::Refused(m) => Stop::Refused(format!("{relative}: {m}")),
        Stop::Failed(m) => Stop::Failed(m),
    })?;
    for ft in filetypes {
        if ft == MH_FILESET {
            return refused(format!("{relative}: a kernel collection (MH_FILESET) is refused"));
        }
        if ft != kind {
            return refused(format!("{relative}: expected macOS Mach-O filetype {kind}, got {ft}"));
        }
    }
    let slices = match oneios_tweaks::macho::describe(&data) {
        Ok(slices) if !slices.is_empty() => slices,
        Ok(_) => return refused(format!("{relative}: macOS guest Mach-O has no slices")),
        Err(error) => return refused(format!("{relative}: macOS guest Mach-O without a readable signature ({error})")),
    };
    for slice in &slices {
        if !slice.adhoc {
            return refused(format!(
                "{relative}: not signed ad hoc ({}): our builds sign ad hoc, Apple's code never is",
                slice.identifier
            ));
        }
        if !matches!(slice.arch.as_str(), "arm64" | "arm64e") {
            return refused(format!("{relative}: unexpected macOS guest arch {}", slice.arch));
        }
        if slice.platform.as_deref() != Some("macos") {
            return refused(format!(
                "{relative}: built for {}, not macOS",
                slice.platform.as_deref().unwrap_or("no platform")
            ));
        }
        if let Some(id) = expected_id {
            if slice.identifier != id {
                return refused(format!(
                    "{relative}: expected macOS helper signed as '{id}', got '{}'",
                    slice.identifier
                ));
            }
        } else if slice.identifier.is_empty() || slice.identifier.starts_with("com.apple.") {
            return refused(format!("{relative}: signed as {}, not as our own code", repr_str(&slice.identifier)));
        }
    }
    Ok(())
}

/// Validate all present macOS guest bundles in `dir` (`out/ikernel/guest-mac` or `lib/guest-mac`).
/// Rejects unknown files, partial bundles, wrong platforms, and non-ad-hoc or Apple-signed binaries.
pub fn check_mac_guest(dir: &Path) -> Result<()> {
    for rel in files_of(dir)? {
        if !MAC_GUEST_ALLOWED.contains(&rel.as_str()) {
            return refused(format!("{rel}: unexpected macOS guest file"));
        }
    }
    for (relative, _) in mac_guest_files_in(dir) {
        let path = dir.join(relative);
        let expect_nonempty = relative != MAC_GPU_WIRE;
        if !path.symlink_metadata().is_ok_and(|m| m.is_file() && (!expect_nonempty || m.len() > 0)) {
            return refused(format!("{}: missing or invalid macOS guest file", path.display()));
        }
        match relative {
            MAC_GPU_BIN => own_mac_guest_code(dir, relative, MH_BUNDLE, None)?,
            MAC_GPU_PLIST => {
                if let Some(kind) = content_kind(&path)? {
                    return refused(format!("{}: {kind}", path.display()));
                }
                let plist = oneios_tweaks::plist::loads(&io(std::fs::read(&path), &path)?)
                    .map_err(|e| Stop::Refused(format!("{}: invalid macOS GPU plist ({e})", path.display())))?;
                if plist.get("CFBundleExecutable").and_then(oneios_tweaks::plist::P::as_str) != Some("reims-graphics") {
                    return refused(format!("{}: wrong macOS GPU bundle executable", path.display()));
                }
            }
            MAC_GPU_WIRE => {}
            MAC_AUDIO_BIN => own_mac_guest_code(dir, relative, MH_BUNDLE, Some("dev.idroid.audio"))?,
            MAC_AUDIO_PLIST => {
                if let Some(kind) = content_kind(&path)? {
                    return refused(format!("{}: {kind}", path.display()));
                }
                let plist = oneios_tweaks::plist::loads(&io(std::fs::read(&path), &path)?).map_err(|e| {
                    Stop::Refused(format!("{}: invalid macOS audio driver plist ({e})", path.display()))
                })?;
                let field = |key| plist.get(key).and_then(oneios_tweaks::plist::P::as_str);
                if field("CFBundleIdentifier") != Some("dev.idroid.audio")
                    || field("CFBundleExecutable") != Some("iDroidAudio")
                {
                    return refused(format!("{}: wrong macOS audio driver identity", path.display()));
                }
            }
            MAC_DNS_BIN => own_mac_guest_code(dir, relative, MH_EXECUTE, Some("idroid-dns"))?,
            MAC_INPUT_BIN => own_mac_guest_code(dir, relative, MH_EXECUTE, Some("idroid-mac-input"))?,
            _ => return refused(format!("{relative}: unexpected macOS guest file")),
        }
    }
    Ok(())
}

/// The guest's own code: our iOS plug-ins (runtime/package.sh's METAL_DIR and CAMERA_DIR), built from source against
/// the SDK's stubs and signed ad hoc by our builds (userland/metal/build.sh, userland/camera/build.sh).
const GUEST: &str = "lib/guest/";
const MH_DYLIB: u32 = 6;
const MH_BUNDLE: u32 = 8;
/// The V54 takeover guest is separate from the hosted Metal/camera slots.
pub const IKERNEL_GUEST: &str = "lib/guest/ikernel/24B156";
/// New native builds include the Ultra layout helper. Earlier kits can omit it.
pub const IKERNEL_ISLAND: &str = "usr/local/lib/liboneios-ultra-island.dylib";
/// Camera.app zoom stops shim, automatically prepared only for verified SM-S948 models.
pub const IKERNEL_CAMERA_ZOOM: &str = "usr/local/lib/liboneios-camera-zoom.dylib";
/// The runtime importers accept '-' but not '@'. Only the two UIKit icon names
/// change between the installed bundle and the transport paths below.
pub const IKERNEL_APP: &str = "Applications/OneiOS.app";
const APP_CODE: &str = "Applications/OneiOS.app/OneiOS";
const APP_INFO: &str = "Applications/OneiOS.app/Info.plist";
const ICON_2X: &str = "Applications/OneiOS.app/AppIcon60x60-2x.png";
const ICON_3X: &str = "Applications/OneiOS.app/AppIcon60x60-3x.png";
pub const IKERNEL_APP_FILES: [(&str, u32); 4] =
    [(APP_CODE, 0o755), (APP_INFO, 0o644), (ICON_2X, 0o644), (ICON_3X, 0o644)];

pub fn ikernel_guest_destination(relative: &str) -> &str {
    match relative {
        ICON_2X => "Applications/OneiOS.app/AppIcon60x60@2x.png",
        ICON_3X => "Applications/OneiOS.app/AppIcon60x60@3x.png",
        _ => relative,
    }
}

const IKERNEL_AUDIO_PLIST: &str = "Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Info.plist";
const IKERNEL_CODE: [(&str, u32, &str); 4] = [
    ("Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/iDroidAudio", MH_BUNDLE, "dev.idroid.audio"),
    ("System/Library/MediaCapture/ISP.mediacapture", MH_DYLIB, "ISP.mediacapture"),
    ("usr/libexec/idroid-dns", MH_EXECUTE, "idroid-dns"),
    ("usr/libexec/ikernel-gpsd", MH_EXECUTE, "com.apple.gpsd"),
];

pub fn ikernel_guest_files() -> impl Iterator<Item = (&'static str, u32)> {
    IKERNEL_CODE.into_iter().map(|(path, _, _)| (path, 0o755)).chain([(IKERNEL_AUDIO_PLIST, 0o644)])
}

/// Include optional code unless it is absent. Broken links and unreadable entries must fail validation.
pub fn ikernel_guest_files_in(dir: &Path) -> impl Iterator<Item = (&'static str, u32)> {
    let present = |name| !dir.join(name).symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    ikernel_guest_files()
        .chain(present(IKERNEL_ISLAND).then_some((IKERNEL_ISLAND, 0o755)))
        .chain(present(IKERNEL_CAMERA_ZOOM).then_some((IKERNEL_CAMERA_ZOOM, 0o755)))
        .chain(present(IKERNEL_APP).then_some(IKERNEL_APP_FILES).into_iter().flatten())
}

/// Check the whole set before copying a prebuilt guest and again before writing the manifest.
pub fn check_ikernel_guest(dir: &Path) -> Result<()> {
    check_guest_layout(dir, std::convert::identity)
}

/// Source builds and the install transaction use the final iOS icon names.
pub fn check_ikernel_guest_destination(dir: &Path) -> Result<()> {
    check_guest_layout(dir, ikernel_guest_destination)
}

fn check_guest_layout(dir: &Path, name: fn(&'static str) -> &'static str) -> Result<()> {
    for (member, _) in ikernel_guest_files_in(dir) {
        let relative = name(member);
        let path = dir.join(relative);
        if !path.symlink_metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return refused(format!("{}: missing or invalid iKernel guest file", path.display()));
        }
        if relative == IKERNEL_ISLAND {
            own_guest_code(dir, relative, Some((MH_DYLIB, "org.oneios.UltraIsland")))?;
        } else if relative == IKERNEL_CAMERA_ZOOM {
            own_guest_code(dir, relative, Some((MH_DYLIB, "org.oneios.CameraZoom")))?;
        } else if relative == APP_CODE {
            for parent in ["Applications", IKERNEL_APP] {
                if !dir.join(parent).symlink_metadata().is_ok_and(|m| m.is_dir()) {
                    return refused(format!("{parent}: expected a real directory"));
                }
            }
            own_guest_code(dir, relative, Some((MH_EXECUTE, "org.oneios.ControlCenter")))?;
        } else if relative == APP_INFO {
            check_app_info(&path)?;
        } else if matches!(member, ICON_2X | ICON_3X) {
            check_app_icon(&path, if member == ICON_2X { 120 } else { 180 })?;
        }
    }
    for (relative, kind, id) in IKERNEL_CODE {
        own_guest_code(dir, relative, Some((kind, id)))?;
    }
    let path = dir.join(IKERNEL_AUDIO_PLIST);
    if let Some(kind) = content_kind(&path)? {
        return refused(format!("{}: {kind}", path.display()));
    }
    let plist = oneios_tweaks::plist::loads(&io(std::fs::read(&path), &path)?)
        .map_err(|e| Stop::Refused(format!("{}: invalid audio driver plist ({e})", path.display())))?;
    let field = |key| plist.get(key).and_then(oneios_tweaks::plist::P::as_str);
    if field("CFBundleIdentifier") != Some("dev.idroid.audio") || field("CFBundleExecutable") != Some("iDroidAudio") {
        return refused(format!("{}: wrong audio driver identity", path.display()));
    }
    Ok(())
}

fn check_app_info(path: &Path) -> Result<()> {
    use oneios_tweaks::plist::{loads, P};
    if let Some(kind) = content_kind(path)? {
        return refused(format!("{}: {kind}", path.display()));
    }
    let plist = loads(&io(std::fs::read(path), path)?)
        .map_err(|e| Stop::Refused(format!("{}: invalid OneiOS plist ({e})", path.display())))?;
    let field = |key| plist.get(key).and_then(P::as_str);
    let icons = matches!(plist.get("CFBundleIconFiles"), Some(P::Array(names)) if names.len() == 2
        && ["AppIcon60x60@2x.png", "AppIcon60x60@3x.png"].iter().all(|icon| names.iter().any(|n| n.as_str() == Some(*icon))));
    if field("CFBundleIdentifier") != Some("org.oneios.ControlCenter")
        || field("CFBundleExecutable") != Some("OneiOS")
        || field("CFBundlePackageType") != Some("APPL")
        || !icons
    {
        return refused(format!("{}: wrong OneiOS app identity or icons", path.display()));
    }
    Ok(())
}

fn check_app_icon(path: &Path, size: u32) -> Result<()> {
    if let Some(kind) = content_kind(path)? {
        return refused(format!("{}: {kind}", path.display()));
    }
    // render_oneios_icon_png emits a single RGB IDAT chunk. Its payload starts
    // at byte 41 and is followed by a 4-byte CRC and a 12-byte IEND.
    let mut png = Vec::new();
    io(io(File::open(path), path)?.take(128 * 1024 + 1).read_to_end(&mut png), path)?;
    if png.len() > 128 * 1024
        || png.len() <= 57
        || !png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || png.get(16..20) != Some(&size.to_be_bytes())
        || png.get(20..24) != Some(&size.to_be_bytes())
        || png[24..29] != [8, 2, 0, 0, 0]
        || png[33..37] != ((png.len() - 57) as u32).to_be_bytes()
        || png.get(37..41) != Some(b"IDAT")
        || !png.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
    {
        return refused(format!("{}: expected a {size}x{size} OneiOS PNG", path.display()));
    }
    Ok(())
}

/// What runtime/package.sh places there, and what the phone's `serve make-image` takes (runtime.json "metal", "camera").
pub const METAL_BUNDLE: &str = "lib/guest/NativeAdrenoMetal.bundle";
pub const METAL_RECORD: &str = "lib/guest/NativeAdrenoMetal.build.json";
pub const CAMERA_DIR: &str = "lib/guest/camera";
const CAMERA_PLUGIN: &str = "H9ISP.mediacapture";
/// The Galaxy A56's GPU plug-ins for iOS 16.5 (docs/a56-gpu.md 6): the Metal plug-in and its OpenGL ES, each with its
/// build record (`oneios-tool ios bundle-record`), runtime.json "metal_a56". The phone builds the image's
/// kernel.kc.gpuaddon of them (Update the kernel, Make iOS image: oneios-imagebuild a56gpu).
pub const A56_METAL_BUNDLE: &str = "lib/guest/OneiOSRadeonMetal.bundle";
pub const A56_METAL_RECORD: &str = "lib/guest/OneiOSRadeonMetal.build.json";
pub const A56_GL_BUNDLE: &str = "lib/guest/OneiOSRadeonGL.bundle";
pub const A56_GL_RECORD: &str = "lib/guest/OneiOSRadeonGL.build.json";

/// The build record of the bundle that holds `relative` (`lib/guest/NAME.bundle/FILE` -> `lib/guest/NAME.build.json`,
/// `userland/metal/build.sh`'s), and FILE; None outside a bundle.
fn bundle_record(relative: &str) -> Option<(String, String)> {
    let at = relative.find(".bundle/")?;
    Some((format!("{}{RECORD_SUFFIX}", &relative[..at]), relative[at + ".bundle/".len()..].to_string()))
}

fn load_record(stage: &Path, relative: &str, of: &str) -> Result<Value> {
    let path = stage.join(relative);
    if !path.is_file() {
        return refused(format!("{of}: a Mach-O in a bundle without its build record ({relative})"));
    }
    let text = io(std::fs::read(&path), &path)?;
    match String::from_utf8(text).map_err(|e| e.to_string()).and_then(|text| json::parse(&text)) {
        Ok(record) if record.as_dict().is_some() => Ok(record),
        Ok(_) => refused(format!("{of}: unreadable build record {relative}: not a JSON object")),
        Err(error) => refused(format!("{of}: unreadable build record {relative}: {error}")),
    }
}

/// Hosted plug-ins must be libraries or bundles. Native paths must match the exact arm64e binary
/// registered for each path. Both require a thin build signed ad hoc for iOS.
fn own_guest_code(stage: &Path, relative: &str, native: Option<(u32, &str)>) -> Result<oneios_tweaks::macho::Slice> {
    let path = stage.join(relative);
    let data = io(std::fs::read(&path), &path)?;
    if data.get(..4) != Some(&[0xcf, 0xfa, 0xed, 0xfe]) {
        return refused(format!("{relative}: a Mach-O that is not a thin 64-bit little-endian image"));
    }
    if data.len() < 32 {
        return refused(format!("{relative}: a Mach-O magic with no header behind it"));
    }
    let word = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap());
    let (cputype, filetype) = (word(4), word(12));
    if filetype == MH_FILESET {
        return refused(format!(
            "{relative}: a kernel collection (MH_FILESET) holds Apple's kexts; it belongs to the image set"
        ));
    }
    if let Some((kind, _)) = native {
        if filetype != kind {
            return refused(format!("{relative}: expected iKernel Mach-O filetype {kind}, got {filetype}"));
        }
    } else if cputype != 0x0100_000c || !(filetype == MH_DYLIB || filetype == MH_BUNDLE) {
        return refused(format!(
            "{relative}: a Mach-O under {GUEST} that is not an arm64 library or bundle (filetype {filetype})"
        ));
    }
    let slices = match oneios_tweaks::macho::describe(&data) {
        Ok(slices) => slices,
        Err(error) => return refused(format!("{relative}: a guest Mach-O without a readable signature ({error})")),
    };
    let [slice] = &slices[..] else {
        return refused(format!("{relative}: a guest Mach-O with {} architectures, not one", slices.len()));
    };
    if !slice.adhoc {
        return refused(format!(
            "{relative}: not signed ad hoc ({}): our builds sign ad hoc, Apple's code never is",
            slice.identifier
        ));
    }
    if let Some((_, id)) = native {
        if slice.arch != "arm64e" || slice.identifier != id {
            return refused(format!("{relative}: expected an arm64e iKernel helper signed as '{id}'"));
        }
        // The GPS bridge serves the stock Mach service. Distinguish our implementation from the
        // stock daemon, and reject the old DNS listener that conflicts with mDNSResponder.
        let marker = match id {
            "com.apple.gpsd" => Some("com.apple.gpsd.ikernel"),
            "idroid-dns" => Some("dev.idroid.dns.udp.oneios.v1"),
            _ => None,
        };
        if marker.is_some_and(|s| !data.windows(s.len()).any(|w| w == s.as_bytes())) {
            return refused(format!("{relative}: missing OneiOS service marker"));
        }
    } else if slice.identifier.starts_with("com.apple.") || slice.identifier.is_empty() {
        return refused(format!("{relative}: signed as {}, not as our own code", repr_str(&slice.identifier)));
    }
    if slice.platform.as_deref() != Some("ios") {
        return refused(format!(
            "{relative}: built for {}, not iOS",
            slice.platform.as_deref().unwrap_or("no platform")
        ));
    }
    if let Some((record_path, file)) = bundle_record(relative) {
        let record = load_record(stage, &record_path, relative)?;
        let listed =
            record.get("files").and_then(|f| f.get(&file)).and_then(|f| f.get("cdhash")).and_then(Value::as_str);
        if listed != Some(slice.cdhash.as_str()) {
            return refused(format!(
                "{relative}: CDHash {} is not the one its build record {record_path} lists ({})",
                slice.cdhash,
                listed.unwrap_or("none")
            ));
        }
    }
    Ok(slice.clone())
}

/// runtime.json's guest plug-ins of one place under lib/guest/ (the default target's `lib/guest/`, or another
/// target's `lib/guest/<build>/`): the Metal bundle's entry and the capture plug-in's (each Null without it). The Metal
/// bundle is taken whole or not at all: its executable, its `oneios-target` and the build record beside it, which
/// names the same `<device> <build>`.
fn guest_slot(stage: &Path, guest: &[(String, oneios_tweaks::macho::Slice)], prefix: &str) -> Result<(Value, Value)> {
    let bundle = format!("{prefix}NativeAdrenoMetal.bundle");
    let record_path = format!("{prefix}NativeAdrenoMetal{RECORD_SUFFIX}");
    let camera_dir = format!("{prefix}camera");
    let mut metal = Value::Null;
    if stage.join(&bundle).exists() {
        let target_path = stage.join(&bundle).join("oneios-target");
        let executable = format!("{bundle}/NativeAdrenoMetal");
        if !stage.join(&executable).is_file() || !target_path.is_file() {
            return refused(format!("{bundle}: not a whole Metal bundle (NativeAdrenoMetal and oneios-target)"));
        }
        let target = io(std::fs::read_to_string(&target_path), &target_path)?.trim().to_string();
        let record = load_record(stage, &record_path, &bundle)?;
        if record.get("target").and_then(Value::as_str) != Some(target.as_str()) {
            return refused(format!(
                "{bundle}: oneios-target says {}, its record {record_path} {}",
                repr_str(&target),
                record.get("target").map_or("None".to_string(), repr_value)
            ));
        }
        let mut cdhashes: Vec<String> =
            guest.iter().filter(|(r, _)| r.starts_with(&format!("{bundle}/"))).map(|(_, s)| s.cdhash.clone()).collect();
        cdhashes.sort();
        let mut entry = Value::dict();
        entry.set("bundle", bundle.as_str());
        entry.set("record", record_path.as_str());
        entry.set("target", target);
        entry.set("cdhashes", cdhashes);
        metal = entry;
    }
    let mut camera = Value::Null;
    let plugin = format!("{camera_dir}/{CAMERA_PLUGIN}");
    if let Some((_, slice)) = guest.iter().find(|(r, _)| *r == plugin) {
        if metal.is_null() {
            return refused(format!("{plugin}: the capture plug-in without the Metal bundle, whose target says which iOS both are built for"));
        }
        let mut entry = Value::dict();
        entry.set("path", camera_dir.as_str());
        entry.set("cdhash", slice.cdhash.as_str());
        camera = entry;
    }
    Ok((metal, camera))
}

/// runtime.json's "metal_a56" (null without the bundles): the A56's Metal plug-in whole (OneiOSRadeonMetal,
/// oneios-target, its record naming the same target), its OpenGL ES bundle the same way when it is there, and the
/// CDHashes of every Mach-O of both (sorted): what the image's owner-trust.json gets with the addon.
fn a56_entry(stage: &Path, guest: &[(String, oneios_tweaks::macho::Slice)]) -> Result<Value> {
    if !stage.join(A56_METAL_BUNDLE).exists() {
        if stage.join(A56_GL_BUNDLE).exists() {
            return refused(format!(
                "{A56_GL_BUNDLE}: the A56's OpenGL ES without its Metal plug-in ({A56_METAL_BUNDLE})"
            ));
        }
        return Ok(Value::Null);
    }
    let one = |bundle: &str, record_path: &str, executable: &str| -> Result<(String, Value)> {
        let target_path = stage.join(bundle).join("oneios-target");
        if !stage.join(bundle).join(executable).is_file() || !target_path.is_file() {
            return refused(format!("{bundle}: not a whole bundle ({executable} and oneios-target)"));
        }
        let target = io(std::fs::read_to_string(&target_path), &target_path)?.trim().to_string();
        let record = load_record(stage, record_path, bundle)?;
        if record.get("target").and_then(Value::as_str) != Some(target.as_str()) {
            return refused(format!(
                "{bundle}: oneios-target says {}, its record {record_path} {}",
                repr_str(&target),
                record.get("target").map_or("None".to_string(), repr_value)
            ));
        }
        let mut entry = Value::dict();
        entry.set("bundle", bundle);
        entry.set("record", record_path);
        Ok((target, entry))
    };
    let (target, metal) = one(A56_METAL_BUNDLE, A56_METAL_RECORD, "OneiOSRadeonMetal")?;
    let gl = if stage.join(A56_GL_BUNDLE).exists() {
        let (gl_target, gl) = one(A56_GL_BUNDLE, A56_GL_RECORD, "OneiOSRadeonGL")?;
        if gl_target != target {
            return refused(format!(
                "{A56_GL_BUNDLE}: for {}, the Metal plug-in for {}",
                repr_str(&gl_target),
                repr_str(&target)
            ));
        }
        gl
    } else {
        Value::Null
    };
    let (m, g) = (format!("{A56_METAL_BUNDLE}/"), format!("{A56_GL_BUNDLE}/"));
    let mut cdhashes: Vec<String> =
        guest.iter().filter(|(r, _)| r.starts_with(&m) || r.starts_with(&g)).map(|(_, s)| s.cdhash.clone()).collect();
    cdhashes.sort();
    let mut entry = Value::dict();
    entry.set("target", target);
    entry.set("metal", metal);
    entry.set("gl", gl);
    entry.set("cdhashes", cdhashes);
    Ok(entry)
}

/// The folders of lib/guest/ that hold another target's plug-ins (`lib/guest/<build>/`, runtime/package.sh's
/// METAL_MORE_DIRS), sorted. Native helpers occupy their own reserved folder.
fn more_guest_folders(stage: &Path) -> Result<Vec<String>> {
    let dir = stage.join(GUEST);
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries {
            let entry = io(entry, &dir)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if io(entry.file_type(), &entry.path())?.is_dir()
                && !matches!(name.as_str(), "camera" | "ikernel")
                && !name.ends_with(".bundle")
            {
                out.push(name);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// runtime.json's guest plug-ins: "metal" and "camera" are the default target's (lib/guest/, what a reader of before
/// 2026-11-25 takes; Null without them); "metals" and "cameras" list every target's, the default's first, then each
/// `lib/guest/<build>/` (another iOS build of the same device: 24A446 beside the 24B156 default), each camera entry with the target
/// of the Metal bundle beside it. A folder must be named after its bundle's build, no two bundles may have one target,
/// and another target's folder needs the default's bundle (an older reader sees that one only).
fn guest_entries(
    stage: &Path,
    guest: &[(String, oneios_tweaks::macho::Slice)],
) -> Result<(Value, Value, Value, Value)> {
    let (metal, camera) = guest_slot(stage, guest, GUEST)?;
    let (mut metals, mut cameras) = (Value::list(), Value::list());
    let mut targets: Vec<String> = Vec::new();
    let mut add = |m: &Value, c: &Value, metals: &mut Value, cameras: &mut Value| -> Result<()> {
        let target = m.get("target").map(str_value).unwrap_or_default();
        if targets.contains(&target) {
            return refused(format!(
                "{}: a second Metal bundle for {}",
                m.get("bundle").map(str_value).unwrap_or_default(),
                repr_str(&target)
            ));
        }
        targets.push(target.clone());
        metals.push(m.clone());
        if !c.is_null() {
            let mut c = c.clone();
            c.set("target", target);
            cameras.push(c);
        }
        Ok(())
    };
    if !metal.is_null() {
        add(&metal, &camera, &mut metals, &mut cameras)?;
    }
    for folder in more_guest_folders(stage)? {
        let prefix = format!("{GUEST}{folder}/");
        let (m, c) = guest_slot(stage, guest, &prefix)?;
        if m.is_null() {
            if guest.iter().any(|(r, _)| r.starts_with(&prefix)) {
                return refused(format!("{prefix}: plug-in code without a Metal bundle (another target's folder holds NativeAdrenoMetal.bundle)"));
            }
            continue;
        }
        let target = m.get("target").map(str_value).unwrap_or_default();
        if target.split(' ').nth(1) != Some(folder.as_str()) {
            return refused(format!(
                "{prefix}NativeAdrenoMetal.bundle: oneios-target says {}, its folder names build {folder}",
                repr_str(&target)
            ));
        }
        if metal.is_null() {
            return refused(format!("{prefix}: another target's plug-ins without the default's ({METAL_BUNDLE}), which runtime.json \"metal\" names"));
        }
        add(&m, &c, &mut metals, &mut cameras)?;
    }
    Ok((metal, camera, metals, cameras))
}

/// `fnmatch.fnmatch(name, pattern)` for a pattern whose only wildcard is `*`.
fn name_matches(name: &str, pattern: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else { return false };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else { return rest.is_empty() };
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// The build record of the kernel in the stage, with "path" set to the kernel's (None without one); a refusal
/// for anything else of Apple's.
pub fn check(stage: &Path) -> Result<Option<Value>> {
    checked(stage).map(|c| c.kernel)
}

/// runtime.json's "kbs": every build packed under `lib/kb/<build>/kb.json` (sorted by build), each verified against its
/// own `files` SHA-256 table so the app and `oneios-tool serve` can trust the staged runtime's pairing files directly.
fn kb_entries(stage: &Path) -> Result<Value> {
    let dir = stage.join("lib/kb");
    let mut out = Value::dict();
    if !dir.is_dir() {
        return Ok(out);
    }
    let mut builds = Vec::new();
    for entry in io(std::fs::read_dir(&dir), &dir)? {
        let entry = io(entry, &dir)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if io(entry.file_type(), &entry.path())?.is_dir() {
            builds.push(name);
        }
    }
    builds.sort();
    for build in builds {
        let rel_dir = format!("lib/kb/{build}");
        let kb_path = stage.join(&rel_dir).join("kb.json");
        if !kb_path.is_file() {
            return refused(format!("{rel_dir}: missing kb.json"));
        }
        let parsed = json::load(&kb_path).map_err(|e| Stop::Refused(format!("{rel_dir}/kb.json: {e}")))?;
        if !matches!(parsed.get("kb"), Some(Value::Int(2))) {
            return refused(format!("{rel_dir}/kb.json: unsupported kb format (expected 2)"));
        }
        if parsed.get("build").and_then(Value::as_str) != Some(build.as_str()) {
            return refused(format!("{rel_dir}/kb.json: build does not match folder {build}"));
        }
        let device = parsed
            .get("device")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Stop::Refused(format!("{rel_dir}/kb.json: missing device")))?;
        let kc_sha = parsed
            .get("kernelcache_sha256")
            .and_then(Value::as_str)
            .filter(|s| s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .ok_or_else(|| Stop::Refused(format!("{rel_dir}/kb.json: malformed kernelcache_sha256")))?;
        let files = match parsed.get("files") {
            Some(Value::Dict(map)) if !map.is_empty() => map,
            _ => return refused(format!("{rel_dir}/kb.json: missing files map")),
        };
        for (name, sum) in files {
            let Some(want) = sum.as_str() else {
                return refused(format!("{rel_dir}/kb.json: file {name} has no sha256 string"));
            };
            let file_path = stage.join(&rel_dir).join(name);
            if !file_path.is_file() {
                return refused(format!("{rel_dir}/{name}: listed in kb.json but missing"));
            }
            let got = sha256(&file_path)?;
            if got != want {
                return refused(format!("{rel_dir}/{name}: sha256 {got} does not match kb.json ({want})"));
            }
        }
        let mut entry = Value::dict();
        entry.set("path", rel_dir.as_str());
        entry.set("build", build.as_str());
        entry.set("device", device);
        entry.set("kernelcache_sha256", kc_sha);
        out.set(&build, entry);
    }
    Ok(out)
}

/// A native kernel template of the Gunyah guest kit, in the folder of its iOS build. The phone prelinks it into its own guest, and no session boots it
/// from the package, so it is never runtime.json's "kernel". `own_kernel` has already checked its provenance.
fn gunyah_seed(relative: &str, build: &str, record: &Value) -> Result<()> {
    let profile = record.get("profile").and_then(Value::as_str).unwrap_or_default();
    if profile.rsplit('-').next() != Some(build) {
        return refused(format!(
            "{relative}: its record's profile is {}, its folder names build {build}",
            repr_str(profile)
        ));
    }
    match record.get("config") {
        Some(config @ Value::Dict(_)) if config.get("XNU_HOSTED").and_then(Value::as_str) != Some("y") => Ok(()),
        _ => refused(format!("{relative}: the Gunyah seed must be a native kernel, not a hosted one")),
    }
}

/// What the check found: the kernel's build record (with "path" set to the kernel's), and runtime.json's "metal"
/// and "camera" (lib/guest/; null without them).
struct Checked {
    kernel: Option<Value>,
    /// Another iOS build's kernels (kernel/<build>/xnu.macho: iOS 27.0.1's 24A446 beside the 24B156 default), their records.
    kernels: Vec<Value>,
    /// runtime.json "kbs": prelink pairing folders packed under `lib/kb/<build>/` (empty dict when absent)
    kbs: Value,
    metal: Value,
    camera: Value,
    metals: Value,
    cameras: Value,
    /// runtime.json "metal_a56" (the Galaxy A56's GPU plug-ins; null without them)
    metal_a56: Value,
}

fn checked(stage: &Path) -> Result<Checked> {
    let mut kernel: Option<Value> = None;
    let mut kernels: Vec<Value> = Vec::new();
    let mut guest = Vec::new();
    let mut native = false;
    let mut mac_guest = false;
    for relative in files_of(stage)? {
        let path = stage.join(&relative);
        if relative.starts_with(MAC_GUEST_PREFIX) {
            let sub = &relative[MAC_GUEST_PREFIX.len()..];
            if !MAC_GUEST_ALLOWED.contains(&sub) {
                return refused(format!("{relative}: unexpected macOS guest file"));
            }
            mac_guest = true;
            continue;
        }
        if relative.starts_with("lib/guest/ikernel/") {
            if !ikernel_guest_files_in(&stage.join(IKERNEL_GUEST))
                .any(|(name, _)| relative == format!("{IKERNEL_GUEST}/{name}"))
            {
                return refused(format!("{relative}: unexpected iKernel guest file"));
            }
            native = true;
            continue;
        }
        let name = relative.rsplit('/').next().unwrap_or(&relative).to_lowercase();
        match content_kind(&path)? {
            Some("Mach-O") if relative.starts_with(GUEST) => {
                let slice = own_guest_code(stage, &relative, None)?;
                guest.push((relative, slice));
                continue;
            }
            Some("Mach-O") => {
                let mut record = own_kernel(&path, &relative)?;
                record.set("path", relative.as_str());
                if let Some(build) = relative
                    .strip_prefix(GUNYAH_SEEDS)
                    .and_then(|r| r.strip_suffix("/xnu.macho"))
                    .filter(|b| !b.contains('/'))
                {
                    gunyah_seed(&relative, build, &record)?;
                    continue;
                }
                // kernel/<build>/xnu.macho: another iOS build's kernel, the build its record's profile names
                if let Some(build) = relative
                    .strip_prefix("kernel/")
                    .and_then(|r| r.strip_suffix("/xnu.macho"))
                    .filter(|b| !b.contains('/'))
                {
                    let profile = record.get("profile").and_then(Value::as_str).unwrap_or_default().to_string();
                    if profile.rsplit('-').next() != Some(build) {
                        return refused(format!(
                            "{relative}: its record's profile is {}, its folder names build {build}",
                            repr_str(&profile)
                        ));
                    }
                    if kernels
                        .iter()
                        .any(|k: &Value| k.get("profile").and_then(Value::as_str) == Some(profile.as_str()))
                    {
                        return refused(format!("{relative}: a second kernel for {profile}"));
                    }
                    kernels.push(record);
                    continue;
                }
                if kernel.is_some() {
                    return refused(format!("{relative}: a second kernel in one package"));
                }
                kernel = Some(record);
                continue;
            }
            Some(kind) => return refused(format!("{relative}: {kind}")),
            None => {}
        }
        if let Some(pattern) = APPLE_NAMES.iter().find(|pattern| name_matches(&name, pattern)) {
            return refused(format!("{relative}: the name matches {pattern} (Apple firmware)"));
        }
    }
    if native {
        check_ikernel_guest(&stage.join(IKERNEL_GUEST))?;
    }
    if mac_guest {
        check_mac_guest(&stage.join(MAC_GUEST))?;
    }
    let (metal, camera, metals, cameras) = guest_entries(stage, &guest)?;
    let metal_a56 = a56_entry(stage, &guest)?;
    let kbs = kb_entries(stage)?;
    if let Some(other) = kernels.first() {
        let Some(default) = &kernel else {
            return refused(format!("{}: another build's kernel without the default one (kernel/xnu.macho), which runtime.json \"kernel\" names", other.get("path").and_then(Value::as_str).unwrap_or_default()));
        };
        if kernels.iter().any(|k| k.get("profile") == default.get("profile")) {
            return refused(format!(
                "kernel/: two kernels for {}",
                default.get("profile").and_then(Value::as_str).unwrap_or_default()
            ));
        }
    }
    Ok(Checked { kernel, kernels, kbs, metal, camera, metals, cameras, metal_a56 })
}

/// STAGE/runtime.json: every file with its size, SHA-256 and mode (which is set to 0755 or 0644 on the way).
pub fn manifest(
    stage: &Path,
    version: &str,
    commit: &str,
    dirty: &str,
    min_fork: &str,
    placeholder: &str,
) -> Result<()> {
    let Checked { kernel, kernels, kbs, metal, camera, metals, cameras, metal_a56 } = checked(stage)?;
    let mut entries = Value::list();
    let mut has_xnuhost = false;
    let mut has_gunyah_runner = false;
    for relative in files_of(stage)?.into_iter().filter(|r| r != MANIFEST) {
        let path = stage.join(&relative);
        let meta = io(std::fs::metadata(&path), &path)?;
        let executable = meta.mode() & 0o111 != 0;
        let mode = if executable { 0o755 } else { 0o644 };
        io(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)), &path)?;
        has_xnuhost |= relative == "bin/xnuhost" && executable;
        if relative == GUNYAH_RUNNER {
            if !executable {
                return refused(format!("{GUNYAH_RUNNER} is present but not executable"));
            }
            has_gunyah_runner = true;
        }
        let mut entry = Value::dict();
        entry.set("path", relative.as_str());
        entry.set("size", meta.len());
        entry.set("sha256", sha256(&path)?);
        entry.set("mode", if executable { "0755" } else { "0644" });
        entries.push(entry);
    }
    if !has_xnuhost {
        return refused("bin/xnuhost is missing or not executable".to_string());
    }
    let mut git = Value::dict();
    git.set("commit", commit);
    git.set("dirty", dirty == "1");
    let mut document = Value::dict();
    document.set("format", 1);
    document.set("name", "oneios-runtime");
    document.set("version", version);
    document.set("arch", "arm64");
    document.set("session_abi", 1);
    document.set("image_formats", vec![1]);
    document.set("xnuhost", "bin/xnuhost");
    if has_gunyah_runner {
        document.set("gunyah_runner", GUNYAH_RUNNER);
    }
    document.set("git", git);
    document.set("min_oneos_fork", min_fork);
    document.set("placeholder", placeholder == "1");
    // "kernels": every kernel with its build, the default's first (none: an empty list); "kernel" stays the default's
    let mut all = Value::list();
    for record in kernel.iter().chain(kernels.iter()) {
        let mut entry = kernel_entry(record);
        entry.set(
            "build",
            record.get("profile").and_then(Value::as_str).and_then(|p| p.rsplit('-').next()).unwrap_or_default(),
        );
        all.push(entry);
    }
    document.set("kernel", kernel.map(|record| kernel_entry(&record)));
    document.set("kernels", all);
    if !matches!(&kbs, Value::Dict(map) if map.is_empty()) {
        document.set("kbs", kbs);
    }
    document.set("metal", metal);
    document.set("camera", camera);
    document.set("metals", metals);
    document.set("cameras", cameras);
    document.set("metal_a56", metal_a56);
    document.set("files", entries);
    let path = stage.join(MANIFEST);
    io(std::fs::write(&path, json::dumps(&document, Some(2), false) + "\n"), &path)?;
    io(std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)), &path)
}

/// The manifest's "kernel": the record's identity, and where the record is in the package.
fn kernel_entry(record: &Value) -> Value {
    let field = |key: &str| record.get(key).cloned().unwrap_or(Value::Null);
    let path = record.get("path").and_then(Value::as_str).unwrap_or_default();
    let mut entry = Value::dict();
    entry.set("path", path);
    entry.set("build_id", field("build_id"));
    entry.set("sha256", field("sha256"));
    entry.set("xnu", field("xnu"));
    entry.set("profile", field("profile"));
    entry.set("record", format!("{path}{RECORD_SUFFIX}"));
    entry
}

/// OUT.tar: the files MEMBERS lists, in that order, as the `tar` crate writes them (ustar; a name too long for
/// ustar as a GNU long name) with owner 0:0, no owner names and the time MTIME.
pub fn archive(stage: &Path, members: &Path, mtime: &str, out: &Path) -> Result<()> {
    let mtime: u64 = mtime.trim().parse().map_err(|_| Stop::Failed(format!("the time {mtime} is not a number")))?;
    let list = io(std::fs::read_to_string(members), members)?;
    let names = list
        .split_inclusive('\n')
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.strip_suffix('\n').unwrap_or(line));
    let mut tar = ::tar::Builder::new(std::io::BufWriter::new(io(File::create(out), out)?));
    let mut seen = std::collections::HashMap::new();
    for name in names {
        let path = stage.join(name);
        let meta = io(std::fs::symlink_metadata(&path), &path)?;
        // (tarfile makes another name of a file it has already written a hard link entry: not a regular file either)
        let stored = name.trim_start_matches('/');
        let again =
            meta.nlink() > 1 && seen.get(&(meta.dev(), meta.ino())).is_some_and(|first: &String| first != stored);
        if !meta.file_type().is_file() || again {
            return refused(format!("{name}: not a regular file"));
        }
        seen.insert((meta.dev(), meta.ino()), stored.to_string());
        let mut h = ::tar::Header::new_ustar();
        h.set_entry_type(::tar::EntryType::Regular);
        h.set_mode(meta.mode() & 0o7777);
        h.set_size(meta.len());
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(mtime);
        let mut body = Counted { inner: io(File::open(&path), &path)?.take(meta.len()), n: 0 };
        tar.append_data(&mut h, stored, &mut body).map_err(|e| Stop::Failed(format!("{name}: {e}")))?;
        if body.n != meta.len() {
            return Err(Stop::Failed(format!("{name}: the file changed while it was read")));
        }
    }
    let mut file = io(tar.into_inner(), out)?;
    io(file.flush(), out)
}

/// A reader that counts what it gave.
struct Counted<R> {
    inner: R,
    n: u64,
}

impl<R: Read> Read for Counted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let got = self.inner.read(buf)?;
        self.n += got as u64;
        Ok(got)
    }
}

#[cfg(test)]
#[path = "pack_tests.rs"]
mod tests;

#[cfg(test)]
mod mac_guest_tests {
    use super::*;
    use std::fs;

    fn signed_macos_macho(id: &str, filetype: u32, adhoc: bool) -> Vec<u8> {
        let (mut bytes, _) = oneios_testkit::fixture::signed_macho(id, filetype, adhoc, b"macos-test");
        // Rewrite LC_BUILD_VERSION platform from 2 (iOS) to 1 (macOS).
        let ncmds = u32::from_le_bytes(bytes[16..20].try_into().unwrap());
        let mut at = 32usize;
        for _ in 0..ncmds {
            let cmd = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
            let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
            if cmd == 0x32 {
                bytes[at + 8..at + 12].copy_from_slice(&1u32.to_le_bytes());
                break;
            }
            at += size;
        }
        bytes
    }

    #[test]
    fn check_accepts_valid_lib_guest_mac_and_rejects_ios_or_unexpected_files() {
        let dir = std::env::temp_dir().join(format!("oneios-pack-mac-guest-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let stage = dir.join("stage");
        let mac = stage.join(MAC_GUEST);
        fs::create_dir_all(mac.join(MAC_GPU_BUNDLE).join("Contents/MacOS")).unwrap();
        fs::create_dir_all(mac.join(MAC_AUDIO_BUNDLE).join("Contents/MacOS")).unwrap();
        fs::create_dir_all(mac.join("usr/libexec")).unwrap();

        fs::write(mac.join(MAC_GPU_BIN), signed_macos_macho("org.reims.graphics", MH_BUNDLE, true)).unwrap();
        fs::write(
            mac.join(MAC_GPU_PLIST),
            "<plist><dict><key>CFBundleExecutable</key><string>reims-graphics</string></dict></plist>",
        )
        .unwrap();
        fs::write(mac.join(MAC_GPU_WIRE), b"").unwrap();
        fs::write(mac.join(MAC_AUDIO_BIN), signed_macos_macho("dev.idroid.audio", MH_BUNDLE, true)).unwrap();
        fs::write(
            mac.join(MAC_AUDIO_PLIST),
            "<plist><dict><key>CFBundleIdentifier</key><string>dev.idroid.audio</string>\
             <key>CFBundleExecutable</key><string>iDroidAudio</string></dict></plist>",
        )
        .unwrap();
        fs::write(mac.join(MAC_DNS_BIN), signed_macos_macho("idroid-dns", MH_EXECUTE, true)).unwrap();
        fs::write(mac.join(MAC_INPUT_BIN), signed_macos_macho("idroid-mac-input", MH_EXECUTE, true)).unwrap();

        check(&stage).unwrap();

        // An iOS binary placed under lib/guest-mac must be refused.
        let (ios_dns, _) = oneios_testkit::fixture::signed_macho("idroid-dns", MH_EXECUTE, true, b"ios");
        fs::write(mac.join(MAC_DNS_BIN), ios_dns).unwrap();
        assert!(matches!(check(&stage), Err(Stop::Refused(m)) if m.contains("not macOS")));

        // Restore valid macOS DNS, then add an unexpected file -> refused.
        fs::write(mac.join(MAC_DNS_BIN), signed_macos_macho("idroid-dns", MH_EXECUTE, true)).unwrap();
        fs::write(mac.join("usr/libexec/stray"), b"nope").unwrap();
        assert!(matches!(check(&stage), Err(Stop::Refused(m)) if m.contains("unexpected macOS guest file")));

        let _ = fs::remove_dir_all(&dir);
    }
}
