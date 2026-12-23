// SPDX-License-Identifier: Apache-2.0
//! `oneios-tool build gunyah`: the Galaxy S25 Gunyah runtime's host side and boot disk.
//!
//! Ported from Cris's build scripts (crisazas/OneOS branch `ios`, 732c97e, Apache-2.0: ios/crosvm/build.sh,
//! ios/scripts/build-{edk2-gunyah,uefi-loaders,efi-disk,host-mods,gh-hugepage,oneios}.sh, build-root-policies.py and
//! patch-adt-trustcache.py). The pinned projects keep their own build systems (cargo, make, meson, edk2's `build`,
//! UniXNU's package/build.sh, the Android DDK container). This module fetches them at their pins, applies OneiOS's
//! patches, runs them and checks what they make.
//!
//!   host       crosvm, edk2, host-mods and hugepage: the files `build package --with-gunyah` puts in lib/gunyah
//!   crosvm     Droid-VM/crosvm (Gunyah, virtio-mmio, KMS display) for aarch64-linux-android, from source
//!   edk2       the UEFI firmware crosvm boots (Droid-VM/edk2-gunyah)
//!   host-mods  the three GKI 6.6 host modules (gunyah_host_mod) in the pinned Android DDK container
//!   hugepage   the gh-hugepage-reserve KernelSU module (the guest's memory pool)
//!   loaders    UniXNU.efi (external/Droid-VM-UniXNU, the kernel's pin) and DarwinBoot.efi
//!   policies   the owner key and the verified root of os.img, systemos.img and app.img
//!   adt        kernel.kc.adt (UniXNU-droidvm's generator, the iPhone 15 Pro identity) and the merged trust cache
//!   disk       droidvm-disk.img: the FAT boot disk with the loaders, the kernel collection and its payloads
//!   stage      the images and the boot disk onto the phone (/data/local/tmp/oneos-ios), over adb
//!
//! Outputs are under out/gunyah. The kernel (kernel/build-native-vm.sh), its prelink, the image set
//! (`build image --vm-backend gunyah`) and the GPU add-on (`build guest metal`) are OneiOS's own commands:
//! docs/gunyah.md section 9 gives the order.

#[cfg(any(target_os = "linux", target_os = "android"))]
mod adt;
mod crosvm;
mod deps;
mod disk;
pub(crate) mod firmware;
pub(crate) mod ios_builds;
mod modules;
mod policies;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod prepare;
#[cfg(any(target_os = "linux", target_os = "android"))]
mod says;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) mod seed;
mod stage;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use oneios_common::job;
use sha2::{Digest, Sha256};

pub(crate) type Result<T> = std::result::Result<T, String>;

const USAGE: &str = "usage: oneios-tool build gunyah [--build BUILD] [--images DIR] [--kernel-kc FILE] [--addon FILE]
                                [--serial SERIAL] [--data-gb N] [--force] COMPONENT...
  COMPONENT: host (crosvm edk2 host-mods hugepage), crosvm, edk2, host-mods, hugepage, loaders, policies, adt, disk,
             stage, kernel-seed, guest-kit (loaders kernel-seed), all (host loaders policies adt disk)
  oneios-tool build gunyah prepare --runtime DIR [--images DIR] [--source IPSW] [--stage DIR]
  --build      the iOS build: 24C69 (27.3, the default), 24B156 (27.2.1) or 24A446 (27.0.1); kernel-seed without it makes all
  --images     the image set (out/image-gunyah/BUILD): os.img, systemos.img, app.img, data.seed, manifest.json, trust/
  --kernel-kc  the prelinked native-VM kernel (out/kernel-native-vm/BUILD/kernel.kc)
  --addon      the GPU boot add-on of `build guest` (out/guest-BUILD/kernel.kc.gpuaddon), optional
  stage only: --serial, --data-gb (16), --force (push even when the phone's copy matches)
Outputs: out/gunyah/{host,efi,verified-root}, out/gunyah/droidvm-disk.img. docs/gunyah.md section 9.";

pub(crate) use ios_builds::{ios_build, IosBuild, BUILDS};

/// The Rust release crosvm's pin builds with (Cris's RUST_VERSION).
pub(crate) const CROSVM_RUST: &str = "1.85.1";
/// The Android API level of the host binaries.
pub(crate) const ANDROID_API: &str = "30";

/// One pinned source: where it comes from, the branch or tag that holds the commit, and the commit.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pin {
    pub name: &'static str,
    pub url: &'static str,
    pub branch: &'static str,
    pub commit: &'static str,
}

