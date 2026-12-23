#!/bin/sh
# Exercise the real Android-takeover CPU-cap loop against a private fake sysfs tree.
set -eu

SELF=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
ROOT=$(cd "$SCRIPT_DIR/../.." && pwd)
SWITCH="$ROOT/runtime/scripts/oneios_switch.sh"
TEST_SH=${ONEIOS_TEST_SH:-/bin/sh}
[ -x "$TEST_SH" ] || { echo "thermal-cap test: shell is not executable: $TEST_SH" >&2; exit 1; }

# The production script refuses ONEIOS_TEST_ROOT when run as root. Keep that safeguard intact in root-run CI too;
# map only this test process to an unprivileged uid in a user namespace (the host suite already requires userns).
if [ "$(id -u)" = 0 ]; then
    command -v unshare >/dev/null 2>&1 || { echo "thermal-cap test: unshare is required to run safely as an unprivileged user" >&2; exit 1; }
    exec unshare --user --map-user=65534 --map-group=65534 -- "$TEST_SH" "$SELF"
fi

TMP_CANDIDATE=${TMPDIR:-/tmp}
[ -d "$TMP_CANDIDATE" ] && [ -w "$TMP_CANDIDATE" ] || TMP_CANDIDATE=/tmp
TMP_BASE=$(cd "$TMP_CANDIDATE" && pwd)
FIXTURE=
cleanup() {
    if [ -n "$FIXTURE" ]; then
        case "$FIXTURE" in
            "$TMP_BASE"/oneios-cpu-cap.*) rm -rf "$FIXTURE" ;;
            *) echo "thermal-cap test: refusing to remove unexpected fixture path: $FIXTURE" >&2; exit 1 ;;
        esac
        FIXTURE=
    fi
}
trap cleanup EXIT

fail() { echo "thermal-cap test: FAIL: $*" >&2; exit 1; }
contains() {
    printf '%s\n' "$OUTPUT" | grep -F "$1" >/dev/null || fail "missing output: $1"
}
equals_file() {
    value=$(cat "$1")
    [ "$value" = "$2" ] || fail "$1: expected '$2', got '$value'"
}

new_fixture() { # <case-tenths-C> <battery-tenths-C>
    FIXTURE=$(mktemp -d "$TMP_BASE/oneios-cpu-cap.XXXXXX")
    case "$FIXTURE" in "$TMP_BASE"/oneios-cpu-cap.*) ;; *) fail "mktemp returned unexpected path: $FIXTURE" ;; esac
    stage="$FIXTURE/data/local/tmp/oneios"
    mkdir -p "$stage/control/base" "$stage/session" "$FIXTURE/bin" \
        "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0" "$FIXTURE/sys/class/power_supply/battery"
    printf 'running\n' > "$stage/control/state"
    printf 'takeover\n' > "$stage/control/base/mode"
    printf '/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 300000 3000000\n' > "$stage/control/base/clocks"
    printf '300000\n' > "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_min_freq"
    printf '3000000\n' > "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq"
    printf '%s\n' "$1" > "$FIXTURE/sys/class/power_supply/battery/lrp"
    printf '%s\n' "$2" > "$FIXTURE/sys/class/power_supply/battery/temp"
    printf '0\n' > "$FIXTURE/thermal-step"
    cat > "$FIXTURE/bin/sleep" <<'FAKE_SLEEP'
#!/bin/sh
t=$ONEIOS_TEST_ROOT
s=$(cat "$t/thermal-step")
s=$((s + 1))
echo "$s" > "$t/thermal-step"
line=$(sed -n "${s}p" "$t/thermal-next")
if [ -n "$line" ]; then
    set -- $line
    if [ "$1" = missing ]; then
        rm -f "$t/sys/class/power_supply/battery/lrp"
    else
        echo "$1" > "$t/sys/class/power_supply/battery/lrp"
    fi
    echo "$2" > "$t/sys/class/power_supply/battery/temp"
else
    echo returned > "$t/data/local/tmp/oneios/control/state"
fi
if [ -f "$t/soc-next" ]; then
    soc=$(sed -n "${s}p" "$t/soc-next")
    if [ -n "$soc" ]; then
        for z in "$t"/sys/class/thermal/thermal_zone*; do
            [ -d "$z" ] && echo "$soc" > "$z/temp"
        done
    fi
fi
FAKE_SLEEP
    chmod 700 "$FIXTURE/bin/sleep"
}

run_cap() {
    if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --cpu-cap 2>&1); then
        return 0
    else
        rc=$?
        printf '%s\n' "$OUTPUT" >&2
        return "$rc"
    fi
}

add_soc_zones() { # <count> <millidegrees>
    i=0
    while [ "$i" -lt "$1" ]; do
        if [ "$i" -lt 20 ]; then name="cpu-0-$i"; else name="gpuss-$((i - 20))"; fi
        d="$FIXTURE/sys/class/thermal/thermal_zone$i"
        mkdir -p "$d"
        printf '%s\n' "$name" > "$d/type"
        printf '%s\n' "$2" > "$d/temp"
        i=$((i + 1))
    done
}

# Case-only level 3 at 50 C must cool one step after three readings below 48 C, without asking for return.
new_fixture 500 300
printf '479 300\n479 300\n479 300\n' > "$FIXTURE/thermal-next"
run_cap || fail "case-only CPU cap loop exited unsuccessfully"
contains "level 3 (50 % of each policy's top; stricter cap from case"
contains "level 2 (65 % of each policy's top; stricter cap from case"
equals_file "$FIXTURE/data/local/tmp/oneios/control/cpu-cap.level" 2
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1950000
[ ! -e "$FIXTURE/data/local/tmp/oneios/session/return.request" ] || fail "case-only level 3 requested return"
cleanup
echo "thermal-cap test: pass (case level 3 cools to level 2 without return)"

# Either a malformed sample or a missing file breaks the streak. One cool read after it cannot lower the cap.
for bad_case in invalid missing; do
    new_fixture 500 300
    printf '479 300\n479 300\n%s 300\n479 300\n' "$bad_case" > "$FIXTURE/thermal-next"
    run_cap || fail "interrupted CPU cap loop exited unsuccessfully"
    equals_file "$FIXTURE/data/local/tmp/oneios/control/cpu-cap.level" 3
    equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1500000
    cleanup
done
echo "thermal-cap test: pass (invalid and missing samples break the cooling streak)"

# Battery level 3 at 55 C must request return even with the case at 35 C, preserving its 60% cap.
new_fixture 350 549
printf '350 549\n' > "$FIXTURE/thermal-next"
run_cap || fail "below-limit battery CPU cap loop exited unsuccessfully"
[ ! -e "$FIXTURE/data/local/tmp/oneios/session/return.request" ] || fail "54.9 C unexpectedly requested return"
equals_file "$FIXTURE/data/local/tmp/oneios/control/cpu-cap.level" 2
cleanup

new_fixture 350 550
# Even after more than the normal recovery dwell, a pending return must keep level 3.
printf '350 500\n350 500\n350 500\n350 500\n' > "$FIXTURE/thermal-next"
run_cap || fail "battery CPU cap loop exited unsuccessfully"
contains "level 3 (60 % of each policy's top; stricter cap from battery"
contains "battery level 3: a return to One UI is asked"
equals_file "$FIXTURE/data/local/tmp/oneios/control/cpu-cap.level" 3
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1800000
grep -F "battery limit: cell 55.0 C" "$FIXTURE/data/local/tmp/oneios/session/return.request" >/dev/null ||
    fail "battery level 3 did not record the return reason"
