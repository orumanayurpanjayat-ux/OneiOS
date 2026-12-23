# Native XNU Kernel + Project Treble VM Acceleration (`/dev/kvm` Primary, `/dev/gunyah` Workaround)

> **Status:** `/dev/kvm` and `bin/oneios-gunyah` remain **host-tested only**. The `/dev/gunyah` native-EL1 XNU path
> (`24A446`, `oneios_defconfig` without `CONFIG_XNU_HOSTED=y`) has been **booted on a real phone** on a
> locked-bootloader Galaxy S25 (`SM-S931B`, `SM8750`, GKI `6.6.127`) via `Droid-VM/crosvm` to Home Screen at 120 Hz
> with Adreno 830 Metal 3D, 8-core CLPC, 6.5 GB 2 MiB hugepages, and clean in-place return to One UI (see
> [s25.md](s25.md) "Base S25 (`SM-S931B`): Native-EL1 Gunyah bring-up (2026-12-13)").
> **Galaxy S24 Ultra default is unchanged:** `vm-backend=xnuhost` remains the default, `oneios-tool build image PROFILE`
> without `--vm-backend` is byte-for-byte unchanged, and `kernel/build-hosted.sh` / `oneios_hosted_defconfig` are
> untouched. `xnuhost`'s `switches:` log line is byte-for-byte unchanged (`line: false` on all VM backend switches).

This document describes OneiOS's opt-in **native-EL1 virtio XNU + Project Treble VM acceleration** path for unlocked
Android devices:

- **Primary generic path (most unlocked Android phones):** a single **non-hosted, native-EL1 virtio XNU kernel**
  (`kernel/build-native-vm.sh`, `oneios_defconfig`, **without** `CONFIG_XNU_HOSTED=y`) running under **`/dev/kvm`
  (`--hypervisor kvm`, `vm-backend=kvm` or `auto`)** — **no Gunyah and no out-of-tree Qualcomm `.ko` modules needed** —
  bridged to standard Android vendor HALs via **Project Treble (`hw-backend=auto|treble`)**.
- **Qualcomm / Samsung unlocked workaround:** the same native-EL1 virtio XNU kernel + Format 1 image set running under
  **`/dev/gunyah` (`--hypervisor gunyah`, `vm-backend=gunyah` or `auto`)** on unlocked Snapdragon devices where Qualcomm
  exposes Gunyah instead of `/dev/kvm` (with `gunyah_host_share` and 2 MiB hugepage/CMA tradeoffs).
- **Locked-bootloader / temp-root Galaxy S24 Ultra default:** hosted **`xnuhost`** (`vm-backend=xnuhost`, untouched
  default; stock locked S24 Ultra firmware refuses unsigned Gunyah VMs with `VM_AUTH_IMAGE` error 6).

---

## 1. Execution paths compared

In OneiOS's standard hosted mode (`vm-backend=xnuhost`, see [architecture.md](architecture.md) and [booter.md](booter.md)),
XNU runs as an ordinary Linux process on One UI's kernel:

- Every iOS system call and Mach trap is intercepted via seccomp in a task process and handed to a vCPU thread (~**70 µs**
  per syscall round trip).
- Every hosted page fault / pmap update crosses the `task_map` / userfaultfd boundary (~**30 µs** per page fault).
- That is roughly **20–30× slower** than hardware EL1 execution on an iPhone for trap-heavy and fault-heavy workloads
  (app launch, `dyld`, `SpringBoard` transitions, CoreAnimation IPC).

Under a hardware hypervisor (**KVM** on most unlocked Android devices, or **Gunyah** on unlocked Snapdragon devices
without KVM), a single native-EL1 virtio XNU kernel runs directly in EL1 with hardware Stage-1 and Stage-2 MMU
translation:

- iOS syscalls, Mach traps, and page faults stay inside guest EL1/EL0 hardware exception paths — no seccomp trap relay,
  no per-iOS-task Linux process, and no `XNU_HOSTED` pmap/userfaultfd layer.
- Guest devices reuse the Droid-VM virtio-mmio stack (`virtio-gpu`, `virtio-blk`, `virtio-input`, `virtio-snd`,
  `virtio-net`, `virtio-media`), bridged on the Android host through **Project Treble** interfaces (`hw-backend=auto|treble`).

