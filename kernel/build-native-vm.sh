#!/bin/bash
# Build the non-hosted, native-EL1 virtio OneiOS XNU kernel (xnu-12377.121.6, arm64e with PAC,
# iOS 27 / iPhone18,2 profile, KERNEL_DEFCONFIG=oneios_defconfig, WITHOUT CONFIG_XNU_HOSTED=y)
# for unlocked Android hosts running KVM (/dev/kvm, primary generic path) or Gunyah (/dev/gunyah,
# Qualcomm/Samsung unlocked workaround).
#
#   scripts/bg.sh kernel-native-vm kernel/build-native-vm.sh
#   kernel/build-native-vm.sh --check          # dry-run preflight (no compile, no downloads)
#   kernel/build-native-vm.sh --overlay-only   # prepare the Gunyah worktree (fetch, apply), check it, stop (CI)
#   kernel/build-native-vm.sh --help
#
# Env:
#   KERNEL_OUT=...        isolated output root (default $ROOT/out/kernel-native-vm; never clobbers
#                         out/kernel or out/kernel-hosted*)
#   KERNEL_DEFCONFIG=...  defconfig in kernel/device/configs/ (default oneios_defconfig; refused if
#                         CONFIG_XNU_HOSTED=y is set)
#   STAGE=prepare|build   sources/tree only, or full kernel build (default build)
#   CLEAN=1               remove the build tree first
#   JOBS=N                parallelism
#   XNU_LINUX_PREFIX=...  xnu-linux-toolchain prefix on Linux (default $ROOT/out/toolchain)
#   ONEIOS_OS_PROFILE=... the iOS build (kernel/unixnu/profiles/os; default ios-27.0.1-24A446; Gunyah overlay only)
#   GUNYAH_OVERLAY=1|0    apply the Galaxy S25 Gunyah patches by Cris (kernel/native-vm/gunyah) in an isolated
#                         worktree (default 1: the Galaxy S25, SM-S931B, on Gunyah is the default native target); 0 builds
#                         the plain native tree for /dev/kvm
#
# Output: $KERNEL_OUT/builds/<build id>/ (xnu.macho, xnu.macho.build.json, series.txt), linked as
# $KERNEL_OUT/current. Never modifies kernel/build-hosted.sh or oneios_hosted_defconfig.
# Status: host-tested only — not yet booted on a phone (see docs/gunyah.md).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
die() { echo "build-native-vm: $*" >&2; exit 1; }

usage() {
  cat <<'EOF'
usage: kernel/build-native-vm.sh [--check|--overlay-only] [--help]

Build the non-hosted, native-EL1 virtio OneiOS XNU kernel (KERNEL_DEFCONFIG=oneios_defconfig,
WITHOUT CONFIG_XNU_HOSTED=y) for unlocked Android hosts using /dev/kvm (primary) or /dev/gunyah
(Qualcomm/Samsung workaround).

Options:
  --check   Dry-run preflight: check host tools, verify oneios_defconfig has no CONFIG_XNU_HOSTED=y,
            verify isolated KERNEL_OUT, and report external/UniXNU-droidvm Gunyah vCPU compat patch
            availability without modifying any files or starting a build.
  --overlay-only
            Prepare the Gunyah worktree (GUNYAH_OVERLAY=1): fetch the pinned sources into it and apply
            every patch of kernel/native-vm/gunyah, check that this checkout did not change, then stop.
            Needs only git, patch and the network. CI runs it (.github/workflows/gunyah.yml).
  --help    Show this help message and exit 0.

Environment:
  KERNEL_OUT        Output directory (default: out/kernel-native-vm; isolated from out/kernel and
                    out/kernel-hosted* so hosted Galaxy S24 Ultra builds are never clobbered).
  KERNEL_DEFCONFIG  Defconfig name under kernel/device/configs/ (default: oneios_defconfig).
  STAGE             prepare | build (default: build).
  CLEAN             1 to remove the UniXNU build tree before building.
  JOBS              Parallel build jobs.
  GUNYAH_OVERLAY    1 (default): apply kernel/native-vm/gunyah (Galaxy S25 Gunyah patches by Cris) in an
                    isolated git worktree under KERNEL_OUT; this checkout and the hosted kernel stay unchanged.
                    0: build the plain native tree (generic /dev/kvm).
EOF
}

