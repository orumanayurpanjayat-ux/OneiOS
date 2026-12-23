#!/system/bin/sh
# SPDX-License-Identifier: Apache-2.0
# The Gunyah session: iOS in crosvm on the Gunyah hypervisor with direct KMS scanout, by Cris. It is alpha: it was
# tested only on the Galaxy S25 (SM-S931B), and every other phone may try it. Source: Cris's session script
# (crisazas/OneOS branch ios, 732c97e, ios/scripts/oneos-ios-kms.sh). OneiOS runs it as the "gunyah" engine.
#
# oneios_switch.sh starts this script from the runtime package. It is also the KernelSU boot module's runner.
# The session's state (images, data.img, sockets, logs) is in ONEIOS_GUNYAH_STAGE, /data/local/tmp/oneos-ios by
# default. crosvm, the UEFI image and the host modules are in the runtime package's lib/gunyah. The bridges, the KMS
# sentinel and crosvm's command line come from bin/oneios-gunyah.
#
# The way back to One UI: the KMS sentinel holds /data/local/tmp/crosvm-kms.lock. Vol+ and Vol- for 1.5 s, or the
# end of crosvm, ends the sentinel, and the EXIT trap (restore_oneui) gives the phone back to One UI.
set -e
export PATH="/data/adb/ksu/bin:/system/bin:/vendor/bin:/sbin:${PATH}"

RUNTIME="${ONEIOS_RUNTIME:-$(cd "$(dirname "$0")/.." && pwd)}"
GUNYAH_BIN="${RUNTIME}/bin/oneios-gunyah"
GUNYAH_LIB="${RUNTIME}/lib/gunyah"
CROSVM="${GUNYAH_LIB}/crosvm"
FIRMWARE="${GUNYAH_LIB}/edk2-gunyah.fd"
KSU_MODULE_SRC="${GUNYAH_LIB}/ksu/oneios-gunyah-boot"
HP_MODULE_SRC="${GUNYAH_LIB}/ksu/gh-hugepage-reserve"
STAGE="${ONEIOS_GUNYAH_STAGE:-/data/local/tmp/oneos-ios}"

SWITCH_MODE="full"          # fast | freeze | full (stops zygote/system_server and the softdog)
MEM_MIB=0                   # 0 = fit the hugepage pool, up to MAX_MEM_MIB
MAX_MEM_MIB=9216
PARCEL_MB=512               # Gunyah SHIM parcel size
COALESCE_MB=1024            # extra MiB above the 2 MiB pool through coalesced parcels
HOST_RESERVE_MB=1792        # non-CMA host RAM kept free for KGSL, msm_vidc and Wi-Fi
VCPUS=8                     # 8 (4E+4P) | 6 | 4
CPU_AFFINITY=auto
THERMAL=auto                # auto | cool | max
PLANES=auto                 # auto (split on a panel 1440 or more pixels wide) | single | split
GUEST_WIDTH=1179
GUEST_HEIGHT=2556
ENABLE_AUDIO=1
ENABLE_MEDIA=1
MEDIA_POOL_MB=96
ENABLE_CAMERA=0
ENABLE_WIFI=1
WIFI_IFACE=wlan0
WIFI_TAP=oneos0
DIRECT_IO=0
RETURN_MODE=reboot          # reboot | soft-reboot | fast
DISABLE_ZRAM=1
TEMP_ZRAM_BYTES=10737418240
KSU_BOOT_DIR="/data/adb/modules/oneios-gunyah-boot"
HP_MODULE_DIR="/data/adb/modules/gh-hugepage-reserve"

usage() {
    cat <<'EOF'
usage: oneios_gunyah.sh [options]
       oneios_gunyah.sh --install-ksu-module [--enable-auto] [--reset-config]

  --mode fast|freeze|full   One UI handling (default: full)
  --mem MiB | --max-mem MiB guest RAM, or the ceiling of the automatic fit (default: auto, up to 9216)
  --parcel-mb MiB           Gunyah SHIM parcel size (default: 512)
  --coalesce-mb MiB         extra MiB above the 2 MiB pool through coalesced parcels (default: 1024)
  --host-reserve-mb MiB     non-CMA host RAM kept free (default: 1792)
  --cpus 4|6|8              vCPUs (default: 8)
  --thermal auto|cool|max   CPU and GPU profile (default: auto)
  --planes auto|single|split
  --guest-res WxH           guest canvas (default: 1179x2556)
  --no-audio | --no-media | --no-wifi | --camera | --direct
  --return-mode reboot|soft-reboot|fast
  --keep-zram               do not touch zram0
  --restart-ios             restart the iOS VM in place
  --check-device            check whether this phone may run Gunyah, without starting anything
  --check-stage             check the runtime and guest files without starting a session
  --install-ksu-module      install the KernelSU boot module from the runtime package, then stop
EOF
}

# The GKI branch of this kernel, which names its host modules (lib/gunyah/mods/*-gki-<branch>.ko).
gunyah_gki() {
    case "${ONEIOS_GUNYAH_KREL:-$(uname -r)}" in
        6.1.*) echo 6.1 ;;
        6.6.*) echo 6.6 ;;
        6.12.*) echo 6.12 ;;
        *) return 1 ;;
    esac
}

write_hp_settings() { # <dir> <boot_acquire> <runs> <wait>
    cat > "$1/settings.prop" <<HPROP
pool_want=512
pool_want_with_cma=2048
cma_reservoir_floor_mb=1536
cma_movable_lever=hook
system_reserve_mb=768
boot_acquire=$2
boot_acquire_runs=$3
boot_acquire_wait=$4
HPROP
    chmod 644 "$1/settings.prop" 2>/dev/null || true
}

hp_settings_need_upgrade() { # <dir>: true when settings.prop is absent or lacks early-boot acquire / CMA lever
    [ -f "$1/settings.prop" ] || return 0
    grep -q '^pool_want=[1-9]' "$1/settings.prop" 2>/dev/null || return 0
    grep -q '^cma_movable_lever=' "$1/settings.prop" 2>/dev/null || return 0
    grep -q '^boot_acquire=[1-9]' "$1/settings.prop" 2>/dev/null || return 0
    return 1
}

install_hp_module() {
    [ -d "${HP_MODULE_SRC}" ] || return 0
    mkdir -p "${HP_MODULE_DIR}"
    for f in "${HP_MODULE_SRC}"/*; do
        [ "$(basename "$f")" = settings.prop ] && [ -f "${HP_MODULE_DIR}/settings.prop" ] && continue
        cp -R "$f" "${HP_MODULE_DIR}/"
    done
    for f in "${HP_MODULE_DIR}"/*.sh "${HP_MODULE_DIR}/kapi_check"; do
        if [ -f "$f" ]; then chmod 0755 "$f"; fi
    done
    # load.sh loads gh_hugepage_reserve.ko (6.6). On another kernel branch, put that branch's build in its place.
    hp_gki="$(gunyah_gki || true)"
    case "${hp_gki}" in
        6.6) ;;
        *) if [ -n "${hp_gki}" ] && [ -f "${HP_MODULE_SRC}/gh_hugepage_reserve-gki-${hp_gki}.ko" ]; then
               cp "${HP_MODULE_SRC}/gh_hugepage_reserve-gki-${hp_gki}.ko" "${HP_MODULE_DIR}/gh_hugepage_reserve.ko"
           else
               rm -f "${HP_MODULE_DIR}/gh_hugepage_reserve.ko"
           fi ;;
    esac
    if hp_settings_need_upgrade "${HP_MODULE_DIR}"; then
        write_hp_settings "${HP_MODULE_DIR}" 3 3 25
    fi
    rm -f "${HP_MODULE_DIR}/disable" "${HP_MODULE_DIR}/remove" "${HP_MODULE_DIR}/crash" "${HP_MODULE_DIR}/stamp"
    echo "installed ${HP_MODULE_DIR}"
}

install_ksu_module() {
    enable_auto=0
    reset_conf=0
    for a in "$@"; do
        case "$a" in
            --enable-auto) enable_auto=1 ;;
            --reset-config) reset_conf=1 ;;
            *) echo "oneios_gunyah.sh: unknown argument: $a" >&2; exit 2 ;;
        esac
    done
    [ -d "${KSU_MODULE_SRC}" ] || { echo "oneios_gunyah.sh: no ${KSU_MODULE_SRC}; build the package with --with-gunyah" >&2; exit 1; }
    mkdir -p "${KSU_BOOT_DIR}"
    for f in module.prop service.sh boot-completed.sh action.sh uninstall.sh; do
        cp "${KSU_MODULE_SRC}/${f}" "${KSU_BOOT_DIR}/${f}"
    done
    if [ "${reset_conf}" = "1" ] || [ ! -f "${KSU_BOOT_DIR}/settings.conf" ]; then
        cp "${KSU_MODULE_SRC}/settings.conf" "${KSU_BOOT_DIR}/settings.conf"
    fi
    [ "${enable_auto}" = "1" ] && sed -i 's/^AUTO_BOOT_IOS=.*/AUTO_BOOT_IOS=1/' "${KSU_BOOT_DIR}/settings.conf"
    printf 'RUNTIME="%s"\nSTAGE="%s"\n' "${RUNTIME}" "${STAGE}" > "${KSU_BOOT_DIR}/runtime.conf"
    chmod 0644 "${KSU_BOOT_DIR}/module.prop" "${KSU_BOOT_DIR}/settings.conf" "${KSU_BOOT_DIR}/runtime.conf"
    chmod 0755 "${KSU_BOOT_DIR}/service.sh" "${KSU_BOOT_DIR}/boot-completed.sh" "${KSU_BOOT_DIR}/action.sh" "${KSU_BOOT_DIR}/uninstall.sh"
    rm -f "${KSU_BOOT_DIR}/disable" "${KSU_BOOT_DIR}/remove" "${KSU_BOOT_DIR}/boot.stamp" "${KSU_BOOT_DIR}/boot.crash"
    # Cris's own module had the id oneos-ios-boot. Two modules would start two sessions.
    [ -d /data/adb/modules/oneos-ios-boot ] && touch /data/adb/modules/oneos-ios-boot/remove
    for f in service.sh boot-completed.sh action.sh uninstall.sh; do sh -n "${KSU_BOOT_DIR}/${f}"; done
    # Cris's gh-hugepage-reserve module (oneios-tool build gunyah hugepage), when the package carries it.
    # The session sets its settings.prop itself, so a settings.prop on the phone is kept.
    install_hp_module
    sync
    echo "installed ${KSU_BOOT_DIR}"
}

if [ "${1:-}" = "--install-ksu-module" ]; then
    shift
    install_ksu_module "$@"
    exit 0
fi

# The device probe. It only reads properties and the record of earlier starts: it opens no /dev/gunyah and makes no
# VM, because a test VM is what reset the Galaxy S24 Ultra (docs/gunyah.md section 3).
#   exit 3: firmware known to refuse these VMs. Nothing overrides it.
#   exit 4: the phone restarted while the last start was under way.
#   exit 5: Gunyah refused the last start (GH_VM_START).
# 4 and 5 hold for the firmware they happened on. gunyah-force=1 in xnuhost.conf tries again.
# START_RECORD has three lines: trying, ran or refused; the boot id; the firmware.
START_RECORD="${STAGE}/.gunyah-start"
SESSION_CONF="${ONEIOS_GUNYAH_CONF:-/data/local/tmp/oneios/config/xnuhost.conf}"
tested_phone() { case "$(getprop ro.product.model 2>/dev/null)" in SM-S931*) return 0 ;; *) return 1 ;; esac; }
firmware_id() { echo "$(getprop ro.boot.bootloader 2>/dev/null) $(getprop ro.vendor.build.fingerprint 2>/dev/null)"; }
boot_id() { cat "${ONEIOS_GUNYAH_BOOT_ID:-/proc/sys/kernel/random/boot_id}" 2>/dev/null || true; }
start_state() { # trying | ran | refused | reset, or nothing without a record for this firmware
    [ -f "${START_RECORD}" ] && [ ! -L "${START_RECORD}" ] || return 0
    { IFS= read -r st_state && IFS= read -r st_boot && IFS= read -r st_fw; } < "${START_RECORD}" || return 0
    [ "${st_fw}" = "$(firmware_id)" ] || return 0
    [ "${st_state}" != trying ] || [ "${st_boot}" = "$(boot_id)" ] || st_state=reset
    echo "${st_state}"
}
write_start() { # <state>, on the disk before this returns: the next step may reset the phone
    printf '%s\n%s\n%s\n' "$1" "$(boot_id)" "$(firmware_id)" > "${START_RECORD}.new" &&
        mv -f "${START_RECORD}.new" "${START_RECORD}" && sync
}
begin_start() {
    if tested_phone || [ "$(start_state)" = ran ]; then return 0; fi
    write_start trying
}
settle_start() { # the phone is still up: what became of this start
    [ "$(start_state)" = trying ] || return 0
    if [ -n "${CROSVM_PID}" ] && [ -s "${STAGE}/logs/console.log" ]; then
        write_start ran || true
    elif [ -n "${CROSVM_PID}" ] && grep -q 'GH_VM_START failed' "${STAGE}/logs/crosvm.log" 2>/dev/null; then
        write_start refused || true
    else
        rm -f "${START_RECORD}"
    fi
}
check_device() {
    if tested_phone; then return 0; fi
    # Samsung's SM8650 firmware (Galaxy S24 series, Fold6, Flip6) with a locked bootloader, or an unknown lock state.
    # The locked Galaxy S25 runs these VMs, so the lock alone says nothing.
    case "$(getprop ro.soc.model 2>/dev/null) $(getprop ro.board.platform 2>/dev/null)" in
        SM8650*|*' pineapple')
            case "$(getprop ro.product.manufacturer 2>/dev/null) $(getprop ro.product.model 2>/dev/null)" in
                [Ss]amsung*|*' SM-'*)
                    if [ "$(getprop ro.boot.flash.locked 2>/dev/null)" != 0 ] &&
                        [ "$(getprop ro.boot.verifiedbootstate 2>/dev/null)" != orange ]; then
                        echo "This phone's locked Samsung SM8650 firmware refuses Gunyah VMs, and an attempt on a Galaxy S24 Ultra reset the phone. Select Hosted XNU or iKernel." >&2
                        return 3
                    fi ;;
            esac ;;
    esac
    case "$(sed -n 's/^[[:space:]]*gunyah-force[[:space:]]*=[[:space:]]*\([a-z0-9]*\).*/\1/p' "${SESSION_CONF}" 2>/dev/null | tail -n 1)" in
        1|yes|true) return 0 ;;
    esac
    case "$(start_state)" in
        reset)
            echo "The phone restarted during its last Gunyah start, so Gunyah stays off until a firmware update. Select Hosted XNU or iKernel. To try again, set gunyah-force=1 in xnuhost.conf." >&2
            return 4 ;;
        refused)
            echo "This phone's firmware refused the last Gunyah VM, so Gunyah stays off until a firmware update. Select Hosted XNU or iKernel. To try again, set gunyah-force=1 in xnuhost.conf." >&2
            return 5 ;;
    esac
}

