//! Host dependency preflight for Arch and its derivatives. No package-manager
//! invocation from build workers, CI, or unattended invocations.
use super::{firmware, modules, Component, Result};
use oneios_ios::is_executable;
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

type Tool = (&'static str, &'static str);
const FIRMWARE: &[Tool] = &[("aarch64-linux-gnu-gcc", "aarch64-linux-gnu-gcc"), ("iasl", "acpica"), ("nasm", "nasm")];
const CROSVM: &[Tool] = &[("meson", "meson"), ("ninja", "ninja"), ("pkg-config", "pkgconf")];
const PDB: &[Tool] = &[("clang", "clang"), ("llvm-lib", "llvm"), ("lld-link", "lld"), ("llvm-rc", "llvm")];
const SEED: &[Tool] = &[
    ("clang", "clang"),
    ("git", "git"),
    ("make", "make"),
    ("cmake", "cmake"),
    ("ninja", "ninja"),
    ("python3", "python"),
    ("flex", "flex"),
    ("bison", "bison"),
    ("m4", "m4"),
    ("dsymutil", "llvm"),
];
const PACMAN: &str = "/usr/bin/pacman";
const SUDO: &str = "/usr/bin/sudo";

fn is_arch(release: &str) -> bool {
    release
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(key, _)| matches!(*key, "ID" | "ID_LIKE"))
        .flat_map(|(_, value)| value.trim().trim_matches(['"', '\'']).split_whitespace())
        .any(|id| matches!(id, "arch" | "cachyos"))
}

fn on_path(path: &[PathBuf], name: &str) -> bool {
    path.iter().any(|dir| is_executable(&dir.join(name)))
}

fn needs_docker(components: &[Component]) -> bool {
    components.iter().any(|c| matches!(c, Component::HostMods | Component::Hugepage))
}

fn check_docker() -> Result<()> {
    let output = modules::docker()
        .args(["info", "--format", "{{.ServerVersion}}"])
        .output()
        .map_err(|e| format!("Gunyah host modules: cannot start Docker: {e}; check DOCKER and PATH"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "Gunyah host modules need Docker access as your current user: {}. Start/configure your Docker daemon and verify with docker info. For the default system service: sudo systemctl start docker. If it fails to start: sudo journalctl -u docker.service -u containerd.service -b -n 60 --no-pager",
            error.trim()
        ));
    }
    Ok(())
}

fn missing_tools(
    components: &[Component],
    has: impl Fn(&str) -> bool,
    has_pdb: bool,
    custom_pdb: bool,
    system_has: impl Fn(&str) -> bool,
) -> Result<Vec<Tool>> {
    let mut missing = Vec::new();
    if needs_docker(components) && !has("docker") {
        missing.push(("docker", "docker"));
    }
    if components.contains(&Component::Crosvm) {
        missing.extend(CROSVM.iter().copied().filter(|(tool, _)| !has(tool)));
    }
    if components.contains(&Component::Edk2) {
        missing.extend(FIRMWARE.iter().copied().filter(|(tool, _)| !has(tool)));
    }
    if components.contains(&Component::Loaders) && !has_pdb {
        if custom_pdb {
            return Err("Gunyah EFI loaders: CLANG_BIN must contain executable clang, llvm-lib, lld-link and llvm-rc; fix that directory or unset CLANG_BIN to use the system packages".into());
        }
        missing.extend(PDB.iter().copied().filter(|(tool, _)| !system_has(tool)));
    }
    if components.contains(&Component::KernelSeed) {
        missing.extend(SEED.iter().copied().filter(|(tool, _)| !has(tool) && !has(&format!("llvm-{tool}"))));
    }
    missing.sort_unstable();
    missing.dedup();
    Ok(missing)
}

fn packages(missing: &[Tool]) -> Vec<&'static str> {
    let mut list: Vec<_> = missing.iter().map(|&(_, package)| package).collect();
    list.sort_unstable();
    list.dedup();
    list
}