| Path | Target devices | Kernel build | Hypervisor / runner | Host HAL bridge | `vm-backend` | Status |
|---|---|---|---|---|---|---|
| **Primary native VM (`/dev/kvm`)** | Most unlocked Android phones (AOSP / MediaTek / Exynos / Pixel / KVM-enabled Snapdragon) | `kernel/build-native-vm.sh` (`oneios_defconfig`, no `CONFIG_XNU_HOSTED=y`) | `/dev/kvm` via `crosvm` (`--hypervisor kvm`, no Gunyah needed) | Project Treble (`hw-backend=auto\|treble`) | `kvm` or `auto` | **Host-tested only — not yet booted on a phone** |
| **Qualcomm / Samsung Gunyah path (`/dev/gunyah`)** | Permissive / unlocked Snapdragon devices exposing `/dev/gunyah` instead of `/dev/kvm` (including locked-bootloader SM8750 Galaxy S25 `SM-S931B` on GKI 6.6) | `kernel/build-native-vm.sh` (`oneios_defconfig`, no `CONFIG_XNU_HOSTED=y`) | `/dev/gunyah` via `crosvm` (`--hypervisor gunyah`) + out-of-tree GPL-2.0 `.ko` modules | Project Treble or direct SDE KMS + `evdev` | `gunyah` or `auto` | **Phone-verified on `SM-S931B` (`crosvm` + `24A446`, 120 Hz Metal 3D, 6.5 GB); `bin/oneios-gunyah` host-tested only** |
| **Locked-bootloader / temp-root default (`xnuhost`)** | Galaxy S24 Ultra (`SM-S928*`, locked bootloader, KernelSU) and any host without `/dev/kvm` or unsigned Gunyah | `kernel/build-hosted.sh` (`oneios_hosted_defconfig`, `CONFIG_XNU_HOSTED=y`) | Hosted Linux process (`bin/xnuhost`, no hypervisor) | `samsung` (S24 Ultra default) or `treble` | `xnuhost` (**default**) | Active S24 Ultra default |

---

## 2. Primary generic path: `/dev/kvm` + Project Treble (most unlocked Android phones)

On most unlocked Android phones (with kernel KVM enabled and `/dev/kvm` accessible to root), **no Gunyah and no
out-of-tree Qualcomm kernel modules are needed**:

1. **Hypervisor:** `/dev/kvm` driven by `crosvm` with `--hypervisor kvm` (or `--hypervisor auto`, which prefers KVM
   before Gunyah).
2. **Kernel:** the non-hosted, native-EL1 virtio XNU kernel built by `kernel/build-native-vm.sh` (`oneios_defconfig`,
   without `CONFIG_XNU_HOSTED=y`), prelinked into `kernel.kc`.
3. **Image set:** standard Format 1 image set ([image-format.md](image-format.md)) built with
   `oneios-tool build image PROFILE --vm-backend kvm --kernel-kc FILE` (or `--vm-backend auto`), which checks that the
   kernel is not a hosted `oneios_hosted_defconfig` build and writes `vm-backend=kvm` (or `auto`) + `hw-backend=auto`
   into `overlay/userland/xnuhost.conf`.
4. **Host bridges:** Project Treble standard interfaces (`hw-backend=auto|treble`: AIDL HALs via `servicemanager`,
   capability-discovered evdev, standard sysfs classes; see [architecture.md](architecture.md) and [hardware.md](hardware.md) 7e).

---

## 3. Galaxy S24 Ultra (`SM8650`) locked-bootloader reality

Although stock Galaxy S24 Ultra (`SM-S928B`, SM8650, GKI 6.1) exposes `/dev/gunyah` (`gunyah_loader`, `gh_rm_drv`), a
real probe recorded in [agents.md](agents.md) (2026-11-10, `tools/gunyah/README.md` survey) proved that unsigned guest
VMs cannot start on locked S24 Ultra firmware:

- **QTVM image authentication refusal:** attempting to launch in the OEM QTVM slot (`vmid 49`, `pas-id 34`) fails in
  Qualcomm's Resource Manager with **`VM_AUTH_IMAGE` (`0x5600000a`), error 6** — unsigned guest images are rejected by
  firmware policy.
- **Non-QTVM `VM_START` and LEND refusals:** non-QTVM `VM_START` calls are refused, and a memory-LEND launch path
  panicked and reset the device.
- **SM8650 GKI 6.1 kernel bugs:** stock SM8650 6.1 kernels also hit `gunyah_kvcalloc` and SCM VMID allocation bugs that
  require out-of-tree kernel fixes on unlocked kernels.

Because OneiOS's home target is a locked-bootloader Galaxy S24 Ultra running One UI beside iOS, **`xnuhost` remains the
unconditional default (`vm-backend=xnuhost`)**.

---

## 4. Qualcomm / Samsung unlocked workaround (`/dev/gunyah` prerequisites and tradeoffs)

On an unlocked or permissive Snapdragon device where Qualcomm exposes `/dev/gunyah` instead of `/dev/kvm` (for example,
an unlocked SM8750 device or a custom-kernel SM8650 build where unsigned Gunyah guests are permitted), running
`vm-backend=gunyah` (`--hypervisor gunyah`) requires:

1. **Hypervisor device:** `/dev/gunyah` present and accessible to root with unsigned guest launch permitted by firmware.
2. **`crosvm` binary:** an arm64 Android `crosvm` built with Gunyah + Droid-VM virtio-gpu (`drm2kgsl`) support, either
   auto-discovered on the host or pointed to explicitly via `gunyah-crosvm=/path/to/crosvm`.