if [ "${1:-}" = "--check-device" ]; then
    check_device
    exit 0
fi

read_hp_counts() { # <hp_param>
    hp_a1="$(cat "$1/pool_avail" 2>/dev/null || echo 0)"
    hp_a2="$(cat "$1/pool_avail_cma_able" 2>/dev/null || echo 0)"
    hp_cma="$(cat "$1/pool_cma" 2>/dev/null || echo 0)"
    hp_cur="${hp_a1}"
    [ "${hp_a2}" -gt "${hp_cur}" ] 2>/dev/null && hp_cur="${hp_a2}"
    hp_total=$(( hp_cur + hp_cma ))
}

ensure_hp_module_ready() { # <hp_dir>: ensure module files, matching GKI .ko and early-boot settings.prop are ready
    hp_repaired=0
    if [ -d "${HP_MODULE_SRC}" ] && { [ ! -x "$1/load.sh" ] || [ ! -s "$1/gh_hugepage_reserve.ko" ]; }; then
        HP_MODULE_DIR="$1" install_hp_module >/dev/null 2>&1 || true
        hp_repaired=1
    fi
    if [ -d "$1" ]; then
        if hp_settings_need_upgrade "$1"; then
            write_hp_settings "$1" 3 3 25
            hp_repaired=1
        fi
        if [ -e "$1/disable" ] || [ -e "$1/remove" ] || [ -e "$1/crash" ] || [ -e "$1/stamp" ]; then
            rm -f "$1/disable" "$1/remove" "$1/crash" "$1/stamp"
            hp_repaired=1
        fi
        [ "${hp_repaired}" = "1" ] && sync 2>/dev/null || true
    fi
}

wait_hp_acquire() { # <hp_param> <max_polls> <poll_sec>
    hp_w=0
    while [ "${hp_w}" -lt "$2" ]; do
        read_hp_counts "$1"
        [ "${hp_total}" -ge 144 ] 2>/dev/null && return 0
        case "$(cat "$1/refill_stat" 2>/dev/null || true)" in
            *acquire_active=1*) ;;
            *) return 0 ;;
        esac
        hp_w=$((hp_w + 1))
        sleep "$3"
    done
    read_hp_counts "$1"
    return 0
}

load_hp_module_now() { # <hp_dir> [hp_param]: synchronously load gh_hugepage_reserve at runtime
    hp_l_dir="$1"
    hp_l_param="${2:-/sys/module/gh_hugepage_reserve/parameters}"
    if [ -d "${hp_l_dir}" ]; then
        [ -f "${hp_l_dir}/settings.prop.bak" ] || cp "${hp_l_dir}/settings.prop" "${hp_l_dir}/settings.prop.bak" 2>/dev/null || true
        # Load with boot_acquire=0 right now so load.sh does not fork a background ba_sequence loop
        # that races with our own harvest passes and crosvm launch; restore boot_acquire=3 below for
        # early boot on the next reboot.
        write_hp_settings "${hp_l_dir}" 0 1 0
    fi
    rm -f "${hp_l_dir}/disable" "${hp_l_dir}/crash" "${hp_l_dir}/stamp"
    if [ -x "${ONEIOS_GUNYAH_HP_LOAD_HOOK:-}" ]; then
        GH_BOOT=0 "${ONEIOS_GUNYAH_HP_LOAD_HOOK}" "${hp_l_dir}" "${hp_l_param}" || true
    elif [ -f "${hp_l_dir}/load.sh" ]; then
        GH_BOOT=0 sh "${hp_l_dir}/load.sh" || true
    fi
    if [ -d "${hp_l_dir}" ]; then
        write_hp_settings "${hp_l_dir}" 3 3 25
    fi
}

check_hugepage_preflight() {
    # Skip on fake-phone test runs unless explicitly pointed at a test sysfs directory.
    if [ -n "${ONEIOS_TEST_ROOT:-}" ] && [ -z "${ONEIOS_GUNYAH_HP_PARAM:-}" ]; then
        return 0
    fi
    if [ -z "${ONEIOS_GUNYAH_HP_PARAM:-}" ] && [ "$(id -u)" != 0 ]; then
        return 0
    fi
    case "$(sed -n 's/^[[:space:]]*gunyah-force[[:space:]]*=[[:space:]]*\([a-z0-9]*\).*/\1/p' "${SESSION_CONF}" 2>/dev/null | tail -n 1)" in
        1|yes|true) return 0 ;;
    esac
    hp_param="${ONEIOS_GUNYAH_HP_PARAM:-/sys/module/gh_hugepage_reserve/parameters}"
    hp_dir="${ONEIOS_GUNYAH_HP_DIR:-${HP_MODULE_DIR}}"
    hp_poll_sec="${ONEIOS_GUNYAH_HP_POLL_SEC:-1}"
    hp_boot_wait="${ONEIOS_GUNYAH_HP_BOOT_WAIT:-15}"
    hp_live_wait="${ONEIOS_GUNYAH_HP_LIVE_WAIT:-10}"
    hp_repaired=0
    hp_late_loaded=0
    if [ ! -d "${hp_param}" ]; then
        if [ "${ONEIOS_CHECK_QUICK:-0}" = "1" ]; then
            if [ -d "${HP_MODULE_SRC}" ] && [ ! -x "${hp_dir}/load.sh" ]; then
                echo "Gunyah needs the gh-hugepage-reserve KernelSU boot module. Tap Switch to install it, then reboot your phone once (or Switch will try loading it live on temproot)." >&2
            else
                echo "Gunyah needs 2 MiB hugepages reserved at early boot: gh-hugepage-reserve is staged at ${hp_dir} but not loaded yet. Tap Switch to try loading it now, or reboot your phone once on persistent KernelSU (or set gunyah-force=1 to try without rebooting)." >&2
            fi
            return 1
        fi
        hp_newly_installed=0
        if [ -d "${HP_MODULE_SRC}" ] && [ ! -x "${hp_dir}/load.sh" ]; then
            hp_newly_installed=1
        fi
        ensure_hp_module_ready "${hp_dir}"
        # On temproot (where KernelSU runs after Android boot and cannot persist across reboot),
        # try the synchronous runtime load + bounded live acquire path before refusing (#431).
        load_hp_module_now "${hp_dir}" "${hp_param}" >/dev/null 2>&1
        if [ ! -d "${hp_param}" ]; then
            if [ "${hp_newly_installed}" = "1" ]; then
                echo "Gunyah needs 2 MiB hugepages reserved at early boot. Installed gh-hugepage-reserve at ${hp_dir}, but runtime loading did not expose ${hp_param}; reboot your phone once on persistent KernelSU, or use iKernel on temproot (or set gunyah-force=1 to try without rebooting)." >&2
            else
                echo "Gunyah needs 2 MiB hugepages reserved at early boot: gh-hugepage-reserve is staged at ${hp_dir} but not loaded yet after a runtime load attempt. Reboot your phone once on persistent KernelSU, or use iKernel on temproot (or set gunyah-force=1 to try without rebooting)." >&2
            fi
            return 1
        fi
        hp_late_loaded=1
    fi
    read_hp_counts "${hp_param}"
    if [ "${hp_total}" -lt 144 ] 2>/dev/null; then
        hp_mib=$(( hp_total * 2 ))
        if [ "${ONEIOS_CHECK_QUICK:-0}" = "1" ]; then
            case "$(cat "${hp_param}/refill_stat" 2>/dev/null || true)" in
                *acquire_active=1*)
                    echo "Gunyah hugepages are still being reserved (${hp_mib} MiB ready so far; avail=${hp_cur}, cma=${hp_cma}). Wait a few seconds and check again." >&2
                    return 1 ;;
            esac
            echo "Only ${hp_mib} MiB of 2 MiB hugepages are reserved (avail=${hp_cur}, cma=${hp_cma}; need >= 288 MiB so Gunyah stays within Stage-2 limits). Tap Switch to try harvesting hugepages now, or perform a full reboot once so KernelSU loads gh-hugepage-reserve at early boot (or set gunyah-force=1 to try anyway)." >&2
            return 1
        fi
        # Ensure module files and early-boot settings.prop are repaired for the next boot if needed.
        if [ "${hp_late_loaded}" != "1" ]; then
            ensure_hp_module_ready "${hp_dir}"
        fi
        # Wait briefly if early-boot boot_acquire is still actively running right after reboot.
        case "$(cat "${hp_param}/refill_stat" 2>/dev/null || true)" in
            *acquire_active=1*)
                wait_hp_acquire "${hp_param}" "${hp_boot_wait}" "${hp_poll_sec}"
                [ "${hp_total}" -ge 144 ] 2>/dev/null && return 0 ;;
        esac
        # Try a bounded, non-disruptive live acquire pass before refusing (helps temp-root and
        # boots whose settings.prop previously omitted boot_acquire=3).
        hp_tried_live=0
        if [ -x "${ONEIOS_GUNYAH_HP_ACQUIRE_HOOK:-}" ]; then
            hp_tried_live=1
            "${ONEIOS_GUNYAH_HP_ACQUIRE_HOOK}" "${hp_param}" || true
            wait_hp_acquire "${hp_param}" "${hp_live_wait}" "${hp_poll_sec}"
            [ "${hp_total}" -ge 144 ] 2>/dev/null && return 0
        elif [ -w "${hp_param}/acquire" ]; then
            hp_tried_live=1
            hp_want_now="$(cat "${hp_param}/pool_want" 2>/dev/null || echo 0)"
            if [ "${hp_want_now}" -lt 512 ] 2>/dev/null && [ -w "${hp_param}/pool_want" ]; then
                echo 512 > "${hp_param}/pool_want" 2>/dev/null || true
            fi
            echo 3 > "${hp_param}/acquire" 2>/dev/null ||
                echo 2 > "${hp_param}/acquire" 2>/dev/null ||
                echo 1 > "${hp_param}/acquire" 2>/dev/null || true
            wait_hp_acquire "${hp_param}" "${hp_live_wait}" "${hp_poll_sec}"
            [ "${hp_total}" -ge 144 ] 2>/dev/null && return 0
        fi
        hp_mib=$(( hp_total * 2 ))
        hp_stat="$(cat "${hp_param}/refill_stat" 2>/dev/null || true)"
        hp_stop="$(printf '%s\n' "${hp_stat}" | sed -n 's/^acquire_stop_reason=//p' | head -n 1)"
        hp_mode="$(printf '%s\n' "${hp_stat}" | sed -n 's/^acquire_mode=//p' | head -n 1)"
        hp_boot_acq="$(cat "${hp_param}/boot_acquire" 2>/dev/null || true)"
        hp_diag=""
        [ -n "${hp_boot_acq}" ] && hp_diag="${hp_diag}, boot_acquire=${hp_boot_acq}"
        [ -n "${hp_mode}" ] && hp_diag="${hp_diag}, mode=${hp_mode}"
        [ -n "${hp_stop}" ] && hp_diag="${hp_diag}, stop=${hp_stop}"
        if [ "${hp_late_loaded}" = "1" ]; then
            echo "Only ${hp_mib} MiB of 2 MiB hugepages are reserved after late-loading gh-hugepage-reserve (avail=${hp_cur}, cma=${hp_cma}${hp_diag}; need >= 288 MiB so Gunyah stays within Stage-2 limits). Because temproot loads late after Android boot, physical RAM may already be too fragmented for 2 MiB hugepages; use iKernel instead (or on persistent KernelSU perform a full reboot once so it loads at early boot; set gunyah-force=1 to try anyway)." >&2
        elif [ "${hp_repaired}" = "1" ] || [ "${hp_boot_acq}" = "0" ]; then
            echo "Only ${hp_mib} MiB of 2 MiB hugepages are reserved (avail=${hp_cur}, cma=${hp_cma}${hp_diag}; need >= 288 MiB so Gunyah stays within Stage-2 limits). Updated ${hp_dir}/settings.prop for early-boot reservation; perform a full reboot once on persistent KernelSU, or use iKernel on temproot where RAM may already be fragmented (or set gunyah-force=1 to try anyway)." >&2
        else
            echo "Only ${hp_mib} MiB of 2 MiB hugepages are reserved (avail=${hp_cur}, cma=${hp_cma}${hp_diag}; need >= 288 MiB so Gunyah stays within Stage-2 limits). Perform a full reboot once on persistent KernelSU so gh-hugepage-reserve loads at early boot, or use iKernel on temproot where RAM may already be fragmented (or set gunyah-force=1 to try anyway)." >&2
        fi
        return 1
    fi
    return 0
}

