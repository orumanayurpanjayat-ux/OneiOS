#!/system/bin/sh
# OneOS iOS 27 Gunyah KMS autonomous boot service (runs asynchronously; never blocks post-fs-data).
export PATH="/data/adb/ksu/bin:/system/bin:/vendor/bin:/sbin:${PATH}"
MODDIR="${0%/*}"
STAGE="/data/local/tmp/oneos-ios"
RUNTIME="/data/local/tmp/oneios/runtime"
# oneios_gunyah.sh --install-ksu-module writes the runtime and session folders here.
# shellcheck disable=SC1091
[ -f "${0%/*}/runtime.conf" ] && . "${0%/*}/runtime.conf"
SESSION="${RUNTIME}/scripts/oneios_gunyah.sh"
LOG="${STAGE}/logs/ksu-boot.log"
CONF="${MODDIR}/settings.conf"
ONCE_FLAG="${STAGE}/boot-to-ios.once"
RETURN_ONEUI_FLAG="${STAGE}/return-to-oneui.once"
SKIP_TMP="/tmp/oneos-skip-autoboot.once"
HANDLED_TS="${STAGE}/.boot-handled.ts"
STAGE_SRC="${1:-service}"
STAMP="${MODDIR}/boot.stamp"
CRASH="${MODDIR}/boot.crash"

mkdir -p "${STAGE}/logs" 2>/dev/null || true

log() {
    printf '[%s] %s\n' "$(date '+%Y-%m-%d %H:%M:%S' 2>/dev/null || echo boot)" "$*" >> "${LOG}"
}

AUTO_BOOT_IOS=0
BOOT_CANCEL_WAIT=3
[ -f "${CONF}" ] && . "${CONF}"

NOW="$(date +%s 2>/dev/null || echo 0)"

# Explicit one-shot launch (Action -> Soft Reboot to iOS) always overrides the One UI return guard
TRIGGER=""
if [ -f "${ONCE_FLAG}" ]; then
    TRIGGER="once"
    rm -f "${ONCE_FLAG}" "${SKIP_TMP}" "${RETURN_ONEUI_FLAG}" 2>/dev/null || true
else
    # Return from iOS via RETURN_MODE=soft-reboot: /tmp/oneos-skip-autoboot.once lives in tmpfs,
    # so it survives ksud soft-reboot indefinitely (zero race with boot-completed.sh!) and is
    # automatically wiped on the next cold reboot so DFroot late-load auto-boots iOS cleanly.
    if [ -f "${RETURN_ONEUI_FLAG}" ]; then
        rm -f "${RETURN_ONEUI_FLAG}" 2>/dev/null || true
        touch "${SKIP_TMP}" 2>/dev/null || true
    fi
    if [ -f "${SKIP_TMP}" ]; then
        log "Return-to-OneUI guard active (${STAGE_SRC}) -> staying in One UI cleanly."
        exit 0
    fi
    if [ "${AUTO_BOOT_IOS}" = "1" ]; then
        TRIGGER="auto"
    fi
fi

# Prevent duplicate triggers if both service.sh and boot-completed.sh fire during late-load
if [ -f "${HANDLED_TS}" ]; then
    _hts="$(cat "${HANDLED_TS}" 2>/dev/null || echo 0)"
    _hdiff=$((NOW - _hts))
    if [ "${_hdiff}" -ge 0 ] && [ "${_hdiff}" -lt 120 ] 2>/dev/null; then
        exit 0
    fi
fi

[ -n "${TRIGGER}" ] || exit 0
echo "${NOW}" > "${HANDLED_TS}" 2>/dev/null || true
log "Triggered (mode=${TRIGGER}, stage=${STAGE_SRC})"

# Crash-guard: if previous boot attempt left boot.stamp or boot.crash, do NOT boot-loop
if [ -f "${STAMP}" ] || [ -f "${CRASH}" ]; then
    log "CRASH-GUARD: previous boot did not complete cleanly; disabling AUTO_BOOT_IOS and booting One UI."
    touch "${CRASH}" 2>/dev/null || true
    rm -f "${STAMP}" 2>/dev/null || true
    if [ -f "${CONF}" ]; then
        sed -i 's/^AUTO_BOOT_IOS=.*/AUTO_BOOT_IOS=0/' "${CONF}" 2>/dev/null || true
    fi
    exit 0
fi

# Never double-launch if crosvm is already alive
if [ -S "${STAGE}/crosvm.sock" ] && [ -f "${STAGE}/crosvm.pid" ]; then
    OLD_PID="$(cat "${STAGE}/crosvm.pid" 2>/dev/null || true)"
    if [ -n "${OLD_PID}" ] && kill -0 "${OLD_PID}" 2>/dev/null; then
        log "iOS VM already running (pid=${OLD_PID}); skipping."
        exit 0
    fi
fi

# Wait for core hardware & staged binaries (up to 45s)
w=0
while [ "${w}" -lt 45 ]; do
    if [ -c /dev/gunyah ] && [ -c /dev/dri/card0 ] && \
       [ -x "${RUNTIME}/lib/gunyah/crosvm" ] && [ -x "${SESSION}" ] && \
       [ -f "${STAGE}/droidvm-disk.img" ]; then
        # Wait until SDE panel & composer/surfaceflinger have initialized the display at least once
        if [ "$(getprop init.svc.surfaceflinger 2>/dev/null)" = "running" ] || \
           [ -f /sys/class/backlight/panel0-backlight/brightness ]; then
            break
        fi
    fi
    w=$((w + 1))
    sleep 1
done

if [ ! -c /dev/gunyah ] || [ ! -c /dev/dri/card0 ] || [ ! -x "${SESSION}" ]; then
    log "Hardware or staged files missing after wait; aborting to One UI."
    exit 0
fi

# If gh_hugepage_reserve is already loaded and running boot_acquire, let it finish (up to 25s)
HP_STAT="/sys/module/gh_hugepage_reserve/parameters/refill_stat"
if [ -f "${HP_STAT}" ]; then
    w=0
    while [ "${w}" -lt 25 ]; do
        case "$(cat "${HP_STAT}" 2>/dev/null || true)" in
            *acquire_active=0*) break ;;
        esac
        w=$((w + 1))
        sleep 1
    done
    log "gh_hugepage_reserve ready after ${w}s wait."
fi

# Physical safety escape: hold or tap Volume Down during BOOT_CANCEL_WAIT to boot One UI instead
if [ "${BOOT_CANCEL_WAIT:-3}" -gt 0 ] 2>/dev/null && command -v getevent >/dev/null 2>&1; then
    log "Waiting ${BOOT_CANCEL_WAIT}s for Vol- cancel..."
    if timeout "${BOOT_CANCEL_WAIT}" getevent -l 2>/dev/null | grep -q "KEY_VOLUMEDOWN.*DOWN"; then
        log "Vol- detected -> cancelled iOS auto-boot; continuing to One UI."
        exit 0
    fi
fi

# Arm crash-guard stamp (cleared automatically once crosvm hits direct dmabuf scanout or on clean One UI return)
touch "${STAMP}" 2>/dev/null || true
log "Launching ${SESSION} (ONEOS_LOAD_KSU_CONF=1)..."
ONEOS_LOAD_KSU_CONF=1 nohup setsid sh "${SESSION}" >"${STAGE}/logs/kms-session.log" 2>&1 </dev/null &
exit 0