cleanup
echo "thermal-cap test: pass (battery return starts at 55 C and holds its cap even after cooling)"

s25_fixture() {
    cat > "$FIXTURE/bin/getprop" <<'GETPROP'
#!/bin/sh
case "$1" in
    ro.product.model) echo SM-S931B ;;
    ro.product.device) echo pa1q ;;
    ro.soc.model) echo SM8750 ;;
esac
GETPROP
    chmod 700 "$FIXTURE/bin/getprop"
    mkdir -p "$stage/config"
}

new_fixture 510 300
s25_fixture
: > "$FIXTURE/thermal-next"
run_cap
contains 'policy=off'
equals_file "$stage/control/cpu-cap.level" 0
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 3000000
cleanup
echo 'thermal-cap test: pass (S25 case cap off by default)'

new_fixture 450 300
s25_fixture
printf 's25-case-cpu-cap=1\n' > "$stage/config/xnuhost.conf"
printf '470 300\n510 300\n' > "$FIXTURE/thermal-next"
run_cap
contains 'policy=s25-lrp'
contains 'level 1 (80 % of each policy'
contains 'level 2 (60 % of each policy'
equals_file "$stage/control/cpu-cap.level" 2
[ ! -e "$stage/session/return.request" ] || fail 'S25 case heat alone requested return'
cleanup
echo 'thermal-cap test: pass (S25 opt-in selects the 80/60% cap)'

new_fixture 510 550
s25_fixture
printf 's25-case-cpu-cap=0\n' > "$stage/config/xnuhost.conf"
: > "$FIXTURE/thermal-next"
run_cap
contains 'policy=off'
contains 'battery level 3: a return to One UI is asked'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1800000
cleanup
echo 'thermal-cap test: pass (S25 opt-out still caps battery heat and requests return)'

new_fixture 510 300
s25_fixture
rm "$FIXTURE/sys/class/power_supply/battery/lrp"
mkdir -p "$FIXTURE/sys/class/sec/sec-ap-thermistor"
printf '510\n' > "$FIXTURE/sys/class/sec/sec-ap-thermistor/temperature"
printf 's25-case-cpu-cap=1\n' > "$stage/config/xnuhost.conf"
: > "$FIXTURE/thermal-next"
run_cap
contains 'policy=off'
equals_file "$stage/control/cpu-cap.level" 0
cleanup
echo 'thermal-cap test: pass (S25 opt-in does not act on an unverified fallback sensor)'

# The real switch can only pick DRM when a matching runtime opts in and a card
# exists. A user config or a hosted session must never be switched out from
# under Android's display service.
new_fixture 350 300
mkdir -p "$stage/config" "$FIXTURE/dev/dri"
touch "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq"
cat > "$FIXTURE/bin/xnuhost" <<'HOST_INFO'
#!/bin/sh
cat "$ONEIOS_TEST_ROOT/host-info"
HOST_INFO
chmod 700 "$FIXTURE/bin/xnuhost"
printf 'host-info: device=galaxy-s24-ultra takeover=yes takeover-display=drm (matched)\n' > "$FIXTURE/host-info"
mode_check() {
    ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" ONEIOS_SESSION_MODE="$1" \
        "$TEST_SH" "$SWITCH" --mode-check
}
no_drm_default() {
    if printf '%s\n' "$OUTPUT" | grep -q 'Display backend: drm (S24 Ultra Takeover profile)'; then
        fail 'DRM profile selected unexpectedly'
    fi
}
OUTPUT=$(mode_check takeover)
contains 'MODE OK takeover'
no_drm_default
touch "$FIXTURE/dev/dri/card0"
OUTPUT=$(mode_check takeover)
contains 'Display backend: drm (S24 Ultra Takeover profile)'
printf 'display=shm\n' > "$stage/config/xnuhost.conf"
OUTPUT=$(mode_check takeover)
no_drm_default
rm "$stage/config/xnuhost.conf"
OUTPUT=$(mode_check hosted)
contains 'MODE OK hosted'
no_drm_default
printf 'host-info: device=galaxy-s24-ultra takeover=yes (old runtime)\n' > "$FIXTURE/host-info"
OUTPUT=$(mode_check takeover)
no_drm_default
# Takeover on every phone (2026-12-18): an untested row or an unknown phone runs with a warning; a runtime up
# to 0.1.94 (takeover=no) is still refused, because its xnuhost refuses the session there.
printf 'host-info: device=galaxy-fold5 takeover=untested ipsw-profile=24B91034 (matched by ro.product.model=SM-F946B)\n' > "$FIXTURE/host-info"
OUTPUT=$(mode_check takeover)
contains 'Warning: Android takeover is not tested on this phone (device=galaxy-fold5 takeover=untested'
contains 'MODE OK takeover'
printf 'host-info: device=none takeover=untested (unknown phone; read: ro.product.model=SM-A556B)\n' > "$FIXTURE/host-info"
OUTPUT=$(mode_check takeover)
contains 'Warning: Android takeover is not tested on this phone (device=none'
contains 'MODE OK takeover'
printf 'host-info: device=galaxy-fold5 takeover=no (old runtime)\n' > "$FIXTURE/host-info"
if OUTPUT=$(mode_check takeover 2>&1); then
    fail 'takeover=no was not refused'
fi
contains 'is older than the takeover on every phone'
printf 'host-info: device=galaxy-s24-ultra takeover=yes (matched)\n' > "$FIXTURE/host-info"
OUTPUT=$(mode_check takeover)
if printf '%s\n' "$OUTPUT" | grep -q 'not tested on this phone'; then
    fail 'tested phone warned'
fi
cleanup
echo 'takeover preflight test: pass (DRM profile requires matching runtime and card, respects overrides; untested phones warn, old runtimes refused)'

# A hosted image on its own passed the old native check. Exercise the same
# read-only decision as the app without ever invoking a real phone session.
new_fixture 350 300
mkdir -p "$stage/runtime/bin" "$FIXTURE/dev/dri"
touch "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq"
cat > "$FIXTURE/bin/xnuhost" <<'HOST_INFO'
#!/bin/sh
echo 'host-info: device=galaxy-s25-ultra takeover=yes (matched)'
HOST_INFO
chmod 700 "$FIXTURE/bin/xnuhost"
touch "$stage/runtime/bin/ikernel"
chmod 700 "$stage/runtime/bin/ikernel"
cat > "$stage/runtime/bin/oneios-tool" <<'NATIVE_CHECK'
#!/bin/sh
[ "$*" = "phone ikernel prepare-v54 --local $ONEIOS_TEST_ROOT/data/local/tmp/oneios --check" ] || exit 1
[ ! -f "$ONEIOS_TEST_ROOT/native-warning" ] || echo 'WARNING: linker: diagnostic from linker64' >&2
cat "$ONEIOS_TEST_ROOT/native-result"
test ! -f "$ONEIOS_TEST_ROOT/invalid-root"
NATIVE_CHECK
chmod 700 "$stage/runtime/bin/oneios-tool"
echo 'iKernel root needs preparation before takeover (local image)' > "$FIXTURE/native-result"
OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover)
contains 'iKernel root needs preparation'
contains 'MODE OK takeover'
echo 'iKernel root ready' > "$FIXTURE/native-result"
OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover)
contains 'MODE OK takeover'
touch "$FIXTURE/native-warning"
OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover) || fail 'linker warning hid ready status'
contains 'MODE OK takeover'