check_stage() {
    check_device || return $?
    GKI="$(gunyah_gki)" ||
        { echo "Gunyah has host modules for Android kernels 6.1, 6.6 and 6.12 only. This phone runs ${ONEIOS_GUNYAH_KREL:-$(uname -r)}. Select Hosted XNU or iKernel." >&2; return 1; }
    for f in "$GUNYAH_BIN" "$CROSVM"; do
        [ -f "$f" ] && [ -x "$f" ] ||
            { echo "Gunyah runtime is incomplete: missing executable $f. Install a runtime built with --with-gunyah." >&2; return 1; }
    done
    [ -f "$FIRMWARE" ] && [ -s "$FIRMWARE" ] ||
        { echo "Gunyah runtime is incomplete: missing or empty $FIRMWARE. Install a runtime built with --with-gunyah." >&2; return 1; }
    for f in gunyah-host-share gh-unmovable udmabuf; do
        [ -s "$GUNYAH_LIB/mods/$f-gki-$GKI.ko" ] ||
            { echo "Gunyah runtime is incomplete: missing or empty $GUNYAH_LIB/mods/$f-gki-$GKI.ko, the module for this phone's $GKI kernel. Install a newer runtime." >&2; return 1; }
    done
    for name in droidvm-disk.img os.img systemos.img app.img data.seed; do
        [ -f "$STAGE/$name" ] && [ -s "$STAGE/$name" ] ||
            { echo "Gunyah guest files are not staged: missing or empty $STAGE/$name. After building the guest, run oneios-tool build gunyah stage. Select Hosted XNU or iKernel to use an existing installation for that engine." >&2; return 1; }
    done
    if [ -L "$STAGE/data.img" ] ||
        { [ -e "$STAGE/data.img" ] && { [ ! -f "$STAGE/data.img" ] || [ ! -s "$STAGE/data.img" ]; }; }; then
        echo "Gunyah data disk is invalid: $STAGE/data.img. Restore a verified backup before switching." >&2
        return 1
    fi
    check_hugepage_preflight || return $?
}

if [ "${1:-}" = "--check-stage" ]; then
    check_stage
    exit 0
fi

# Computes the Gunyah VM RAM budget (`MEM_MIB`) while keeping the 4 KiB non-hugepage tail within
# Gunyah SM8750's Stage-2 limit (~1536 MiB observed wall -> 1408 MiB safe cap).
# Inputs: POOL_MIB, COALESCE_MB, SAFE_TAIL_MIB, MAX_MEM_MIB, MEM_MIB (0=auto or requested MiB).
# Outputs: EFF_COALESCE, SAFE_4K_CAP, MAX_LAUNCHABLE_MIB, MEM_MIB. Returns 1 when < 1664 MiB fits.
compute_gunyah_mem_mib() {
    MAX_4K_TAIL_MIB=1408
    MIN_USABLE_MEM_MIB=1664
    EFF_COALESCE="${COALESCE_MB}"
    [ "${EFF_COALESCE}" -gt "${SAFE_TAIL_MIB}" ] && EFF_COALESCE="${SAFE_TAIL_MIB}"
    [ "${EFF_COALESCE}" -gt "${MAX_4K_TAIL_MIB}" ] && EFF_COALESCE="${MAX_4K_TAIL_MIB}"
    SAFE_4K_CAP="${MAX_4K_TAIL_MIB}"
    [ "${SAFE_4K_CAP}" -gt "${SAFE_TAIL_MIB}" ] && SAFE_4K_CAP="${SAFE_TAIL_MIB}"
    MAX_LAUNCHABLE_MIB=$(( ((POOL_MIB + SAFE_4K_CAP - 32) / 32) * 32 ))
    [ "${MAX_LAUNCHABLE_MIB}" -lt 0 ] && MAX_LAUNCHABLE_MIB=0
    [ "${MAX_LAUNCHABLE_MIB}" -gt "${MAX_MEM_MIB}" ] && MAX_LAUNCHABLE_MIB="${MAX_MEM_MIB}"
    if [ "${MAX_LAUNCHABLE_MIB}" -lt "${MIN_USABLE_MEM_MIB}" ]; then
        MEM_MIB=0
        return 1
    fi
    if [ "${MEM_MIB}" = "0" ]; then
        MEM_MIB=$(( ((POOL_MIB + EFF_COALESCE - 32) / 32) * 32 ))
        [ "${MEM_MIB}" -gt "${MAX_LAUNCHABLE_MIB}" ] && MEM_MIB="${MAX_LAUNCHABLE_MIB}"
        if [ "${MEM_MIB}" -lt 2048 ]; then
            if [ "${MAX_LAUNCHABLE_MIB}" -ge 2048 ]; then
                MEM_MIB=2048
            else
                MEM_MIB="${MAX_LAUNCHABLE_MIB}"
            fi
        fi
    else
        REQ_MEM_MIB="${MEM_MIB}"
        MEM_MIB=$(( (MEM_MIB / 32) * 32 ))
        if [ "${MEM_MIB}" -gt "${MAX_LAUNCHABLE_MIB}" ]; then
            echo "    WARNING: requested --mem ${REQ_MEM_MIB} MiB exceeds Gunyah Stage-2 safe budget ${MAX_LAUNCHABLE_MIB} MiB (${POOL_MIB} MiB 2 MiB hugepages + ${SAFE_4K_CAP} MiB 4 KiB tail); clamping to ${MAX_LAUNCHABLE_MIB} MiB"
            MEM_MIB="${MAX_LAUNCHABLE_MIB}"
        fi
        if [ "${MEM_MIB}" -lt "${MIN_USABLE_MEM_MIB}" ]; then
            MEM_MIB="${MIN_USABLE_MEM_MIB}"
        fi
    fi
    return 0
}

RESTART_IOS=0
CLI_MEM=0
CLI_VCPUS=0
while [ $# -gt 0 ]; do
    case "$1" in
        --mode)            SWITCH_MODE="$2"; shift 2 ;;
        --fast|--freeze|--full) SWITCH_MODE="${1#--}"; shift ;;
        --mem)             MEM_MIB="$2"; CLI_MEM=1; shift 2 ;;
        --max-mem)         MAX_MEM_MIB="$2"; shift 2 ;;
        --parcel-mb)       PARCEL_MB="$2"; shift 2 ;;
        --coalesce-mb)     COALESCE_MB="$2"; shift 2 ;;
        --host-reserve-mb) HOST_RESERVE_MB="$2"; shift 2 ;;
        --cpus)            VCPUS="$2"; CLI_VCPUS=1; shift 2 ;;
        --thermal)         THERMAL="$2"; shift 2 ;;
        --planes)          PLANES="$2"; shift 2 ;;
        --guest-res)       GUEST_WIDTH="${2%x*}"; GUEST_HEIGHT="${2#*x}"; shift 2 ;;
        --no-audio)        ENABLE_AUDIO=0; shift ;;
        --no-media)        ENABLE_MEDIA=0; shift ;;
        --no-wifi)         ENABLE_WIFI=0; shift ;;
        --camera)          ENABLE_CAMERA=1; shift ;;
        --direct)          DIRECT_IO=1; shift ;;
        --return-mode)     RETURN_MODE="$2"; shift 2 ;;
        --keep-zram)       DISABLE_ZRAM=0; shift ;;
        --restart-ios)     RESTART_IOS=1; shift ;;
        -h|--help)         usage; exit 0 ;;
        *) echo "oneios_gunyah.sh: unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
done

check_stage
mkdir -p "${STAGE}/logs"
ORIG_P0_MAX="$(cat /sys/devices/system/cpu/cpufreq/policy0/cpuinfo_max_freq 2>/dev/null || echo 3532800)"
ORIG_P6_MAX="$(cat /sys/devices/system/cpu/cpufreq/policy6/cpuinfo_max_freq 2>/dev/null || echo 4473600)"
ORIG_P0_GOV="$(cat /sys/devices/system/cpu/cpufreq/policy0/scaling_governor 2>/dev/null || echo walt)"
GPU_HW_MAX_MHZ="$(awk '{for(i=1;i<=NF;i++) if($i>m) m=$i} END{print int(m/1000000)}' /sys/class/kgsl/kgsl-3d0/gpu_available_frequencies 2>/dev/null || echo 1200)"
LOCK_FILE="/data/local/tmp/crosvm-kms.lock"
READY_FILE="${STAGE}/kms-lock.ready"
RESTART_ONCE="${STAGE}/.restart-ios.once"
if [ "${RESTART_IOS}" = "1" ]; then
    touch "${RESTART_ONCE}"
fi
echo "$$" > "${STAGE}/run-kms.pid"
FROZEN_PIDS=""
SENTINEL_PID=""
GUARD_PID=""
WIFI_BRIDGE_PID=""
HW_BRIDGE_PID=""
CROSVM_PID=""
STOPPED_HAL_SVCS=""
STOPPED_SVCS=""
ZRAM_DEV="/dev/block/zram0"
ZRAM_TEMP_ACTIVE=0
ORIG_ACQ_FLOOR=""
ORIG_CMA_FLOOR=""
ORIG_BYPASS_FLOOR=""
ZYGOTE_STOPPED=0
RESTORED=0
ORIG_SWAPPINESS="$(cat /proc/sys/vm/swappiness 2>/dev/null || echo 100)"
ORIG_VFS_PRESSURE="$(cat /proc/sys/vm/vfs_cache_pressure 2>/dev/null || echo 100)"
ORIG_EXTFRAG="$(cat /proc/sys/vm/extfrag_threshold 2>/dev/null || echo 500)"
ORIG_RESCUE="$(getprop persist.sys.disable_rescue 2>/dev/null || true)"
ORIG_SOFTDOG="$(getprop persist.vendor.softdog 2>/dev/null || true)"
ORIG_ZYGOTE_SEC="$(getprop init.svc.zygote_secondary 2>/dev/null || true)"
ORIG_ZYGOTE_NEXT="$(getprop init.svc.zygote_next 2>/dev/null || true)"

# Optional override from KernelSU module settings.conf when invoked autonomously on-device
if [ "${ONEOS_LOAD_KSU_CONF:-0}" = "1" ] && [ -f "${KSU_BOOT_DIR}/settings.conf" ]; then
    . "${KSU_BOOT_DIR}/settings.conf"
fi
# Honour gunyah-mem-mib and gunyah-vcpus from xnuhost.conf when not overridden on the CLI.
if [ -f "${SESSION_CONF}" ]; then
    if [ "${CLI_MEM}" != "1" ]; then
        CONF_MEM="$(sed -n 's/^[[:space:]]*gunyah-mem-mib[[:space:]]*=[[:space:]]*\([0-9][0-9]*\).*/\1/p' "${SESSION_CONF}" 2>/dev/null | tail -n 1)"
        if [ -n "${CONF_MEM}" ] && [ "${CONF_MEM}" -gt 0 ] 2>/dev/null; then
            MEM_MIB="${CONF_MEM}"
        fi
    fi
    if [ "${CLI_VCPUS}" != "1" ]; then
        CONF_VCPUS="$(sed -n 's/^[[:space:]]*gunyah-vcpus[[:space:]]*=[[:space:]]*\([0-9][0-9]*\).*/\1/p' "${SESSION_CONF}" 2>/dev/null | tail -n 1)"
        case "${CONF_VCPUS}" in
            4|6|8) VCPUS="${CONF_VCPUS}" ;;
        esac
    fi
fi
# A 1440-wide QHD+ panel (the S25 Ultra, the S24 Ultra) needs two SDE planes. The base S25 has 1080x2340.
if [ "${PLANES}" = "auto" ]; then
    PLANES=single
    case "$(getprop ro.product.model 2>/dev/null)" in
        SM-S931*) ;;
        SM-S938*) PLANES=split ;;
        *)
            PANEL_WIDTH="$(sed -n '1s/^\([0-9]\{1,\}\)x.*/\1/p' /sys/class/drm/card0-DSI-1/modes 2>/dev/null || true)"
            if [ "${PANEL_WIDTH:-0}" -ge 1440 ] 2>/dev/null; then PLANES=split; fi ;;
    esac
fi
# The thermal and vCPU tables are oneios-gunyah's (runtime/gunyah/src/s25.rs), so this script and crosvm's command
# line read the same numbers.
PROFILE="$("${GUNYAH_BIN}" profile "${THERMAL}" "${VCPUS}")" || exit 2
eval "${PROFILE}"
[ "${CPU_AFFINITY}" = "auto" ] && CPU_AFFINITY="${CPU_AFFINITY_AUTO}"

# The caps below name policy0 and policy6, the two clusters of the Galaxy S25 (SM8750). A phone with other clusters
# gets the same share of each cluster's own top speed instead, so the thermal guard holds there too.
OTHER_POLICIES=""
for p in /sys/devices/system/cpu/cpufreq/policy*; do
    case "${p##*/}" in policy0|policy6|'policy*') ;; *) OTHER_POLICIES="${OTHER_POLICIES} $p" ;; esac
done
cap_clusters() { # <policy0 kHz> <policy6 kHz>
    if [ -z "${OTHER_POLICIES}" ]; then
        echo "$1" > /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null || true
        echo "$2" > /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null || true
        return 0
    fi
    cap_pct=$(( $2 / 44736 ))
    for p in /sys/devices/system/cpu/cpufreq/policy*; do
        cap_top="$(cat "$p/cpuinfo_max_freq" 2>/dev/null || echo 0)"
        [ "${cap_top}" -gt 0 ] 2>/dev/null && echo $(( cap_top / 100 * cap_pct )) > "$p/scaling_max_freq" 2>/dev/null || true
    done
}
# The battery's temperature in m°C: its thermal zone, else the power supply's own reading (0.1 °C). Empty: neither.
BATT_ZONE=""
for z in /sys/class/thermal/thermal_zone*; do
    if [ "$(cat "$z/type" 2>/dev/null)" = "battery" ]; then BATT_ZONE="$z/temp"; break; fi
done
battery_mc() {
    if [ -n "${BATT_ZONE}" ]; then
        cat "${BATT_ZONE}" 2>/dev/null || true
    else
        sed -n 's/^\([0-9]\{1,\}\)$/\100/p' /sys/class/power_supply/battery/temp 2>/dev/null || true
    fi
}
[ -n "$(battery_mc)" ] || { echo "oneios_gunyah.sh: no battery temperature to read, so the session could not protect the battery; not started" >&2; exit 1; }

COMPOSER_SVC=""
for c in vendor.qti.hardware.display.composer vendor.qti.hardware.display.composer-service vendor.composer-hal-3-0 vendor.hwcomposer-3-0; do
    [ -n "$(getprop init.svc.$c)" ] && { COMPOSER_SVC="$c"; break; }
done
[ -n "${COMPOSER_SVC}" ] || COMPOSER_SVC="$(getprop | sed -n 's/^\[init\.svc\.\([^]]*\)\]: \[running\]$/\1/p' | grep -m1 -E 'hwcomposer|display\.composer|graphics\.composer' || true)"

