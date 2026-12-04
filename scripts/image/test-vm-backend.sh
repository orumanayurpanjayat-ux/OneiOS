#!/bin/bash
# Fast, deterministic host test for kernel/build-native-vm.sh and scripts/image/build.sh --vm-backend.
# Uses temporary directories and a minimal mock oneios-tool stub (zero Apple files, zero real IPSW, zero Python).
set -euo pipefail
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)

TMP=$(mktemp -d "${TMPDIR:-/tmp}/oneios-vm-backend-test.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

pass=0
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { pass=$((pass + 1)); echo "ok $pass: $*"; }

# 1. Bash syntax checks.
bash -n "$ROOT/scripts/image/build.sh" "$ROOT/kernel/build-native-vm.sh" "$ROOT/scripts/image/test-vm-backend.sh"
ok "bash -n scripts/image/build.sh kernel/build-native-vm.sh scripts/image/test-vm-backend.sh"

# 2. scripts/image/build.sh --help exits 0 and documents --vm-backend.
help_out=$("$ROOT/scripts/image/build.sh" --help)
printf '%s\n' "$help_out" | grep -q -- '--vm-backend' || fail "build.sh --help did not mention --vm-backend"
printf '%s\n' "$help_out" | grep -q -- '--allow-hosted-kernel' || fail "build.sh --help did not mention --allow-hosted-kernel"
ok "scripts/image/build.sh --help exits 0 and mentions --vm-backend"

# 3. scripts/image/build.sh --vm-backend bogus fails with a clear error.
if err=$("$ROOT/scripts/image/build.sh" --vm-backend bogus 2>&1); then
  fail "build.sh --vm-backend bogus unexpectedly succeeded"
fi
printf '%s\n' "$err" | grep -qE "invalid --vm-backend 'bogus'" || fail "unexpected error for --vm-backend bogus: $err"
ok "scripts/image/build.sh --vm-backend bogus rejected cleanly"

# 4. kernel/build-native-vm.sh --help and --check succeed and verify non-hosted oneios_defconfig.
nv_help=$("$ROOT/kernel/build-native-vm.sh" --help)
printf '%s\n' "$nv_help" | grep -q -- '--check' || fail "build-native-vm.sh --help did not mention --check"
nv_check=$("$ROOT/kernel/build-native-vm.sh" --check)
printf '%s\n' "$nv_check" | grep -q 'no CONFIG_XNU_HOSTED=y' || fail "build-native-vm.sh --check did not confirm non-hosted defconfig: $nv_check"
printf '%s\n' "$nv_check" | grep -q 'out/kernel-native-vm' || fail "build-native-vm.sh --check did not report isolated out/kernel-native-vm: $nv_check"
ok "kernel/build-native-vm.sh --check passes and verifies oneios_defconfig has no CONFIG_XNU_HOSTED=y"

# 5. kernel/build-native-vm.sh --check refuses a hosted defconfig.
if err=$(KERNEL_DEFCONFIG=oneios_hosted_defconfig "$ROOT/kernel/build-native-vm.sh" --check 2>&1); then
  fail "build-native-vm.sh --check accepted oneios_hosted_defconfig"
fi
printf '%s\n' "$err" | grep -q 'CONFIG_XNU_HOSTED=y' || fail "unexpected error for hosted defconfig: $err"
ok "kernel/build-native-vm.sh --check refuses oneios_hosted_defconfig"

# 6. Build a minimal mock fixture + POSIX mock oneios-tool (no Apple files, no FUSE, no Cargo build needed).
MOCK_TOOL=$TMP/mock-oneios-tool
cat > "$MOCK_TOOL" <<'EOF'
#!/bin/bash
set -euo pipefail
cmd=${1:-}; shift || true
case "$cmd" in
  json)
    sub=${1:-}; shift || true
    case "$sub" in
      get)
        def=
        while [ $# -gt 0 ]; do
          case "$1" in
            --default) def=$2; shift 2 ;;
            --json) shift ;;
            *) break ;;
          esac
        done
        file=$1; path=$2
        # Minimal deterministic JSON lookup for flat and one-level nested keys used in build.sh tests.
        val=$(awk -v key="$path" '
          function trim(s) { gsub(/^[[:space:]]+|[[:space:]]+$/, "", s); return s }
          function unquote(s) {
            s = trim(s)
            sub(/,[[:space:]]*$/, "", s)
            if (s ~ /^".*"$/) { sub(/^"/, "", s); sub(/"$/, "", s) }
            return s
          }
          BEGIN { depth = 0; parent = ""; found = 0 }
          {
            line = $0
            if (index(key, ".") > 0) {
              split(key, parts, ".")
              if (line ~ "\"" parts[1] "\"[[:space:]]*:[[:space:]]*\\{") { parent = parts[1]; next }
              if (parent == parts[1]) {
                if (line ~ /\}/) { parent = ""; next }
                if (line ~ "\"" parts[2] "\"[[:space:]]*:") {
                  sub(/^[^:]*:/, "", line)
                  print unquote(line)
                  found = 1
                  exit 0
                }
              }
            } else {
              if (depth <= 1 && line ~ "\"" key "\"[[:space:]]*:") {
                sub(/^[^:]*:/, "", line)
                v = trim(line)
                if (v !~ /^\{/) {
                  print unquote(v)
                  found = 1
                  exit 0
                }
              }
            }
            n_open = gsub(/\{/, "{", line)
            n_close = gsub(/\}/, "}", line)
            depth += n_open - n_close
          }
          END { if (!found) exit 1 }
        ' "$file" 2>/dev/null || true)
        if [ -n "$val" ]; then
          printf '%s\n' "$val"
        elif [ -n "${def+x}" ]; then
          printf '%s\n' "$def"
        else
          exit 1
        fi
        ;;
      set)
        # Accept json set invocations cleanly in mock hook tests.
        exit 0
        ;;
      *) exit 1 ;;
    esac
    ;;
  image)
    sub=${1:-}; shift || true
    case "$sub" in
      profile)
        case "${2:-}" in
          --shell)
            cat <<'SHELL'