# The automatic profile never takes a software-only route, even if an
# older app asks to start hosted XNU or the Gunyah session explicitly.
mkdir -p "$stage/config"
cat > "$FIXTURE/bin/xnuhost" <<'HOST_INFO'
#!/bin/sh
cat "$ONEIOS_TEST_ROOT/host-info"
HOST_INFO
printf 'host-info: device=automatic takeover=untested engine=ikernel metal=required gpu-probe=drm-amdgpu panel=1080x2340 backend=samsung\n' > "$FIXTURE/host-info"
if OUTPUT=$(mode_check hosted); then fail 'automatic profile passed without a GPU host'; fi
contains 'require bin/ikernel-gpuhost'
touch "$stage/runtime/bin/ikernel-gpuhost"
chmod 700 "$stage/runtime/bin/ikernel-gpuhost"
OUTPUT=$(mode_check hosted)
contains 'MODE OK takeover'
contains 'Host profile: host-info: device=automatic takeover=untested engine=ikernel metal=required'
contains 'Display backend: drm (engine=ikernel'
contains 'Warning: Android takeover is not tested'
printf '%s\n' "$OUTPUT" | grep -Fx 'Automatic profile: iKernel with hardware Metal required' >/dev/null || fail 'missing app preflight acknowledgement'
for other in xnu gunyah; do
    if OUTPUT=$(ONEIOS_ENGINE=$other mode_check takeover); then fail "automatic profile accepted $other"; fi
    contains 'require engine=ikernel'
done
for bad in ikernel-gpu-host=off ikernel-gpu-host=/wrong gpu=2d engine=xnu; do
    echo "$bad" > "$stage/config/xnuhost.conf"
    if OUTPUT=$(mode_check takeover); then fail "automatic profile accepted $bad"; fi
    contains 'PREFLIGHT REFUSED: automatic profiles require'
done
printf 'ikernel-gpu-host=auto\ngpu=auto\n' > "$stage/config/xnuhost.conf"
OUTPUT=$(ONEIOS_ENGINE=ikernel ONEIOS_REQUIRE_METAL=1 mode_check takeover)
contains 'Automatic profile: iKernel with hardware Metal required'
contains 'Host profile: host-info: device=automatic'
rm "$stage/config/xnuhost.conf" "$stage/runtime/bin/ikernel-gpuhost"
printf 'host-info: device=automatic takeover=untested (old runtime)\n' > "$FIXTURE/host-info"
if OUTPUT=$(mode_check hosted); then fail 'automatic profile accepted a missing Metal requirement'; fi
contains 'require a runtime with iKernel and hardware Metal enforcement'
printf 'host-info: device=none takeover=untested (host-device=none: detection off; read: no property area)\n' > "$FIXTURE/host-info"
if OUTPUT=$(ONEIOS_ENGINE=ikernel ONEIOS_REQUIRE_METAL=1 mode_check takeover); then fail 'automatic switch accepted host-device=none'; fi
contains 'automatic profile detection is off (host-device=none in xnuhost.conf). Remove host-device=none or set host-device=auto'
printf 'host-info: device=galaxy-s25-ultra takeover=yes (matched)\n' > "$FIXTURE/host-info"
if OUTPUT=$(ONEIOS_ENGINE=ikernel ONEIOS_REQUIRE_METAL=1 mode_check takeover); then fail 'automatic switch accepted a changed identity'; fi
contains 'the automatic profile was not detected'
contains 'host-info: device=galaxy-s25-ultra'
OUTPUT=$(mode_check hosted)
contains 'MODE OK hosted'
contains 'Host profile: host-info: device=galaxy-s25-ultra'
echo 'automatic profile preflight test: pass (iKernel, DRM, Metal, conflicting engines, missing GPU host, host-device=none, named phone)'

printf '%s\n' 'iKernel root needs preparation before takeover (local image)' 'unexpected second line' > "$FIXTURE/native-result"
if OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover); then fail 'ambiguous preparation response passed'; fi
contains 'PREFLIGHT REFUSED: iKernel root check returned an unexpected result'
echo 'dyld cache missing' > "$FIXTURE/native-result"
touch "$FIXTURE/invalid-root"
if OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover); then fail 'incomplete root passed'; fi
contains 'PREFLIGHT REFUSED: dyld cache missing'
printf '%s\n' 'oneios-tool phone ikernel: incomplete root' 'dyld cache missing' 'Keep existing data' > "$FIXTURE/native-result"
if OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover); then fail 'multiline failure passed'; fi
contains 'PREFLIGHT REFUSED: oneios-tool phone ikernel: incomplete root dyld cache missing Keep existing data'
: > "$FIXTURE/native-result"
if OUTPUT=$(ONEIOS_ENGINE=ikernel mode_check takeover); then fail 'missing status passed'; fi
contains 'PREFLIGHT REFUSED: iKernel root check failed (oneios-tool exit 1)'
OUTPUT=$(ONEIOS_ENGINE=xnu mode_check hosted)
contains 'MODE OK hosted'
cleanup
echo 'native preflight test: pass (first install, prepared, incomplete, hosted)'

# S26 thermal B1: the clock policy is picked only for an SM-S948B iKernel takeover; the boot ceilings and their
# One UI rollback values are written, verified, and restored through the return script's own clocks_restore path.
new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
cat > "$FIXTURE/bin/xnuhost" <<'HOST_INFO'
#!/bin/sh
cat "$ONEIOS_TEST_ROOT/host-info"
HOST_INFO
cat > "$FIXTURE/bin/getprop" <<'GETPROP'
#!/bin/sh
case "$1" in
    ro.product.model) cat "$ONEIOS_TEST_ROOT/product-model" ;;
esac
GETPROP
chmod 700 "$FIXTURE/bin/xnuhost" "$FIXTURE/bin/getprop"
pick_clocks() { # <engine> <host-info> <model>
    printf '%s\n' "$2" > "$FIXTURE/host-info"
    printf '%s\n' "$3" > "$FIXTURE/product-model"
    if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_ENGINE="$1" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" \
        "$TEST_SH" "$SWITCH" --clocks-pick 2>&1); then
        return 0
    else
        rc=$?
        printf '%s\n' "$OUTPUT" >&2
        return "$rc"
    fi
}
pick_clocks ikernel 'host-info: device=galaxy-s26-ultra takeover=yes clocks-top=oneui (matched by ro.product.model=SM-S948B)' SM-S948B ||
    fail 'SM-S948B iKernel host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=1'
pick_clocks ikernel 'host-info: device=galaxy-s26-ultra takeover=yes clocks-top=oneui (matched by ro.product.model=SM-S948B)' SM-S948U ||
    fail 'non-SM-S948B S26 host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=0'
pick_clocks ikernel 'host-info: device=galaxy-s25-ultra takeover=yes clocks-top=oneui (matched by ro.product.model=SM-S938B)' SM-S938B ||
    fail 'S25 Ultra iKernel clocks-top=oneui host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=0'
pick_clocks ikernel 'host-info: device=galaxy-s25 takeover=yes clocks-top=oneui (matched by ro.product.model=SM-S931B)' SM-S931B ||
    fail 'S25 iKernel clocks-top=oneui host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=0'
pick_clocks ikernel 'host-info: device=galaxy-s24-ultra takeover=yes takeover-display=drm (matched by ro.product.model=SM-S928B)' SM-S928B ||
    fail 'S24 Ultra iKernel clocks-top=hardware host-info failed'
contains 'CPU clock ceiling: clocks-top=hardware'
contains 'S26_SOC_POLICY=0'
pick_clocks ikernel 'host-info: device=galaxy-s24-ultra takeover=yes clocks-top=oneui takeover-display=drm (matched by ro.product.model=SM-S928B)' SM-S928B ||
    fail 'S24 Ultra iKernel explicit clocks-top=oneui host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=0'
