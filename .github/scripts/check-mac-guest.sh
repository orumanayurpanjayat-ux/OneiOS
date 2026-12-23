#!/bin/bash
# CI and release: whether a runtime package can set up OneMacOS (docs/macos-ikernel.md, 4.1).
#   .github/scripts/check-mac-guest.sh PACKAGE.tar.zst
# OneMacOS needs lib/guest-mac/ with Reims graphics (reims-graphics.bundle), audio (iDroidAudio.driver) and DNS
# (idroid-dns). They build only on a macOS host, so a Linux-only build has none, and `prepare-macos` on the phone
# refuses such a runtime before its download. This check says so where the release is read: a warning annotation and
# the job summary. With ONEIOS_REQUIRE_MAC_GUEST=1 a missing part fails the job, for a release that ships OneMacOS.
set -euo pipefail
PKG=${1:?usage: check-mac-guest.sh PACKAGE.tar.zst}
d=$(mktemp -d)
trap 'rm -rf "$d"' EXIT
# A package without lib/guest-mac/ makes tar exit non-zero for the member it does not have.
zstd -dc "$PKG" | tar -x -C "$d" --wildcards 'lib/guest-mac/*' 2>/dev/null || true
g="$d/lib/guest-mac"
missing=
[ -f "$g/System/Library/Extensions/reims-graphics.bundle/Contents/MacOS/reims-graphics" ] || missing="$missing reims-graphics.bundle"
[ -f "$g/Library/Audio/Plug-Ins/HAL/iDroidAudio.driver/Contents/MacOS/iDroidAudio" ] || missing="$missing iDroidAudio.driver"
[ -f "$g/usr/libexec/idroid-dns" ] || missing="$missing idroid-dns"
if [ -z "$missing" ]; then
    echo "check-mac-guest: $(basename "$PKG") has lib/guest-mac with reims-graphics.bundle, iDroidAudio.driver and idroid-dns"
    exit 0
fi
msg="$(basename "$PKG") has no macOS guest files (lib/guest-mac:$missing). OneMacOS setup on the phone refuses this runtime. Build them on a Mac (oneios-tool build ikernel gpu --gpu-parts bundle-mac and build ikernel guest --guest-parts audio-mac,dns-mac,mac-input) to ship OneMacOS."
echo "::warning title=OneMacOS cannot be set up with this runtime::$msg"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '### OneMacOS\n\n%s\n' "$msg" >> "$GITHUB_STEP_SUMMARY"
fi
if [ "${ONEIOS_REQUIRE_MAC_GUEST:-0}" = 1 ]; then
    echo "check-mac-guest: ONEIOS_REQUIRE_MAC_GUEST=1 and the macOS guest files are missing" >&2
    exit 1
fi
