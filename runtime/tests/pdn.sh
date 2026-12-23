#!/bin/sh
# Nonprivileged PDN regression fixtures shared by the two Linux host suites.
set -eu
cd "$(dirname "$0")/../bridges/baseband/vendor"
tmp=$(mktemp -d)
trap 'rm -f "$tmp/session" "$tmp/network"; rmdir "$tmp"' EXIT
"${CC:-cc}" -std=gnu11 -Wall -Wextra -Werror tests/pdn_net_test.c -o "$tmp/network"
"$tmp/network"
"${CC:-cc}" -std=gnu11 -Wall -Wextra -Werror -pthread tests/pdn_session_test.c \
    baseband/sim.c qmi/qmi_core.c qmi/qmi_msgs.c qmi/voice_state.c qmi/euicc_read.c qmi/qmi_sim.c -o "$tmp/session"
"$tmp/session"