/// Cris's VERSIONS.env (732c97e). Distinct names: external/ already has other pins of crosvm, virglrenderer and
/// gunyah_host_mod for the hosted runtime (scripts/setup/get-references.sh).
pub(crate) const PINS: &[Pin] = &[
    Pin {
        name: "crosvm",
        url: "https://github.com/Droid-VM/crosvm.git",
        branch: "wip/virtio-mmio",
        commit: "da647254c2a9c6458ac2f5e0d15fb4c33c6333a8",
    },
    Pin {
        name: "virglrenderer",
        url: "https://github.com/Droid-VM/virglrenderer.git",
        branch: "wip/winvpu",
        commit: "b6c49d3c77f903624a7be33fa4243f5049881857",
    },
    Pin {
        name: "virtio-media",
        url: "https://github.com/Droid-VM/virtio-media.git",
        branch: "wip/hackintosh",
        commit: "3fe8fb594f5761c4d70d0f05781af23f42b47698",
    },
    Pin {
        name: "v4l2r",
        url: "https://github.com/Droid-VM/v4l2r.git",
        branch: "android16-qpr2-release",
        commit: "1f2bbec61f0b09955f0610478ccaa356b7a6ecac",
    },
    Pin {
        name: "minijail",
        url: "https://github.com/google/minijail.git",
        branch: "",
        commit: "934703683e7f9e3ae9473c73088a5c4c048f91ab",
    },
    Pin {
        name: "libcap",
        url: "https://git.kernel.org/pub/scm/libs/libcap/libcap.git",
        branch: "libcap-2.75",
        commit: "f02e46a44a268f6ea17c95673ecdced31f1188a4",
    },
    Pin {
        name: "libvncserver",
        url: "https://github.com/Droid-VM/libvncserver.git",
        branch: "droidvm",
        commit: "082e869d0e6e2441b810fc9877bce1acd30f9393",
    },
    Pin {
        name: "libepoxy",
        url: "https://github.com/anholt/libepoxy.git",
        branch: "1.5.10",
        commit: "c84bc9459357a40e46e2fec0408d04fbdde2c973",
    },
    Pin {
        name: "edk2-gunyah",
        url: "https://github.com/Droid-VM/edk2-gunyah.git",
        branch: "droidvm",
        commit: "90c4d52c7d11485318bbb4fb9291a15ea1550ab2",
    },
    Pin {
        name: "Mu_Basecore",
        url: "https://github.com/microsoft/mu_basecore.git",
        branch: "release/202608",
        commit: "3138bde671e56f2c5ab3708ad05d1fa42ea7dbaf",
    },
    Pin {
        name: "DarwinBoot",
        url: "https://github.com/Droid-VM/DarwinBoot.git",
        branch: "",
        commit: "c936dc6d7b85eff9ad08dd5467ff44cb11d8440a",
    },
    Pin {
        name: "gunyah_host_mod",
        url: "https://github.com/Droid-VM/gunyah_host_mod.git",
        branch: "",
        commit: "623f8e740ab122c55afd28b51ad9f7b67198823a",
    },
    Pin {
        name: "gh-hugepage-reserve",
        url: "https://github.com/Droid-VM/gh-hugepage-reserve.git",
        branch: "",
        commit: "00c8a0322aa6fb25593e00352af2764be5317d7e",
    },
];
/// edk2-gunyah's edk2 submodule at its pin.
pub(crate) const EDK2_SUBMODULE: &str = "b7a715f7c03c45c6b4575bf88596bfd79658b8ce";
/// One Android kernel branch the host modules are built for, and its pinned Android DDK container.
pub(crate) struct Ddk {
    /// The branch, as `uname -r` starts and as the session script names the modules.
    pub(crate) gki: &'static str,
    pub(crate) kmi: &'static str,
    pub(crate) image: &'static str,
}