3. **Out-of-tree GPL-2.0 host kernel modules (supplied separately by the device owner):**
   - `gunyah_host_share` (Gunyah host memory sharing),
   - `gunyah_kvcalloc` (SM8650 large-table allocation workaround),
   - `gh_unmovable` (unmovable Gunyah CMA/guest pages),
   - `udmabuf` (on GKI 6.1 kernels that do not build `CONFIG_UDMABUF=y` in; stock S24 Ultra already has `/dev/udmabuf`).
   - These kernel modules are GPL-2.0 (see [references.md](references.md), `Droid-VM/gunyah_host_mod`). For the
     Galaxy S25, `oneios-tool build package --with-gunyah` puts them in the runtime package's `lib/gunyah`, beside crosvm.
4. **2 MiB hugepage / CMA pool vs One UI way-back cost:**
   - Gunyah requires contiguous guest memory backed by 2 MiB hugepages / CMA (`gunyah-mem-mib`).
   - Reserving a large hugepage pool removes that RAM from Android's reclaimable pool while active. `gunyah-mem-mib=0`
     (auto) bounds guest memory by available hugepages minus `ram-session-reserve` so One UI's return path (`surfaceflinger`,
     the composer, the fork's watcher, and `zygote` restart) keeps the headroom it needs.
   - As with `xnuhost`, the way back to One UI must always work: no grabbing side keys (`event0`, `event2`, `event4`),
     no realtime threads, stay in the session cgroup/namespace, and keep `ram-session-reserve` intact.

---

## 5. Building the native VM XNU kernel and Format 1 image set

### Step 1: Native-EL1 virtio XNU kernel (`kernel/build-native-vm.sh`)

`kernel/build-native-vm.sh` builds the non-hosted, native-EL1 virtio XNU kernel (`KERNEL_DEFCONFIG=oneios_defconfig`,
**without** `CONFIG_XNU_HOSTED=y`) into its own isolated output tree (`out/kernel-native-vm/`, never clobbering
`out/kernel/` or `out/kernel-hosted*`). It never touches `kernel/build-hosted.sh` or `oneios_hosted_defconfig`.

```sh
# Dry-run preflight: check host tools, verify oneios_defconfig has no CONFIG_XNU_HOSTED=y,
# and report external/UniXNU-droidvm Gunyah vCPU compat patch availability (builds nothing)
kernel/build-native-vm.sh --check

# Build the native-EL1 virtio XNU kernel in tmux
scripts/bg.sh kernel-native-vm kernel/build-native-vm.sh
# -> out/kernel-native-vm/builds/<build id>/{xnu.macho, xnu.macho.build.json, series.txt}
# -> linked as out/kernel-native-vm/current
```

#### Galaxy S25 Gunyah default (patches by Cris)

