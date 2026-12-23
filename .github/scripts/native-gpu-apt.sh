#!/usr/bin/env bash
# Install only missing/old native GPU build tools on Ubuntu CI. Cache the small
# authenticated .deb downloads, not the runner's apt state or executables.
set -euo pipefail

cache=${1:?usage: native-gpu-apt.sh CACHE_DIRECTORY}
: "${RUNNER_TEMP:?this helper is for a disposable GitHub runner}"
sources=/etc/apt/sources.list.d/ubuntu.sources
apt_opts=(-o "Dir::Etc::sourcelist=$sources" -o Dir::Etc::sourceparts=-
  -o Acquire::Retries=2 -o Acquire::http::Timeout=30 -o Acquire::https::Timeout=30)

version_at_least() {
  local version=$1 major=$2 minor=$3
  [[ $version =~ ^([0-9]+)\.([0-9]+)($|[.]) ]] &&
    (( 10#${BASH_REMATCH[1]} > major ||
      (10#${BASH_REMATCH[1]} == major && 10#${BASH_REMATCH[2]} >= minor) ))
}

missing_tools() {
  local version
  # Ubuntu 24.04 ships CMake 3.28 and Ninja 1.11; keep compatible newer tools
  # the runner already provides rather than fetching redundant Ubuntu packages.
  version=$(cmake --version 2>/dev/null | awk 'NR == 1 {print $3}') || version=
  version_at_least "$version" 3 28 || printf '%s\n' cmake
  version=$(ninja --version 2>/dev/null) || version=
  version_at_least "$version" 1 11 || printf '%s\n' ninja-build
  for tool in pkg-config bison flex; do
    command -v "$tool" >/dev/null || printf '%s\n' "$tool"
  done
  # glslangValidator reports "Glslang Version: <epoch>:<version>".
  version=$(glslangValidator --version 2>/dev/null | awk '$1=="Glslang" && $2=="Version:" {print $3}') || version=
  version_at_least "${version##*:}" 12 2 || printf '%s\n' glslang-tools
  return 0
}

missing=$(missing_tools)
if [[ -z $missing ]]; then
  echo "native-gpu apt: runner tools already meet build requirements"
  exit 0
fi
mapfile -t packages <<< "$missing"
printf 'native-gpu apt: missing packages: %s\n' "${packages[*]}"

shopt -s nullglob
# The cache is keyed by runner image, sources and week, and only main can
# populate it. Check the manifest before installing the exact local .debs.
if [[ -s "$cache/SHA256SUMS" ]] &&
   (cd "$cache"; debs=(./*.deb); (( ${#debs[@]} )) &&
     sha256sum -- "${debs[@]}" | cmp -s SHA256SUMS -) &&
   sudo apt-get "${apt_opts[@]}" --no-download install -y --no-install-recommends "$cache"/*.deb &&
   [[ -z $(missing_tools) ]]; then
  echo "native-gpu apt: restored verified tools without a network install"
  exit 0
fi

# No usable cache. Keep Ubuntu's signed source and authentication policy.
work=$(mktemp -d "$RUNNER_TEMP/native-gpu-apt.XXXXXXXX")
trap 'sudo rm -rf -- "$work"' EXIT
chmod 0755 "$work"
mkdir "$work/archives"
archives=(-o "Dir::Cache::archives=$work/archives")
sudo apt-get "${apt_opts[@]}" update -qq
sudo apt-get "${apt_opts[@]}" "${archives[@]}" --download-only install -y --no-install-recommends "${packages[@]}"
# Copy before install: apt may delete its own downloads after installation.
debs=("$work/archives"/*.deb)
mkdir "$work/downloads"
if (( ${#debs[@]} )); then
  cp -- "${debs[@]}" "$work/downloads"
fi
sudo apt-get "${apt_opts[@]}" "${archives[@]}" --no-download install -y --no-install-recommends "${packages[@]}"
missing=$(missing_tools)
if [[ -n $missing ]]; then
  printf '::error::native GPU build tools still missing or too old: %s\n' "$missing"
  exit 1
fi
if (( ${#debs[@]} )); then
  mkdir -p "$cache"
  rm -f -- "$cache"/*.deb "$cache/SHA256SUMS"
  cp -- "$work/downloads"/*.deb "$cache"
  (cd "$cache"; sha256sum -- ./*.deb > SHA256SUMS)
fi
echo "native-gpu apt: installed missing tools from Ubuntu"