restore_oneui() {
    [ "${RESTORED}" = "1" ] && return 0
    RESTORED=1
    set +e
    echo "==> Restoring One UI (KMS mode=${SWITCH_MODE})..."
    if [ -s "${STAGE}/logs/last-exit-reason.txt" ]; then
        echo "    Exit reason: $(cat "${STAGE}/logs/last-exit-reason.txt" 2>/dev/null)"
    fi
    if [ -S "${STAGE}/crosvm.sock" ]; then
        timeout 3 "${CROSVM}" stop "${STAGE}/crosvm.sock" >/dev/null 2>&1 || true
    fi
    if [ -n "${CROSVM_PID}" ]; then
        n=0
        while [ "$n" -lt 40 ] && kill -0 "${CROSVM_PID}" 2>/dev/null; do
            n=$((n + 1)); sleep 0.25
        done
    fi
    if [ -n "${SENTINEL_PID}" ]; then
        kill -TERM "${SENTINEL_PID}" 2>/dev/null || true
    fi
    if [ -n "${WIFI_BRIDGE_PID}" ]; then
        kill -TERM "${WIFI_BRIDGE_PID}" 2>/dev/null || true
        n=0
        while [ "$n" -lt 20 ] && kill -0 "${WIFI_BRIDGE_PID}" 2>/dev/null; do
            n=$((n + 1)); sleep 0.1
        done
        kill -9 "${WIFI_BRIDGE_PID}" 2>/dev/null || true
    fi
    if [ -n "${HW_BRIDGE_PID}" ]; then
        kill -TERM "${HW_BRIDGE_PID}" 2>/dev/null || true
        n=0
        while [ "$n" -lt 20 ] && kill -0 "${HW_BRIDGE_PID}" 2>/dev/null; do
            n=$((n + 1)); sleep 0.1
        done
        kill -9 "${HW_BRIDGE_PID}" 2>/dev/null || true
    fi
    if [ -n "${GUARD_PID}" ]; then
        kill -TERM "${GUARD_PID}" 2>/dev/null || true
        sleep 0.2
        kill -9 "${GUARD_PID}" 2>/dev/null || true
    fi
    rm -f "${READY_FILE}" "${STAGE}/crosvm.pid" "${STAGE}/kms-guard.pid" "${STAGE}/wifi-bridge.pid" "${STAGE}/wifi.ready" "${STAGE}/wifi.mac" "${STAGE}/hw-bridge.pid" "${STAGE}/hw-bridge.sock" "${STAGE}/hw-bridge.ready" "${STAGE}/buttons.sock" "${STAGE}/motion.sock" "${STAGE}/audio.sock" "${STAGE}/run-kms.pid"

    settle_start

    # Fast in-place iOS restart (--restart-ios): crosvm and bridges are cleanly stopped; wait
    # until Gunyah releases VM ownership (active_vms=0 & refill worker idle), then exit WITHOUT
    # rebooting or reviving One UI so the already-harvested hugepage pool & temp-root stay intact.
    if [ -f "${RESTART_ONCE}" ]; then
        rm -f "${RESTART_ONCE}" "${LOCK_FILE}"
        if [ -d /sys/module/gh_hugepage_reserve/parameters ]; then
            w=0
            while [ "$w" -lt 40 ]; do
                if grep -q '^active_vms=0$' /sys/module/gh_hugepage_reserve/parameters/refill_stat 2>/dev/null && \
                   grep -q '^state=idle$' /sys/module/gh_hugepage_reserve/parameters/refill_stat 2>/dev/null; then
                    break
                fi
                w=$((w + 1)); sleep 0.25
            done
        fi
        sync
        echo "==> Fast iOS restart (.restart-ios.once): VM stopped cleanly; keeping One UI stopped & hugepage pool intact."
        return 0
    fi

    [ -w /sys/class/lcd/panel/vrr_lfd ] && echo "client=disp scope=normal fix=0" > /sys/class/lcd/panel/vrr_lfd 2>/dev/null || true
    echo "crosvm_kms" > /sys/power/wake_unlock 2>/dev/null || true

    VM_BOOTED=0
    if [ -n "${CROSVM_PID}" ] && [ -s "${STAGE}/logs/console.log" ]; then
        VM_BOOTED=1
    fi
    if [ "${ZYGOTE_STOPPED}" = "1" ] && [ "${RETURN_MODE:-reboot}" = "reboot" ] && [ ! -f /tmp/oneos-no-reboot.once ]; then
        if [ "${VM_BOOTED}" = "1" ]; then
            rm -f "${KSU_BOOT_DIR}/boot.stamp" "${STAGE}/stopped_hals.state" "${STAGE}/stopped_svcs.state" "${STAGE}/zram.state" "${LOCK_FILE}" 2>/dev/null || true
            if [ -n "${ORIG_SOFTDOG}" ]; then
                setprop persist.vendor.softdog "${ORIG_SOFTDOG}" 2>/dev/null || true
            else
                setprop persist.vendor.softdog "" 2>/dev/null || true
            fi
            if [ -n "${ORIG_RESCUE}" ]; then
                setprop persist.sys.disable_rescue "${ORIG_RESCUE}" 2>/dev/null || true
            else
                setprop persist.sys.disable_rescue false 2>/dev/null || true
            fi
            [ -w /sys/class/backlight/panel0-backlight/brightness ] && echo 200 > /sys/class/backlight/panel0-backlight/brightness 2>/dev/null || true
            sync
            sleep 0.3
            echo "==> Returning to One UI cleanly via full reboot (RETURN_MODE=reboot)..."
            /system/bin/reboot 2>/dev/null || reboot 2>/dev/null || svc power reboot 2>/dev/null || true
            return 0
        else
            echo "==> Gunyah VM did not boot; restoring One UI in place without rebooting..."
            touch /tmp/oneos-no-reboot.once 2>/dev/null || true
        fi
    fi
    for p in ${OTHER_POLICIES}; do
        cat "$p/cpuinfo_max_freq" > "$p/scaling_max_freq" 2>/dev/null || true
    done
    echo "${ORIG_SWAPPINESS}" > /proc/sys/vm/swappiness 2>/dev/null || true
    echo "${ORIG_VFS_PRESSURE}" > /proc/sys/vm/vfs_cache_pressure 2>/dev/null || true
    echo "${ORIG_EXTFRAG}" > /proc/sys/vm/extfrag_threshold 2>/dev/null || true
    # During full One UI framework restart, cap CPU/GPU gently for ~15s so the BOOT_COMPLETED burst
    # does not spike battery temp to 50C; full 100% clocks are restored right after system_server is up.
    echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit 2>/dev/null || true
    echo 0 > /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null || true
    if [ "${ZYGOTE_STOPPED}" = "1" ]; then
        echo 2400000 > /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null || true
        echo 2841600 > /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null || true
        echo 607 > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
    else
        [ "${GPU_HW_MAX_MHZ}" -gt 0 ] 2>/dev/null && echo "${GPU_HW_MAX_MHZ}" > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
        echo "${ORIG_P0_MAX}" > /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null || true
        echo "${ORIG_P6_MAX}" > /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null || true
    fi

    # Flip hugepages directly into the CMA reservoir BEFORE reviving One UI:
    # 1) Keep pool_want_with_cma=pool_size_max + moveable_to_cma_gfp_cma_hook=1 armed FIRST
    # 2) Then drop pool_want -> 512 (1 GiB) + reconcile=1 so all extra 2 MiB blocks become
    #    MIGRATE_CMA (usable by One UI apps/cache, immune to UNMOVABLE slab fragmentation!)
    if [ "${ZYGOTE_STOPPED}" = "1" ] && [ -d /sys/module/gh_hugepage_reserve/parameters ]; then
        HP_P=/sys/module/gh_hugepage_reserve/parameters
        PMAX="$(cat "${HP_P}/pool_size_max" 2>/dev/null || echo 4588)"
        echo 0 > "${HP_P}/acquire" 2>/dev/null || true
        # Wait until crosvm's VM memory is fully returned and refill/acquire worker is idle
        w=0
        while [ "$w" -lt 30 ]; do
            if grep -q '^active_vms=0$' "${HP_P}/refill_stat" 2>/dev/null && \
               grep -q '^served=0$' "${HP_P}/refill_stat" 2>/dev/null && \
               grep -q '^acquire_active=0$' "${HP_P}/refill_stat" 2>/dev/null; then
                break
            fi
            w=$((w + 1)); sleep 0.25
        done
        echo 1 > "${HP_P}/moveable_to_cma_gfp_cma_hook" 2>/dev/null || true
        # Restore generous One UI non-CMA headroom so GFP_KERNEL (Unmovable) NEVER hits OOM!
        # Two-step kernel state machine requirement in gh_hugepage_reserve:
        #   1) Lower pool_want -> 512 FIRST and wait until acquire_active=0 (otherwise pool_want_with_cma returns EINVAL/EBUSY)
        #   2) Then cap pool_want_with_cma -> 2048 (512 pool_avail + 1536 pool_cma = 4 GiB) + reconcile + wait acquire_active=0
        # This preserves 4 GiB for fast re-entry while leaving ~6.5 GiB non-CMA RAM for One UI.
        RESTORE_ACQ="${ORIG_ACQ_FLOOR:-512}"
        [ "${RESTORE_ACQ}" -lt 512 ] 2>/dev/null && RESTORE_ACQ=512
        RESTORE_CMA="${ORIG_CMA_FLOOR:-1536}"
        [ "${RESTORE_CMA}" -lt 1536 ] 2>/dev/null && RESTORE_CMA=1536
        RESTORE_BYP="${ORIG_BYPASS_FLOOR:-1024}"
        [ "${RESTORE_BYP}" -lt 1024 ] 2>/dev/null && RESTORE_BYP=1024
        ONEUI_CMA_CAP=2048
        [ "${PMAX}" -lt "${ONEUI_CMA_CAP}" ] 2>/dev/null && ONEUI_CMA_CAP="${PMAX}"
        echo "${RESTORE_ACQ}" > "${HP_P}/acquire_mem_floor_mb" 2>/dev/null || true
        echo "${RESTORE_CMA}" > "${HP_P}/cma_reservoir_floor_mb" 2>/dev/null || true
        echo "${RESTORE_BYP}" > "${HP_P}/cma_bypass_floor_mb" 2>/dev/null || true
        echo 512 > "${HP_P}/pool_want" 2>/dev/null || true
        rw=0
        while [ "$rw" -lt 24 ]; do
            grep -q '^acquire_active=0$' "${HP_P}/refill_stat" 2>/dev/null && break
            rw=$((rw + 1)); sleep 0.25
        done
        echo "${ONEUI_CMA_CAP}" > "${HP_P}/pool_want_with_cma" 2>/dev/null || true
        echo 1 > "${HP_P}/reconcile" 2>/dev/null || true
        rw=0
        while [ "$rw" -lt 24 ]; do
            grep -q '^acquire_active=0$' "${HP_P}/refill_stat" 2>/dev/null && break
            rw=$((rw + 1)); sleep 0.25
        done
        echo "    Preserved hugepages in CMA reservoir for One UI: avail=$(cat "${HP_P}/pool_avail" 2>/dev/null) pool_cma=$(cat "${HP_P}/pool_cma" 2>/dev/null) with_cma=$(cat "${HP_P}/pool_want_with_cma" 2>/dev/null) want=$(cat "${HP_P}/pool_want" 2>/dev/null)"
    fi

    # Restore original zram0 / RAM Plus configuration cleanly (works whether RAM Plus is ON or OFF)
    if [ -f "${STAGE}/zram.state" ]; then
        . "${STAGE}/zram.state" 2>/dev/null || true
        if [ -b "${ZRAM_DEV}" ]; then
            swapoff "${ZRAM_DEV}" 2>/dev/null || true
            echo 1 > /sys/block/zram0/reset 2>/dev/null || true
            if [ "${ORIG_ZRAM_ACTIVE:-0}" = "1" ] && [ -n "${ORIG_ZRAM_SIZE:-}" ] && [ "${ORIG_ZRAM_SIZE}" != "0" ]; then
                [ -n "${ORIG_ZRAM_ALGO:-}" ] && echo "${ORIG_ZRAM_ALGO}" > /sys/block/zram0/comp_algorithm 2>/dev/null || true
                if [ -n "${ORIG_ZRAM_BACKING:-}" ] && [ "${ORIG_ZRAM_BACKING}" != "none" ] && [ -b "${ORIG_ZRAM_BACKING}" ]; then
                    echo "${ORIG_ZRAM_BACKING}" > /sys/block/zram0/backing_dev 2>/dev/null || true
                fi
                echo "${ORIG_ZRAM_SIZE}" > /sys/block/zram0/disksize 2>/dev/null || true
                mkswap "${ZRAM_DEV}" >/dev/null 2>&1 || true
                swapon "${ZRAM_DEV}" 2>/dev/null && echo "    Restored original zram0 (size=${ORIG_ZRAM_SIZE}, backing=${ORIG_ZRAM_BACKING:-none})" || true
            else
                echo "    Left zram0 disabled (matching original RAM Plus OFF state)"
            fi
        fi
        rm -f "${STAGE}/zram.state"
    fi
    rm -f "${KSU_BOOT_DIR}/boot.stamp" 2>/dev/null || true

    if [ -n "${FROZEN_PIDS}" ]; then
        kill -CONT ${FROZEN_PIDS} 2>/dev/null || true
    fi

    _SKIP_REBOOT=0
    if [ -f /tmp/oneos-no-reboot.once ]; then
        _SKIP_REBOOT=1
        rm -f /tmp/oneos-no-reboot.once 2>/dev/null || true
    fi
    if [ "${ZYGOTE_STOPPED}" = "1" ] && { [ "${RETURN_MODE:-fast}" = "soft-reboot" ] || [ "${_SKIP_REBOOT}" = "1" ]; }; then
        KSUD_BIN="$(command -v ksud 2>/dev/null || true)"
        [ -x "${KSUD_BIN}" ] || [ ! -x /data/adb/ksud ] || KSUD_BIN=/data/adb/ksud
        [ -x "${KSUD_BIN}" ] || [ ! -x /data/adb/ksu/bin/ksud ] || KSUD_BIN=/data/adb/ksu/bin/ksud
        if [ -x "${KSUD_BIN}" ]; then
            # Start stopped class-hal vendor HALs (composer/camera/audio/biometrics/media) first,
            # because ksud soft-reboot restarts class main/zygote and may leave explicitly stopped HALs down.
            [ -n "${COMPOSER_SVC}" ] && setprop ctl.start "${COMPOSER_SVC}" 2>/dev/null || true
            if [ -f "${STAGE}/stopped_hals.state" ]; then
                STOPPED_HAL_SVCS="${STOPPED_HAL_SVCS} $(cat "${STAGE}/stopped_hals.state" 2>/dev/null || true)"
            fi
            if [ -f "${STAGE}/stopped_svcs.state" ]; then
                STOPPED_SVCS="${STOPPED_SVCS} $(cat "${STAGE}/stopped_svcs.state" 2>/dev/null || true)"
            fi
            for s in ${STOPPED_HAL_SVCS}; do
                setprop ctl.start "$s" 2>/dev/null || true
            done
            rm -f "${STAGE}/stopped_hals.state" "${STAGE}/stopped_svcs.state"
            # Restart health HAL (vendor.health-samsung) cleanly BEFORE ksud soft-reboot:
            # ksud soft-reboot only restarts class main, leaving vendor.health-samsung holding a
            # stale binder state that deadlocks BatteryService.onStart->getExtension() for 66s.
            HEALTH_SVCS="$(getprop | sed -n 's/^\[init\.svc\.\([^]]*health[^]]*\)\]: \[.*\]$/\1/p' || true)"
            for hs in ${HEALTH_SVCS}; do
                setprop ctl.stop "$hs" 2>/dev/null || true
            done
            sleep 0.5
            for hs in ${HEALTH_SVCS}; do
                setprop ctl.start "$hs" 2>/dev/null || true
            done
            hw=0
            while [ "$hw" -lt 20 ]; do
                case "$(service check android.hardware.health.IHealth/default 2>/dev/null || true)" in
                    *": found"*) break ;;
                esac
                hw=$((hw + 1)); sleep 0.25
            done
            if [ -n "${ORIG_SOFTDOG}" ]; then
                setprop persist.vendor.softdog "${ORIG_SOFTDOG}" 2>/dev/null || true
            else
                setprop persist.vendor.softdog "" 2>/dev/null || true
            fi
            if [ -n "${ORIG_RESCUE}" ]; then
                setprop persist.sys.disable_rescue "${ORIG_RESCUE}" 2>/dev/null || true
            else
                setprop persist.sys.disable_rescue false 2>/dev/null || true
            fi
            echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_min_limit 2>/dev/null || true
            echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit 2>/dev/null || true
            echo 556800 > /sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq 2>/dev/null || true
            echo 1017600 > /sys/devices/system/cpu/cpufreq/policy6/scaling_min_freq 2>/dev/null || true
            echo 0 > /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null || true
            [ "${GPU_HW_MAX_MHZ}" -gt 0 ] 2>/dev/null && echo "${GPU_HW_MAX_MHZ}" > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
            echo "${ORIG_P0_GOV}" > /sys/devices/system/cpu/cpufreq/policy0/scaling_governor 2>/dev/null || true
            echo "${ORIG_P0_MAX}" > /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null || true
            echo "${ORIG_P6_MAX}" > /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null || true
            # Reset dev.bootcomplete=0 before soft-reboot so when One UI finishes starting and sets
            # dev.bootcomplete=1, init fires bootchecker.rc's dev.platform_bootcomplete=1 cleanly.
            setprop dev.bootcomplete 0 2>/dev/null || true
            # Arm tmpfs guard (/tmp survives ksud soft-reboot, auto-cleared on cold reboot)
            # so both service.sh and boot-completed.sh stay in One UI regardless of boot duration.
            touch /tmp/oneos-skip-autoboot.once "${STAGE}/return-to-oneui.once"
            sync
            sleep 0.4
            echo "==> Returning to One UI cleanly via ${KSUD_BIN} soft-reboot..."
            "${KSUD_BIN}" soft-reboot >/dev/null 2>&1 || true
            return 0
        else
            echo "    [warn] RETURN_MODE=soft-reboot requested but ksud not found; falling back to fast restore."
        fi
    fi

    [ -n "${COMPOSER_SVC}" ] && setprop ctl.start "${COMPOSER_SVC}" 2>/dev/null || true
    sleep 0.3
    setprop ctl.start surfaceflinger 2>/dev/null || true

    if [ "${ZYGOTE_STOPPED}" = "1" ]; then
        # Restart vendor HALs first (camera/audio/media/biometrics) before framework daemons
        if [ -f "${STAGE}/stopped_hals.state" ]; then
            STOPPED_HAL_SVCS="${STOPPED_HAL_SVCS} $(cat "${STAGE}/stopped_hals.state" 2>/dev/null || true)"
        fi
        if [ -f "${STAGE}/stopped_svcs.state" ]; then
            STOPPED_SVCS="${STOPPED_SVCS} $(cat "${STAGE}/stopped_svcs.state" 2>/dev/null || true)"
        fi
        for s in ${STOPPED_HAL_SVCS}; do
            setprop ctl.start "$s" 2>/dev/null || true
        done
        [ -n "${STOPPED_HAL_SVCS}" ] && sleep 0.4
        for s in ${STOPPED_SVCS}; do
            setprop ctl.start "$s" 2>/dev/null || true
        done
        rm -f "${STAGE}/stopped_hals.state" "${STAGE}/stopped_svcs.state"
        if [ -n "${ORIG_SOFTDOG}" ]; then
            setprop persist.vendor.softdog "${ORIG_SOFTDOG}" 2>/dev/null || true
        else
            setprop persist.vendor.softdog "" 2>/dev/null || true
        fi
        # Stop then start health HAL (vendor.health-samsung) cleanly and WAIT until the NEW
        # IHealth/default instance is registered before starting zygote (no race with old instance).
        HEALTH_SVCS="$(getprop | sed -n 's/^\[init\.svc\.\([^]]*health[^]]*\)\]: \[.*\]$/\1/p' || true)"
        for hs in ${HEALTH_SVCS}; do
            setprop ctl.stop "$hs" 2>/dev/null || true
        done
        sleep 0.6
        for hs in ${HEALTH_SVCS}; do
            setprop ctl.start "$hs" 2>/dev/null || true
        done
        hw=0
        while [ "$hw" -lt 20 ]; do
            case "$(service check android.hardware.health.IHealth/default 2>/dev/null || true)" in
                *": found"*) break ;;
            esac
            hw=$((hw + 1)); sleep 0.25
        done
        sleep 0.5
        setprop dev.bootcomplete 0 2>/dev/null || true
        timeout 10 vdc volume abort_fuse >/dev/null 2>&1 || true
        [ "${ORIG_ZYGOTE_NEXT}" = "running" ] && setprop ctl.restart zygote_next 2>/dev/null || true
        setprop ctl.restart netd 2>/dev/null || true
        n=0
        while [ "$n" -lt 20 ] && [ "$(getprop init.svc.zygote)" != "running" ]; do
            sleep 0.5; n=$((n + 1))
        done
        [ "$(getprop init.svc.zygote)" = "running" ] || setprop ctl.start zygote 2>/dev/null || true
        [ "${ORIG_ZYGOTE_SEC}" = "running" ] && setprop ctl.start zygote_secondary 2>/dev/null || true
        # Wait for system_server before re-enabling RescueParty
        t=0
        while [ "$t" -lt 45 ]; do
            ss="$(pidof system_server 2>/dev/null || true)"
            [ -n "$ss" ] && break
            sleep 1; t=$((t + 1))
        done
        echo "    One UI system_server back (pid=${ss:-pending}, waited ${t}s)"
        # Wait 10s for BOOT_COMPLETED spike to settle under gentle clocks, then restore 100% CPU/GPU clocks
        sleep 10
        echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit 2>/dev/null || true
        echo 0 > /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null || true
        [ "${GPU_HW_MAX_MHZ}" -gt 0 ] 2>/dev/null && echo "${GPU_HW_MAX_MHZ}" > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
        echo "${ORIG_P0_MAX}" > /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null || true
        echo "${ORIG_P6_MAX}" > /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null || true
        if [ -n "${ORIG_RESCUE}" ]; then
            setprop persist.sys.disable_rescue "${ORIG_RESCUE}" 2>/dev/null || true
        else
            setprop persist.sys.disable_rescue false 2>/dev/null || true
        fi
    fi
    echo "==> Returned to One UI cleanly."
}
trap restore_oneui EXIT INT TERM