By default (`GUNYAH_OVERLAY=1`) the script builds for **iOS 27 on Gunyah on the Galaxy S25** (`SM-S931B`, `pa1q`), the
phone where [Cris](https://github.com/crisazas) booted it. It applies the Galaxy S25 patches by Cris from
`kernel/native-vm/gunyah/`, copied verbatim from the `ios` branch of `crisazas/OneOS` (Apache-2.0; the upstream parts
keep their own licenses, see `kernel/native-vm/gunyah/README.md`). The patches change files that the hosted kernel
also uses, so the script applies them only in a git worktree under `$KERNEL_OUT/src`, never in this checkout. Commit
first: uncommitted changes are not in the worktree.

- `oneios/0*.patch`: applied to the worktree (series, `board.toml`, defconfig, prelink pairs, drivers).
- `oneios/oneos-gunyah-*.patch`: copied into `kernel/device/patches/xnu-12377/` of the worktree.
- `armcpu/*.patch`: copied into `kernel/patches/armcpu/` of the worktree.
- `unixnu-droidvm/*.patch`: applied to the worktree's `external/UniXNU-droidvm` after `kernel/fetch.sh`.

`kernel/build-native-vm.sh --overlay-only` prepares the worktree and stops. CI runs it (`.github/workflows/gunyah.yml`)
on every change to the overlay, the native-VM build, the Gunyah crate or the switch.

**Gunyah is very experimental, buggy, and not recommended on most phones.** It is never selected automatically by default
on any phone; **iKernel** is the recommended default on supported iOS 27 phones, with **Hosted XNU** below it and
**Gunyah** last as an explicit opt-in in OneOS (Runtime engine -> Gunyah). OneOS shows a disclaimer once on every
phone before the first engine pick, guest setup, or switch: Gunyah was only tested on the base Galaxy S25 (`SM-S931B`),
may fail to reserve hugepages or boot, and may freeze or restart the phone. The switch prints the same warning in its
log on untested phones. What the session adapts to the phone:

| Part | Galaxy S25 | Another phone (not booted on any) |
|---|---|---|
| Host modules | GKI 6.6 | the build for its own kernel: 6.1, 6.6 or 6.12 (6.1 also gets `gunyah-kvcalloc`). Any other kernel is refused in the preflight, with One UI still running |
| SDE planes | single | split on the S25 Ultra and on a panel 1440 or more pixels wide |
| Touchscreen | `sec_touchscreen` | the same, else the first direct multitouch input device |
| CPU caps | `policy0` and `policy6`, in kHz | the same share of each cluster's own top speed |
| Battery guard | the `battery` thermal zone | the same, else the power supply's temperature. With neither, the session does not start |

**The phone probe.** Section 3 has the results on a locked Galaxy S24 Ultra: its firmware refused the VM, and a
memory-LEND launch reset the phone. So the switch, OneOS's engine picker, guest setup and the KernelSU boot module first
ask `oneios_gunyah.sh --check-device`, while One UI still runs. It only reads properties and its own record. It starts
no test VM, because that is what reset the phone.

| Probe result | Exit | When | `gunyah-force=1` |
|---|---|---|---|
| may try | 0 | anything not below, and always the Galaxy S25 (its bootloader is locked and it runs the VM) | |
| `firmware` | 3 | a Samsung SM8650 (`ro.soc.model`, or platform `pineapple`: Galaxy S24 series, Fold6, Flip6) unless `ro.boot.flash.locked=0` or `ro.boot.verifiedbootstate=orange` | no effect |
| `reset` | 4 | the phone restarted between the first host module and the VM's first sign of life | tries again |
| `refused` | 5 | crosvm reported `GH_VM_START failed` | tries again |

On a phone other than the Galaxy S25 the session writes `.gunyah-start` in the stage, and syncs it, before it loads the
first host module. The record becomes `ran` when iOS draws or the guest printed to its console, `refused` as above, and
goes away after any other failure. `reset` and `refused` hold until the phone's firmware changes. **The probe cannot
predict an untested phone's first start**: that one can still be refused or restart the phone, but it is not repeated. A
forced restart by the user during that first start counts as `reset`.

 `GUNYAH_OVERLAY=0` builds the plain native tree for `/dev/kvm`.

The switch takes `engine=gunyah` (from the app, or `engine=gunyah` in `xnuhost.conf`). It does not start xnuhost: after
its preflight it starts the runtime's Gunyah session, `runtime/scripts/oneios_gunyah.sh`, the same way as the KernelSU
boot module does. That session stops One UI, runs crosvm (`lib/gunyah/crosvm`) on `/dev/gunyah` through
`bin/oneios-gunyah` and owns the return to One UI. Before stopping One UI, the switch checks `/dev/gunyah` and
runs the session script's read-only `--check-stage`. It reports missing runtime files separately from missing or
empty guest files. The guest stage at `/data/local/tmp/oneos-ios` needs `droidvm-disk.img`, `os.img`,
`systemos.img`, `app.img` and `data.seed`. An absent `data.img` can be created at first launch. An existing invalid
disk is refused to protect guest data. Section 9 describes the Galaxy S25 build and staging commands.

On a base Galaxy S25, OneOS automatically selects Gunyah once those files are ready. Until then, it uses the
configured engine. An explicit Gunyah selection shows the missing file and staging command. Installing the runtime
tarball supplies the host components. A runtime with the guest setup kit can prepare its Gunyah guest on the phone.

Prelink the resulting `xnu.macho` into a native VM `kernel.kc` before building the image set (see [building.md](building.md)
section 3 and [kernel/prelink/README.md](../kernel/prelink/README.md)).

### Step 2: Format 1 image set with `--vm-backend` (`oneios-tool build image`)

`oneios-tool build image` supports `--vm-backend xnuhost|auto|kvm|gunyah` (default `xnuhost`, 100% unchanged when omitted):

```sh
P='profiles/ios-27.0.1-iPhone18,2.toml'

# Primary unlocked generic path (/dev/kvm + Project Treble hw-backend=auto)
scripts/bg.sh image oneios-tool build image "$P" --repo . --no-fetch \
  --vm-backend kvm \
  --kernel-kc out/kernel-native-vm/24A446/kernel.kc

# Auto-detect native VM backend (/dev/kvm, then /dev/gunyah, else xnuhost)
scripts/bg.sh image oneios-tool build image "$P" --repo . --no-fetch \
  --vm-backend auto \
  --kernel-kc out/kernel-native-vm/24A446/kernel.kc

# Unlocked Snapdragon Gunyah workaround (/dev/gunyah + Project Treble hw-backend=auto)
scripts/bg.sh image oneios-tool build image "$P" --repo . --no-fetch \
  --vm-backend gunyah \
  --kernel-kc out/kernel-native-vm/24A446/kernel.kc
```

When `--vm-backend` is `auto`, `kvm`, or `gunyah`:

- **Hosted-kernel mismatch guard:** the Rust builder inspects the sibling build record (`<kernel_dir>/xnu.macho.build.json`,
  `${kernel%.kc}.build.json`, or `${kernel}.build.json` and its `inputs.kernel.path` record if present). If the record
  is a hosted `oneios_hosted_defconfig` / `CONFIG_XNU_HOSTED=y` build, it refuses with a clear error pointing to
  `kernel/build-native-vm.sh`. Pass `--allow-hosted-kernel` only as an explicit testing escape hatch.
- **Session config in overlay:** the builder writes `vm-backend=<val>` and `hw-backend=auto` into
  `overlay/userland/xnuhost.conf` (safely preserving any other lines a hook wrote). Because `overlay/userland/xnuhost.conf`
  is excluded from `manifest.json` hashing ([image-format.md](image-format.md) section 3), it can still be overridden at
  runtime by `/data/local/tmp/oneios/config/xnuhost.conf` via `oneios-tool phone conf set`.

---

## 6. Switches (`xnuhost.conf` / `--set`)

All VM backend switches are registered in [runtime/switches/src/lib.rs](../runtime/switches/src/lib.rs) and validated by
[runtime/xnuhost/src/config.rs](../runtime/xnuhost/src/config.rs). Every switch has `line: false`, so `xnuhost`'s
`switches:` log line is unchanged at defaults and when modified.

| Key | Values | Default | Meaning | Phone |
|---|---|---|---|---|
| `vm-backend` | `xnuhost\|auto\|kvm\|gunyah` | `xnuhost` | `xnuhost`: hosted XNU process (default, required on locked S24 Ultra). `kvm`: primary native-EL1 VM path on unlocked Android phones via `/dev/kvm` + Project Treble (no Gunyah needed). `gunyah`: Qualcomm/Samsung unlocked workaround via `/dev/gunyah`. `auto`: probe `/dev/kvm` then `/dev/gunyah`, falling back to `xnuhost`. | Host-tested only (not booted) |
| `gunyah-mem-mib` | `0..=65536` | `0` | Guest RAM in MiB for the VM runner (`0` = auto-sized minus `ram-session-reserve`; bounded by available 2 MiB hugepages on Gunyah). | Host-tested only (not booted) |
| `gunyah-vcpus` | `0..=8` | `0` | Guest vCPU count for the VM runner (`0` = auto from host CPU topology). | Host-tested only (not booted) |
| `gunyah-crosvm` | path (< 512 bytes) | `""` (empty) | Optional explicit path to the `crosvm` binary; empty auto-discovers. | Host-tested only (not booted) |
| `gunyah-force` | `0\|1` | `0` | `1`: try again after a Gunyah start that was refused or restarted the phone, and bypass `oneios-gunyah run`'s host probe on an experimental unlocked kernel (may reset the phone). Locked Samsung SM8650 firmware stays blocked. `0`: respect probe verdict. | Host-tested only (not booted) |

Example fragment in `<stage>/config/xnuhost.conf` (or `overlay/userland/xnuhost.conf` written by `oneios-tool build image --vm-backend`):

```text
# Primary unlocked generic device (/dev/kvm + Project Treble)
vm-backend=kvm
hw-backend=auto

# Or Qualcomm/Samsung unlocked Gunyah workaround:
# vm-backend=gunyah
# hw-backend=auto
# gunyah-mem-mib=4096
# gunyah-vcpus=6
# gunyah-crosvm=/data/local/tmp/crosvm
# gunyah-force=0
```

---

## 7. Commands

### Probing and dry-run checks

```sh
# Read-only host capability probe via bridgectl (checks /dev/kvm, /dev/gunyah, hugepages, modules, crosvm)
bridgectl gunyah
bridgectl gunyah --json

# Standalone VM runner probe, preflight check, and dry-run command preview (starts no VM)
oneios-gunyah probe --json
oneios-gunyah check --hypervisor kvm      # primary unlocked generic path (/dev/kvm)
oneios-gunyah check --hypervisor gunyah   # unlocked Snapdragon workaround (/dev/gunyah)
oneios-gunyah check --hypervisor auto
oneios-gunyah --hypervisor kvm --dry-run
```

### Building `bin/oneios-gunyah`

See [building.md](building.md) section 4 for toolchain prerequisites (NDK 28.2, `aarch64-linux-android`):

```sh
# Full runtime build including dynamic bin/oneios-gunyah (requires runtime/gunyah/Cargo.toml)
runtime/build.sh --with-gunyah out/stage
# Equivalent environment toggle:
WITH_GUNYAH=1 runtime/build.sh out/stage

# Build only dynamic bin/oneios-gunyah (no external/virglrenderer required; default output out/gunyah)
runtime/build.sh gunyah
runtime/build.sh gunyah out/stage-gunyah
```

When `runtime/gunyah/Cargo.toml` is present, `oneios-tool build runtime STAGE` builds and stages dynamic `bin/oneios-gunyah` (linked against `libc.so` and `libdl.so` so `hw-bridge` can `dlopen` `/vendor/lib64/libagm.so`)
automatically; when it is absent, standard `runtime/build.sh STAGE` is unchanged and `--with-gunyah` / `gunyah` fails
clearly with exit 1.

### Packaging with `--with-gunyah`

See [releases.md](releases.md) for manifest and verification rules:

```sh
# Standard package (no gunyah_runner field when bin/oneios-gunyah is absent)
oneios-tool build package 0.1.0-dev

# Package requiring bin/oneios-gunyah (fails if not staged; records "gunyah_runner": "bin/oneios-gunyah")
oneios-tool build package --with-gunyah 0.1.0-dev

# Package with a prebuilt arm64 oneios-gunyah binary
GUNYAH_BIN=out/gunyah/bin/oneios-gunyah oneios-tool build package --with-gunyah 0.1.0-dev
```

When `bin/oneios-gunyah` is staged and executable, `oneios-tool package manifest` includes it in `files` (`0755`) and
adds `"gunyah_runner": "bin/oneios-gunyah"` to `runtime.json`. When absent, `"gunyah_runner"` is omitted so existing
manifests remain byte-for-byte backward-compatible. Standard `oneios-tool release` defaults are untouched.

Actual runner sessions record the runtime package version and the hypervisor selected by the launch plan at
startup and shutdown. A dry run only shows the plan. Retained telemetry uses `gunyah` when the runner chose Gunyah.
KVM is a separate hypervisor and remains uncategorized in the current telemetry schema.

---

## 8. Verification status

- **Phone-verified (`/dev/gunyah` native-EL1 XNU on Galaxy S25 `SM-S931B`, 2026-12-13):**
  - Locked-bootloader `SM-S931B` (`S931BXXUCDZIF`, SM8750, GKI `6.6.127`, Diabl0w RAM temp-root) booted native-EL1 iOS
    27.0.1 (`24A446`) via `Droid-VM/crosvm` (`--protected-vm-pseudo-unprotected`, `DROIDVM_SHIM_PARCEL_MB=1024`,
    `--virt-cpufreq-upstream`, `--kms-display`, `refresh-rate=120`) + `udmabuf msm_prime` (kCFI-checked) +
    `gh_hugepage_reserve` v11 to Lock Screen, Home Screen, Settings, and stock apps (`owner-staged-apps=1`) at
    `120..120 Hz (fixed)` with Adreno 830 Metal 3D (`2.5–4.5 ms/frame`), 6,528 MiB 2 MiB hugepages, direct `evdev`
    multitouch, and clean in-place return to One UI. See [s25.md](s25.md) and
    [`crisazas/OneOS`](https://github.com/crisazas/OneOS/tree/ios) (`ios` branch).
- **Host-tested only (`/dev/kvm` and `bin/oneios-gunyah`):**
  - Native VM kernel preflight and image-builder `--vm-backend` flag validation, hosted-kernel build-record refusal,
    `--allow-hosted-kernel` escape hatch, and `overlay/userland/xnuhost.conf` emission
    (`bash scripts/image/test-vm-backend.sh` and `kernel/build-native-vm.sh --check`).
  - Switch catalog + `xnuhost` config parsing, validation, error messages, precedence, and unchanged `switches:` line
    (`cargo test -p oneios-switches -p xnuhost --lib`).
  - `oneios-package` manifest emission with/without `bin/oneios-gunyah`, and `.ko` host modules packed
    (`cargo test -p oneios-package`).
  - `oneios-tool build package --with-gunyah` staging, `gunyah_runner` manifest field, default-absent manifest check, and
    `lib/gunyah` (crosvm and the host modules) (`runtime/package/test.sh`).
  - Static repository invariants (`.github/scripts/check-tracked-files.sh && .github/scripts/check-invariants.sh`).

---

## 9. The Galaxy S25 Gunyah runtime (by Cris)

[Cris (crisazas)](https://github.com/crisazas) booted iOS 27 (`24A446`) in native EL1 on a locked-bootloader Galaxy S25
(`SM-S931B`, `pa1q`) over Qualcomm's Gunyah, with no unlocked bootloader and no flashed partition. OneiOS carries his
stack as its Gunyah runtime, beside xnuhost and ikernel, under the Apache License 2.0
([CREDITS.md](../CREDITS.md) lists what came from where). Cris tested it on the base S25 only.

<p align="center">
  <img src="images/gunyah/lockscreen-s25-gunyah.jpg" alt="iOS 27 Lock Screen in native EL1 on a Galaxy S25" width="270" />
  &nbsp;&nbsp;
  <img src="images/gunyah/homescreen-s25-gunyah.jpg" alt="iOS 27 Home Screen in native EL1 on a Galaxy S25" width="270" />
</p>

Cris measured these results on his S25: 120 Hz direct KMS scanout of a 1179x2556 frame buffer, Adreno 830 Metal at
1.5 to 4.2 ms a frame, all 8 Oryon cores with XNU's CLPC, native `en0` Wi-Fi and AirDrop, Bluetooth and AirPods, audio,
haptics, sensors and the hardware video codecs with no Android HAL, about 7.1 to 7.4 GiB of guest RAM, and about 3 to
8 % idle CPU. Hold Vol+ and Vol- for 1.5 s to return to One UI.

### Where the parts are

| Part | Where | Built by |
|---|---|---|
| kernel patches, storage driver, `unixnu.toml` | `kernel/native-vm/gunyah/` | `kernel/build-native-vm.sh` (`GUNYAH_OVERLAY=1`) |
| the launch plan, KMS sentinel, Wi-Fi and hardware bridges | `runtime/gunyah/` (`bin/oneios-gunyah`), `runtime/bridges/` | `oneios-tool build runtime` |
| the session (stops One UI, starts crosvm, returns) | `runtime/scripts/oneios_gunyah.sh` | packed by `build package --with-gunyah` |
| the KernelSU boot module | `runtime/gunyah/ksu/oneios-gunyah-boot` | packed by `build package --with-gunyah` |
| crosvm, edk2, host modules, hugepage module | patches in `runtime/gunyah/patches/`, shims in `runtime/gunyah/shim/` | `oneios-tool build gunyah host` |
| UniXNU.efi, DarwinBoot.efi, verified root, ADT, trust cache, boot disk | `out/gunyah/` | `oneios-tool build gunyah loaders policies adt disk` |

Firmware submodule fetches use the build job budget (`--jobs` or `JOBS`), and retries check out missing nested submodules
instead of assuming the existing EDK2 directory is complete. The dashboard shows clone and checkout stages; Git output
is recorded as `out/gunyah/logs/edk2-gunyah-submodules.log` or `out/gunyah/logs/Mu_Basecore-submodules.log`.
EDK2 BaseTools and the firmware compile also use that build job budget.

`oneios-tool build gunyah` fetches each pinned project into `out/gunyah/src` at its commit and applies the patches. The
pins are Rust constants in `tools/oneios-tool/crates/oneios-tool/src/build_gunyah/mod.rs`. The host modules build in the
pinned Android DDK containers (`android14-6.1`, `android15-6.6` and `android16-6.12`), so the host needs Docker for `host-mods` and `hugepage`. crosvm needs the Android NDK
(`ANDROID_NDK_HOME`), Rust 1.85.1 (`rustup toolchain install 1.85.1`), meson and libclang. The firmware needs edk2's
usual tools (gcc-aarch64-linux-gnu, nasm, iasl, uuid-dev) and Clang. The disk needs dosfstools and mtools.

### On-phone setup with the guest kit

On Linux, `oneios-tool build gunyah guest-kit` builds the EFI loaders, a virtual hardware template and one
source-built native kernel seed per iOS build: 27.3 (24C69), 27.2.1 (24B156) and 27.0.1 (24A446). Each is in
`kernel-seed/<BUILD>/`, and `kernel-seed/manifest.json` names them (`--build BUILD` makes one only). A release build includes the kit with
`oneios-tool release VERSION --skip-tests --gunyah-guest-kit`. The package checks the seed build record
and file hashes. It also wants a GPU boot add-on for each seed: the one beside that build's session kernel, or the kit's own
in `lib/gunyah/addon/<BUILD>` (27.3, which has no session kernel; `GUNYAH_ADDON_DIR`). The kit carries no finished boot disk or files extracted from Apple firmware.

With a matching OneOS app and staged runtime, choose **Prepare Gunyah guest**. This runs
`oneios-tool build gunyah prepare --runtime /data/local/tmp/oneios/runtime` on the phone. The setup
uses **the iOS image that is already installed** (`--images DIR`, default `image/` beside the runtime): the guest's
`os.img`, `systemos.img`, `app.img` and `data.seed` are hard links to its files, so they take no more room and nothing
is downloaded. The guest then runs that image's iOS version. Only without an installed image, or for a build the kit
has no kernel for, the tool fetches the newest iOS of the kit (27.3) from Apple and builds an image. It signs the
verified-root policies of the three volumes with a local owner key, prelinks the native kernel, and assembles the EFI disk. It publishes the complete
stage at `/data/local/tmp/oneos-ios` only after assembly succeeds. The private sibling
directory `.oneos-ios.prepare` holds resumable downloads while it works; a finished setup leaves only the owner key
there, and the next setup deletes what a stopped one left. While it works, setup says the running step with its share of the bytes and the time
left, and repeats a step without numbers every 30 s: the app stops a setup that says nothing for 30 minutes. Run it
again after it stopped: a complete stage is ready at once, an incomplete one gets its five guest files replaced
together, and `data.img` and everything else in the stage stay. Starting a setup in the app ends one that an earlier try
left running. **Reset Gunyah setup** in the app (`gunyah-reset`) deletes the stage and the preparation folder, the
guest's own data too; the installed iOS image stays.
Switching to iOS is a separate action.

iKernel's own 27.3 is an unpacked root folder, not an image set, so Gunyah cannot use it: on such a phone the guest is
the version of `image/`. A stage with a `data.img` keeps its images, so it never mixes one iOS version's data with
another's system; delete `/data/local/tmp/oneos-ios` to move the guest to a newer image (its data goes too).

The on-phone setup flow is experimental. The reuse of the installed image and the 27.2.1 and 27.3 kernels are built
and host-tested, not booted on a phone. Use the manual flow below for runtime packages without the kit.

### The build, in order

```sh
B=24A446
P='profiles/ios-27.0.1-iPhone18,2.toml'

# 1. The kernel inputs (the iPhone identity tree), and the image set (os.img, systemos.img, app.img, data.seed)
scripts/image/kernel-inputs.sh "$P"
oneios-tool build image "$P" --repo . --vm-backend gunyah --no-kernel --out out/image-gunyah/$B

# 2. The owner key and the verified root of the three images (writes out/gunyah/verified-root/RootAnchor.c)
oneios-tool build gunyah policies --build $B

# 3. The native-EL1 kernel with Cris's patches (reads RootAnchor.c), then its prelink into
#    out/kernel-native-vm/$B/kernel.kc (section 5, step 1)
ONEIOS_OS_PROFILE=ios-27.0.1-$B kernel/build-native-vm.sh

# 4. The Adreno 830 Metal add-on
oneios-tool build guest all --build $B

# 5. The firmware loaders, the ADT and trust cache, and the boot disk
oneios-tool build gunyah loaders adt disk --build $B

# 6. crosvm, edk2 and the host modules, then the runtime package that carries them in lib/gunyah
oneios-tool build gunyah host
oneios-tool build runtime
oneios-tool build package --with-gunyah

# 7. On the phone: the package (as for every engine), then the images and the disk
oneios-tool build gunyah stage --build $B
```

`oneios-tool build gunyah all` runs steps 2, 5 and 6's `host` in one command once steps 1, 3 and 4 are done. Install
the boot module on the phone with `oneios_gunyah.sh --install-ksu-module` from the staged runtime. It also installs the
`gh-hugepage-reserve` module when the package carries it, in the build for the phone's kernel, with `settings.prop`
configured for early-boot reservation (`pool_want=512`, `pool_want_with_cma=2048`, `cma_reservoir_floor_mb=1536`,
`cma_movable_lever=hook`, `system_reserve_mb=768`, `boot_acquire=3`, `boot_acquire_runs=3`, `boot_acquire_wait=25`).
Before stopping One UI, `oneios_gunyah.sh --check-stage` verifies `pool_avail + pool_cma >= 144` (288 MiB), repairs
incomplete legacy `settings.prop` or stale `disable`/`crash` stamps, waits briefly if `boot_acquire` is still running,
and tries a bounded live `acquire` pass (`3 -> 2 -> 1`) before refusing (`gunyah-force=1` bypasses this check;
host-tested only). On temproot, where KernelSU starts after Android boot and cannot persist across a reboot,
`gh_hugepage_reserve.ko` is not loaded at early boot: during a real Switch (not a read-only quick status check),
`--check-stage` stages/repairs the module, attempts a synchronous runtime load (`GH_BOOT=0 load.sh`), and runs the
bounded live `acquire` pass before deciding. If late loading reaches at least 288 MiB, Gunyah proceeds without asking
for a reboot; if Android has already fragmented physical RAM below the 288 MiB / Stage-2 safety limit, preflight still
refuses before stopping One UI and recommends iKernel on temproot (or a full reboot on persistent KernelSU; host-tested
only). Then pick the Gunyah engine in the app, or run the session
from the KernelSU module's action button.

Every runtime package of CI and of `oneios-tool release` carries the Gunyah runtime by default. The
`gunyah-host` job of `.github/workflows/release.yml` runs step 6's `oneios-tool build gunyah host` (the NDK, Rust 1.85.1,
edk2's tools and the DDK container). A main build caches its output by the inputs (`runtime/gunyah`,
`src/build_gunyah`). The `runtime-package` job then runs `build package --with-ikernel --with-gunyah`, and
`.github/scripts/check-release-runtime.sh` refuses a package without `bin/oneios-gunyah` and `lib/gunyah`. The release
script does the same and keeps the host files in `out/release-cache` (`--gunyah-host-dir DIR` takes a folder built
before, `--no-gunyah` leaves the Gunyah runtime out). `.github/workflows/gunyah.yml` still tests the Rust parts, the
switch preflight and the kernel overlay on each Gunyah change. Runtime packages without the guest kit
use the manual build. When the kit is present, the phone assembles the final boot disk from its local inputs.

### Not yet done

- Heavy blur and modal animations (Shortcuts, Photos) stutter: many small GPU allocations cross Gunyah and crosvm.
- The base S25 has no UWB, so Precision Finding does not work. AirPods pairing and AirTag discovery use BLE and work.
- The S25 Ultra and every phone other than the base S25 are not tested. The 6.1 and 6.12 host modules are compiled, not
  loaded on a phone.

## Logs in a report

A log bundle from the OneOS app or `oneios-tool log bundle` holds the last Gunyah session's logs as
`gunyah-session.log`, `gunyah-crosvm.log`, `gunyah-console.log` and `gunyah-bridge.log` (2026-12-19, host-tested only).
Before that a report of a black screen held only `switch.log`
([#420](https://github.com/akshaynexus/OneiOS/issues/420)).
