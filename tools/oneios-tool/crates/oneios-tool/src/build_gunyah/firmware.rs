// SPDX-License-Identifier: Apache-2.0
//! `build gunyah edk2`, `loaders` and `disk`: the UEFI firmware crosvm boots and the boot disk it reads.
//!
//! Ported from Cris's build-edk2-gunyah.sh, build-uefi-loaders.sh and build-efi-disk.sh (crisazas/OneOS 732c97e,
//! Apache-2.0). edk2's own `build` and UniXNU's package/build.sh do the work; this module puts their sources at the
//! pins, applies runtime/gunyah/patches/{edk2,darwinboot} and checks the outputs.

use super::{checked, copy, fetch, git, git_head, need, patch_files, pin, Ctx, IosBuild, Result, EDK2_SUBMODULE};
use oneios_common::job;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// edk2's environment script wants no arguments and unset variables; the build then runs in the same shell.
const EDK2_BUILD: &str = r#"set +u; set --; . "$EDK2_DIR/edksetup.sh"; set -u
mkdir -p "$WORKSPACE"
make -C "$EDK_TOOLS_PATH" -j "$JOBS"
build -n "$JOBS" -t GCC -a AARCH64 -b RELEASE -D DISABLE_NEW_DEPRECATED_INTERFACES=TRUE -D PCI_CAM_MODE=FALSE \
  -p GunyahPkg/GunyahKernel.dsc"#;

/// Applies a patch unless it is already in (Cris's reverse dry run), whitespace ignored (edk2 has CRLF files).
fn apply_once(dir: &Path, file: &Path) -> Result<()> {
    let input = |f: &Path| fs::File::open(f).map_err(|e| format!("{}: {e}", f.display()));
    let applied = Command::new("patch")
        .arg("-d")
        .arg(dir)
        .args(["-sfRp1", "--dry-run", "--ignore-whitespace"])
        .stdin(input(file)?)
        .output()
        .is_ok_and(|o| o.status.success());
    if applied {
        return Ok(());
    }
    checked(
        Command::new("patch")
            .arg("-d")
            .arg(dir)
            .args(["-tNp1", "--ignore-whitespace", "--no-backup-if-mismatch"])
            .stdin(input(file)?),
        &format!("patch {}", file.display()),
    )
}

fn submodule_command(repo: &Path, jobs: usize, recursive: bool, paths: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(repo)
        .args(["submodule", "update", "--init", "--depth", "1", "--progress", "--jobs"])
        .arg(jobs.to_string());
    if recursive {
        command.arg("--recursive");
    }
    command.arg("--").args(paths);
    command
}

fn submodule_progress(line: &str) -> Option<(&'static str, &str)> {
    if let Some(path) = line.strip_prefix("Cloning into '").and_then(|line| line.strip_suffix("'...")) {
        Some(("fetch", Path::new(path).file_name()?.to_str()?))
    } else {
        let (path, _) = line.strip_prefix("Submodule path '")?.split_once("': checked out '")?;
        Some(("ready", Path::new(path).file_name()?.to_str()?))
    }
}

fn submodules(ctx: &Ctx, repo: &Path, name: &str, recursive: bool, paths: &[&str]) -> Result<()> {
    let phase = format!("{name} submodules");
    job::step(&phase);
    crate::build_ikernel::logged(
        &mut submodule_command(repo, ctx.jobs, recursive, paths),
        &ctx.log(&format!("{name}-submodules")),
        &phase,
        |line| {
            if let Some((status, path)) = submodule_progress(line) {
                job::step(&format!("{name} {status} {path}"));
            }
        },
    )
}