/// 6.6 is the Galaxy S25's (Cris's GH_HUGEPAGE_KMI and DDK_IMAGE_DIGEST). 6.1 and 6.12 are built from the same pinned
/// sources and were not booted.
pub(crate) const DDKS: [Ddk; 3] = [
    Ddk {
        gki: "6.6",
        kmi: "android15-6.6",
        image: "ghcr.io/ylarod/ddk-min:android15-6.6@sha256:51159bc935c75a282fc65bc87e02f16bd098d1cdf55dc558c4fdd0fcf7a132e2",
    },
    Ddk {
        gki: "6.1",
        kmi: "android14-6.1",
        image: "ghcr.io/ylarod/ddk-min:android14-6.1@sha256:1dd6ac340b627a90a4031d6d0df6b129d8cc949b139fb56032c898f023d3d5d3",
    },
    Ddk {
        gki: "6.12",
        kmi: "android16-6.12",
        image: "ghcr.io/ylarod/ddk-min:android16-6.12@sha256:fd3ec5cc71d7f2716212e9df8d5674a9afe68fb769282fcac87b83f207f949ee",
    },
];

pub(crate) fn pin(name: &str) -> Pin {
    *PINS.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no Gunyah pin {name}"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Component {
    Crosvm,
    Edk2,
    HostMods,
    Hugepage,
    Loaders,
    KernelSeed,
    Policies,
    Adt,
    Disk,
    Stage,
}

fn components(word: &str) -> Option<&'static [Component]> {
    use Component::*;
    Some(match word {
        "host" => &[Crosvm, Edk2, HostMods, Hugepage],
        "guest-kit" => &[Loaders, KernelSeed],
        "all" => &[Crosvm, Edk2, HostMods, Hugepage, Loaders, Policies, Adt, Disk],
        "crosvm" => &[Crosvm],
        "edk2" => &[Edk2],
        "host-mods" => &[HostMods],
        "hugepage" => &[Hugepage],
        "loaders" => &[Loaders],
        "kernel-seed" => &[KernelSeed],
        "policies" => &[Policies],
        "adt" => &[Adt],
        "disk" => &[Disk],
        "stage" => &[Stage],
        _ => return None,
    })
}

/// What every component reads: the checkout, out/gunyah and the inputs the options name.
pub(crate) struct Ctx {
    pub root: PathBuf,
    pub out: PathBuf,
    pub build: String,
    /// What `kernel-seed` makes: the build asked for, or every one.
    pub seeds: Vec<&'static IosBuild>,
    pub images: PathBuf,
    pub kernel_kc: PathBuf,
    pub addon: PathBuf,
    pub serial: Option<String>,
    pub data_gb: u32,
    pub force: bool,
    pub jobs: usize,
}

impl Ctx {
    /// out/gunyah/host: crosvm, edk2-gunyah.fd, mods/*.ko, ksu/gh-hugepage-reserve (`build package --with-gunyah`).
    pub fn host(&self) -> PathBuf {
        self.out.join("host")
    }
    pub fn efi(&self) -> PathBuf {
        self.out.join("efi")
    }
    pub fn verified_root(&self) -> PathBuf {
        self.out.join("verified-root")
    }
    pub fn disk(&self) -> PathBuf {
        self.out.join("droidvm-disk.img")
    }
    /// The build folder of one component.
    pub fn work(&self, name: &str) -> PathBuf {
        self.out.join("build").join(name)
    }
    pub fn log(&self, name: &str) -> PathBuf {
        self.out.join("logs").join(format!("{name}.log"))
    }
    /// A source tree of the kernel's pins (kernel/fetch.sh): external/NAME.
    pub fn external(&self, name: &str) -> Result<PathBuf> {
        let dir = self.root.join("external").join(name);
        if dir.is_dir() {
            Ok(dir)
        } else {
            Err(format!("no external/{name} (kernel/fetch.sh fetches the kernel's pins)"))
        }
    }

