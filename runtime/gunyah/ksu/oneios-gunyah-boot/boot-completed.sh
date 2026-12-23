#!/system/bin/sh
# Fallback hook for KernelSU late-load (e.g. DFroot jailbreak activation after cold reboot).
# Delegates to service.sh only if service.sh did not already handle this boot/late-load event.
export PATH="/data/adb/ksu/bin:/system/bin:/vendor/bin:/sbin:${PATH}"
MODDIR="${0%/*}"
STAGE="/data/local/tmp/oneos-ios"
RUNTIME="/data/local/tmp/oneios/runtime"
# oneios_gunyah.sh --install-ksu-module writes the runtime and session folders here.
# shellcheck disable=SC1091
[ -f "${0%/*}/runtime.conf" ] && . "${0%/*}/runtime.conf"
SESSION="${RUNTIME}/scripts/oneios_gunyah.sh"
SKIP_TMP="/tmp/oneos-skip-autoboot.once"

# Give service.sh a brief head start if both stages fired back-to-back
sleep 2

# If we returned to One UI via soft-reboot in this kernel session (and no explicit one-shot launch),
# stay in One UI permanently until cold reboot or explicit Action button launch.
if [ -f "${SKIP_TMP}" ] && [ ! -f "${STAGE}/boot-to-ios.once" ]; then
    # Self-heal cameraserver if it raced system_server during soft-reboot and failed to publish media.camera
    case "$(service check media.camera 2>/dev/null || true)" in
        *": found"*) ;;
        *) setprop ctl.restart cameraserver 2>/dev/null || true ;;
    esac
    exit 0
fi

# If service.sh already triggered iOS in this boot, do nothing
NOW="$(date +%s 2>/dev/null || echo 0)"
if [ -f "${STAGE}/.boot-handled.ts" ]; then
    TS="$(cat "${STAGE}/.boot-handled.ts" 2>/dev/null || echo 0)"
    DIFF=$((NOW - TS))
    if [ "${DIFF}" -ge 0 ] && [ "${DIFF}" -lt 120 ] 2>/dev/null; then
        exit 0
    fi
fi

# Skip if the session script or crosvm is already alive
if ps -A -o ARGS 2>/dev/null | grep -q 'oneios_gunyah.sh'; then
    exit 0
fi

exec sh "${MODDIR}/service.sh" boot-completed
