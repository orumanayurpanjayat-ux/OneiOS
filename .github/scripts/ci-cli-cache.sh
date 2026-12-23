#!/usr/bin/env bash
# Exact CI-only raw CLI cache. A hit must match the inputs and the executable hash.
set -euo pipefail

case "${1:-}" in
key)
  flavor=${2:?missing CLI flavor}
  [[ $flavor = linux || $flavor = android ]] || exit 2
  [[ ${ImageVersion:-} ]] || exit 1
  {
    printf '%s\n' "$flavor" "$PWD" "$ImageVersion"
    rustc -vV
    cargo -V
    cc --version
    # Include code outside the workspace (path dependencies and include! inputs).
    git ls-tree HEAD -- .cargo .github/scripts/ci-cli-cache.sh .github/workflows/release.yml drivers kernel profiles runtime scripts tools userland
    env | LC_ALL=C sort | grep -E '^(CARGO_(PROFILE|TARGET)_|RUSTFLAGS=|CARGO_ENCODED_RUSTFLAGS=|ONEIOS_VERSION=|CC=|AR=)' || true
    if [[ $flavor = android ]]; then
      printf '%s\n' "${VERSION:?missing Android CLI version}" "${ANDROID_NDK_ROOT:?missing NDK}"
      cat "$ANDROID_NDK_ROOT/source.properties"
      # Match build package's compile epoch; never retag an older build as current.
      git show -s --format=%ct HEAD
    fi
  } | sha256sum | cut -d' ' -f1
  ;;
valid)
  dir=${2:?missing cache directory}
  key=${3:?missing cache key}
  [[ -s $dir/oneios-tool && -f $dir/inputs && -f $dir/oneios-tool.sha256 ]] &&
    [[ $(cat "$dir/inputs") = "$key" ]] &&
    (cd "$dir" && [[ $(cat oneios-tool.sha256) = "$(sha256sum oneios-tool)" ]])
  ;;
record)
  dir=${2:?missing cache directory}
  key=${3:?missing cache key}
  install -D -m 0755 "${4:?missing built executable}" "$dir/oneios-tool"
  printf '%s\n' "$key" > "$dir/inputs"
  (cd "$dir" && sha256sum oneios-tool > oneios-tool.sha256)
  ;;
*) echo "usage: ci-cli-cache.sh {key FLAVOR|valid DIR KEY|record DIR KEY BINARY}" >&2; exit 2 ;;
esac