fn approved(answer: &str) -> bool {
    matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

// Recheck the binaries, not just pacman's exit status: an installed package
// still cannot fix a customized PATH, a broken executable, or CLANG_BIN.
pub(super) fn ensure(components: &[Component]) -> Result<()> {
    if !cfg!(target_os = "linux")
        || !(needs_docker(components)
            || components
                .iter()
                .any(|c| matches!(c, Component::Crosvm | Component::Edk2 | Component::Loaders | Component::KernelSeed)))
        || !fs::read_to_string("/etc/os-release")
            .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
            .is_ok_and(|release| is_arch(&release))
    {
        return Ok(());
    }
    let path: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default()).collect();
    let docker_override = env::var_os("DOCKER").filter(|value| value != OsStr::new("docker"));
    let ready = || if needs_docker(components) { check_docker() } else { Ok(()) };
    let missing_now = || {
        missing_tools(
            components,
            |name| (name == "docker" && docker_override.is_some()) || on_path(&path, name),
            !components.contains(&Component::Loaders) || firmware::clang_dir().is_ok(),
            env::var_os("CLANG_BIN").is_some(),
            |name| is_executable(&Path::new("/usr/bin").join(name)),
        )
    };
    let missing = missing_now()?;
    if missing.is_empty() {
        return ready();
    }
    let names = packages(&missing);
    let command = format!("sudo pacman -S --needed {}", names.join(" "));
    let tools = |entries: &[Tool]| entries.iter().map(|&(tool, _)| tool).collect::<Vec<_>>().join(", ");
    let reason = format!("missing Gunyah build tools: {}", tools(&missing));
    if env::var_os("CI").is_some()
        || !io::stdin().is_terminal()
        || !io::stderr().is_terminal()
        || !is_executable(Path::new(PACMAN))
        || !is_executable(Path::new(SUDO))
    {
        return Err(format!("{reason}; install first: {command}"));
    }
    eprint!("Gunyah: {reason}\nInstall missing packages with `{command}`? [y/N] ");
    io::stderr().flush().map_err(|e| format!("write dependency prompt: {e}"))?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer).map_err(|e| format!("read dependency confirmation: {e}"))?;
    if !approved(&answer) {
        return Err(format!("dependency installation declined; to install manually: {command}"));
    }
    eprintln!("Gunyah: installing missing dependencies via pacman: {}", names.join(", "));
    let status = Command::new(SUDO)
        .args([PACMAN, "-S", "--needed"])
        .args(&names)
        .status()
        .map_err(|e| format!("could not run {command}: {e}"))?;
    if !status.success() {
        return Err(format!("{command} failed ({status}); build not started"));
    }
    let remaining = missing_now()?;
    if !remaining.is_empty() {
        return Err(format!(
            "after pacman, still missing Gunyah tools: {}; check PATH or CLANG_BIN",
            tools(&remaining)
        ));
    }
    ready()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_preflight_batches_only_missing_packages() {
        let missing = missing_tools(&[Component::Edk2], |tool| tool == "nasm", false, false, |_| false).unwrap();
        assert_eq!(packages(&missing), ["aarch64-linux-gnu-gcc", "acpica"]);
        let modules = [Component::HostMods, Component::Hugepage];
        assert_eq!(packages(&missing_tools(&modules, |_| false, false, false, |_| false).unwrap()), ["docker"]);
        assert_eq!(
            packages(&missing_tools(&[Component::Crosvm], |_| false, false, false, |_| false).unwrap()),
            ["meson", "ninja", "pkgconf"]
        );
        assert!(missing_tools(&[Component::Stage], |_| false, false, false, |_| false).unwrap().is_empty());
    }

    #[test]
    fn loader_and_seed_deduplicate_llvm_and_honor_custom_toolchain() {
        let guest = [Component::Loaders, Component::KernelSeed];
        let missing = missing_tools(
            &guest,
            |tool| tool != "dsymutil" && tool != "llvm-dsymutil",
            false,
            false,
            |tool| tool == "clang",
        )
        .unwrap();
        assert_eq!(packages(&missing), ["lld", "llvm"]);
        assert!(missing_tools(&[Component::Loaders], |_| false, true, true, |_| false).unwrap().is_empty());
        assert!(missing_tools(&[Component::Loaders], |_| false, false, true, |_| false).is_err());
    }

    #[test]
    fn only_arch_like_systems_and_explicit_yes_are_supported() {
        assert!(is_arch("ID=arch"));
        assert!(is_arch("ID=manjaro\nID_LIKE=\"arch linux\""));
        assert!(is_arch("ID=cachyos"));
        assert!(!is_arch("ID=ubuntu\nID_LIKE=debian"));
        assert!(!is_arch("NAME=Arch Linux\nID=archless"));
        for answer in ["", "\n", "no", "y maybe", "yes; anything"] {
            assert!(!approved(answer));
        }
        assert!(approved("Y\n"));
        assert!(approved("yes\n"));
    }
}