pick_clocks hosted 'host-info: device=galaxy-s26-ultra takeover=yes clocks-top=oneui (matched by ro.product.model=SM-S948B)' SM-S948B ||
    fail 'hosted S26 host-info failed'
contains 'CPU clock ceiling: clocks-top=oneui'
contains 'S26_SOC_POLICY=0'
cleanup
echo 'S26 thermal test: pass (clocks-top=oneui respected under iKernel; S26_SOC_POLICY scoped to SM-S948B iKernel)'

add_gpu_nodes() {
    mkdir -p "$FIXTURE/sys/kernel/gpu" "$FIXTURE/sys/class/kgsl/kgsl-3d0"
    printf '/sys/kernel/gpu/gpu_max_clock 1200000000 1200000000\n' >> "$stage/control/base/clocks"
    printf '300000000 600000000 900000000 1200000000\n' > "$FIXTURE/sys/kernel/gpu/gpu_freq_table"
    printf '1200000000\n' > "$FIXTURE/sys/kernel/gpu/gpu_max_clock"
    printf '/sys/class/kgsl/kgsl-3d0/max_gpuclk 1200000000 1200000000\n' >> "$stage/control/base/clocks"
    printf '300000000 600000000 900000000 1200000000\n' > "$FIXTURE/sys/class/kgsl/kgsl-3d0/gpu_available_frequencies"
    printf '1200000000\n' > "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk"
}

# A stable 86 C must retry the same target after a failed write, even without a level transition.
gpu_failure_fixture() {
    new_fixture 350 300
    add_soc_zones 27 86000
    printf '1\n' > "$stage/control/base/s26-soc-policy"
    printf '350 300\n350 300\n' > "$FIXTURE/thermal-next"
    add_gpu_nodes
}

expect_gpu_return() {
    run_cap || fail 'S26 GPU failure loop exited unsuccessfully'
    [ ! -e "$stage/control/cpu-cap.soc-ready" ] || fail 'S26 declared ready without both GPU ceilings'
    grep -F 'S26_SOC: GPU cap verification failed' "$stage/session/return.request" >/dev/null ||
        fail 'S26 missing return request after three failed GPU ticks'
}
# A successful write with no readable ceiling is not evidence of an applied cap.
gpu_failure_fixture
ln -sf /dev/null "$FIXTURE/sys/kernel/gpu/gpu_max_clock"
expect_gpu_return
cleanup

# The battery guard must still request return when the junction cap already wins.
gpu_failure_fixture
echo 550 > "$FIXTURE/sys/class/power_supply/battery/temp"
run_cap || fail 'S26 battery guard failed'
grep -F 'battery limit: cell 55.0 C' "$stage/session/return.request" >/dev/null ||
    fail 'S26 junction cap masked the battery return'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1500000
cleanup


gpu_failure_fixture
chmod 400 "$FIXTURE/sys/kernel/gpu/gpu_max_clock" "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk"
expect_gpu_return
equals_file "$FIXTURE/sys/kernel/gpu/gpu_max_clock" 1200000000
equals_file "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk" 1200000000
cleanup

gpu_failure_fixture
sed '/max_gpuclk/d' "$stage/control/base/clocks" > "$FIXTURE/incomplete"
mv "$FIXTURE/incomplete" "$stage/control/base/clocks"
expect_gpu_return
cleanup

gpu_failure_fixture
chmod 400 "$FIXTURE/sys/kernel/gpu/gpu_max_clock"
cat >> "$FIXTURE/bin/sleep" <<'RESTORE_GPU'
if [ "$s" = 1 ]; then
    if [ -e "$t/data/local/tmp/oneios/control/cpu-cap.soc-ready" ]; then
        touch "$t/early-ready"
    fi
    chmod 600 "$t/sys/kernel/gpu/gpu_max_clock"
fi
RESTORE_GPU
run_cap || fail 'S26 GPU retry loop exited unsuccessfully'
[ ! -e "$FIXTURE/early-ready" ] || fail 'S26 marked ready before GPU retry'
equals_file "$stage/control/cpu-cap.soc-ready" 1
equals_file "$FIXTURE/sys/kernel/gpu/gpu_max_clock" 600000000
equals_file "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk" 600000000
[ ! -e "$stage/session/return.request" ] || fail 'S26 transient GPU failure requested return'
cleanup
echo 'S26 thermal test: pass (missing, denied and transient GPU ceilings)'

new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
add_soc_zones 26 30000
printf '1\n' > "$stage/control/base/s26-soc-policy"
add_gpu_nodes
: > "$FIXTURE/thermal-next"
run_cap || fail 'S26 sensor-unavailable loop exited unsuccessfully'
contains 'S26_SOC: sensor_unavailable'
contains 'S26_SOC_READY: 26 sensors, 30000 mC'
equals_file "$stage/control/cpu-cap.level" 3
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1500000
[ ! -e "$stage/session/return.request" ] || fail 'S26 sensor-unavailable requested return'
cleanup
echo 'S26 thermal test: pass (fewer than 27 sensors cap at 50% without return)'

new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
add_soc_zones 27 30000
printf '1\n' > "$stage/control/base/s26-soc-policy"
add_gpu_nodes
: > "$FIXTURE/thermal-next"
run_cap || fail 'S26 sensor-ready loop exited unsuccessfully'
contains 'S26_SOC_READY: 27 sensors, 30000 mC'
equals_file "$stage/control/cpu-cap.soc-ready" 1
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 3000000
[ ! -e "$stage/session/return.request" ] || fail 'cool S26 sensors requested return'
cleanup
echo 'S26 thermal test: pass (27 valid sensors report ready without capping)'

new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
add_soc_zones 27 71000
printf '1\n' > "$stage/control/base/s26-soc-policy"
add_gpu_nodes
printf '350 300\n350 300\n350 300\n350 300\n' > "$FIXTURE/thermal-next"
printf '79000\n86000\n30000\n30000\n' > "$FIXTURE/soc-next"
run_cap || fail 'S26 threshold loop exited unsuccessfully'
contains 'S26_SOC: 71000 mC (cpu-0-0), cap=80%'
contains 'S26_SOC: 79000 mC (cpu-0-0), cap=60%'
contains 'S26_SOC: 86000 mC (cpu-0-0), cap=50%'
contains 'S26_SOC_GPU: 80% of top: /sys/kernel/gpu/gpu_max_clock=900000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=900000000'
contains 'S26_SOC_GPU: 60% of top: /sys/kernel/gpu/gpu_max_clock=600000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=600000000'
contains 'S26_SOC_GPU: 50% of top: /sys/kernel/gpu/gpu_max_clock=600000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=600000000'
equals_file "$stage/control/cpu-cap.level" 3
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1500000
equals_file "$FIXTURE/sys/kernel/gpu/gpu_max_clock" 600000000
equals_file "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk" 600000000
[ ! -e "$stage/session/return.request" ] || fail 'S26 thermal limit requested return instead of capping'
cleanup
echo 'S26 thermal test: pass (80/60/50% thresholds cap CPU/GPU without return)'

# A hot SoC that cools goes back up one cap level after 24 quarter-second ticks (3 x 2 s readings):
# 50 % -> 60 % at <=83 C, 60 % -> 80 % at <=76 C, and 80 % -> 100 % at <=68 C, with GPU clocks restored.
new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
add_soc_zones 27 86000
printf '1\n' > "$stage/control/base/s26-soc-policy"
add_gpu_nodes
i=0
while [ "$i" -lt 72 ]; do
    printf '350 300\n' >> "$FIXTURE/thermal-next"
    printf '30000\n' >> "$FIXTURE/soc-next"
    i=$((i + 1))