check_only=0
overlay_only=0
while [ $# -gt 0 ]; do
  case "$1" in
    -h|--help) usage; exit 0 ;;
    --check) check_only=1 ;;
    --overlay-only) overlay_only=1 ;;
    *) die "unknown option '$1' (try --help)" ;;
  esac
  shift
done

CONFIG_NAME=${KERNEL_DEFCONFIG:-oneios_defconfig}
GUNYAH_OVERLAY=${GUNYAH_OVERLAY:-1}
GUNYAH_DIR=$ROOT/kernel/native-vm/gunyah
case "$GUNYAH_OVERLAY" in 0|1) ;; *) die "GUNYAH_OVERLAY must be 0 or 1" ;; esac
DEFCONFIG_PATH=$ROOT/kernel/device/configs/$CONFIG_NAME
OUT_DIR=${KERNEL_OUT:-$ROOT/out/kernel-native-vm}
HOST=$(uname -s)

# 1. Verify defconfig exists and is strictly non-hosted (no CONFIG_XNU_HOSTED=y).
[ -f "$DEFCONFIG_PATH" ] || die "defconfig not found: $DEFCONFIG_PATH"
if grep -Eq '^[[:space:]]*CONFIG_XNU_HOSTED=y([[:space:]]|#|$)' "$DEFCONFIG_PATH"; then
  die "$DEFCONFIG_PATH enables CONFIG_XNU_HOSTED=y; native VM builds require a non-hosted defconfig (oneios_defconfig)"
fi

# 2. Verify KERNEL_OUT stays isolated from default out/kernel and hosted trees.
case "$OUT_DIR" in
  "$ROOT/out/kernel"|"$ROOT/out/kernel/"|"$ROOT/out/kernel-hosted"|"$ROOT/out/kernel-hosted-"*)
    die "KERNEL_OUT=$OUT_DIR overlaps the default or hosted kernel output tree; use an isolated path (default: $ROOT/out/kernel-native-vm)" ;;
esac

[ "$check_only:$overlay_only" != 1:1 ] || die "--check and --overlay-only do not go together"
[ "$overlay_only:$GUNYAH_OVERLAY" != 1:0 ] || die "--overlay-only needs GUNYAH_OVERLAY=1"

# 3. Check host tools (not for --overlay-only: it compiles nothing).
missing=()
case "$HOST" in
  Linux)
    # python3 is only for other projects' pinned scripts run by UniXNU/xnu-linux-toolchain (build-linux.sh).
    for t in clang git make cmake ninja python3 flex bison m4 dsymutil; do
      command -v "$t" >/dev/null 2>&1 || command -v "llvm-$t" >/dev/null 2>&1 || missing+=("$t")
    done
    if ! command -v cargo >/dev/null 2>&1 && [ ! -x "$HOME/.cargo/bin/cargo" ]; then
      missing+=("cargo")
    fi
    ;;
  Darwin)
    for t in clang git xcodebuild; do
      command -v "$t" >/dev/null 2>&1 || missing+=("$t")
    done
    if ! command -v cargo >/dev/null 2>&1 && [ ! -x "$HOME/.cargo/bin/cargo" ]; then
      missing+=("cargo")
    fi
    ;;
  *)
    die "unsupported host OS '$HOST' (Linux or macOS only)" ;;
esac

if [ "$overlay_only" = 1 ]; then
  missing=()
