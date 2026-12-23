#!/system/bin/sh
# KernelSU Action button handler for OneOS iOS 27 Gunyah KMS Boot
export PATH="/data/adb/ksu/bin:/system/bin:/vendor/bin:/sbin:${PATH}"
MODDIR="${0%/*}"
STAGE="/data/local/tmp/oneos-ios"
RUNTIME="/data/local/tmp/oneios/runtime"
# oneios_gunyah.sh --install-ksu-module writes the runtime and session folders here.
# shellcheck disable=SC1091
[ -f "${0%/*}/runtime.conf" ] && . "${0%/*}/runtime.conf"
SESSION="${RUNTIME}/scripts/oneios_gunyah.sh"
CONF="${MODDIR}/settings.conf"
STAMP="${MODDIR}/boot.stamp"
CRASH="${MODDIR}/boot.crash"

AUTO_BOOT_IOS=0
[ -f "${CONF}" ] && . "${CONF}"

echo "=========================================="
echo "  OneOS iOS 27 — Gunyah KMS Control"
echo "=========================================="
if [ -f "${CRASH}" ] || [ -f "${STAMP}" ]; then
    rm -f "${CRASH}" "${STAMP}" 2>/dev/null || true
    echo "[!] Cleared previous boot crash-guard stamp."
fi

# Show current status
echo "Auto-boot on KSU start : ${AUTO_BOOT_IOS} (0=manual, 1=auto)"
echo "Return to One UI mode  : ${RETURN_MODE:-reboot} (reboot | soft-reboot | fast)"
echo "Coalesced RAM tail     : ${COALESCE_MB:-1024} MiB"
Z_SZ="$(cat /sys/block/zram0/disksize 2>/dev/null || echo 0)"
Z_BK="$(cat /sys/block/zram0/backing_dev 2>/dev/null || echo none)"
echo "Host zram0 / RAM Plus  : $(awk -v b="${Z_SZ:-0}" 'BEGIN{printf "%d", b/1048576}') MiB (backing=${Z_BK})"
if [ -d /sys/module/gh_hugepage_reserve/parameters ]; then
    P_AV="$(cat /sys/module/gh_hugepage_reserve/parameters/pool_avail 2>/dev/null || echo 0)"
    P_CM="$(cat /sys/module/gh_hugepage_reserve/parameters/pool_cma 2>/dev/null || echo 0)"
    P_MX="$(cat /sys/module/gh_hugepage_reserve/parameters/pool_size_max 2>/dev/null || echo 0)"
    echo "Hugepage pool          : avail=${P_AV}, cma=${P_CM}, max=${P_MX} (x2 MiB)"
else
    echo "Hugepage pool          : unloaded (will load with One UI stopped)"
fi
[ -f "${STAGE}/last_mem" ] && echo "Last iOS RAM           : $(cat "${STAGE}/last_mem") MiB"

if [ ! -x "${SESSION}" ] || [ ! -x "${RUNTIME}/lib/gunyah/crosvm" ]; then
    echo "ERROR: ${SESSION} or crosvm is missing. Push the OneiOS runtime package built with --with-gunyah, then run oneios_gunyah.sh --install-ksu-module."
    exit 1
fi

echo ""
echo "Press a volume key within 6 seconds:"
echo "  [Vol+] (or wait 6s) -> Launch iOS 27 NOW (no reboot)"
echo "  [Vol-]              -> More options (Soft Reboot to iOS / Toggle AUTO_BOOT_IOS)"
echo ""

CHOICE="launch"
if command -v getevent >/dev/null 2>&1; then
    KEY="$(timeout 6 getevent -l 2>/dev/null | grep -m1 -E 'KEY_VOLUME(UP|DOWN).*DOWN' || true)"
    case "${KEY}" in
        *KEY_VOLUMEDOWN*) CHOICE="more" ;;
        *KEY_VOLUMEUP*)   CHOICE="launch" ;;
    esac
fi

if [ "${CHOICE}" = "more" ]; then
    echo "Select option within 5 seconds:"
    echo "  [Vol+]              -> Soft Reboot straight into iOS 27 (one-shot via ksud soft-reboot)"
    echo "  [Vol-] (or wait 5s) -> Toggle AUTO_BOOT_IOS (${AUTO_BOOT_IOS} -> $((1 - AUTO_BOOT_IOS)))"
    SUB="toggle"
    if command -v getevent >/dev/null 2>&1; then
        KEY2="$(timeout 5 getevent -l 2>/dev/null | grep -m1 -E 'KEY_VOLUME(UP|DOWN).*DOWN' || true)"
        case "${KEY2}" in
            *KEY_VOLUMEUP*) SUB="softreboot" ;;
        esac
    fi
    if [ "${SUB}" = "softreboot" ]; then
        KSUD="$(command -v ksud 2>/dev/null || echo /data/adb/ksud)"
        if [ ! -x "${KSUD}" ]; then
            echo "ERROR: ksud not found; cannot run soft-reboot."
            exit 1
        fi
        rm -f /tmp/oneos-skip-autoboot.once "${STAGE}/return-to-oneui.once" 2>/dev/null || true
        touch "${STAGE}/boot-to-ios.once"
        sync
        echo "=> Armed one-shot iOS boot (hold Vol- during boot to cancel) -> running ksud soft-reboot..."
        sleep 1
        "${KSUD}" soft-reboot
        exit 0
    fi
    if [ "${AUTO_BOOT_IOS}" = "1" ]; then
        NEW_VAL=0
        STATE_TXT="OFF (manual only)"
    else
        NEW_VAL=1
        STATE_TXT="ON (next KSU boot / soft-reboot enters iOS; Vol- cancels)"
    fi
    if grep -q '^AUTO_BOOT_IOS=' "${CONF}" 2>/dev/null; then
        sed -i "s/^AUTO_BOOT_IOS=.*/AUTO_BOOT_IOS=${NEW_VAL}/" "${CONF}"
    else
        printf 'AUTO_BOOT_IOS=%s\n' "${NEW_VAL}" >> "${CONF}"
    fi
    sync
    echo "=> AUTO_BOOT_IOS is now ${STATE_TXT}"
    exit 0
fi

rm -f /tmp/oneos-skip-autoboot.once "${STAGE}/return-to-oneui.once" 2>/dev/null || true
echo "=> Launching iOS 27 in full KMS mode (Vol+ + Vol- 1.5s returns to One UI)..."
mkdir -p "${STAGE}/logs" 2>/dev/null || true
ONEOS_LOAD_KSU_CONF=1 nohup setsid sh "${SESSION}" >"${STAGE}/logs/kms-session.log" 2>&1 </dev/null &
sleep 1
echo "=> Handed off to session runner (logs: ${STAGE}/logs/kms-session.log)."
exit 0