done
run_cap || fail 'S26 recovery loop exited unsuccessfully'
contains 'S26_SOC: 86000 mC (cpu-0-0), cap=50%'
contains 'S26_SOC: 30000 mC (cpu-0-0), cap=60%'
contains 'S26_SOC: 30000 mC (cpu-0-0), cap=80%'
contains 'S26_SOC: 30000 mC (cpu-0-0), cap=100%'
contains 'S26_SOC_GPU: 50% of top: /sys/kernel/gpu/gpu_max_clock=600000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=600000000'
contains 'S26_SOC_GPU: 60% of top: /sys/kernel/gpu/gpu_max_clock=600000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=600000000'
contains 'S26_SOC_GPU: 80% of top: /sys/kernel/gpu/gpu_max_clock=900000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=900000000'
contains 'S26_SOC_GPU: 100% of top: /sys/kernel/gpu/gpu_max_clock=1200000000 /sys/class/kgsl/kgsl-3d0/max_gpuclk=1200000000'
equals_file "$stage/control/cpu-cap.level" 0
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 3000000
equals_file "$FIXTURE/sys/kernel/gpu/gpu_max_clock" 1200000000
equals_file "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk" 1200000000
[ ! -e "$stage/session/return.request" ] || fail 'S26 recovery requested return'
cleanup
echo 'S26 thermal test: pass (50/60/80% caps recover to 100% CPU/GPU after cooling)'

# 84 C is above the 2 C hysteresis release threshold (83 C): 50 % holds even after 30 hotter samples.
new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
add_soc_zones 27 86000
printf '1\n' > "$stage/control/base/s26-soc-policy"
add_gpu_nodes
i=0
while [ "$i" -lt 30 ]; do
    printf '350 300\n' >> "$FIXTURE/thermal-next"
    printf '84000\n' >> "$FIXTURE/soc-next"
    i=$((i + 1))
done
run_cap || fail 'S26 hysteresis loop exited unsuccessfully'
contains 'S26_SOC: 86000 mC (cpu-0-0), cap=50%'
equals_file "$stage/control/cpu-cap.level" 3
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1500000
equals_file "$FIXTURE/sys/kernel/gpu/gpu_max_clock" 600000000
equals_file "$FIXTURE/sys/class/kgsl/kgsl-3d0/max_gpuclk" 600000000
[ ! -e "$stage/session/return.request" ] || fail 'S26 hysteresis test requested return'
cleanup
echo 'S26 thermal test: pass (84 C does not release the 83 C hysteresis)'

new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup"
for spec in '0 300000 3000000 3000000' '6 500000 3200000 3200000' '7 400000 2600000 2600000'; do
    set -- $spec
    d="$FIXTURE/sys/devices/system/cpu/cpufreq/policy$1"
    mkdir -p "$d"
    echo "$2" > "$d/cpuinfo_min_freq"
    echo "$3" > "$d/cpuinfo_max_freq"
    echo "$2" > "$d/scaling_min_freq"
    echo "$4" > "$d/scaling_max_freq"
done
clocks_field() { # <node> <2=old|3=new>
    awk -v n="$1" -v c="$2" '$1 == n { print $c; exit }' "$stage/control/base/clocks"
}
ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_CLOCKS_TOP=hardware S26_SOC_POLICY=0 "$TEST_SH" "$SWITCH" --clocks-save \
    > "$FIXTURE/clocks-save-hw.log" 2>&1 || fail 'S26 clocks_save (hardware) failed'
[ ! -e "$stage/control/base/s26-soc-policy" ] || fail 'non-S26 clocks_save wrote the S26 policy marker'
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 3)" = 3000000 ] ||
    fail 'non-S26 clocks_save changed policy0 top'
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 3)" = 3200000 ] ||
    fail 'non-S26 clocks_save changed policy6 top'
ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_CLOCKS_TOP=hardware S26_SOC_POLICY=1 "$TEST_SH" "$SWITCH" --clocks-save \
    > "$FIXTURE/clocks-save-s26.log" 2>&1 || fail 'S26 clocks_save (S26) failed'
equals_file "$stage/control/base/s26-soc-policy" 1
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 3)" = 2112000 ] ||
    fail 'S26 clocks_save did not cap policy0 at 2112000'
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 3)" = 2438400 ] ||
    fail 'S26 clocks_save did not cap policy6 at 2438400'
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy7/scaling_max_freq 3)" = 2600000 ] ||
    fail 'S26 clocks_save changed an unrelated policy'
[ "$(clocks_field /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2)" = 3000000 ] ||
    fail 'S26 clocks_save did not preserve policy0 One UI value'
ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --clocks-tops > "$FIXTURE/clocks-tops.log" 2>&1 ||
    fail 'S26 clocks_tops failed'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 2112000
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq" 2438400
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy7/scaling_max_freq" 2600000
[ -e "$stage/control/clocks.set" ] || fail 'clocks_tops did not mark clocks.set'
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --s26-verify-clocks 2>&1) ||
    fail 'S26 boot ceiling readback verification failed'
contains 'S26_SOC_BOOT_CLOCKS=VERIFIED'
echo 2500000 > "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --s26-verify-clocks 2>&1); then
    fail 'S26 boot ceiling readback accepted an over-limit policy6 clock'
fi
echo 2438400 > "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$ROOT/runtime/scripts/oneios_return.sh" --clocks-restore 2>&1) ||
    fail 'return clocks restore failed'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 3000000
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq" 3200000
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy7/scaling_max_freq" 2600000
[ ! -e "$stage/control/clocks.set" ] || fail 'return clocks restore left clocks.set'
grep -F 'policy0/scaling_max_freq' "$FIXTURE/data/local/tmp/oneios/return.log" >/dev/null ||
    fail 'return clocks restore did not log the restored policy0'
cleanup
echo 'S26 thermal test: pass (boot ceilings verify and the return restores One UI values)'

# HYPER-HAL cpufreq_max_limit latch (issue #444):
# 1. At cap level 0 with target -1 in control/base/clocks, a drifted positive cap (1843200) is released back to -1
#    and logged once.
add_cpufreq_limit() { # <saved-old> <saved-target> <live-value>
    mkdir -p "$FIXTURE/sys/devices/system/cpu/cpufreq_limit"
    printf '/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit %s %s\n' "$1" "$2" >> "$stage/control/base/clocks"
    printf '%s\n' "$3" > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
}

new_fixture 350 300
add_cpufreq_limit -1 -1 -1
printf '350 300\n350 300\n' > "$FIXTURE/thermal-next"
cat >> "$FIXTURE/bin/sleep" <<'LATCH_LIMIT'
if [ "$s" = 1 ]; then
    echo 1843200 > "$t/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
elif [ "$s" = 2 ]; then
    echo 1843200 > "$t/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
fi
LATCH_LIMIT
run_cap || fail 'cpufreq_max_limit release test failed'
contains 'cpufreq_max_limit drifted to 1843200 at level 0: released -> -1'
[ "$(printf '%s\n' "$OUTPUT" | grep -cF 'cpufreq_max_limit drifted')" -eq 1 ] ||
    fail 'cpufreq_max_limit release should log once per session'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" -1
equals_file "$stage/control/cpu-cap.level" 0
cleanup
echo 'thermal-cap test: pass (drifted cpufreq_max_limit released to -1 at level 0 and logged once)'

# 2. When control/base/clocks target is not -1 (e.g. clocks-top=oneui), cpufreq_max_limit is never released.
new_fixture 350 300
add_cpufreq_limit 2400000 2400000 1843200
: > "$FIXTURE/thermal-next"
run_cap || fail 'cpufreq_max_limit non--1 target test failed'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 1843200
cleanup
echo 'thermal-cap test: pass (cpufreq_max_limit preserved when clocks target is not -1)'