echo "==> Stopping any previous iOS VM cleanly..."
if [ -S "${STAGE}/crosvm.sock" ]; then
    timeout 3 "${CROSVM}" stop "${STAGE}/crosvm.sock" >/dev/null 2>&1 || true
    sleep 2
fi
if [ -f "${STAGE}/crosvm.pid" ]; then
    OLD="$(cat "${STAGE}/crosvm.pid" 2>/dev/null || true)"
    [ -n "${OLD}" ] && kill -TERM "${OLD}" 2>/dev/null || true
    sleep 1
fi
if [ -f "${STAGE}/kms-guard.pid" ]; then
    OLDG="$(cat "${STAGE}/kms-guard.pid" 2>/dev/null || true)"
    [ -n "${OLDG}" ] && kill -9 "${OLDG}" 2>/dev/null || true
fi
if [ -f "${STAGE}/wifi-bridge.pid" ]; then
    OLDW="$(cat "${STAGE}/wifi-bridge.pid" 2>/dev/null || true)"
    if [ -n "${OLDW}" ] && kill -0 "${OLDW}" 2>/dev/null; then
        kill -TERM "${OLDW}" 2>/dev/null || true
        sleep 0.5
        kill -9 "${OLDW}" 2>/dev/null || true
    fi
    rm -f "${STAGE}/wifi-bridge.pid" "${STAGE}/wifi.ready" "${STAGE}/wifi.mac"
fi
if [ -f "${STAGE}/hw-bridge.pid" ]; then
    OLDH="$(cat "${STAGE}/hw-bridge.pid" 2>/dev/null || true)"
    if [ -n "${OLDH}" ] && kill -0 "${OLDH}" 2>/dev/null; then
        kill -TERM "${OLDH}" 2>/dev/null || true
        sleep 0.5
        kill -9 "${OLDH}" 2>/dev/null || true
    fi
    rm -f "${STAGE}/hw-bridge.pid" "${STAGE}/hw-bridge.sock" "${STAGE}/hw-bridge.ready" "${STAGE}/buttons.sock" "${STAGE}/motion.sock"
fi

# From here a bad module or VM can reset the phone. check_device finds this record after such a restart.
begin_start
echo "==> Loading Gunyah GKI ${GKI} host modules (share, unmovable, kCFI-safe udmabuf msm_prime)..."
# 6.1 only: guest RAM above 2 GiB needs Gunyah's page array from vmalloc. A kernel that has the fix refuses the module.
if [ -f "${GUNYAH_LIB}/mods/gunyah-kvcalloc-gki-${GKI}.ko" ] && ! lsmod | grep -q gunyah_kvcalloc; then
    insmod "${GUNYAH_LIB}/mods/gunyah-kvcalloc-gki-${GKI}.ko" ||
        echo "    WARNING: gunyah-kvcalloc did not load; a guest above 2 GiB may fail to start"
fi
lsmod | grep -q gunyah_host_share || insmod "${GUNYAH_LIB}/mods/gunyah-host-share-gki-${GKI}.ko"
lsmod | grep -q gh_unmovable      || insmod "${GUNYAH_LIB}/mods/gh-unmovable-gki-${GKI}.ko"
if lsmod | grep -q udmabuf; then
    if ! ls /sys/module/udmabuf*/parameters/msm_prime >/dev/null 2>&1; then
        echo "    Reloading udmabuf module to enable msm_prime..."
        MOD_NAME="$(lsmod | awk '/udmabuf/{print $1; exit}')"
        [ -n "${MOD_NAME}" ] && rmmod "${MOD_NAME}" 2>/dev/null && insmod "${GUNYAH_LIB}/mods/udmabuf-gki-${GKI}.ko" || echo "    (udmabuf reload deferred until reboot)"
    fi
else
    insmod "${GUNYAH_LIB}/mods/udmabuf-gki-${GKI}.ko"
fi

echo "==> Waking the display & acquiring wake_lock BEFORE stopping One UI..."
echo "crosvm_kms" > /sys/power/wake_lock 2>/dev/null || true
if [ "${ONEOS_FAST_RESTART:-0}" != "1" ] && [ "$(getprop init.svc.zygote 2>/dev/null)" = "running" ]; then
    input keyevent KEYCODE_WAKEUP 2>/dev/null || true
    sleep 1
else
    BR_CUR="$(cat /sys/class/backlight/panel0-backlight/brightness 2>/dev/null || echo 0)"
    [ "${BR_CUR:-0}" -le 1 ] 2>/dev/null && [ -w /sys/class/backlight/panel0-backlight/brightness ] && echo 400 > /sys/class/backlight/panel0-backlight/brightness 2>/dev/null || true
fi
BR="$(cat /sys/class/backlight/panel0-backlight/brightness 2>/dev/null || cat /sys/class/backlight/panel/brightness 2>/dev/null || echo 0)"
echo "    panel brightness=${BR}"

# Detect Samsung sec_touchscreen evdev node dynamically before stopping anything
TOUCH_DEV=""
for d in /sys/class/input/event*; do
    name="$(cat "$d/device/name" 2>/dev/null || true)"
    if [ "$name" = "sec_touchscreen" ]; then
        TOUCH_DEV="/dev/input/$(basename "$d")"
        break
    fi
done
# Any other phone: the first direct-touch screen with multitouch (ABS_MT_POSITION_X, bit 53 of the last word).
if [ -z "${TOUCH_DEV}" ]; then
    for d in /sys/class/input/event*; do
        case "$(cat "$d/device/properties" 2>/dev/null || true)" in *[2367abef]) ;; *) continue ;; esac
        abs="$(cat "$d/device/capabilities/abs" 2>/dev/null || true)"
        abs="${abs##* }"
        case "${abs}" in ??????????????*) ;; *) continue ;; esac
        abs="${abs%?????????????}"
        case "${abs}" in
            *[2367abef]) TOUCH_DEV="/dev/input/${d##*/}"; break ;;
        esac
    done
