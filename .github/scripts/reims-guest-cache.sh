#!/usr/bin/env bash
# Guest producer inputs, not Android host runtime, APK, or release package inputs.
# Keep this list in sync with the metal-plugin reims job and its build entry point.
set -euo pipefail
expected='27A9275-24A94232-20ddd0171'
case "${1:-key}" in
  expected) printf '%s\n' "$expected" ;;
  key)
    cd "$(git rev-parse --show-toplevel)"
    # Hash Git modes and blob/gitlink IDs rather than timestamps or generated output.
    # The complete CLI workspace is intentional: it also builds and signs the guest.
    git ls-files --stage -z -- \
      .github/scripts/reims-guest-cache.sh .github/workflows/metal-plugin.yml \
      .gitmodules .cargo rust-toolchain rust-toolchain.toml \
      tools/oneios-tool external/ikernel-oneios scripts/ios \
      runtime/ikernel-gpuhost/patches runtime/switches runtime/bridges/cell/parse \
      kernel/patches/oneios-hosted/hid profiles userland \
      scripts/setup/get-references.sh scripts/release/ikernel-members.txt drivers/net/awdl/LICENSE |
      sha256sum | { read -r digest _; printf 'ci-verified-guest-v2-%s-%s\n' "$expected" "$digest"; }
    ;;
  *) echo 'usage: reims-guest-cache.sh [key|expected]' >&2; exit 2 ;;
esac