# 3. When battery cap level >= 1 (50 C) or 55 C safeguard is latched, cpufreq_max_limit is NOT released and the
#    55 C battery safeguard still requests return and holds the 60% cap even after cooling.
new_fixture 350 500
add_cpufreq_limit -1 -1 1843200
: > "$FIXTURE/thermal-next"
run_cap || fail 'cpufreq_max_limit level 1 guard test failed'
equals_file "$stage/control/cpu-cap.level" 1
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 1843200
cleanup

new_fixture 350 550
add_cpufreq_limit -1 -1 1843200
printf '350 400\n350 400\n350 400\n350 400\n' > "$FIXTURE/thermal-next"
run_cap || fail 'cpufreq_max_limit 55 C safeguard test failed'
contains 'battery level 3: a return to One UI is asked'
equals_file "$stage/control/cpu-cap.level" 3
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1800000
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 1843200
grep -F 'battery limit: cell 55.0 C' "$stage/session/return.request" >/dev/null ||
    fail '55 C safeguard did not request return when cpufreq_max_limit was present'
cleanup
echo 'thermal-cap test: pass (cpufreq_max_limit not released during battery cap or 55 C safeguard)'

# S26 Ultra boot ceiling & thermal cap fallback when per-policy scaling_max_freq is Permission denied (#451):
# (a) Preserved Samsung global cpufreq_max_limit (2112000) + denied per-policy scaling_max_freq -> boot ceiling
#     verifies without ever releasing cpufreq_max_limit to -1, and --cpu-cap enforces SoC/battery caps via
#     cpufreq_max_limit fallback without releasing it at level 0.
new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup" "$FIXTURE/sys/devices/system/cpu/cpufreq_limit"
for spec in '0 384000 3628800 2112000' '6 768000 4339200 2112000'; do
    set -- $spec
    d="$FIXTURE/sys/devices/system/cpu/cpufreq/policy$1"
    mkdir -p "$d"
    echo "$2" > "$d/cpuinfo_min_freq"
    echo "$3" > "$d/cpuinfo_max_freq"
    echo "$4" > "$d/scaling_min_freq"
    echo "$4" > "$d/scaling_max_freq"
done
echo 2112000 > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
echo -1 > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_min_limit"
ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_CLOCKS_TOP=oneui S26_SOC_POLICY=1 "$TEST_SH" "$SWITCH" --clocks-save \
    > "$FIXTURE/s26-fallback-save.log" 2>&1 || fail 'S26 fallback clocks_save failed'
chmod 400 "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq" \
    "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" \
    "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_min_freq" \
    "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --clocks-tops 2>&1) ||
    fail 'S26 fallback clocks_tops failed'
contains 'cpufreq_max_limit 2112000 kept (reads 2112000; S26 per-policy scaling_max_freq not writable)'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 2112000
equals_file "$stage/control/base/s26-cpufreq-limit" 2112000
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --s26-verify-clocks 2>&1) ||
    fail 'S26 fallback boot ceiling verification failed with preserved cpufreq_max_limit'
contains 'S26_SOC_BOOT_CLOCKS=VERIFIED'
# Thermal cap loop with denied per-policy nodes: preserves 2112000 at level 0 and scales cpufreq_max_limit on SoC heat.
add_soc_zones 27 30000
add_gpu_nodes
printf '350 300\n350 300\n350 300\n350 300\n' > "$FIXTURE/thermal-next"
printf '30000\n71000\n86000\n86000\n' > "$FIXTURE/soc-next"
run_cap || fail 'S26 cpufreq_max_limit fallback thermal loop failed'
contains 'S26_SOC: 71000 mC (cpu-0-0), cap=80%'
contains 'cpufreq_max_limit=1689600'
contains 'S26_SOC: 86000 mC (cpu-0-0), cap=50%'
contains 'cpufreq_max_limit=1056000'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 1056000
equals_file "$stage/control/cpu-cap.level" 3
# Battery >= 55 C with denied per-policy nodes still enforces 60% via cpufreq_max_limit and requests return.
printf 'running\n' > "$stage/control/state"
printf '0\n' > "$FIXTURE/thermal-step"
printf '2112000\n' > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
printf '550\n' > "$FIXTURE/sys/class/power_supply/battery/temp"
for z in "$FIXTURE"/sys/class/thermal/thermal_zone*; do printf '30000\n' > "$z/temp"; done
printf '350 400\n350 400\n350 400\n350 400\n' > "$FIXTURE/thermal-next"
rm -f "$FIXTURE/soc-next" "$stage/session/return.request"
run_cap || fail 'S26 cpufreq_max_limit fallback 55 C battery guard failed'
contains 'battery level 3: a return to One UI is asked'
contains 'cpufreq_max_limit=1267200'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 1267200
equals_file "$stage/control/cpu-cap.level" 3
grep -F 'battery limit: cell 55.0 C' "$stage/session/return.request" >/dev/null ||
    fail 'S26 cpufreq_max_limit fallback did not request return at 55 C'
cleanup
echo 'S26 thermal test: pass (denied per-policy scaling_max_freq uses cpufreq_max_limit ceiling and thermal fallback)'

# (b) Uncapped cpufreq_max_limit (-1) + denied per-policy scaling_max_freq writes 2112000 fallback, and if
#     policy readbacks stay above boot ceilings (ineffective or unwritable fallback), verification still fails safely.
new_fixture 350 300
mkdir -p "$FIXTURE/proc" "$FIXTURE/sys/fs/cgroup" "$FIXTURE/sys/devices/system/cpu/cpufreq_limit"
for spec in '0 384000 3628800 3628800' '6 768000 4339200 4339200'; do
    set -- $spec
    d="$FIXTURE/sys/devices/system/cpu/cpufreq/policy$1"
    mkdir -p "$d"
    echo "$2" > "$d/cpuinfo_min_freq"
    echo "$3" > "$d/cpuinfo_max_freq"
    echo "$2" > "$d/scaling_min_freq"
    echo "$4" > "$d/scaling_max_freq"
done
echo -1 > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_CLOCKS_TOP=oneui S26_SOC_POLICY=1 "$TEST_SH" "$SWITCH" --clocks-save \
    > "$FIXTURE/s26-ineff-save.log" 2>&1 || fail 'S26 ineffective fallback clocks_save failed'
chmod 400 "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" \
    "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --clocks-tops 2>&1) ||
    fail 'S26 ineffective fallback clocks_tops failed'
contains 'cpufreq_max_limit -1 -> 2112000 (reads 2112000; S26 global ceiling fallback)'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 2112000
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --s26-verify-clocks 2>&1); then
    fail 'S26 boot ceiling verification passed despite policies remaining above boot limits'
fi
# Unwritable cpufreq_max_limit too -> fails safely.
chmod 600 "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
echo -1 > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
chmod 400 "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --clocks-tops 2>&1) ||
    fail 'S26 unwritable fallback clocks_tops failed'
contains 'cpufreq_max_limit -1 -> 2112000 not written (left at -1; S26 global ceiling fallback)'
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$SWITCH" --s26-verify-clocks 2>&1); then
    fail 'S26 boot ceiling verification passed with unwritable cpufreq_max_limit and over-limit policies'
fi
cleanup
echo 'S26 thermal test: pass (ineffective or unwritable cpufreq_max_limit fallback still fails verification safely)'

