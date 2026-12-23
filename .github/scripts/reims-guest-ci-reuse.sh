#!/usr/bin/env bash
# Find a trusted main cache key for a guest-neutral branch change.
set -euo pipefail
base=${1:-}
candidate=${2:-}
[[ $base =~ ^[0-9a-f]{40}$ && $candidate =~ ^[0-9a-f]{40}$ ]] || exit 1
[[ $base != 0000000000000000000000000000000000000000 ]] || exit 1
git merge-base --is-ancestor "$base" "$candidate" || exit 1
cd "$(git rev-parse --show-toplevel)"
fingerprint=.github/scripts/reims-guest-cache.sh
# A changed fingerprint cannot authorize reuse under the old format.
git diff --quiet "$base" "$candidate" -- "$fingerprint" || exit 1
tmp=$(mktemp -d)
trap 'rm -rf -- "$tmp"' EXIT
export GIT_INDEX_FILE=$tmp/index
git read-tree "$base"
base_key=$(bash "$fingerprint" key)
# The standalone package command is not executed by the guest producer. The
# CLI README is documentation. Compare every other tracked guest input.
ignored=(
  tools/oneios-tool/crates/oneios-tool/src/build_package.rs
  tools/oneios-tool/README.md
)
base_entries=$(git ls-files --stage -- "${ignored[@]}")
[[ $(grep -c '^100644 ' <<< "$base_entries") == "${#ignored[@]}" && -n $base_key ]] || exit 1
git read-tree "$candidate"
printf '%s\n' "$base_entries" | git update-index --index-info
[[ $(bash "$fingerprint" key) == "$base_key" ]] || exit 1
printf '%s\n' "$base_key"