P_BUILD=MOCK24
P_VERSION=27.0.1
P_DEVICE=MockDevice1,1
P_BOARD=mockap
P_KERNEL=kernel.kc
P_DATA_SOURCE=private/var
P_SEED=data.seed
P_DATA_UUID=11111111-2222-3333-4444-555555555555
P_EPOCH=1700000000
P_ARCHIVE=Mock.tar.zst
SHELL
            ;;
          --members)
            printf 'os\tos.dmg\tos.dmg\tfalse\t4\tos.img\n'
            printf 'systemos\tsys.dmg\tsys.dmg\tfalse\t4\tsystemos.img\n'
            printf 'app\tapp.dmg\tapp.dmg\tfalse\t4\tapp.img\n'
            ;;
        esac
        ;;
      apfs-info) echo "ok" ;;
      tree-copy)
        mkdir -p "$2"
        echo '{}' > "$3"
        ;;
      seed-pack)
        : > "$3"
        echo '{"format":"tar"}'
        ;;
      manifest)
        echo '{"format":1,"name":"oneios-image"}' > "$2/manifest.json"
        ;;
      verify)
        [ -f "$1/manifest.json" ]
        ;;
      *) exit 1 ;;
    esac
    ;;
  *) exit 1 ;;
esac
EOF
chmod +x "$MOCK_TOOL"

PROFILE=$TMP/mock.toml
echo 'schema = 1' > "$PROFILE"
IN_DIR=$TMP/inputs
mkdir -p "$IN_DIR" "$TMP/osroot/private/var" "$TMP/sysroot" "$TMP/approot"
printf 'APFS' > "$IN_DIR/os.dmg"
printf 'APFS' > "$IN_DIR/sys.dmg"
printf 'APFS' > "$IN_DIR/app.dmg"

