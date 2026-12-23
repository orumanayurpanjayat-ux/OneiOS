// SPDX-License-Identifier: MIT
#ifndef ASOFT_BRIDGES_PDN_H
#define ASOFT_BRIDGES_PDN_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

// The native backend owns one PDN per session. Guest proxies borrow it and
// must have joined their readers before destroy. Discovery never owns a PDN.
typedef struct br_pdn br_pdn;
br_pdn *br_pdn_create(const char *scratch, bool radio, bool enabled, unsigned slot);
void br_pdn_destroy(br_pdn *p);
void br_pdn_configure(br_pdn *p, bool radio, bool enabled, unsigned slot);
// Slots are physical (1 or 2), subscriptions are QMI GW primary/secondary
// (0 or 1). An automatic selection is safe only for a single usable SIM.
bool br_pdn_note_attach(br_pdn *p, int sub, unsigned slot, bool sole, const uint8_t *v, size_t n);
// Do not forward a guest StartNetwork until the host has relinquished the mux.
bool br_pdn_guest_start(br_pdn *p);
void br_pdn_guest_link(br_pdn *p, bool up);

#endif