pub(crate) fn edk2(ctx: &Ctx) -> Result<()> {
    let src = ctx.out.join("src/edk2-gunyah");
    fetch(&pin("edk2-gunyah"), &src, &ctx.log("fetch-edk2-gunyah"))?;
    let edk2 = src.join("edk2");
    // The outer checkout can exist after Ctrl-C while one of its nested submodules is still missing.
    // A pinned submodule update is a local no-op for a warm, complete checkout.
    submodules(ctx, &src, "edk2-gunyah", true, &[])?;
    match git_head(&edk2) {
        Some(head) if head == EDK2_SUBMODULE => {}
        head => return Err(format!("edk2-gunyah's edk2 is at {head:?}, the pin is {EDK2_SUBMODULE}")),
    }
    job::step("edk2 patches");
    git(&edk2, &["checkout", "--", "."])?;
    checked(Command::new("bash").arg("scripts/patch.sh").current_dir(&src), "edk2-gunyah scripts/patch.sh")?;
    for file in patch_files(&ctx.root, &["edk2"])? {
        apply_once(&edk2, &file)?;
    }
    job::step("edk2 GunyahKernel (RELEASE)");
    let workspace = src.join("build");
    crate::build_ikernel::logged(
        Command::new("bash")
            .arg("-ec")
            .arg(EDK2_BUILD)
            .current_dir(&src)
            .env("EDK2_DIR", &edk2)
            .env("EDK2_TARGET", "RELEASE")
            .env("EDK_TOOLS_PATH", edk2.join("BaseTools"))
            .env("PACKAGES_PATH", format!("{}:{}", edk2.display(), src.display()))
            .env("WORKSPACE", &workspace)
            .env("GCC_AARCH64_PREFIX", "aarch64-linux-gnu-")
            .env("JOBS", ctx.jobs.to_string()),
        &ctx.log("edk2"),
        "edk2 build",
        |_| {},
    )?;
    let fv = workspace.join("Build/GunyahKernel-AARCH64/RELEASE_GCC/FV");
    copy(&fv.join("GUNYAH_EFI.fd"), &ctx.host().join("edk2-gunyah.fd"))?;
    println!("edk2: {}", ctx.host().join("edk2-gunyah.fd").display());
    Ok(())
}

pub(super) fn clang_dir() -> Result<String> {
    let out = Command::new("sh").args(["-c", "command -v clang"]).output().map_err(|e| format!("sh: {e}"))?;
    let path = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let usable = |dir: &Path| {
        ["clang", "llvm-lib", "lld-link", "llvm-rc"].into_iter().all(|tool| oneios_ios::is_executable(&dir.join(tool)))
    };
    if let Some(dir) = std::env::var_os("CLANG_BIN").map(PathBuf::from) {
        return usable(&dir)
            .then(|| format!("{}/", dir.display()))
            .ok_or_else(|| format!("{} does not contain the complete CLANGPDB toolchain", dir.display()));
    }
    let dir = path
        .parent()
        .filter(|dir| out.status.success() && usable(dir))
        .or_else(|| Some(Path::new("/usr/bin")).filter(|dir| usable(dir)))
        .ok_or("CLANGPDB needs clang, llvm-lib, lld-link and llvm-rc in one directory; set CLANG_BIN")?;
    Ok(format!("{}/", dir.display()))
}

/// Only these independent EFI build products can enter a release. The local
/// efi/ folder can also hold a device tree and trust cache, so never copy it.
pub(crate) const LOADER_FILES: [&str; 4] = ["UniXNU.efi", "DarwinBoot.efi", "unixnu.toml", "LICENSES.txt"];

/// The GPU boot add-on of one iOS build: the seed's own (a build no session kernel is packaged for), else the one beside
/// that build's session kernel, which is the runtime's only kernel or a secondary one.
pub(crate) fn guest_addon(runtime: &Path, ios: &IosBuild) -> Result<PathBuf> {
    let pair = |dir: &Path| {
        let addon = dir.join("gpuaddon");
        (addon.is_file() && dir.join("gpuaddon.cdhashes").is_file()).then_some(addon)
    };
    if let Some(addon) = pair(&runtime.join("lib/gunyah/addon").join(ios.id)) {
        return Ok(addon);
    }
    for dir in [runtime.join("kernel").join(ios.id), runtime.join("kernel")] {
        let record = fs::read(dir.join("xnu.macho.build.json"))
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok());
        if record.is_some_and(|doc| doc["profile"] == ios.os_profile) {
            if let Some(addon) = pair(&dir) {
                return Ok(addon);
            }
        }
    }
    Err(format!("the runtime has no GPU boot add-on for iOS {} ({}). Reinstall the runtime", ios.version, ios.id))
}