    /// The pinned source NAME in out/gunyah/src, at its commit, with `patches` (a folder of runtime/gunyah/patches)
    /// applied. A tree whose commit and patches are those of the last run is used as it is; otherwise it is reset
    /// to the pin first, so a removed patch does not stay applied.
    pub fn source(&self, name: &str, patches: &[&str]) -> Result<PathBuf> {
        let pin = pin(name);
        let dir = self.out.join("src").join(name);
        fetch(&pin, &dir, &self.log(&format!("fetch-{name}")))?;
        let files = patch_files(&self.root, patches)?;
        let stamp = self.out.join("src").join(format!(".{name}.patches"));
        let want = patch_signature(pin.commit, &files)?;
        if fs::read_to_string(&stamp).ok().as_deref() == Some(want.as_str()) {
            return Ok(dir);
        }
        let _ = fs::remove_file(&stamp);
        git(&dir, &["checkout", "-q", "-f", "--detach", pin.commit])?;
        git(&dir, &["clean", "-q", "-f", "-d"])?;
        for file in &files {
            job::step(&format!("{name}: {}", file.file_name().unwrap_or_default().to_string_lossy()));
            apply_patch(&dir, file)?;
        }
        fs::write(&stamp, &want).map_err(|e| format!("{}: {e}", stamp.display()))?;
        Ok(dir)
    }
}

/// `git -C DIR ARGS`, quiet unless it fails.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<()> {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().map_err(|e| format!("git: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("git -C {} {}: {}", dir.display(), args.join(" "), String::from_utf8_lossy(&out.stderr).trim()))
    }
}

pub(crate) fn git_head(dir: &Path) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(dir).args(["rev-parse", "HEAD"]).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// A shallow fetch of the pinned commit into DIR (Cris's fetch_pinned): the commit itself, or the branch when the
/// server refuses a fetch by commit; the checkout must then be at the pin.
pub(crate) fn fetch(pin: &Pin, dir: &Path, log: &Path) -> Result<()> {
    if git_head(dir).as_deref() == Some(pin.commit) {
        return Ok(());
    }
    job::step(&format!("fetch {} {}", pin.name, &pin.commit[..12]));
    if !dir.join(".git").exists() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        git(dir, &["init", "-q"])?;
        git(dir, &["remote", "add", "origin", pin.url])?;
    }
    let by_commit = crate::build_ikernel::logged(
        Command::new("git").arg("-C").arg(dir).args(["fetch", "-q", "--depth", "1", "origin", pin.commit]),
        log,
        &format!("fetch {}", pin.name),
        |_| {},
    );
    if by_commit.is_err() && !pin.branch.is_empty() {
        crate::build_ikernel::logged(
            Command::new("git").arg("-C").arg(dir).args(["fetch", "-q", "--depth", "1", "origin", pin.branch]),
            log,
            &format!("fetch {} {}", pin.name, pin.branch),
            |_| {},
        )?;
    } else {
        by_commit?;
    }
    git(dir, &["checkout", "-q", "-f", "--detach", pin.commit])
        .or_else(|_| git(dir, &["checkout", "-q", "-f", "--detach", "FETCH_HEAD"]))?;
    match git_head(dir) {
        Some(head) if head == pin.commit => Ok(()),
        head => Err(format!(
            "{}: at {} after the fetch, the pin is {} (branch {})",
            pin.name,
            head.unwrap_or_else(|| "nothing".into()),
            pin.commit,
            pin.branch
        )),
    }
}