fi
if [ ${#missing[@]} -ne 0 ]; then
  die "missing host tool(s): ${missing[*]}"
fi

# 4. Report external/UniXNU-droidvm Gunyah vCPU compatibility patch availability (Snapdragon workaround).
report_gunyah_compat() {
  local droidvm=$ROOT/external/UniXNU-droidvm found
  if [ ! -d "$droidvm" ]; then
    echo "build-native-vm: gunyah-compat: external/UniXNU-droidvm not fetched yet (run kernel/fetch.sh; only needed for Snapdragon /dev/gunyah workarounds, not /dev/kvm)"
    return 0
  fi
  found=$(find "$droidvm" -maxdepth 4 -type f \( -iname '*gunyah*' -o -iname '*vcpu*' \) 2>/dev/null | sort || true)
  if [ -n "$found" ]; then
    echo "build-native-vm: gunyah-compat: found in external/UniXNU-droidvm:"
    while IFS= read -r line; do
      [ -z "$line" ] || echo "  - ${line#"$ROOT"/}"
    done <<< "$found"
  else
    echo "build-native-vm: gunyah-compat: external/UniXNU-droidvm present at checkout, no dedicated Gunyah vCPU compat patch files found (standard virtio/KVM path unaffected; check Snapdragon Gunyah vCPU quirks if targeting /dev/gunyah)"
  fi
}

# 5. The Gunyah overlay (Galaxy S25 patches by Cris, docs/gunyah.md). The patches change files that the hosted kernel
# also builds from (board.toml, the series, drivers), so they go only into a worktree of their own, never into $ROOT.
gunyah_patches() { find "$GUNYAH_DIR/$1" -maxdepth 1 -name "$2" -type f 2>/dev/null | sort; }
prepare_gunyah_tree() {
  local tree=$OUT_DIR/src p
  command -v git >/dev/null 2>&1 && git -C "$ROOT" rev-parse --git-dir >/dev/null 2>&1 \
    || die "GUNYAH_OVERLAY=1 needs a git checkout (it builds in a worktree); set GUNYAH_OVERLAY=0 for the plain tree"
  command -v patch >/dev/null 2>&1 || die "missing host tool: patch"
  mkdir -p "$OUT_DIR"
  if [ -e "$tree" ]; then
    git -C "$ROOT" worktree remove --force "$tree" 2>/dev/null || rm -rf "${tree:?}"
  fi
  git -C "$ROOT" worktree prune
  git -C "$ROOT" worktree add --quiet --detach "$tree" HEAD
  echo "build-native-vm: gunyah overlay: worktree $tree at $(git -C "$tree" rev-parse --short HEAD) (uncommitted changes are not in it)"
  cp -f $(gunyah_patches oneios 'oneos-gunyah-*.patch') "$tree/kernel/device/patches/xnu-12377/"
  mkdir -p "$tree/kernel/patches/armcpu"
  cp -f $(gunyah_patches armcpu '*.patch') "$tree/kernel/patches/armcpu/"
  for p in $(gunyah_patches oneios '0*.patch'); do
    echo "build-native-vm: gunyah overlay: applying ${p#"$ROOT"/}"
    patch -d "$tree" -tNp1 --no-backup-if-mismatch -s < "$p" || die "${p#"$ROOT"/} does not apply to $(git -C "$ROOT" rev-parse --short HEAD)"
  done
  # Cris's 0006 runs his Python storage generator. OneiOS ports it to `oneios-tool kernel gen gunyah-storage`
  # (oneios-kernel build_gunyah_storage.rs), so the board runs that command. The patch stays as Cris wrote it.
  sed -i 's#"python3 /repo/ios/scripts/build-droidvm-storage-linux.py \."#"oneios-tool kernel gen gunyah-storage"#' \
    "$tree/kernel/device/board.toml"
  grep -q '"oneios-tool kernel gen gunyah-storage"' "$tree/kernel/device/board.toml" \
    || die "the Gunyah overlay's board.toml has no storage archive line to replace"
  # Another iOS build (ONEIOS_OS_PROFILE): the board archives read the original classes' records of the build that the
  # device copy's os_profile names.
  if [ -n "${ONEIOS_OS_PROFILE:-}" ]; then
    sed -i "s/^os_profile = .*/os_profile = \"$ONEIOS_OS_PROFILE\"/" "$tree/kernel/device/board.toml"
    grep -qx "os_profile = \"$ONEIOS_OS_PROFILE\"" "$tree/kernel/device/board.toml" \
      || die "the overlay's board.toml has no os_profile line"
  fi
  # The owner's key of the verified root (oneios-tool build gunyah policies) comes from this checkout: the
  # worktree's out/ is empty.
  export ONEIOS_GUNYAH_ANCHOR="${ONEIOS_GUNYAH_ANCHOR:-$ROOT/out/gunyah/verified-root/RootAnchor.c}"
  if [ "${ONEIOS_GUNYAH_SEED:-0}" = 1 ]; then
    # Seed kernels take the provider from the boot collection the phone builds.
    # Never ship the restricted source fallback linked into a development kernel.
    cp "$GUNYAH_DIR/seed/original-corecrypto.patch" "$tree/kernel/device/patches/xnu-12377/"
    printf '\n%s\n' original-corecrypto.patch >> "$tree/kernel/device/patches/xnu-12377/series"
    # No source-provider code is present to seal. Kernel seed verification
    # requires the build record to confirm no restricted archive was linked.
    export ONEIOS_SKIP_SOURCE_SEAL=1
  fi
  EXTERNAL_DIR=$tree/external "$tree/kernel/fetch.sh"
  # The native storage archive uses these two pinned submodules. The general
  # source fetch initializes only ArmCpu, ArmDTPlatform and the matcher kit.
  if [ "$overlay_only" = 0 ]; then
    git -C "$tree/external/Droid-VM-UniXNU" submodule update --init --depth 1 -- \
      drivers/VirtioMmioBlock kits/VerifiedRoot
    REF_DIR="$tree/external" "$ROOT/scripts/setup/get-references.sh" \
      NativeHidInput NativeAdreno NativeMetal NativeMobileDisplay AdrenoPM4 ArmSmmu4K
  fi
  for p in $(gunyah_patches unixnu-droidvm '*.patch'); do
    echo "build-native-vm: gunyah overlay: applying ${p#"$ROOT"/} to external/UniXNU-droidvm"
    patch -d "$tree/external/UniXNU-droidvm" -tNp1 --no-backup-if-mismatch -s < "$p" \
      || die "${p#"$ROOT"/} does not apply to external/UniXNU-droidvm"
  done
  BUILD_ROOT=$tree
}

if [ "$check_only" = 1 ]; then
  echo "build-native-vm: host=$HOST tools=ok"
  echo "build-native-vm: defconfig=$CONFIG_NAME (verified: no CONFIG_XNU_HOSTED=y)"
  echo "build-native-vm: out=$OUT_DIR (isolated from out/kernel and out/kernel-hosted*)"
  if [ "$HOST" = Linux ]; then
    echo "build-native-vm: linux-shims: staged in the local UniXNU toolchain during build"
  fi
  report_gunyah_compat
  if [ "$GUNYAH_OVERLAY" = 1 ]; then
    echo "build-native-vm: gunyah overlay: on ($(gunyah_patches oneios '0*.patch' | wc -l) tree patches, $(gunyah_patches oneios 'oneos-gunyah-*.patch' | wc -l) XNU series patches, $(gunyah_patches armcpu '*.patch' | wc -l) ArmCpu, $(gunyah_patches unixnu-droidvm '*.patch' | wc -l) UniXNU-droidvm; worktree $OUT_DIR/src)"
  else
    echo "build-native-vm: gunyah overlay: off (plain native tree)"
  fi
  echo "build-native-vm: preflight ok (native-EL1 virtio XNU; host-tested only — not yet booted on a phone)"
  exit 0
fi

if [ "$overlay_only" = 1 ]; then
  before=$(git -C "$ROOT" status --porcelain --untracked-files=no)
  prepare_gunyah_tree
  after=$(git -C "$ROOT" status --porcelain --untracked-files=no)
  [ "$before" = "$after" ] || die "the overlay changed this checkout (it must change only $OUT_DIR/src)"
  [ -n "$(git -C "$BUILD_ROOT" status --porcelain --untracked-files=no)" ] || die "the overlay changed nothing in $BUILD_ROOT"
  echo "build-native-vm: gunyah overlay ok: $(gunyah_patches oneios '0*.patch' | wc -l) tree patches and $(gunyah_patches unixnu-droidvm '*.patch' | wc -l) UniXNU-droidvm patches applied in $BUILD_ROOT; this checkout unchanged"
  exit 0
fi

report_gunyah_compat
BUILD_ROOT=$ROOT
if [ "$GUNYAH_OVERLAY" = 1 ]; then
  prepare_gunyah_tree
  # The worktree shares this checkout's toolchain rather than building a second one.
  export XNU_LINUX_PREFIX=${XNU_LINUX_PREFIX:-$ROOT/out/toolchain}
fi
export KERNEL_DEFCONFIG=$CONFIG_NAME
export KERNEL_OUT=$OUT_DIR
echo "build-native-vm: building native-EL1 virtio XNU (defconfig=$KERNEL_DEFCONFIG, out=$KERNEL_OUT, gunyah overlay=$GUNYAH_OVERLAY)"
case "$HOST" in
  Linux) exec "$BUILD_ROOT/kernel/build-linux.sh" ;;
  Darwin) exec "$BUILD_ROOT/kernel/build-macos.sh" ;;
esac
