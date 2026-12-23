// SPDX-License-Identifier: MIT
#ifndef ONEIOS_PDN_NET_H
#define ONEIOS_PDN_NET_H

#include "../qmi/qmi.h"

#define PDN_NETDEV "rmnet_data7"

// One zero-initialized owner per bearer, serialized by the session. A failed
// setup rolls back all changes. Restore is safe on an empty owner.
struct br_pdn_net {
    struct br_pdn_state *state;
};

int br_pdn_net_apply(struct br_pdn_net *net, const qmi_wds_settings *s, const char *scratch);
int br_pdn_net_guest_up(struct br_pdn_net *net);
void br_pdn_net_restore(struct br_pdn_net *net);

#endif