run_build() {
  local out_dir=$1; shift
  ONEIOS_TOOL=$MOCK_TOOL INPUTS=$IN_DIR OUT=$out_dir \
    "$ROOT/scripts/image/build.sh" \
    --os-root "$TMP/osroot" --systemos-root "$TMP/sysroot" --app-root "$TMP/approot" \
    --no-pack "$@" "$PROFILE"
}

# 6a. Hosted kernel record (config="oneios_hosted_defconfig") refused for --vm-backend kvm, auto, gunyah.
K_HOSTED=$TMP/k-hosted
mkdir -p "$K_HOSTED"
printf 'FAKEKC' > "$K_HOSTED/kernel.kc"
cat > "$K_HOSTED/xnu.macho.build.json" <<'EOF'
{
  "config": "oneios_hosted_defconfig"
}
EOF

for mode in kvm auto gunyah; do
  if err=$(run_build "$TMP/out-refuse-$mode" --no-hook --kernel "$K_HOSTED/kernel.kc" --vm-backend "$mode" 2>&1); then
    fail "hosted kernel was unexpectedly accepted for --vm-backend $mode"
  fi
  printf '%s\n' "$err" | grep -q 'kernel/build-native-vm.sh' || fail "missing build-native-vm.sh guidance for --vm-backend $mode: $err"
  printf '%s\n' "$err" | grep -q 'oneios_defconfig' || fail "missing oneios_defconfig guidance for --vm-backend $mode: $err"
done
ok "hosted xnu.macho.build.json (config=oneios_hosted_defconfig) refused for --vm-backend kvm, auto, gunyah"

# 6b. Real build-record shape (defconfig + config.XNU_HOSTED=y + hosted=true) also refused for --vm-backend kvm.
K_HOSTED_REAL=$TMP/k-hosted-real
mkdir -p "$K_HOSTED_REAL"
printf 'FAKEKC' > "$K_HOSTED_REAL/kernel.kc"
cat > "$K_HOSTED_REAL/xnu.macho.build.json" <<'EOF'
{
  "defconfig": "oneios_hosted_defconfig",
  "config": {
    "XNU_HOSTED": "y"
  },
  "hosted": true
}
EOF
if err=$(run_build "$TMP/out-refuse-real" --no-hook --kernel "$K_HOSTED_REAL/kernel.kc" --vm-backend kvm 2>&1); then
  fail "real hosted build record was unexpectedly accepted for --vm-backend kvm"
fi
printf '%s\n' "$err" | grep -q 'kernel/build-native-vm.sh' || fail "missing guidance for real hosted record: $err"
ok "real hosted build-record shape (defconfig/CONFIG_XNU_HOSTED/hosted) refused for --vm-backend kvm"

# 6c. Sibling ${kernel%.kc}.build.json with hosted config also refused for --vm-backend kvm.
K_HOSTED_SIB=$TMP/k-hosted-sib
mkdir -p "$K_HOSTED_SIB"
printf 'FAKEKC' > "$K_HOSTED_SIB/custom.kc"
cat > "$K_HOSTED_SIB/custom.build.json" <<'EOF'
{
  "config": "oneios_hosted_defconfig"
}
EOF
if err=$(run_build "$TMP/out-refuse-sib" --no-hook --kernel "$K_HOSTED_SIB/custom.kc" --vm-backend kvm 2>&1); then
  fail "hosted sibling .build.json was unexpectedly accepted for --vm-backend kvm"
fi
ok "hosted sibling \${kernel%.kc}.build.json refused for --vm-backend kvm"

# 6d. Hosted kernel record accepted for default --vm-backend xnuhost (and writes no xnuhost.conf or vm-backend line).
out_xnuhost=$(run_build "$TMP/out-xnuhost" --no-hook --kernel "$K_HOSTED/kernel.kc" --vm-backend xnuhost)
[ ! -e "$TMP/out-xnuhost/MOCK24/overlay/userland/xnuhost.conf" ] || fail "xnuhost default unexpectedly wrote overlay/userland/xnuhost.conf"
if printf '%s\n' "$out_xnuhost" | grep -q '^vm-backend:'; then
  fail "xnuhost default unexpectedly printed vm-backend status line"