fn unixnu_pin(root: &Path) -> Result<String> {
    fs::read_to_string(root.join("kernel/pins.sh"))
        .map_err(|e| format!("kernel/pins.sh: {e}"))?
        .lines()
        .map(str::split_whitespace)
        .find(|row| row.clone().next() == Some("Droid-VM-UniXNU"))
        .and_then(|mut row| row.nth(2))
        .filter(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| "kernel/pins.sh: missing Droid-VM-UniXNU pin".to_owned())
}

// PE32+ for AArch64, EFI application or boot service driver.
fn check_efi(path: &Path) -> Result<()> {
    let data = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = data
        .get(60..64)
        .filter(|_| data.starts_with(b"MZ"))
        .map(|offset| u32::from_le_bytes(offset.try_into().unwrap()) as usize)
        .and_then(|offset| data.get(offset..))
        .filter(|pe| pe.len() >= 94 && pe.starts_with(b"PE\0\0\x64\xaa") && pe[24..26] == [0x0b, 0x02]);
    if !header.is_some_and(|pe| matches!(&pe[92..94], [10 | 11, 0])) {
        return Err(format!("{}: expected an AArch64 EFI loader", path.display()));
    }
    Ok(())
}

/// Recompute from the staged bytes and checkout pins, including the ordered
/// DarwinBoot patch series. Never trust paths or source IDs from a supplied manifest.
pub(crate) fn loader_manifest(root: &Path, dir: &Path) -> Result<Value> {
    let mut files = serde_json::Map::new();
    for name in LOADER_FILES {
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > 32 << 20 {
            return Err(format!("{}: invalid loader bundle member", path.display()));
        }
        if name.ends_with(".efi") {
            check_efi(&path)?;
        }
        let digest = super::sha256_file(&path)?;
        if name == "unixnu.toml" && digest != super::sha256_file(&root.join("kernel/native-vm/gunyah/efi/unixnu.toml"))?
        {
            return Err("Gunyah loader configuration differs from the checked-out unixnu.toml".into());
        }
        files.insert(name.into(), Value::String(digest));
    }
    let darwin = pin("DarwinBoot").commit;
    let patches = super::patch_signature(darwin, &patch_files(root, &["darwinboot"])?)?;
    Ok(json!({
        "format": 1, "architecture": "aarch64",
        "sources": {"Droid-VM-UniXNU": unixnu_pin(root)?, "DarwinBoot": darwin, "Mu_Basecore": pin("Mu_Basecore").commit},
        "darwinboot_patches": patches.lines().skip(1).collect::<Vec<_>>(),
        "files": files,
    }))
}

fn loader_notices(sources: &[(&str, &Path)]) -> Result<String> {
    let mut notices = String::new();
    for (name, dir) in sources {
        let license = ["LICENSE", "LICENSE.txt", "License.txt", "LICENSE.md", "License.md", "COPYING"]
            .iter()
            .map(|file| dir.join(file))
            .find(|file| file.is_file())
            .ok_or_else(|| format!("no licence notice for {name} in {}", dir.display()))?;
        let text = fs::read_to_string(&license).map_err(|e| format!("{}: {e}", license.display()))?;
        notices.push_str(&format!("{name}\n\n{text}\n\n"));
    }
    Ok(notices)
}