fi
echo "==> Touch evdev: ${TOUCH_DEV:-none}"

stop_display_services() {
    echo "==> Stopping SurfaceFlinger + ${COMPOSER_SVC:-none} for zero-copy SDE KMS..."
    setprop ctl.stop surfaceflinger 2>/dev/null || true
    n=0
    while [ "$n" -lt 30 ] && [ "$(getprop init.svc.surfaceflinger)" != "stopped" ]; do
        # Wait 1.5s for clean ctl.stop before SIGKILL fallback so init never sees a crash
        # and never fires surfaceflinger.rc's "onrestart restart zygote".
        if [ "$n" -ge 15 ]; then
            kill -9 $(pidof surfaceflinger 2>/dev/null || true) 2>/dev/null || true
        fi
        n=$((n + 1)); sleep 0.1
    done
    if [ -n "${COMPOSER_SVC}" ]; then
        setprop ctl.stop "${COMPOSER_SVC}" 2>/dev/null || true
        n=0
        while [ "$n" -lt 30 ] && [ "$(getprop init.svc.${COMPOSER_SVC})" != "stopped" ]; do
            n=$((n + 1)); sleep 0.1
        done
    fi
}

if [ "${SWITCH_MODE}" = "full" ]; then
    echo "==> [full] Shutting down One UI framework completely (zygote + system_server + apps + optional services)..."
    echo "    MemAvailable BEFORE One UI stop: $(grep '^MemAvailable:' /proc/meminfo | tr -s ' ')"
    setprop persist.sys.disable_rescue true 2>/dev/null || true
    setprop sys.rescue_boot_count 0 2>/dev/null || true
    setprop crashrecovery.rescue_boot_count 0 2>/dev/null || true

    # Record any watchdog nodes held by system_server before stopping it
    HOST_SOFTDOG_NODES=""
    for p in $(pidof system_server 2>/dev/null || true); do
        for fd in /proc/$p/fd/*; do
            t="$(readlink "$fd" 2>/dev/null || true)"
            case "$t" in /dev/watchdog*|/dev/softdog*) HOST_SOFTDOG_NODES="${HOST_SOFTDOG_NODES} $t" ;; esac
        done
    done

    # Snapshot all zygote/webview_zygote children BEFORE stopping zygote (captures persistent
    # system/radio/bluetooth/nfc/vendor_*/oem_* ART processes that survive a plain u0_* filter)
    ZYGOTE_PIDS="$(pidof zygote64 zygote zygote_secondary webview_zygote 2>/dev/null || true)"
    ZYGOTE_CHILD_PIDS=""
    if [ -n "${ZYGOTE_PIDS}" ]; then
        ZYGOTE_CHILD_PIDS="$(ps -A -o PID,PPID,NAME | awk -v zp=" ${ZYGOTE_PIDS} " '
            NR==1 { next }
            $3 ~ /(crosvm|dnsmasq|adbd|oneios-gunyah|ksud|magisk|kernelsu)/ { next }
            index(zp, " " $2 " ") > 0 { printf "%s ", $1 }
        ')"
    fi

    # Stop zygote cleanly FIRST (before SurfaceFlinger) so init transitions zygote -> stopped
    # instead of restarting. Otherwise surfaceflinger.rc ("onrestart restart zygote") triggers
    # bootchecker.rc ("on property:init.svc.zygote=restarting -> restart bootchecker"), which
    # triggers a sysrq kernel panic after ~9.5 min when boot_completed never arrives.
    ZYGOTE_STOPPED=1
    setprop ctl.stop zygote 2>/dev/null || true
    [ -n "${ORIG_ZYGOTE_SEC}" ] && setprop ctl.stop zygote_secondary 2>/dev/null || true
    n=0
    while [ "$n" -lt 30 ] && [ "$(getprop init.svc.zygote)" != "stopped" ]; do
        n=$((n + 1)); sleep 0.1
    done
    stop_display_services

    for proc in bootanimation app_process64 zygote64 zygote_secondary webview_zygote system_server; do
        kill -9 $(pidof "$proc" 2>/dev/null || true) 2>/dev/null || true
    done
    [ -n "${ZYGOTE_CHILD_PIDS}" ] && kill -9 ${ZYGOTE_CHILD_PIDS} 2>/dev/null || true
    # Kill any remaining Android app UIDs (u0_a*, u10_a*, u10_*, etc.)
    KILL_PIDS="$(ps -A -o PID,USER,NAME | awk '
        NR==1 { next }
        $3 ~ /(crosvm|dnsmasq|adbd|oneios-gunyah|ksud|magisk|kernelsu)/ { next }
        $2 ~ /^u[0-9]+_/ { printf "%s ", $1 }
    ')"
    [ -n "${KILL_PIDS}" ] && kill -9 ${KILL_PIDS} 2>/dev/null || true

    # Belt-and-suspenders: stop Samsung bootchecker/bugreportm (e.g. if lingering after a prior
    # soft-reboot) and release any stale zygote_kwl wakelock so bootchecker can never trigger
    # /proc/sysrq-trigger during a long iOS session.
    for bc in bootchecker bootchecker-bootc bugreportm; do
        setprop ctl.stop "$bc" 2>/dev/null || true
    done
    kill -9 $(pidof bootchecker 2>/dev/null || true) 2>/dev/null || true
    setprop dev.platform_bootcomplete 1 2>/dev/null || true
    echo "zygote_kwl" > /sys/power/wake_unlock 2>/dev/null || true

    # Disarm Samsung software watchdog immediately (same mechanism as OneOS switcher)
    SOFTDOG_V=0
    if { printf V > /dev/watchdog; } 2>/dev/null; then
        echo "    Softdog: /dev/watchdog closed with V"
        SOFTDOG_V=1
    fi
    for wd in ${HOST_SOFTDOG_NODES} /dev/softdog; do
        [ "$wd" = "/dev/watchdog" ] && continue
        [ -c "$wd" ] && printf V > "$wd" 2>/dev/null && echo "    Softdog: $wd closed with V" || true
    done
    if grep -q '^on property:persist\.vendor\.softdog=off' /system/etc/init/init.sysfw.rc 2>/dev/null; then
        setprop persist.vendor.softdog off 2>/dev/null || true
        echo "    Softdog: persist.vendor.softdog=off set for session"
    fi

    # Stop optional framework daemons not needed by iOS KMS (restarted cleanly on return).
    # Audio is served HAL-free via in-process /vendor/lib64/libagm.so (zero audioserver/audio-hal-aidl).
    OPT_SVCS="audioserver media mediaextractor mediametrics media.swcodec update_engine statsd traced perfmond perfservice perfsdkserver"
    [ "${ENABLE_CAMERA}" = "0" ] && OPT_SVCS="cameraserver $OPT_SVCS"
    for s in $OPT_SVCS; do
        if [ "$(getprop init.svc.$s 2>/dev/null)" = "running" ]; then
            setprop ctl.stop "$s" 2>/dev/null || true
            STOPPED_SVCS="${STOPPED_SVCS} $s"
        fi
    done

    # Modular vendor HAL stop (only unused HALs; never touches vold/servicemanager/adbd/lmkd/keystore2/netd/thermal/sscrpcd/audioadsprpcd)
    HAL_PAT='media[.-]c2|media[.-]codec|biometrics[.-]face|biometrics[.-]fingerprint|fingerprint-default|sensors[.-]hal[.-]multihal|sensors[.-]multihal|qti\.hardware\.perf|perf2-hal|perf-hal|vendor\.perfservice|audio-hal|audiohalservice|secaudiohal'
    [ "${ENABLE_CAMERA}" = "0" ] && HAL_PAT="${HAL_PAT}|camera[.-]provider"
    for s in $(getprop | sed -n 's/^\[init\.svc\.\([^]]*\)\]: \[running\]$/\1/p' | grep -E "${HAL_PAT}" || true); do
        setprop ctl.stop "$s" 2>/dev/null || true
        STOPPED_HAL_SVCS="${STOPPED_HAL_SVCS} $s"
    done
    echo "    Stopped optional framework services:${STOPPED_SVCS:- none}"
    echo "    Stopped unused vendor HALs:${STOPPED_HAL_SVCS:- none}"
    [ -n "${STOPPED_SVCS}" ] && printf '%s\n' "${STOPPED_SVCS}" >> "${STAGE}/stopped_svcs.state"
    [ -n "${STOPPED_HAL_SVCS}" ] && printf '%s\n' "${STOPPED_HAL_SVCS}" >> "${STAGE}/stopped_hals.state"

    # Switch policy0 (cpu0..5) from Qualcomm WALT to schedutil (rate_limit_us=500):
    # On SM8750 GKI 6.6, WALT's normalized-load (nl=520..812 from memlat/bwmon kworkers on cpu3..5)
    # pins all 6 policy0 cores at 100% scaling_max_freq (2.23-2.92 GHz, under_half=0%) even at 2% busy
    # with iOS display off. schedutil honors virt-cpufreq & virglrenderer uclamp.min in 0.5 ms while
    # dropping straight to 556 MHz at idle (policy6 stays on walt, already 95% under_half at idle).
    if grep -qw schedutil /sys/devices/system/cpu/cpufreq/policy0/scaling_available_governors 2>/dev/null; then
        echo schedutil > /sys/devices/system/cpu/cpufreq/policy0/scaling_governor 2>/dev/null || true
        echo 500 > /sys/devices/system/cpu/cpufreq/policy0/schedutil/rate_limit_us 2>/dev/null || true
    fi
    # Release ALL stuck Samsung SSRM/SIOP & One UI touch-boost votes (cpufreq_min_limit / cpufreq_max_limit / scaling_min_freq)
    echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_min_limit 2>/dev/null || true
    echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit 2>/dev/null || true
    echo 556800 > /sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq 2>/dev/null || true
    echo 1017600 > /sys/devices/system/cpu/cpufreq/policy6/scaling_min_freq 2>/dev/null || true
    echo 0 > /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null || true
    echo "${GPU_L0_MHZ}" > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
    cap_clusters "${CPU_L0_P0}" "${CPU_L0_P6}"
    echo "    Clocks (${THERMAL}): policy0=$(cat /sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq 2>/dev/null)..$(cat /sys/devices/system/cpu/cpufreq/policy0/scaling_max_freq 2>/dev/null) policy6=$(cat /sys/devices/system/cpu/cpufreq/policy6/scaling_min_freq 2>/dev/null)..$(cat /sys/devices/system/cpu/cpufreq/policy6/scaling_max_freq 2>/dev/null) gpu_max=$(cat /sys/class/kgsl/kgsl-3d0/max_gpuclk 2>/dev/null) thermal_pwrlevel=$(cat /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null)"

    # Lightweight anti-resurrection + softdog feeder + reversible 4-level SIOP thermal guard (every 2s; ~0.2% CPU)
    # Level 0 (<43C): 100% CPU (3.53/4.47 GHz) + 100% GPU (1.20 GHz)
    # Level 1 (43-45.9C): 2.92/3.51 GHz + 832 MHz GPU (smooth 120 Hz; returns to L0 at <=41C)
    # Level 2 (46-47.9C): 2.40/2.84 GHz + 607 MHz GPU (returns to L1 at <=44C)
    # Level 3 (48-49.9C): 1.79/2.25 GHz + 443 MHz GPU (holds temp ~47-48C; returns to L2 at <=46.5C)
    # Emergency (>=50C): clean VM stop + return to One UI to protect battery
    mkdir -p "${STAGE}/logs"
    rm -f "${STAGE}/logs/last-exit-reason.txt"
    : > "${STAGE}/logs/thermal.log"
    (
        n=0
        tlevel=0
        THERMAL_LOG="${STAGE}/logs/thermal.log"
        EXIT_REASON_FILE="${STAGE}/logs/last-exit-reason.txt"
        apply_tlevel() {
            lvl="$1"
            bt_now="${2:-0}"
            echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_min_limit 2>/dev/null || true
            echo -1 > /sys/devices/system/cpu/cpufreq_limit/cpufreq_max_limit 2>/dev/null || true
            echo 556800 > /sys/devices/system/cpu/cpufreq/policy0/scaling_min_freq 2>/dev/null || true
            echo 1017600 > /sys/devices/system/cpu/cpufreq/policy6/scaling_min_freq 2>/dev/null || true
            echo 0 > /sys/class/kgsl/kgsl-3d0/thermal_pwrlevel 2>/dev/null || true
            case "$lvl" in
                0)
                    p0="${CPU_L0_P0}"; p6="${CPU_L0_P6}"; gm="${GPU_L0_MHZ}"
                    ;;
                1)
                    p0="${CPU_L1_P0}"; p6="${CPU_L1_P6}"; gm="${GPU_L1_MHZ}"
                    ;;
                2)
                    p0="${CPU_L2_P0}"; p6="${CPU_L2_P6}"; gm="${GPU_L2_MHZ}"
                    ;;
                3)
                    p0="${CPU_L3_P0}"; p6="${CPU_L3_P6}"; gm="${GPU_L3_MHZ}"
                    ;;
            esac
            cap_clusters "$p0" "$p6"
            echo "$gm" > /sys/kernel/gpu/gpu_max_clock 2>/dev/null || true
            echo "$(date '+%F %T') [thermal] L${tlevel} -> L${lvl} (battery=${bt_now} mC, p0=${p0} p6=${p6} gpu=${gm} MHz)" >> "${THERMAL_LOG}" 2>/dev/null || true
            tlevel="$lvl"
        }
        while true; do
            [ "$(getprop init.svc.zygote)" = "running" ] && setprop ctl.stop zygote 2>/dev/null
            [ -n "${ORIG_ZYGOTE_SEC}" ] && [ "$(getprop init.svc.zygote_secondary)" = "running" ] && setprop ctl.stop zygote_secondary 2>/dev/null
            [ "$(getprop init.svc.surfaceflinger)" = "running" ] && setprop ctl.stop surfaceflinger 2>/dev/null
            { printf V > /dev/watchdog; } 2>/dev/null || true
            [ -c /dev/softdog ] && { printf V > /dev/softdog; } 2>/dev/null || true
            n=$((n + 1))
            if [ $((n % 2)) -eq 0 ]; then
                for s in bootanim bootchecker bootchecker-bootc dumpstate dumpstatez bugreport bugreportd bugreportm; do
                    [ "$(getprop init.svc.$s)" = "running" ] && setprop ctl.stop "$s" 2>/dev/null
                done
            fi
            bt=""
            [ $((n % 3)) -ne 0 ] || bt="$(battery_mc)"
            if [ -n "$bt" ]; then
                if [ "$bt" -ge "${BATT_SHUTDOWN_MC}" ] 2>/dev/null; then
                    msg="[THERMAL EMERGENCY] battery=${bt} mC >= ${BATT_SHUTDOWN_MC} mC -> stopping VM cleanly"
                    echo "$(date '+%F %T') ${msg}" >> "${THERMAL_LOG}" 2>/dev/null || true
                    printf '%s\n' "${msg}" > "${EXIT_REASON_FILE}" 2>/dev/null || true
                    log -p w -t oneos-ios "${msg}" 2>/dev/null || true
                    timeout 3 "${CROSVM}" stop "${STAGE}/crosvm.sock" >/dev/null 2>&1 || true
                    break
                elif [ "$bt" -ge "${BATT_L3_MC}" ] 2>/dev/null; then
                    [ "$tlevel" -ne 3 ] && apply_tlevel 3 "$bt"
                elif [ "$bt" -ge "${BATT_L2_MC}" ] 2>/dev/null; then
                    if [ "$tlevel" -lt 2 ] || { [ "$tlevel" -eq 3 ] && [ "$bt" -le $((BATT_L3_MC - 1500)) ]; }; then
                        apply_tlevel 2 "$bt"
                    fi
                elif [ "$bt" -ge "${BATT_L1_MC}" ] 2>/dev/null; then
                    if [ "$tlevel" -lt 1 ] || { [ "$tlevel" -ge 2 ] && [ "$bt" -le $((BATT_L2_MC - 2000)) ]; }; then
                        apply_tlevel 1 "$bt"
                    elif [ "$tlevel" -eq 3 ] && [ "$bt" -le $((BATT_L3_MC - 1500)) ]; then
                        apply_tlevel 2 "$bt"
                    fi
                elif [ "$bt" -le $((BATT_L1_MC - 2000)) ] 2>/dev/null; then
                    [ "$tlevel" -ne 0 ] && apply_tlevel 0 "$bt"
                else
                    [ "$tlevel" -ge 2 ] && apply_tlevel 1 "$bt"
                fi
            fi
            sleep 2
        done
    ) </dev/null >/dev/null 2>&1 &
    GUARD_PID=$!
    echo "${GUARD_PID}" > "${STAGE}/kms-guard.pid"

    # Snapshot original zram0 / RAM Plus state once, then swapoff + reset zram0 before hugepage harvest
    # (frees UNMOVABLE zsmalloc slabs AND detaches any UFS backing_dev; works with RAM Plus ON or OFF).
    # In fast-restart mode, if clean RAM-only temp zram0 is already active, keep it as-is.
    if [ "${DISABLE_ZRAM}" = "1" ] && [ -b "${ZRAM_DEV}" ]; then
        CUR_ZRAM_SIZE="$(cat /sys/block/zram0/disksize 2>/dev/null || echo 0)"
        if [ "${ONEOS_FAST_RESTART:-0}" = "1" ] && [ "${CUR_ZRAM_SIZE}" = "${TEMP_ZRAM_BYTES}" ] && grep -q "^/dev/block/zram0" /proc/swaps 2>/dev/null; then
            ZRAM_TEMP_ACTIVE=1
            echo "    Fast restart: reusing active clean RAM-only temp zram0"
        else
            if [ ! -f "${STAGE}/zram.state" ] && [ "${CUR_ZRAM_SIZE}" != "${TEMP_ZRAM_BYTES}" ]; then
                ORIG_ZRAM_ACTIVE=0
                grep -q "^/dev/block/zram0" /proc/swaps 2>/dev/null && ORIG_ZRAM_ACTIVE=1
                ORIG_ZRAM_SIZE="${CUR_ZRAM_SIZE}"
                ORIG_ZRAM_BACKING="$(cat /sys/block/zram0/backing_dev 2>/dev/null || echo none)"
                ORIG_ZRAM_ALGO="$(sed -n 's/.*\[\([^]]*\)\].*/\1/p' /sys/block/zram0/comp_algorithm 2>/dev/null || true)"
                cat > "${STAGE}/zram.state" <<ZSTATE