/// The *.patch files of runtime/gunyah/patches/FOLDER for each folder, each folder's in name order.
pub(crate) fn patch_files(root: &Path, folders: &[&str]) -> Result<Vec<PathBuf>> {
    let mut all = Vec::new();
    for folder in folders {
        let dir = root.join("runtime/gunyah/patches").join(folder);
        let mut found: Vec<PathBuf> = fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(std::result::Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("patch"))
            .collect();
        found.sort();
        all.extend(found);
    }
    Ok(all)
}

/// What a prepared tree was made from: the commit, then each patch's name and SHA-256.
pub(crate) fn patch_signature(commit: &str, files: &[PathBuf]) -> Result<String> {
    let mut text = format!("{commit}\n");
    for file in files {
        let data = fs::read(file).map_err(|e| format!("{}: {e}", file.display()))?;
        text.push_str(&format!(
            "{:x}  {}\n",
            Sha256::digest(&data),
            file.file_name().unwrap_or_default().to_string_lossy()
        ));
    }
    Ok(text)
}

/// `patch -d DIR -tNp1 --no-backup-if-mismatch -s < FILE` (whitespace ignored: edk2 has CRLF files).
pub(crate) fn apply_patch(dir: &Path, file: &Path) -> Result<()> {
    let input = fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let out = Command::new("patch")
        .arg("-d")
        .arg(dir)
        .args(["-tNp1", "--no-backup-if-mismatch", "-s", "--ignore-whitespace"])
        .stdin(input)
        .output()
        .map_err(|e| format!("patch: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} does not apply to {}: {}{}",
            file.display(),
            dir.display(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ))
    }
}

