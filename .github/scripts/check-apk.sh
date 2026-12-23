#!/bin/bash
# The OneOS APK that a OneiOS release carries holds no package set, no image and no firmware: nothing of Apple's,
# Samsung's, Google's or OPPO's (docs/releases.md, "What is never in a release").
#   .github/scripts/check-apk.sh APK PACKAGES_DIR
# JOBS limits parallel content scans (default: available CPUs). Reports stay in entry order on each stream.
# PACKAGES_DIR is the fork's app-android/packages: its <set>.sha256 lists name every file of every Android package
# set (the OEM files: jars, apks, images, Samsung's camera tar). The build packs them only with
# -Poneos.packSets=true; the release build never passes it. The APK keeps its files content-addressed
# (assets/oneos/files/<sha256>) and its own lists (assets/oneos/sets/*.sha256, scripts.sha256 for the session
# scripts) name them; this script names each entry by those lists. Every entry is unpacked and refused when:
#   - its SHA-256 is a set file's (OneOSGuest.apk excepted: the fork's own in-guest app, app-android/guest);
#   - its name, or the name its hash has in the APK's lists, is a firmware, image or OTA name (Apple's, Android's
#     sparse and raw images, Samsung's Odin and lz4 files, Google's payload.bin and .new.dat, OPPO's
#     .ozip/.ofp/.ops, an image's .apex/.odex/.vdex/.oat, a .tar);
#   - its content is a Mach-O (a CAFEBABE with a Java class's version, such as kotlinx-coroutines'
#     DebugProbesKt.bin, is not one), an IMG4/IM4P/IM4M, an AEA archive, a dyld cache, an Android sparse image, or
#     (from 1 MiB) an ext4, erofs or APFS volume or a .dmg;
#   - it is over 64 MiB (the largest real entry, the debug guest_manager.apk, was 45.5 MB on 2026-11-15).
# Prints the APK's assets/ entries with their sizes and names. Exit 0: clean; 3: refused (the lines above say why);
# 2: usage.
set -euo pipefail
[ $# = 2 ] && [ -f "$1" ] && [ -d "$2" ] || { echo "usage: check-apk.sh APK PACKAGES_DIR" >&2; exit 2; }
apk=$1 packages=$2
W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
sets=("$packages"/*.sha256)
[ -f "${sets[0]}" ] || { echo "check-apk: no set lists (*.sha256) in $packages" >&2; exit 2; }
cat "${sets[@]}" | awk '!/^#/ && NF == 2 && $2 != "OneOSGuest.apk" { print $1 }' | sort -u > "$W/set-hashes"
[ -s "$W/set-hashes" ] || { echo "check-apk: the set lists in $packages name no file" >&2; exit 2; }
mkdir "$W/x"
unzip -q "$apk" -d "$W/x"
# sha256 -> "name (list)" from the APK's own lists
: > "$W/names"
for l in "$W"/x/assets/oneos/sets/*.sha256; do
  [ -f "$l" ] || continue
  awk -v s="$(basename "$l" .sha256)" '!/^#/ && NF == 2 { print $1, $2 " (" s ")" }' "$l" >> "$W/names"
done
max=$((64 * 1024 * 1024))
# Audited app resource: the current OneOS model-card pictures (66 PNG/WebP files), not a package archive.
# Pin the exact bytes; re-audit and update this digest if the upstream asset changes.
safe_devpics_sha256=8fc2c066c9a92862e1c1fad73ca1849144e824be44ecfecbbdecfb76d4b6b03c
bad=0
refuse() {
  local message="check-apk: refused $1: $2"
  echo "$message" >&2
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    message=${message//'%'/'%25'}
    message=${message//$'\r'/'%0D'}
    message=${message//$'\n'/'%0A'}
    printf '::error title=APK content rejected::%s\n' "$message"
  fi
  bad=1
}
hex() { od -An -tx1 -j "$2" -N "$3" "$1" | tr -d ' \n'; }
name_rule() { # <entry> <lower-case name> <SHA-256>
  case "$2" in
    kernelcache*|*cryptex*|*.ipsw|*.dmg|*.aea|*.im4p|*.img4|*.im4m|*.kc|*.trustcache|buildmanifest.plist|restore.plist|*.shsh*|dyld_shared_cache*|*.macho)
      refuse "$1" "an Apple firmware name ($2)" ;;
    *.img|*.simg|*.erofs|*.ext4|*.sparse|super*.img*|*.new.dat|*.new.dat.br|*.transfer.list|*.patch.dat|payload.bin|payload_properties.txt)
      refuse "$1" "an Android image or OTA name ($2)" ;;
    *.tar.md5|*.pit|*.lz4|sboot*.bin|param.bin|cm.bin|modem.bin|up_param.bin)
      refuse "$1" "a Samsung firmware name ($2)" ;;
    *.ozip|*.ofp|*.ops)
      refuse "$1" "an OPPO firmware name ($2)" ;;
    oneos_devpics.tar)
      if [ "$1" != "assets/oneos/files/$safe_devpics_sha256" ] || [ "$3" != "$safe_devpics_sha256" ]; then
        refuse "$1" "an unrecognized device-picture archive ($2)"
      fi ;;
    *.apex|*.capex|*.odex|*.vdex|*.oat|*.tar|*.tar.*)
      refuse "$1" "a system image's file or a package-set archive ($2)" ;;
  esac
}
echo "assets of $(basename "$apk") (bytes, path, the name of a content-addressed file):"
( cd "$W/x" && find . -type f | sed 's|^\./||' | LC_ALL=C sort ) > "$W/entries"
scan_entry() {
  local e=$1 f size sum known k
  f=$W/x/$e
  size=$(wc -c < "$f" | tr -d ' ')
  sum=$(sha256sum "$f" | cut -d' ' -f1)
  known=$(awk -v h="$sum" '$1 == h { $1 = ""; sub(/^ /, ""); print }' "$W/names" | paste -sd, -)
  case "$e" in assets/*) printf '  %10s  %s%s\n' "$size" "$e" "${known:+  = $known}" ;; esac
  name_rule "$e" "$(basename "$e" | tr '[:upper:]' '[:lower:]')" "$sum"
  if [ -n "$known" ]; then
    while IFS= read -r k; do name_rule "$e" "$(printf '%s' "${k%% (*}" | tr '[:upper:]' '[:lower:]')" "$sum"; done < <(tr , '\n' <<< "$known")
  fi
  [ "$size" -le "$max" ] || refuse "$e" "$size bytes, over 64 MiB"
  case "$(hex "$f" 0 4)" in
    feedface|feedfacf|cefaedfe|cffaedfe|cafebabf|bebafeca) refuse "$e" "a Mach-O" ;;
    cafebabe)
      # A fat Mach-O counts its architectures here (a few); a Java class has its version (45 or more).
      [ $((16#$(hex "$f" 4 4))) -ge 45 ] || refuse "$e" "a Mach-O (fat)" ;;
    41454131) refuse "$e" "an AEA archive" ;;
    3aff26ed) refuse "$e" "an Android sparse image" ;;
  esac
  if head -c 32 "$f" | LC_ALL=C grep -aq 'IM4P\|IMG4\|IM4M'; then refuse "$e" "an IMG4 container"; fi
  if [ "$(hex "$f" 0 7)" = 64796c645f7631 ]; then refuse "$e" "a dyld shared cache"; fi
  if [ "$size" -ge 1048576 ]; then
    [ "$(hex "$f" 1080 2)" != 53ef ] || refuse "$e" "an ext4 volume"
    [ "$(hex "$f" 1024 4)" != e0f5e1e2 ] || refuse "$e" "an erofs volume"
    [ "$(hex "$f" 32 4)" != 4e585342 ] || refuse "$e" "an APFS container"
    [ "$(tail -c 512 "$f" | od -An -tx1 -N4 | tr -d " \n")" != 6b6f6c79 ] || refuse "$e" "a .dmg disk image"
  fi
  if grep -qx "$sum" "$W/set-hashes"; then
    refuse "$e" "a package set's file ($sum, $(grep -l "^$sum " "${sets[@]}" | xargs -n1 basename | paste -sd, -))"
  fi
}

# Give each worker a contiguous part of the sorted list. A normal refusal
# finishes the whole part. An aborted worker leaves no valid verdict.
scan_part() {
  local part=$1 e bad=0
  while IFS= read -r e; do
    scan_entry "$e"
  done < "$part"
  printf '%s\n' "$bad" > "$part.verdict"
}
jobs=${JOBS:-$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 1)}
[[ $jobs =~ ^[1-9][0-9]*$ ]] || { echo "check-apk: JOBS must be a positive integer" >&2; exit 2; }
count=$(wc -l < "$W/entries")
if (( count > 0 )); then
  # More workers than entries cannot help, and a very large JOBS can overflow Bash arithmetic.
  if (( ${#jobs} > ${#count} )) || (( jobs > count )); then jobs=$count; fi
  split -a 6 -l "$(( (count - 1) / jobs + 1 ))" "$W/entries" "$W/part-"
  parts=("$W"/part-*)
  pids=()
  for part in "${parts[@]}"; do
    ( trap - EXIT; scan_part "$part" ) > "$part.out" 2> "$part.err" &
    pids+=("$!")
  done
  failed=0
  for i in "${!parts[@]}"; do
    part=${parts[i]}
    if wait "${pids[i]}"; then
      verdict=$(cat "$part.verdict" 2>/dev/null || true)
    else
      verdict=
    fi
    cat "$part.out"
    cat "$part.err" >&2
    case $verdict in
      0) ;;
      1) bad=1 ;;
      *) echo "check-apk: scan failed for ${part##*/}" >&2; failed=1 ;;
    esac
  done
  [ "$failed" = 0 ] || exit 1
fi
if [ "$bad" = 1 ]; then
  echo "check-apk: $(basename "$apk") refused: a OneiOS release carries no package set, image or firmware (docs/releases.md)" >&2
  exit 3
fi
echo "check-apk: $(basename "$apk"): $(wc -l < "$W/entries" | tr -d ' ') entries, no package set, image or firmware ($(wc -l < "$W/set-hashes" | tr -d ' ') set files checked)"