fi
ok "hosted kernel accepted for --vm-backend xnuhost (default behavior unchanged)"

# 6e. Hosted kernel record accepted when --allow-hosted-kernel escape hatch is passed.
out_override=$(run_build "$TMP/out-override" --no-hook --kernel "$K_HOSTED/kernel.kc" --vm-backend kvm --allow-hosted-kernel)
printf '%s\n' "$out_override" | grep -q '^vm-backend: kvm (native VM kernel + Project Treble hw-backend=auto; no xnuhost required on unlocked devices)$' \
  || fail "missing vm-backend status line with --allow-hosted-kernel: $out_override"
grep -qx 'vm-backend=kvm' "$TMP/out-override/MOCK24/overlay/userland/xnuhost.conf" || fail "missing vm-backend=kvm in xnuhost.conf"
grep -qx 'hw-backend=auto' "$TMP/out-override/MOCK24/overlay/userland/xnuhost.conf" || fail "missing hw-backend=auto in xnuhost.conf"
ok "hosted kernel accepted with --allow-hosted-kernel and writes vm-backend=kvm + hw-backend=auto"

# 6f. Native kernel record (config="oneios_defconfig") accepted for --vm-backend kvm.
K_NATIVE=$TMP/k-native
mkdir -p "$K_NATIVE"
printf 'FAKEKC' > "$K_NATIVE/kernel.kc"
cat > "$K_NATIVE/xnu.macho.build.json" <<'EOF'
{
  "config": "oneios_defconfig"
}
EOF
out_native=$(run_build "$TMP/out-native" --no-hook --kernel "$K_NATIVE/kernel.kc" --vm-backend kvm)
printf '%s\n' "$out_native" | grep -q '^vm-backend: kvm (native VM kernel + Project Treble hw-backend=auto; no xnuhost required on unlocked devices)$' \
  || fail "missing vm-backend status line for native kernel: $out_native"
grep -qx 'vm-backend=kvm' "$TMP/out-native/MOCK24/overlay/userland/xnuhost.conf" || fail "missing vm-backend=kvm in xnuhost.conf"
grep -qx 'hw-backend=auto' "$TMP/out-native/MOCK24/overlay/userland/xnuhost.conf" || fail "missing hw-backend=auto in xnuhost.conf"
ok "native xnu.macho.build.json (config=oneios_defconfig) accepted for --vm-backend kvm"

# 6g. Existing hook-written overlay/userland/xnuhost.conf is preserved and updated without duplicate keys.
MOCK_HOOK=$TMP/mock-hook.sh
cat > "$MOCK_HOOK" <<'EOF'
#!/bin/bash
set -euo pipefail
mkdir -p "$ONEIOS_OVERLAY/userland"
cat > "$ONEIOS_OVERLAY/userland/xnuhost.conf" <<'CONF'
# hook comment
ram=auto
hw-backend=samsung
CONF
EOF
chmod +x "$MOCK_HOOK"
out_hook=$(run_build "$TMP/out-hook" --hook "$MOCK_HOOK" --kernel "$K_NATIVE/kernel.kc" --vm-backend gunyah)
conf=$TMP/out-hook/MOCK24/overlay/userland/xnuhost.conf
grep -qx 'ram=auto' "$conf" || fail "existing hook setting ram=auto was lost"
grep -qx 'vm-backend=gunyah' "$conf" || fail "missing vm-backend=gunyah in hook-merged xnuhost.conf"
grep -qx 'hw-backend=auto' "$conf" || fail "missing hw-backend=auto in hook-merged xnuhost.conf"
[ "$(grep -c '^hw-backend=' "$conf")" = 1 ] || fail "duplicate hw-backend= lines in $conf"
[ "$(grep -c '^vm-backend=' "$conf")" = 1 ] || fail "duplicate vm-backend= lines in $conf"
ok "existing hook overlay/userland/xnuhost.conf safely updated for --vm-backend gunyah"

echo "test-vm-backend: all $pass checks passed"