/// Build the loaders for local disk assembly and a separate redistributable bundle.
pub(crate) fn loaders(ctx: &Ctx) -> Result<()> {
    // The kernel's pin of UniXNU (kernel/pins.sh): the same commit as Cris's UNIXNU_COMMIT.
    let unixnu = ctx.external("Droid-VM-UniXNU")?;
    need(&unixnu.join("package/build.sh"), "kernel/fetch.sh")?;
    let expected = unixnu_pin(&ctx.root)?;
    if git_head(&unixnu).as_deref() != Some(expected.as_str()) {
        return Err(format!("Droid-VM-UniXNU: expected {expected} from kernel/pins.sh"));
    }
    git(&unixnu, &["diff", "--quiet", "HEAD", "--", "package", "LICENSE"])?;
    let mu = ctx.out.join("src/Mu_Basecore");
    fetch(&pin("Mu_Basecore"), &mu, &ctx.log("fetch-Mu_Basecore"))?;
    submodules(
        ctx,
        &mu,
        "Mu_Basecore",
        false,
        &[
            "MdePkg/Library/BaseFdtLib/libfdt",
            "MdePkg/Library/MipiSysTLib/mipisyst",
            "BaseTools/Source/C/BrotliCompress/brotli",
        ],
    )?;
    let darwinboot = ctx.source("DarwinBoot", &["darwinboot"])?;
    let notices = loader_notices(&[("UniXNU", &unixnu), ("DarwinBoot", &darwinboot), ("Mu_Basecore", &mu)])?;
    let build = ctx.work("efi");
    fs::create_dir_all(&build).map_err(|e| format!("{}: {e}", build.display()))?;

    job::step("UniXNU.efi");
    crate::build_ikernel::logged(
        Command::new("bash")
            .arg(unixnu.join("package/build.sh"))
            .args(["-b", "RELEASE", "-t", "CLANGPDB"])
            .env("UNIXNU_EDK2", &mu)
            .env("UNIXNU_BUILD_DIR", &build)
            .env("CLANG_BIN", clang_dir()?)
            .env("JOBS", ctx.jobs.to_string()),
        &ctx.log("unixnu"),
        "UniXNU package/build.sh",
        |_| {},
    )?;

    job::step("DarwinBoot.efi");
    let tools = mu.join("BaseTools");
    let path = format!(
        "{}:{}:{}",
        tools.join("BinWrappers/PosixLike").display(),
        tools.join("Source/C/bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    crate::build_ikernel::logged(
        Command::new("build")
            .args(["-p", "DarwinBootPkg/DarwinBoot.dsc", "-a", "AARCH64", "-b", "RELEASE", "-t", "CLANGPDB", "-n"])
            .arg(ctx.jobs.to_string())
            .current_dir(&build)
            .env("WORKSPACE", &build)
            .env(
                "PACKAGES_PATH",
                format!("{}:{}:{}", darwinboot.display(), unixnu.join("package").display(), mu.display()),
            )
            .env("EDK_TOOLS_PATH", &tools)
            .env("CONF_PATH", build.join("Build/Conf"))
            .env("PYTHON_COMMAND", "python3")
            .env("CLANG_BIN", clang_dir()?)
            .env("PATH", path),
        &ctx.log("darwinboot"),
        "DarwinBoot build",
        |_| {},
    )?;
    let out = build.join("Build/Out/AARCH64-RELEASE");
    let darwin = ["build", "Build"]
        .iter()
        .map(|base| build.join(base).join("DarwinBoot/RELEASE_CLANGPDB/AARCH64/DarwinBoot.efi"))
        .find(|path| path.is_file())
        .ok_or_else(|| format!("no DarwinBoot.efi under {}", build.display()))?;
    let bundle = ctx.out.join("loaders");
    copy(&out.join("UniXNU.efi"), &bundle.join("UniXNU.efi"))?;
    copy(&darwin, &bundle.join("DarwinBoot.efi"))?;
    copy(&ctx.root.join("kernel/native-vm/gunyah/efi/unixnu.toml"), &bundle.join("unixnu.toml"))?;
    fs::write(bundle.join("LICENSES.txt"), notices).map_err(|e| format!("loader notices: {e}"))?;
    let manifest = loader_manifest(&ctx.root, &bundle)?;
    fs::write(bundle.join("manifest.json"), format!("{manifest:#}\n")).map_err(|e| format!("loader manifest: {e}"))?;
    for name in ["UniXNU.efi", "DarwinBoot.efi"] {
        copy(&bundle.join(name), &ctx.efi().join(name))?;
    }
    println!("loaders: {} (package with GUNYAH_LOADERS_DIR={})", ctx.efi().display(), bundle.display());
    Ok(())
}

/// The files of the boot disk: where each comes from and where it goes.
fn disk_files(ctx: &Ctx, config: &Path) -> Vec<(PathBuf, &'static str, bool)> {
    let efi = ctx.efi();
    vec![
        (efi.join("UniXNU.efi"), "::/EFI/BOOT/BOOTAA64.EFI", true),
        (config.to_owned(), "::/EFI/UniXNU/unixnu.toml", true),
        (efi.join("DarwinBoot.efi"), "::/EFI/UniXNU/Payloads/DarwinBoot.efi", true),
        (ctx.kernel_kc.clone(), "::/EFI/UniXNU/Payloads/kernel.kc", true),
        (efi.join("kernel.kc.adt"), "::/EFI/UniXNU/Payloads/kernel.kc.adt", true),
        (efi.join("kernel.kc.trustcache"), "::/EFI/UniXNU/Payloads/kernel.kc.trustcache", true),
        (ctx.verified_root().join("root-policies.bin"), "::/EFI/UniXNU/Payloads/kernel.kc.vroot", true),
        (ctx.addon.clone(), "::/EFI/UniXNU/Payloads/kernel.kc.gpuaddon", false),
    ]
}

/// droidvm-disk.img: 320 MiB FAT32 named UNIXNU.
pub(crate) fn disk(ctx: &Ctx) -> Result<()> {
    disk_with_config(ctx, &ctx.root.join("kernel/native-vm/gunyah/efi/unixnu.toml"))
}

pub(super) fn disk_with_config(ctx: &Ctx, config: &Path) -> Result<()> {
    let files = disk_files(ctx, config);
    for (path, _, required) in &files {
        if *required {
            need(path, "oneios-tool build gunyah loaders policies adt, and the native-VM kernel")?;
        }
    }
    job::step("droidvm-disk.img");
    let disk = ctx.disk();
    let temp = disk.with_extension("img.tmp");
    let _ = fs::remove_file(&temp);
    let result = (|| {
        fs::create_dir_all(&ctx.out).map_err(|e| format!("{}: {e}", ctx.out.display()))?;
        super::disk::write(&temp, &files)?;
        fs::rename(&temp, &disk).map_err(|e| format!("{}: {e}", disk.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result?;
    println!("disk: {}", disk.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{submodule_command, submodule_progress};
    use std::path::Path;

    #[test]
    fn submodule_update_keeps_pins_and_passes_budget_to_git() {
        let edk2 = submodule_command(Path::new("edk2-gunyah"), 8, true, &[]);
        let args = edk2.get_args().map(|arg| arg.to_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(
            args,
            ["submodule", "update", "--init", "--depth", "1", "--progress", "--jobs", "8", "--recursive", "--"]
        );

        let mu = submodule_command(Path::new("Mu_Basecore"), 3, false, &["libfdt", "brotli"]);
        let args = mu.get_args().map(|arg| arg.to_str().unwrap()).collect::<Vec<_>>();
        assert_eq!(
            args,
            ["submodule", "update", "--init", "--depth", "1", "--progress", "--jobs", "3", "--", "libfdt", "brotli"]
        );
    }

    #[test]
    fn submodule_progress_reports_stages_without_guessing_a_total() {
        assert_eq!(submodule_progress("Cloning into '/tmp/edk2/MdePkg/Library/libfdt'..."), Some(("fetch", "libfdt")));
        assert_eq!(
            submodule_progress("Submodule path 'edk2/libfdt': checked out 'deadbeef'"),
            Some(("ready", "libfdt"))
        );
        assert_eq!(submodule_progress("remote: Enumerating objects: 100% (10/10)"), None);
    }
}