pub(crate) fn checked(command: &mut Command, what: &str) -> Result<()> {
    let status = command
        .status()
        .map_err(|e| format!("{what}: could not start {}: {e}", command.get_program().to_string_lossy()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{what}: {status}"))
    }
}

pub(crate) fn copy(from: &Path, to: &Path) -> Result<()> {
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    fs::copy(from, to).map_err(|e| format!("copy {} to {}: {e}", from.display(), to.display()))?;
    Ok(())
}

pub(crate) fn need(path: &Path, hint: &str) -> Result<()> {
    if path.exists() {
        Ok(())
    } else {
        Err(format!("no {} ({hint})", path.display()))
    }
}

pub(crate) fn sha256_file(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buffer).map_err(|e| format!("{}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn workers() -> usize {
    if job::jobs_given() {
        job::jobs()
    } else {
        std::env::var("JOBS")
            .ok()
            .and_then(|n| n.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from))
    }
}

fn execute(ctx: &Ctx, component: Component) -> Result<()> {
    match component {
        Component::Crosvm => crosvm::build(ctx),
        Component::Edk2 => firmware::edk2(ctx),
        Component::HostMods => modules::host_mods(ctx),
        Component::Hugepage => modules::hugepage(ctx),
        Component::Loaders => firmware::loaders(ctx),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Component::KernelSeed => seed::build(ctx),
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        Component::KernelSeed => Err("build gunyah kernel-seed requires a Linux build host".to_owned()),
        Component::Policies => policies::build(ctx),
        #[cfg(any(target_os = "linux", target_os = "android"))]
        Component::Adt => adt::build(ctx),
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        Component::Adt => Err("build gunyah adt runs on Linux (the XNU loader's device-tree codec)".to_owned()),
        Component::Disk => firmware::disk(ctx),
        Component::Stage => stage::push(ctx),
    }
}

/// Only these groups are known to have disjoint source, build, and output
/// directories. Each child also has its own build-progress state.
fn build_independent(ctx: &Ctx, names: &[&str]) -> Result<()> {
    let tool = env::current_exe().map_err(|e| format!("locate oneios-tool: {e}"))?;
    use crate::build_progress::Mode;
    let progress = match crate::build_progress::mode() {
        Mode::Json => "json",
        Mode::Off => "off",
        Mode::Text | Mode::Bars => "text",
    };
    for wave in names.chunks(ctx.jobs) {
        let results = std::thread::scope(|scope| {
            wave.iter()
                .enumerate()
                .map(|(i, &name)| {
                    let tool = &tool;
                    scope.spawn(move || {
                        let jobs = (ctx.jobs / wave.len() + usize::from(i < ctx.jobs % wave.len())).to_string();
                        let mut command = Command::new(tool);
                        command
                            .current_dir(&ctx.root)
                            .args(["build", "--progress", progress, "gunyah", name, "--build", &ctx.build])
                            .arg("--images")
                            .arg(&ctx.images)
                            .arg("--kernel-kc")
                            .arg(&ctx.kernel_kc)
                            .arg("--addon")
                            .arg(&ctx.addon)
                            .env("ONEIOS_GUNYAH_OUT", &ctx.out)
                            .env("JOBS", &jobs)
                            .env("CARGO_BUILD_JOBS", &jobs)
                            .env("RAYON_NUM_THREADS", &jobs);
                        if ctx.force {
                            command.arg("--force");
                        }
                        checked(&mut command, &format!("Gunyah {name}"))
                    })
                })
                .collect::<Vec<_>>()
                .into_iter()
                .map(|worker| worker.join().unwrap_or_else(|_| Err("Gunyah build worker panicked".into())))
                .collect::<Vec<_>>()
        });
        for result in results {
            result?;
        }
    }
    Ok(())
}

pub(crate) fn ensure_build_dependencies(host: bool, loaders: bool, seed: bool) -> Result<()> {
    let components: Vec<_> = [
        host.then_some(Component::Crosvm),
        host.then_some(Component::Edk2),
        host.then_some(Component::HostMods),
        loaders.then_some(Component::Loaders),
        seed.then_some(Component::KernelSeed),
    ]
    .into_iter()
    .flatten()
    .collect();
    deps::ensure(&components)
}

pub fn run(root: &Path, args: &[String]) -> i32 {
    let mut build = None;
    let (mut images, mut kernel_kc, mut addon) = (None, None, None);
    let (mut serial, mut data_gb, mut force) = (None, 16u32, false);
    let mut chosen: Vec<Component> = Vec::new();
    let mut words = args.iter();
    while let Some(word) = words.next() {
        let mut value = |name: &str| -> std::result::Result<String, i32> {
            words.next().cloned().ok_or_else(|| {
                eprintln!("build gunyah: {name} needs a value\n{USAGE}");
                2
            })
        };
        let parsed = match word.as_str() {
            "-h" | "--help" => {
                println!("{USAGE}");
                return 0;
            }
            "--build" => value("--build").map(|v| build = Some(v)),
            "--images" => value("--images").map(|v| images = Some(PathBuf::from(v))),
            "--kernel-kc" => value("--kernel-kc").map(|v| kernel_kc = Some(PathBuf::from(v))),
            "--addon" => value("--addon").map(|v| addon = Some(PathBuf::from(v))),
            "--serial" => value("--serial").map(|v| serial = Some(v)),
            "--data-gb" => match value("--data-gb").map(|v| v.parse::<u32>()) {
                Ok(Ok(n)) if n > 0 => {
                    data_gb = n;
                    Ok(())
                }
                Ok(_) => {
                    eprintln!("build gunyah: --data-gb needs a whole number of GiB");
                    Err(2)
                }
                Err(code) => Err(code),
            },
            "--force" => {
                force = true;
                Ok(())
            }
            other => match components(other) {
                Some(list) => {
                    for c in list {
                        if !chosen.contains(c) {
                            chosen.push(*c);
                        }
                    }
                    Ok(())
                }
                None => {
                    eprintln!("build gunyah: unknown component or option {other}\n{USAGE}");
                    Err(2)
                }
            },
        };
        if let Err(code) = parsed {
            return code;
        }
    }
    if chosen.is_empty() {
        eprintln!("{USAGE}");
        return 2;
    }
    let seeds = match build.as_deref().map(ios_build) {
        Some(Some(one)) => vec![one],
        _ => BUILDS.iter().filter(|b| b.kit).collect(),
    };
    let build = build.unwrap_or_else(|| ios_builds::default_build().id.to_owned());
    if build.len() < 5 || !build.chars().all(|c| c.is_ascii_alphanumeric()) {
        eprintln!("build gunyah: --build {build}: not an iOS build");
        return 2;
    }
    if let Err(error) = deps::ensure(&chosen) {
        eprintln!("build gunyah: {error}");
        return 1;
    }
    let out = env::var_os("ONEIOS_GUNYAH_OUT").map(PathBuf::from).unwrap_or_else(|| root.join("out/gunyah"));
    let ctx = Ctx {
        root: root.to_path_buf(),
        images: images.unwrap_or_else(|| root.join("out/image-gunyah").join(&build)),
        kernel_kc: kernel_kc.unwrap_or_else(|| root.join("out/kernel-native-vm").join(&build).join("kernel.kc")),
        addon: addon.unwrap_or_else(|| root.join("out").join(format!("guest-{build}")).join("kernel.kc.gpuaddon")),
        build,
        seeds,
        out,
        serial,
        data_gb,
        force,
        jobs: workers(),
    };
    if ctx.jobs > 1 && args.first().is_some_and(|arg| arg == "host") && chosen == components("host").unwrap() {
        return match build_independent(&ctx, &["crosvm", "edk2", "host-mods", "hugepage"]) {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("build gunyah: {error}");
                1
            }
        };
    }
    for component in chosen {
        if let Err(error) = execute(&ctx, component) {
            eprintln!("build gunyah: {error}");
            return 1;
        }
    }
    0
}