ORIG_ZRAM_ACTIVE=${ORIG_ZRAM_ACTIVE}
ORIG_ZRAM_SIZE=${ORIG_ZRAM_SIZE}
ORIG_ZRAM_BACKING=${ORIG_ZRAM_BACKING}
ORIG_ZRAM_ALGO=${ORIG_ZRAM_ALGO}
ZSTATE
            fi
            swapoff "${ZRAM_DEV}" 2>/dev/null || true
            echo 1 > /sys/block/zram0/reset 2>/dev/null || true
            echo "    Disabled & reset ${ZRAM_DEV} temporarily (freed UNMOVABLE zsmalloc slabs before hugepage harvest)"
        fi
    fi

    # Flush page/slab caches & compact RAM aggressively now that Android and zram slabs are gone
    echo 1000 > /proc/sys/vm/vfs_cache_pressure 2>/dev/null || true
    echo 1 > /proc/sys/vm/compact_unevictable_allowed 2>/dev/null || true
    echo 100 > /proc/sys/vm/extfrag_threshold 2>/dev/null || true
    sync
    for _c in 1 2; do
        echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
        echo 1 > /proc/sys/vm/compact_memory 2>/dev/null || true
        sleep 0.5
    done
    echo "    MemAvailable AFTER One UI stop:  $(grep '^MemAvailable:' /proc/meminfo | tr -s ' ') ($(grep '^AnonPages:' /proc/meminfo | tr -s ' '))"
elif [ "${SWITCH_MODE}" = "freeze" ]; then
    stop_display_services
    am kill-all 2>/dev/null || true
    FROZEN_PIDS="$(ps -A -o PID,USER,NAME | awk '
        NR==1 { next }
        $3 ~ /(crosvm|dnsmasq|adbd|oneios-gunyah|audioserver|mediaserver|mediacodec|surfaceflinger|system_server)/ { next }
        $2 ~ /^u[0-9]+_a[0-9]+$/ || $3 == "com.sec.android.app.launcher" || $3 == "com.android.systemui" { printf "%s ", $1 }
    ')"
    [ -n "${FROZEN_PIDS}" ] && kill -STOP ${FROZEN_PIDS} 2>/dev/null || true
    echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
else
    stop_display_services
fi

# Load or harvest gh_hugepage_reserve AFTER One UI is down (maximum unfragmented physical RAM!)
HP_DIR="${HP_MODULE_DIR}"
HP_PARAM=/sys/module/gh_hugepage_reserve/parameters
TARGET_PAGES=$(( (MAX_MEM_MIB + 128) / 2 ))
if [ ! -d "${HP_PARAM}" ]; then
    # Stage gh-hugepage-reserve into KernelSU's module directory if missing so the next cold boot
    # reserves 2 MiB hugepages at post-fs-data before One UI fragments physical RAM.
    if [ ! -x "${HP_DIR}/load.sh" ] && [ -d "${HP_MODULE_SRC}" ]; then
        install_hp_module || true
    fi
    echo "==> Configuring & loading gh_hugepage_reserve with One UI stopped (system_reserve_mb=768, One UI CMA cap=2048)..."
    load_hp_module_now "${HP_DIR}" "${HP_PARAM}"
fi
if [ -d "${HP_PARAM}" ] && [ "${SWITCH_MODE}" = "full" ]; then
    CUR_AVAIL="$(cat "${HP_PARAM}/pool_avail" 2>/dev/null || echo 0)"
    if [ "${ONEOS_FAST_RESTART:-0}" = "1" ] && [ "${CUR_AVAIL}" -ge 2560 ] 2>/dev/null; then
        echo "==> Fast restart: reusing existing hugepage pool (avail=${CUR_AVAIL} x 2 MiB = $((CUR_AVAIL * 2)) MiB; skipping 45s harvest)"
        echo 1 > /proc/sys/vm/drop_caches 2>/dev/null || true
    else
    # Wait/cancel any background boot_acquire first so pool_want update always takes effect
    echo 0 > "${HP_PARAM}/acquire" 2>/dev/null || true
    w=0
    while [ "$w" -lt 10 ]; do
        case "$(cat "${HP_PARAM}/refill_stat" 2>/dev/null || true)" in *acquire_active=0*) break ;; esac
        w=$((w + 1)); sleep 0.5
    done
    ORIG_ACQ_FLOOR="$(cat "${HP_PARAM}/acquire_mem_floor_mb" 2>/dev/null || true)"
    ORIG_CMA_FLOOR="$(cat "${HP_PARAM}/cma_reservoir_floor_mb" 2>/dev/null || true)"
    ORIG_BYPASS_FLOOR="$(cat "${HP_PARAM}/cma_bypass_floor_mb" 2>/dev/null || true)"
    echo 64 > "${HP_PARAM}/acquire_mem_floor_mb" 2>/dev/null || true
    echo 64 > "${HP_PARAM}/cma_reservoir_floor_mb" 2>/dev/null || true
    echo 64 > "${HP_PARAM}/cma_bypass_floor_mb" 2>/dev/null || true
    echo 1 > "${HP_PARAM}/acquire_drop_slab" 2>/dev/null || true
    POOL_MAX="$(cat "${HP_PARAM}/pool_size_max" 2>/dev/null || echo 4972)"
    [ "${TARGET_PAGES}" -gt "${POOL_MAX}" ] 2>/dev/null && TARGET_PAGES="${POOL_MAX}"
    echo "==> Harvesting maximum 2 MiB hugepages (pool_size_max=${POOL_MAX}, target=${TARGET_PAGES} pages = $((TARGET_PAGES * 2)) MiB, floors=64/64/64 MiB)..."
    echo 1 > "${HP_PARAM}/moveable_to_cma_gfp_cma_hook" 2>/dev/null || true
    echo "${POOL_MAX}" > "${HP_PARAM}/pool_want_with_cma" 2>/dev/null || true
    echo "${TARGET_PAGES}" > "${HP_PARAM}/pool_want" 2>/dev/null || true
    echo 1 > "${HP_PARAM}/reconcile" 2>/dev/null || true
    sleep 1
    PREV_CUR=-1
    for pass in 1 2 3; do
        A1="$(cat "${HP_PARAM}/pool_avail" 2>/dev/null || echo 0)"
        A2="$(cat "${HP_PARAM}/pool_avail_cma_able" 2>/dev/null || echo 0)"
        CUR="$A1"; [ "$A2" -gt "$A1" ] 2>/dev/null && CUR="$A2"
        [ "$CUR" -ge "$TARGET_PAGES" ] 2>/dev/null && break
        [ "$pass" -gt 1 ] && [ "$CUR" -le "$PREV_CUR" ] 2>/dev/null && break
        PREV_CUR="$CUR"
        echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
        echo 1 > /proc/sys/vm/compact_memory 2>/dev/null || true
        echo "    acquire=3 pass ${pass}/3 (pool_want=$(cat "${HP_PARAM}/pool_want"), avail=${A1}, cma_able=${A2}, pool_cma=$(cat "${HP_PARAM}/pool_cma"))..."
        echo 3 > "${HP_PARAM}/acquire" 2>/dev/null || echo 2 > "${HP_PARAM}/acquire" 2>/dev/null || echo 1 > "${HP_PARAM}/acquire" 2>/dev/null || true
        w=0
        while [ "$w" -lt 25 ]; do
            ST="$(cat "${HP_PARAM}/refill_stat" 2>/dev/null || true)"
            case "$ST" in *acquire_active=0*) break ;; esac
            w=$((w + 1)); sleep 1
        done
    done
    # Stage 2 harvest: provision clean 10 GiB RAM-only zram0 (0 UFS I/O) + swappiness=200 BEFORE
    # final reclaim passes so ~220 MiB of idle native-daemon AnonPages compress to ~55 MiB in zram0,
    # freeing additional contiguous 2 MiB blocks for the hugepage pool AND preparing crosvm Phase 2.
    if [ "${DISABLE_ZRAM}" = "1" ] && [ -b "${ZRAM_DEV}" ]; then
        swapoff "${ZRAM_DEV}" 2>/dev/null || true
        echo 1 > /sys/block/zram0/reset 2>/dev/null || true
        echo lzo-rle > /sys/block/zram0/comp_algorithm 2>/dev/null || echo lz4 > /sys/block/zram0/comp_algorithm 2>/dev/null || true
        echo "${TEMP_ZRAM_BYTES}" > /sys/block/zram0/disksize 2>/dev/null || true
        if mkswap "${ZRAM_DEV}" >/dev/null 2>&1 && swapon "${ZRAM_DEV}" 2>/dev/null; then
            ZRAM_TEMP_ACTIVE=1
            ZRAM_GB="$(awk -v b="${TEMP_ZRAM_BYTES}" 'BEGIN{printf "%.0f", b/1073741824}')"
            echo "    Provisioned clean RAM-only temp zram0 (${ZRAM_GB} GiB, no UFS writeback)"
        fi
    fi
    echo 200 > /proc/sys/vm/swappiness 2>/dev/null || echo 100 > /proc/sys/vm/swappiness 2>/dev/null || true
    # Proactively compress idle native-daemon AnonPages (~220 MiB -> ~55 MiB in RAM-only zram0) via GKI 6.6 cgroup v2 memory.reclaim
    if [ -w /sys/fs/cgroup/memory.reclaim ]; then
        timeout 4 sh -c 'echo 536870912 > /sys/fs/cgroup/memory.reclaim' 2>/dev/null || true
        echo "    cgroup memory.reclaim done (AnonPages now: $(awk '/^AnonPages:/{print $2}' /proc/meminfo 2>/dev/null) kB)"
    fi
    # Follow-up acquire=3, 2, 1 sweeps with clean zram0 + swappiness=200 to compress idle daemon AnonPages
    for mode in 3 2 1; do
        A1="$(cat "${HP_PARAM}/pool_avail" 2>/dev/null || echo 0)"
        [ "${A1}" -ge "${TARGET_PAGES}" ] 2>/dev/null && break
        echo 3 > /proc/sys/vm/drop_caches 2>/dev/null || true
        echo 1 > /proc/sys/vm/compact_memory 2>/dev/null || true
        echo "    stage2 acquire=${mode} sweep (avail=${A1}, anon=$(awk '/^AnonPages:/{print $2}' /proc/meminfo 2>/dev/null) kB)..."
        echo "${mode}" > "${HP_PARAM}/acquire" 2>/dev/null || true
        w=0
        while [ "$w" -lt 20 ]; do
            ST="$(cat "${HP_PARAM}/refill_stat" 2>/dev/null || true)"
            case "$ST" in *acquire_active=0*) break ;; esac
            w=$((w + 1)); sleep 1
        done
    done
    echo "    refill_stat: $(cat "${HP_PARAM}/refill_stat" 2>/dev/null | tr '\n' ' ')"
    fi
