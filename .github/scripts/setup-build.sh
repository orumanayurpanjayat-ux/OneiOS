#!/bin/bash
# CI: the pinned NDK (through the SDK's own manager), a current stable Rust with rustfmt and clippy, and the Rust
# targets (aarch64-linux-android: the runtime and oneios-tool for the phone; aarch64-unknown-none: the task stub and the
# test kernel), qemu-user (the test kernel's boots, runtime/tests/host.sh), for runtime/build.sh and runtime/package.sh, and oneios-tool (tools/oneios-tool, Rust 1.95 or newer): runtime/package.sh checks the package
# with it (`oneios-tool package`: no Apple file may go in) and kernel/tests/host.sh runs its checks.
# The revision is the one runtime/package.sh checks.
set -euo pipefail
NDK_REVISION=28.2.13676358
SDK=${ANDROID_SDK_ROOT:-${ANDROID_HOME:-}}
[ -n "$SDK" ] || { echo "::error::no Android SDK on this runner (ANDROID_SDK_ROOT and ANDROID_HOME are unset)" >&2; exit 1; }
NDK="$SDK/ndk/$NDK_REVISION"
if [ ! -f "$NDK/source.properties" ]; then
  manager=$(find "$SDK/cmdline-tools" -type f -name sdkmanager -print 2>/dev/null | sort -V | tail -1 || true)
  [ -x "$manager" ] || { echo "::error::sdkmanager was not found under $SDK/cmdline-tools" >&2; exit 1; }
  echo "Installing pinned NDK $NDK_REVISION into $SDK with $manager"
  # `yes` ends with SIGPIPE when the manager has read its answers: not a failure of the install.
  set +o pipefail
  if yes 2>/dev/null | "$manager" --sdk_root="$SDK" --install "ndk;$NDK_REVISION"; then
    install_status=0
  else
    install_status=$?
  fi
  set -o pipefail
  [ "$install_status" -eq 0 ] || { echo "::error::sdkmanager failed to install NDK $NDK_REVISION (exit $install_status)" >&2; exit "$install_status"; }
fi
if ! grep -Fqx "Pkg.Revision = $NDK_REVISION" "$NDK/source.properties"; then
  echo "::error::NDK at $NDK does not report the pinned revision $NDK_REVISION" >&2
  exit 1
fi
echo "ANDROID_NDK_ROOT=$NDK" >> "$GITHUB_ENV"
echo "Verified NDK $NDK_REVISION at $NDK"
rustup toolchain install stable --profile minimal --component rustfmt,clippy --no-self-update
rustup default stable
rustup target add aarch64-linux-android aarch64-unknown-none
command -v qemu-aarch64 > /dev/null || { sudo apt-get update -qq && sudo apt-get install -y -qq qemu-user > /dev/null; }
cargo build --release --manifest-path "$(dirname "${BASH_SOURCE[0]}")/../../tools/oneios-tool/Cargo.toml"