pub(crate) fn prepare(args: &[String]) -> i32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let result = prepare::run(args);
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let result: Result<()> = Err({
        let _ = args;
        "build gunyah prepare requires Android or Linux".to_owned()
    });
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("gunyah prepare failed: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pin_is_a_full_commit_with_a_unique_name() {
        for (i, p) in PINS.iter().enumerate() {
            assert_eq!(p.commit.len(), 40, "{}", p.name);
            assert!(p.commit.bytes().all(|b| b.is_ascii_hexdigit()), "{}", p.name);
            assert!(p.url.starts_with("https://"), "{}", p.name);
            assert!(PINS[i + 1..].iter().all(|q| q.name != p.name), "{}", p.name);
        }
    }

    #[test]
    fn host_and_all_expand_in_build_order() {
        use Component::*;
        assert_eq!(components("host").unwrap(), &[Crosvm, Edk2, HostMods, Hugepage]);
        assert!(components("all").unwrap().ends_with(&[Loaders, Policies, Adt, Disk]));
        assert!(!components("all").unwrap().contains(&Stage), "all never touches the phone");
        assert!(components("python").is_none());
    }

    #[test]
    fn the_patch_signature_changes_with_a_patch() {
        let dir = std::env::temp_dir().join(format!("gunyah-sig-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let a = dir.join("0001-a.patch");
        fs::write(&a, "one").unwrap();
        let first = patch_signature("c0ffee", std::slice::from_ref(&a)).unwrap();
        fs::write(&a, "two").unwrap();
        assert_ne!(first, patch_signature("c0ffee", std::slice::from_ref(&a)).unwrap());
        assert_ne!(first, patch_signature("decaf", &[]).unwrap());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_checked_in_patch_folders_exist() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        for folder in ["crosvm", "virglrenderer", "v4l2r", "minijail", "edk2", "darwinboot", "host-mods"] {
            let files = patch_files(&root, &[folder]).unwrap();
            assert!(!files.is_empty(), "runtime/gunyah/patches/{folder} has no patches");
        }
    }
}
