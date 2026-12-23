#!/bin/bash
# Host tests of the runtime, the Rust workspace runtime/Cargo.toml (CI runs every executable */tests/host.sh; the
# whole suite with the port, link and package checks is runtime/host-tests.sh). No phone and no Apple files.
#   cargo test --workspace: every crate's tests (the binder ones on a binderfs in a user namespace, skipped with a
#     line where the kernel has none; drm2kgsl's when external/virglrenderer is there)
#   cargo fmt --check, cargo clippy --workspace --all-targets -D warnings on the host and, with the NDK, for
#     aarch64-linux-android (the phone-only code: the Android back ends, JNI, the vCPU machinery)
#   runtime/xnuhost/check-arm64.sh smoke check: the static Android xnuhost booting the Rust test kernel under qemu-aarch64
#     (as it is on an arm64 Linux host), when the NDK and qemu-aarch64 are there; skipped with a line otherwise
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [ "$#" -gt 1 ]; then
  echo "usage: runtime/tests/host.sh [all|unit|lint|arm64]" >&2
  exit 2
fi
mode=${1:-all}
case "$mode" in
  all|unit|lint|arm64) ;;
  *) echo "usage: runtime/tests/host.sh [all|unit|lint|arm64]" >&2; exit 2 ;;
esac
# Linux tests: on a Mac, runtime/host-tests.sh runs the suite in an arm64 Linux container.
[ "$(uname -s)" != Darwin ] || { echo "runtime: host tests are Linux tests: run runtime/host-tests.sh" >&2; exit 1; }
[ -d "$HOME/.cargo/bin" ] && PATH=$HOME/.cargo/bin:$PATH
# The NDK for every part (runtime/ndk-cc, the build scripts, the tests that probe the NDK's headers): CI sets ANDROID_NDK_ROOT
export NDK=${NDK:-${ANDROID_NDK_ROOT:-${ANDROID_NDK_HOME:-$HOME/Android/Sdk/ndk/28.2.13676358}}}
if [ "$mode" = all ] || [ "$mode" = unit ]; then
  sh tests/return-chord.sh
  sh tests/pdn.sh
  # Keep the 55 C battery return covered by GitHub CI as well as the standalone suite.
  sh scripts/test-cpu-cap.sh
  # engine=gunyah in the switch preflight (docs/gunyah.md section 5).
  sh scripts/test-gunyah-engine.sh
  # Exercise the native eUICC command framing and cleanup without a modem.
  tmp_euicc=$(mktemp -d)
  trap 'rm -rf "$tmp_euicc"' EXIT
  "${CC:-cc}" -std=c11 -Wall -Wextra -Werror bridges/baseband/vendor/tests/euicc_read_fixture.c -o "$tmp_euicc/euicc"
  "$tmp_euicc/euicc"
  cargo test --workspace --locked
fi
if [ "$mode" = all ] || [ "$mode" = lint ]; then
  cargo fmt --all --check
  cargo clippy --workspace --all-targets --locked -- -D warnings
  if [ -x "$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android30-clang" ]; then
    cargo clippy --workspace --all-targets --locked --target aarch64-linux-android -- -D warnings
  fi
fi
if [ "$mode" = all ] || [ "$mode" = arm64 ]; then
  if [ ! -x "$NDK/toolchains/llvm/prebuilt/linux-x86_64/bin/aarch64-linux-android30-clang" ]; then
    echo "runtime: no NDK at $NDK: the test kernel's boots skipped"
  elif [ "$(uname -m)" != aarch64 ] && ! command -v qemu-aarch64 > /dev/null; then
    echo "runtime: no qemu-aarch64: the test kernel's boots skipped"
  else
    xnuhost/check-arm64.sh smoke check
  fi
fi
