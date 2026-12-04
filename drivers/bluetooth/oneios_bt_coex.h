/*
 * SPDX-License-Identifier: BSD-2-Clause-Patent
 *
 * Ported from brunostjohn/ios-on-switch-lmao (drivers/SwitchBluetooth/SwitchCoex.h, commit fcb9e9c885,
 * BSD-2-Clause-Patent) for OneiOS (Galaxy S24 Ultra SM-S928B, iOS 27).
 *
 * Wi-Fi/Bluetooth 2.4 GHz coexistence LE scan shaping: during AirDrop/Continuity discovery, bluetoothd
 * switches LE scanning between 30/300 ms (10%), 30/40 ms (75%), and 30/30 ms (100%) duty cycles. On a
 * shared-antenna combo radio (WCN785x), aggressive 30 ms / 75-100% BLE scan windows starve 2.4 GHz Wi-Fi
 * and AWDL channel-6 excursions. While awdl0 is active, clamp LE Set Scan Parameters (0x200B) and LE Set
 * Extended Scan Parameters (0x2041) to <=10 ms windows (16 slots) and <=10% passive / <=20% active duty
 * cycle while preserving lower requested duty cycles proportionally.
 */
#ifndef ONEIOS_BT_COEX_H
#define ONEIOS_BT_COEX_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
	ONEIOS_COEX_OP_LE_SCAN_PARAMS = 0x200bu,
	ONEIOS_COEX_OP_LE_EXT_SCAN_PARAMS = 0x2041u,
};

enum {
	ONEIOS_COEX_LE_AWDL_MAX_WINDOW = 16u,   /* 16 * 0.625 ms = 10 ms */
	ONEIOS_COEX_LE_AWDL_PASSIVE_DIV = 10u,  /* <= 10% passive duty cycle */
	ONEIOS_COEX_LE_AWDL_ACTIVE_DIV = 5u,    /* <= 20% active duty cycle */
	ONEIOS_COEX_LE_MAX_INTERVAL = 0x4000u,  /* Bluetooth Core spec max LE scan interval */
};

static inline uint16_t
oneios_bt_coex_le16(const uint8_t *p)
{
	return (uint16_t)(p[0] | ((unsigned)p[1] << 8));
}

static inline void
oneios_bt_coex_put_le16(uint8_t *p, uint16_t v)
{
	p[0] = (uint8_t)v;
	p[1] = (uint8_t)(v >> 8);
}

static inline bool
oneios_bt_coex_le_scan_clamp(bool awdl_active, uint8_t type, uint16_t *interval, uint16_t *window)
{
	if (!awdl_active || !interval || !window || !*interval || !*window) {
		return false;
	}
	const uint16_t orig_interval = *interval;
	const uint16_t orig_window = *window;
	const uint16_t new_window =
	    orig_window > ONEIOS_COEX_LE_AWDL_MAX_WINDOW ? ONEIOS_COEX_LE_AWDL_MAX_WINDOW : orig_window;
	const uint32_t scaled = (uint32_t)orig_interval * new_window / orig_window;
	const uint32_t div = type == 1u ? ONEIOS_COEX_LE_AWDL_ACTIVE_DIV : ONEIOS_COEX_LE_AWDL_PASSIVE_DIV;
	const uint32_t min_interval = (uint32_t)new_window * div;
	uint32_t new_interval = scaled < min_interval ? min_interval : scaled;
	if (new_interval > ONEIOS_COEX_LE_MAX_INTERVAL) {
		new_interval = ONEIOS_COEX_LE_MAX_INTERVAL;
	}
	if (new_window == orig_window && new_interval == orig_interval) {
		return false;
	}
	*interval = (uint16_t)new_interval;
	*window = new_window;
	return true;
}

static inline bool
oneios_bt_coex_le_scan_shape(bool awdl_active, uint16_t opcode, uint8_t *p, uint32_t length)
{
	if (!awdl_active || !p) {
		return false;
	}
	if (opcode == ONEIOS_COEX_OP_LE_SCAN_PARAMS) {
		if (length < 5u) {
			return false;
		}
		uint16_t interval = oneios_bt_coex_le16(p + 1);
		uint16_t window = oneios_bt_coex_le16(p + 3);
		if (!oneios_bt_coex_le_scan_clamp(true, p[0], &interval, &window)) {
			return false;
		}
		oneios_bt_coex_put_le16(p + 1, interval);
		oneios_bt_coex_put_le16(p + 3, window);
		return true;
	}
	if (opcode == ONEIOS_COEX_OP_LE_EXT_SCAN_PARAMS) {
		if (length < 8u) {
			return false;
		}
		bool changed = false;
		uint32_t offset = 3u;
		for (unsigned bit = 0; bit < 8u && offset + 5u <= length; ++bit) {
			if (!(p[2] & (1u << bit))) {
				continue;
			}
			uint16_t interval = oneios_bt_coex_le16(p + offset + 1u);
			uint16_t window = oneios_bt_coex_le16(p + offset + 3u);
			if (oneios_bt_coex_le_scan_clamp(true, p[offset], &interval, &window)) {
				oneios_bt_coex_put_le16(p + offset + 1u, interval);
				oneios_bt_coex_put_le16(p + offset + 3u, window);
				changed = true;
			}
			offset += 5u;
		}
		return changed;
	}
	return false;
}

#ifdef __cplusplus
}
#endif

#endif /* ONEIOS_BT_COEX_H */