fi

# Fallback: ensure clean 10 GiB RAM-only zram0 is active before crosvm Phase 2 if Stage 2 didn't run
if [ "${DISABLE_ZRAM}" = "1" ] && [ "${ZRAM_TEMP_ACTIVE}" != "1" ] && [ -b "${ZRAM_DEV}" ]; then
    swapoff "${ZRAM_DEV}" 2>/dev/null || true
    echo 1 > /sys/block/zram0/reset 2>/dev/null || true
    echo lzo-rle > /sys/block/zram0/comp_algorithm 2>/dev/null || echo lz4 > /sys/block/zram0/comp_algorithm 2>/dev/null || true
    echo "${TEMP_ZRAM_BYTES}" > /sys/block/zram0/disksize 2>/dev/null || true
    if mkswap "${ZRAM_DEV}" >/dev/null 2>&1 && swapon "${ZRAM_DEV}" 2>/dev/null; then
        ZRAM_TEMP_ACTIVE=1
        ZRAM_GB="$(awk -v b="${TEMP_ZRAM_BYTES}" 'BEGIN{printf "%.0f", b/1073741824}')"
        echo "    Provisioned clean RAM-only temp zram0 (${ZRAM_GB} GiB, no UFS writeback) for crosvm Phase 2"
    fi
fi

A1="$(cat "${HP_PARAM}/pool_avail" 2>/dev/null || echo 0)"
A2="$(cat "${HP_PARAM}/pool_avail_cma_able" 2>/dev/null || echo 0)"
AVAIL="$A1"
[ "$A2" -gt "$A1" ] 2>/dev/null && AVAIL="$A2"
POOL_MIB=$(( AVAIL * 2 ))
# Gunyah SM8750 Stage-2 accepts up to ~1536 MiB of coalesced non-CMA 4 KiB tail cleanly (178 ms, ~10k entries)
# when capped against non-CMA host headroom (HOST_RESERVE_MB) so buddy order-4..8 blocks stay healthy and
# Adreno 830 KGSL always retains >=768 MiB non-CMA (~1.0 GiB total MemAvailable).
# Reserve 32 MiB of 2 MiB folios for crosvm boot regions (6 MiB) + GH-FB (10 MiB) + Drm2KgslPool (8 MiB) + 8 MiB margin.
HOST_AVAIL_MIB="$(awk '/^MemAvailable:/{print int($2/1024)}' /proc/meminfo 2>/dev/null || echo 0)"
HOST_CMA_FREE_MIB="$(awk '/^CmaFree:/{print int($2/1024)}' /proc/meminfo 2>/dev/null || echo 0)"
HOST_NONCMA_MIB=$(( HOST_AVAIL_MIB - HOST_CMA_FREE_MIB ))
[ "${HOST_NONCMA_MIB}" -lt 0 ] && HOST_NONCMA_MIB=0
SAFE_TAIL_MIB=$(( HOST_NONCMA_MIB - HOST_RESERVE_MB ))
[ "${SAFE_TAIL_MIB}" -lt 0 ] && SAFE_TAIL_MIB=0
if ! compute_gunyah_mem_mib; then
    echo "==> ERROR: Only ${POOL_MIB} MiB of 2 MiB hugepages available (avail=${A1}, cma_able=${A2}; max safe Gunyah VM RAM is ${MAX_LAUNCHABLE_MIB} MiB within the ${SAFE_4K_CAP} MiB 4 KiB Stage-2 limit, need >= ${MIN_USABLE_MEM_MIB} MiB)."
    echo "==> gh-hugepage-reserve is staged at ${HP_MODULE_DIR}. On persistent KernelSU, reboot once so hugepages reserve at early boot before One UI fragments RAM; on temproot, RAM may already be too fragmented after late load, so use iKernel instead."
    exit 1
fi
echo "==> Hugepages: avail=${A1}, cma_able=${A2} (${POOL_MIB} MiB 2 MiB folios) + coalesce=${EFF_COALESCE}/${COALESCE_MB} MiB (4k_cap=${SAFE_4K_CAP} MiB, host_noncma=${HOST_NONCMA_MIB} MiB, reserve=${HOST_RESERVE_MB} MiB) -> VM --mem ${MEM_MIB} MiB"

[ -w /sys/class/sec/tsp/enabled ] && echo 2,1 > /sys/class/sec/tsp/enabled 2>/dev/null || true
[ -w /sys/class/sec/tsp/input/enabled ] && echo 1 > /sys/class/sec/tsp/input/enabled 2>/dev/null || true

rm -f "${READY_FILE}" "${STAGE}/crosvm.pid" "${STAGE}/crosvm.sock" \
      "${STAGE}/logs/console.log" "${STAGE}/logs/sbsa.log" "${STAGE}/logs/crosvm.log"

echo "==> Starting the KMS sentinel (lock=${LOCK_FILE}; Vol+ and Vol- for 1.5 s return to One UI)..."
"${GUNYAH_BIN}" kms-sentinel \
    --lock "${LOCK_FILE}" \
    --ready-file "${READY_FILE}" \
    --pid-file "${STAGE}/crosvm.pid" \
    --stop-cmd "timeout 5 ${CROSVM} stop ${STAGE}/crosvm.sock" &
SENTINEL_PID=$!

n=0
while [ "$n" -lt 30 ] && [ ! -f "${READY_FILE}" ]; do
    n=$((n + 1)); sleep 0.1
done

if [ "${ENABLE_WIFI:-1}" = "1" ]; then
    rm -f "${STAGE}/wifi.ready" "${STAGE}/wifi.mac" "${STAGE}/logs/wifi-bridge.log"
    echo "==> Starting the host Wi-Fi bridge (${WIFI_TAP} <-> ${WIFI_IFACE})..."
    "${GUNYAH_BIN}" wifi-bridge \
        --tap "${WIFI_TAP}" \
        --wlan "${WIFI_IFACE}" \
        --state-dir "${STAGE}" \
        --mac-file "${STAGE}/wifi.mac" \
        --ready-file "${STAGE}/wifi.ready" \
        > "${STAGE}/logs/wifi-bridge.log" 2>&1 &
    WIFI_BRIDGE_PID=$!
    echo "${WIFI_BRIDGE_PID}" > "${STAGE}/wifi-bridge.pid"
    n=0
    while [ "$n" -lt 50 ] && [ ! -f "${STAGE}/wifi.ready" ] && kill -0 "${WIFI_BRIDGE_PID}" 2>/dev/null; do
        n=$((n + 1)); sleep 0.1
    done
    if [ -f "${STAGE}/wifi.ready" ] && [ -s "${STAGE}/wifi.mac" ]; then
        echo "    Wi-Fi bridge ready: tap=${WIFI_TAP} mac=$(tr -d '\r\n ' < "${STAGE}/wifi.mac")"
    else
        echo "    WARNING: the Wi-Fi bridge is not ready (see ${STAGE}/logs/wifi-bridge.log); iOS starts without Wi-Fi"
    fi
fi

rm -f "${STAGE}/hw-bridge.sock" "${STAGE}/hw-bridge.ready" "${STAGE}/buttons.sock" "${STAGE}/motion.sock" "${STAGE}/audio.sock" "${STAGE}/logs/hw-bridge.log"
"${GUNYAH_BIN}" input-config "${STAGE}" >/dev/null
echo "==> Starting the hardware bridge (brightness, ALS, battery, thermal, haptics, buttons, sensors, audio)..."
HW_EXTRA_ARGS="--buttons-socket ${STAGE}/buttons.sock --motion-socket ${STAGE}/motion.sock"
[ "${ENABLE_AUDIO}" = "1" ] && HW_EXTRA_ARGS="${HW_EXTRA_ARGS} --audio-socket ${STAGE}/audio.sock"
# shellcheck disable=SC2086 # HW_EXTRA_ARGS is a list of words.
LD_LIBRARY_PATH="/system/lib64:/vendor/lib64" \
ONEOS_KMS_DIM_SOCK="${STAGE}/kms-dim.sock" \
"${GUNYAH_BIN}" hw-bridge \
    --socket "${STAGE}/hw-bridge.sock" \
    ${HW_EXTRA_ARGS} \
    --ready-file "${STAGE}/hw-bridge.ready" \
    > "${STAGE}/logs/hw-bridge.log" 2>&1 &
HW_BRIDGE_PID=$!
echo "${HW_BRIDGE_PID}" > "${STAGE}/hw-bridge.pid"
n=0
while [ "$n" -lt 80 ] && [ ! -f "${STAGE}/hw-bridge.ready" ] && kill -0 "${HW_BRIDGE_PID}" 2>/dev/null; do
    n=$((n + 1)); sleep 0.1
done
if [ -f "${STAGE}/hw-bridge.ready" ] && [ -S "${STAGE}/hw-bridge.sock" ]; then
    echo "    Hardware bridge ready: $(tr -d '\r\n' < "${STAGE}/hw-bridge.ready")"
else
    echo "    WARNING: the hardware bridge is not ready (see ${STAGE}/logs/hw-bridge.log); iOS starts without it"
fi

LAUNCH_ARGS=""
[ "${ENABLE_AUDIO}" = "1" ] || LAUNCH_ARGS="${LAUNCH_ARGS} --no-audio"
[ "${ENABLE_MEDIA:-1}" = "1" ] || LAUNCH_ARGS="${LAUNCH_ARGS} --no-media"
[ "${DIRECT_IO:-0}" = "1" ] && LAUNCH_ARGS="${LAUNCH_ARGS} --direct-io"
if [ -r /proc/sys/kernel/io_uring_disabled ] && [ "$(cat /proc/sys/kernel/io_uring_disabled 2>/dev/null || echo 1)" = "0" ]; then
    LAUNCH_ARGS="${LAUNCH_ARGS} --io-uring"
fi

[ -f "${STAGE}/data.img" ] || truncate -s 16G "${STAGE}/data.img"
echo "${MEM_MIB}" > "${STAGE}/last_mem"
: > "${STAGE}/logs/crosvm.log"
: > "${STAGE}/logs/console.log"

echo "==> Launching crosvm (mem=${MEM_MIB} MiB, parcel=${PARCEL_MB} MiB, cpus=${VCPUS}, thermal=${THERMAL}, planes=${PLANES}, touch=${TOUCH_DEV:-none})..."
# oneios-gunyah launch builds crosvm's command line (runtime/gunyah/src/s25.rs) and then becomes crosvm, so its pid is
# crosvm's pid.
# shellcheck disable=SC2086 # LAUNCH_ARGS is a list of words.
"${GUNYAH_BIN}" launch \
    --stage "${STAGE}" \
    --crosvm "${CROSVM}" \
    --firmware "${FIRMWARE}" \
    --mem "${MEM_MIB}" \
    --cpus "${VCPUS}" \
    --cpu-affinity "${CPU_AFFINITY:-none}" \
    --thermal "${THERMAL}" \
    --planes "${PLANES}" \
    --guest-size "${GUEST_WIDTH}x${GUEST_HEIGHT}" \
    --parcel-mb "${PARCEL_MB}" \
    --media-pool-mb "${MEDIA_POOL_MB}" \
    --touch "${TOUCH_DEV}" \
    --wifi-tap "${WIFI_TAP}" \
    ${LAUNCH_ARGS} \
    > "${STAGE}/logs/crosvm.log" 2>&1 &
CROSVM_PID=$!
echo "${CROSVM_PID}" > "${STAGE}/crosvm.pid"

# Post-boot watcher: once iOS reaches zero-copy GPU scanout, clear KernelSU crash-guard
# stamp and only trim host page cache if MemAvailable drops below 1200 MiB (keeping hot APFS
# reads cached in free host RAM for faster app launches).
(
    _w=0
    while [ "$_w" -lt 60 ] && kill -0 "${CROSVM_PID}" 2>/dev/null; do
        if grep -q "kms: first direct dmabuf scanout" "${STAGE}/logs/crosvm.log" 2>/dev/null; then
            rm -f "${KSU_BOOT_DIR}/boot.stamp" 2>/dev/null || true
            settle_start
            sleep 5
            _ma=$(awk '/^MemAvailable:/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 2000000)
            [ "${_ma:-0}" -lt 1228800 ] && echo 1 > /proc/sys/vm/drop_caches 2>/dev/null || true
            sleep 40
            if kill -0 "${CROSVM_PID}" 2>/dev/null; then
                _ma=$(awk '/^MemAvailable:/{print $2; exit}' /proc/meminfo 2>/dev/null || echo 2000000)
                [ "${_ma:-0}" -lt 1228800 ] && echo 1 > /proc/sys/vm/drop_caches 2>/dev/null || true
            fi
            break
        fi
        _w=$((_w + 1)); sleep 2
    done
    # Two minutes without scanout, but the guest ran: no start can be under way any more.
    if [ "$_w" -ge 60 ] && kill -0 "${CROSVM_PID}" 2>/dev/null; then settle_start; fi
) </dev/null >/dev/null 2>&1 &

# Wait until sentinel exits (Vol+ + Vol- chord OR crosvm exited) -> trap restores One UI cleanly
wait "${SENTINEL_PID}" || true