# S25 Ultra CPU restoration failsafe false positive (#449):
# Helper fixture for oneios_return.sh --clocks-restore with TAKEOVER=1 and CAP_LEVEL=2.
new_return_clocks_fixture() { # <saved-old> <live-policy6>
    new_fixture 350 300
    mkdir -p "$FIXTURE/proc/sys/kernel" "$FIXTURE/sys/fs/cgroup" \
        "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6" \
        "$FIXTURE/sys/devices/system/cpu/cpufreq_limit"
    printf '#!/bin/sh\nexit 0\n' > "$FIXTURE/bin/sleep"
    printf '#!/bin/sh\nexit 0\n' > "$FIXTURE/bin/sync"
    printf '#!/bin/sh\nexit 0\n' > "$FIXTURE/bin/kill"
    printf '#!/bin/sh\necho 1000\n' > "$FIXTURE/bin/now"
    printf '#!/bin/sh\necho "$*" >> "$ONEIOS_TEST_ROOT/setprop.log"\n' > "$FIXTURE/bin/setprop"
    chmod 700 "$FIXTURE/bin/sleep" "$FIXTURE/bin/sync" "$FIXTURE/bin/kill" "$FIXTURE/bin/now" "$FIXTURE/bin/setprop"
    printf 'takeover\n' > "$stage/control/base/mode"
    printf '2\n' > "$stage/control/cpu-cap.level"
    printf '1000\n' > "$stage/control/clocks.set"
    printf '/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit %s -1\n' "$1" > "$stage/control/base/clocks"
    printf '/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq %s %s\n' "$1" "$1" >> "$stage/control/base/clocks"
    printf '%s\n' -1 > "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit"
    printf '%s\n' "$2" > "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
}

# (a) Denied scaling_max_freq write whose effective readback already equals One UI's saved value -> no false failsafe.
new_return_clocks_fixture 3283200 3283200
chmod 400 "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$ROOT/runtime/scripts/oneios_return.sh" --clocks-restore 2>&1) ||
    fail 'return clocks_restore triggered false failsafe when readback matched saved One UI value'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit" 3283200
[ ! -e "$stage/return.outcome" ] || fail 'return clocks_restore wrote failsafe outcome despite matching readback'
[ ! -e "$FIXTURE/setprop.log" ] || fail 'return clocks_restore triggered reboot despite matching readback'
contains 'no takeover cap remains'
cleanup

# (b) Denied scaling_max_freq write still capped below saved One UI value -> failsafe MUST fire.
new_return_clocks_fixture 3283200 1969920
chmod 400 "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$ROOT/runtime/scripts/oneios_return.sh" --clocks-restore 2>&1); then
    fail 'return clocks_restore did not fire failsafe when policy6 stayed capped below One UI value'
fi
contains "FAILSAFE: the Android takeover's CPU cap is still in force"
grep -F "the Android takeover's CPU cap is still in force" "$stage/return.outcome" >/dev/null ||
    fail 'return clocks_restore did not record failsafe outcome when still capped'
grep -F 'sys.powerctl reboot,oneios-inplace-failsafe' "$FIXTURE/setprop.log" >/dev/null ||
    fail 'return clocks_restore did not request failsafe reboot when still capped'
cleanup

# (c) Unreadable scaling_max_freq readback -> failsafe MUST fire.
new_return_clocks_fixture 3283200 3283200
chmod 000 "$FIXTURE/sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" "$TEST_SH" "$ROOT/runtime/scripts/oneios_return.sh" --clocks-restore 2>&1); then
    fail 'return clocks_restore did not fire failsafe when policy6 scaling_max_freq was unreadable'
fi
contains "FAILSAFE: the Android takeover's CPU cap is still in force"
contains 'unreadable'
grep -F 'sys.powerctl reboot,oneios-inplace-failsafe' "$FIXTURE/setprop.log" >/dev/null ||
    fail 'return clocks_restore did not request failsafe reboot on unreadable scaling_max_freq'
cleanup
echo 'return clocks-restore test: pass (verified readback avoids false failsafe; still-capped and unreadable still trigger failsafe)'

# Misleading "old runtime" error on bad xnuhost.conf key (#425 bug #2):
new_fixture 350 300
mkdir -p "$stage/config"
touch "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq"
cat > "$FIXTURE/bin/xnuhost" <<'CONF_XNUHOST'
#!/bin/sh
# Stand-in mimicking runtime/xnuhost/src/config.rs strict --config parsing.
while [ $# -gt 0 ]; do
    case "$1" in
        --config)
            cf=$2
            shift 2
            line_no=0
            while IFS= read -r l || [ -n "$l" ]; do
                line_no=$((line_no + 1))
                case "$l" in ''|\#*) continue ;; esac
                k=${l%%=*}
                case "$k" in
                    oneios-*)
                        echo "xnuhost: $cf:$line_no: bad setting $k" >&2
                        exit 2 ;;
                    vm-backend)
                        echo "WARNING: linker: diagnostic from linker64" >&2
                        echo "xnuhost: $cf:$line_no: bad setting vm-backend (expected one of: xnuhost, auto, kvm, gunyah)" >&2
                        exit 2 ;;
                esac
            done < "$cf" ;;
        *) shift ;;
    esac
done
echo 'host-info: device=galaxy-s24-ultra takeover=yes (matched)'
CONF_XNUHOST
chmod 700 "$FIXTURE/bin/xnuhost"
mode_check_conf() {
    ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$1" ONEIOS_SESSION_MODE=takeover \
        "$TEST_SH" "$SWITCH" --mode-check 2>&1
}
# (a) Kernel boot-arg switch oneios-dl-full=0 in xnuhost.conf surfaces config error + boot-args-add hint.
printf 'oneios-dl-full=0\n' > "$stage/config/xnuhost.conf"
if OUTPUT=$(mode_check_conf "$FIXTURE/bin/xnuhost"); then
    fail 'oneios-dl-full=0 in xnuhost.conf unexpectedly passed'
fi
contains 'PREFLIGHT REFUSED: xnuhost.conf error:'
contains 'bad setting oneios-dl-full'
contains 'boot-args-add=...'
if printf '%s\n' "$OUTPUT" | grep -q 'runtime from before the Android takeover'; then
    fail 'bad xnuhost.conf key reported misleading old-runtime error'
fi
# (b) Regular bad setting surfaces verbatim error (skipping linker warnings) without boot-args-add hint.
printf 'vm-backend=bogus\n' > "$stage/config/xnuhost.conf"
if OUTPUT=$(mode_check_conf "$FIXTURE/bin/xnuhost"); then
    fail 'vm-backend=bogus in xnuhost.conf unexpectedly passed'
fi
contains 'PREFLIGHT REFUSED: xnuhost.conf error: xnuhost:'
contains 'bad setting vm-backend (expected one of: xnuhost, auto, kvm, gunyah)'
if printf '%s\n' "$OUTPUT" | grep -q 'runtime from before the Android takeover'; then
    fail 'bad vm-backend setting reported misleading old-runtime error'
fi
if printf '%s\n' "$OUTPUT" | grep -q 'boot-args-add='; then
    fail 'non-oneios setting printed boot-args-add hint'
fi
# (c) Genuine legacy xnuhost binaries (unsupported --host-info) still report the legacy-runtime refusal.
rm -f "$stage/config/xnuhost.conf"
cat > "$FIXTURE/bin/xnuhost-legacy-1" <<'LEGACY1'
#!/bin/sh
echo 'xnuhost: unknown or incomplete argument --host-info' >&2
echo 'usage: xnuhost --image DIR' >&2
exit 2
LEGACY1
cat > "$FIXTURE/bin/xnuhost-legacy-2" <<'LEGACY2'
#!/bin/sh
echo 'xnuhost: bad value for --host-info' >&2
exit 2
LEGACY2
chmod 700 "$FIXTURE/bin/xnuhost-legacy-1" "$FIXTURE/bin/xnuhost-legacy-2"
if OUTPUT=$(mode_check_conf "$FIXTURE/bin/xnuhost-legacy-1"); then
    fail 'legacy xnuhost (unknown argument) unexpectedly passed'
