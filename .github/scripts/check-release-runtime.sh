#!/usr/bin/env bash
# Fail closed before artifact upload and again before publishing.
set -euo pipefail
archive=${1:?usage: check-release-runtime.sh ARCHIVE VERSION COMMIT}
version=${2:?missing version}
commit=${3:?missing commit}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
tar --zstd -tf "$archive" > "$dir/list"
[[ $(head -1 "$dir/list") == runtime.json ]]
if grep -Ev '^(runtime\.json|NOTICE|LICENSE|(bin|lib|scripts)/[^/].*|kernel/([0-9A-Z]+/)?(xnu\.macho(\.build\.json)?|gpuaddon(\.cdhashes)?))$' "$dir/list"; then
  echo "unexpected archive member" >&2; exit 1
fi
tar --zstd -xOf "$archive" runtime.json > "$dir/runtime.json"
jq -e --arg v "$version" --arg commit "$commit" '
  .version == $v and .git.commit == $commit and .git.dirty == false and .placeholder == false
  and (([.kernels[].build] | sort) == ["24A446", "24B156"])
  and (([.metals[].target] | sort) == ["iPhone18,2 24A446", "iPhone18,2 24B156"])
  and (([.cameras[].target] | sort) == ["iPhone18,2 24A446", "iPhone18,2 24B156"])
  and .metal_a56.target == "iPhone10,3 20F66"
' "$dir/runtime.json" >/dev/null || { echo "release manifest is incomplete or has wrong provenance" >&2; exit 1; }
for f in kernel/{,24B156/}{xnu.macho,xnu.macho.build.json,gpuaddon,gpuaddon.cdhashes} \
  lib/guest/{,24B156/}{NativeAdrenoMetal.bundle/NativeAdrenoMetal,NativeAdrenoMetal.build.json,camera/H9ISP.mediacapture} \
  lib/guest/{NOTICE,OneiOSRadeonMetal.bundle/OneiOSRadeonMetal,OneiOSRadeonGL.bundle/OneiOSRadeonGL}; do
  grep -Fxq "$f" "$dir/list" || { echo "release is missing $f" >&2; exit 1; }
  jq -e --arg f "$f" 'any(.files[]; .path == $f and .size > 0)' "$dir/runtime.json" >/dev/null ||
    { echo "$f missing or empty in manifest" >&2; exit 1; }
done
echo "Verified full runtime: both kernels, both Adreno/camera sets and boot addons, plus A56 Metal/GL"