fi
contains 'does not answer --host-info (a runtime from before the Android takeover)'
printf 'display=shm\n' > "$stage/config/xnuhost.conf"
if OUTPUT=$(mode_check_conf "$FIXTURE/bin/xnuhost-legacy-2"); then
    fail 'legacy xnuhost (bad value for --host-info) unexpectedly passed'
fi
contains 'does not answer --host-info (a runtime from before the Android takeover)'
cleanup
echo 'takeover preflight test: pass (bad xnuhost.conf keys surface exact config error and boot-args-add hint; legacy runtimes still refused)'

# Standalone macOS ikernel-root preflight:
# (a) When engine=ikernel and ikernel-root points to an existing macOS root (SystemVersion.plist with <string>macOS</string>),
#     stage_checks and --check succeed without hosted image/ or image.conf while still requiring bin/ikernel,
#     bin/ikernel-gpuhost, and `ikernel --root ... --check-root`.
# (b) Standard iOS S24 Ultra preflight still requires image/ and image.conf when no macOS root is configured.
new_macos_stage_fixture() {
    new_fixture 350 300
    mkdir -p "$stage/runtime/bin" "$stage/config" "$stage/ikernel-macos-root/System/Library/CoreServices"
    cp "$SWITCH" "$stage/oneios_switch.sh"
    printf '#!/bin/sh\nexit 0\n' > "$stage/oneios_return.sh"
    chmod 700 "$stage/oneios_switch.sh" "$stage/oneios_return.sh"
    # Minimal 20-byte arm64 ELF header so stage_checks accepts bin/xnuhost without executing it.
    printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\002\000\267\000' > "$stage/runtime/bin/xnuhost"
    chmod 700 "$stage/runtime/bin/xnuhost"
    cat > "$stage/runtime/bin/ikernel" <<'FAKE_IKERNEL'
#!/bin/sh
if [ "$1" = "--root" ] && [ "$3" = "--check-root" ]; then
    [ ! -f "$ONEIOS_TEST_ROOT/macos-check-fail" ] || { echo "missing macOS dyld cache" >&2; exit 1; }
    [ -f "$2/System/Library/CoreServices/SystemVersion.plist" ] || { echo "missing plist" >&2; exit 1; }
    echo "check-root ok: $2"
    exit 0
fi
exit 1
FAKE_IKERNEL
    printf '#!/bin/sh\nexit 0\n' > "$stage/runtime/bin/ikernel-gpuhost"
    chmod 700 "$stage/runtime/bin/ikernel" "$stage/runtime/bin/ikernel-gpuhost"
    cat > "$stage/runtime.conf" <<'RT_CONF'
version=0.1.test
session_abi=1
xnuhost=bin/xnuhost
image_formats=1
RT_CONF
    (cd "$stage/runtime" && sha256sum bin/xnuhost bin/ikernel bin/ikernel-gpuhost) > "$stage/runtime.sha256"
    chmod 700 "$stage" "$stage/runtime" "$stage/runtime/bin" "$stage/runtime.conf" "$stage/runtime.sha256"
    cat > "$stage/ikernel-macos-root/System/Library/CoreServices/SystemVersion.plist" <<'MAC_PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>ProductName</key><string>macOS</string>
<key>ProductVersion</key><string>26.0</string>
</dict></plist>
MAC_PLIST
    cat > "$FIXTURE/bin/xnuhost" <<'S24_INFO'
#!/bin/sh
echo 'host-info: device=galaxy-s24-ultra takeover=yes takeover-display=drm (matched)'
S24_INFO
    chmod 700 "$FIXTURE/bin/xnuhost"
}

new_macos_stage_fixture
printf 'engine=ikernel\nikernel-root=/data/ikernel-macos-root\n' > "$stage/config/xnuhost.conf"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" "$TEST_SH" "$SWITCH" --check 2>&1) ||
    fail 'standalone macOS ikernel-root preflight failed without hosted image/'
contains 'iKernel macOS root ready'
contains 'image macOS ikernel format ikernel-macos'
contains 'TEST ROOT: stage checks passed'

# Failing `ikernel --check-root` must refuse preflight cleanly.
touch "$FIXTURE/macos-check-fail"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" "$TEST_SH" "$SWITCH" --check 2>&1); then
    fail 'macOS ikernel-root passed despite failing ikernel --check-root'
fi
contains 'PREFLIGHT REFUSED: iKernel macOS root check failed: missing macOS dyld cache'
rm -f "$FIXTURE/macos-check-fail"

# Missing bin/ikernel-gpuhost must refuse standalone macOS preflight.
rm -f "$stage/runtime/bin/ikernel-gpuhost"
(cd "$stage/runtime" && sha256sum bin/xnuhost bin/ikernel) > "$stage/runtime.sha256"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" "$TEST_SH" "$SWITCH" --check 2>&1); then
    fail 'macOS ikernel-root passed without bin/ikernel-gpuhost'
fi
contains 'lacks bin/ikernel-gpuhost'

# Standard iOS S24 Ultra preflight (without macOS root) still requires hosted image/ and image.conf.
printf 'engine=ikernel\n' > "$stage/config/xnuhost.conf"
if OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_TEST_XNUHOST="$FIXTURE/bin/xnuhost" "$TEST_SH" "$SWITCH" --check 2>&1); then
    fail 'iOS S24 Ultra preflight unexpectedly passed without hosted image/'
fi
contains 'PREFLIGHT REFUSED: no iOS image set is staged'
cleanup
echo 'macOS ikernel preflight test: pass (standalone macOS root skips hosted image/, validates gpuhost + --check-root; iOS preflight unchanged)'

# 27. iKernel boot CPU pace caps policies to 62% during the initial boot window, then lifts back to 100%,
#     and battery safeguard (60% at 55 C + return) still overrides it immediately.
new_fixture 300 280
printf '1\n' > "$stage/control/base/ikernel-boot-pace"
printf '300 280\n300 280\n300 280\n' > "$FIXTURE/thermal-next"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_BOOT_CPU_CAP_SECS=4 "$TEST_SH" "$SWITCH" --cpu-cap 2>&1) ||
    fail 'ikernel boot CPU pace run failed'
contains 'boot pace: capping CPU policies to 62 % of top for first 4 s'
contains 'policy0=1860000'
contains 'boot pace: lifted after 4 s (restoring CPU policies to 100 % of top)'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 3000000
equals_file "$stage/control/cpu-cap.level" 0
cleanup

new_fixture 300 550
printf '1\n' > "$stage/control/base/ikernel-boot-pace"
printf '300 550\n' > "$FIXTURE/thermal-next"
OUTPUT=$(ONEIOS_TEST_ROOT="$FIXTURE" ONEIOS_BOOT_CPU_CAP_SECS=10 "$TEST_SH" "$SWITCH" --cpu-cap 2>&1) ||
    fail 'battery safeguard under ikernel boot pace failed'
contains 'battery level 3: a return to One UI is asked'
equals_file "$FIXTURE/sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq" 1800000
[ -s "$stage/session/return.request" ] || fail 'battery safeguard did not request return under boot pace'
cleanup
echo 'ikernel boot CPU pace test: pass (62% during boot, lifts to 100% after boot, battery 55 C safeguard overrides)'
