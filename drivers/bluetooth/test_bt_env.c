/*
 * Host test: bluetoothd's BT_HCI_TRANSPORT (oneios_bt_env.h) and the vendor-command answers of the H4 core
 * (oneios_bt_h4.c obt_local_answer) in both modes. Run by drivers/tests/host.sh.
 */
#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "oneios_bt.h"
#include "oneios_bt_env.h"

bool obt_vsc_empty;
char oneios_bluetoothd_env[64];

static void
env(void)
{
	char out[OBT_HCI_ENV_MAX];

	assert(obt_hci_env("", out, sizeof(out)) == 2 && !strcmp(out, "BT_HCI_TRANSPORT=H4:POSIX"));
	assert(obt_hci_env("0", out, sizeof(out)) == 0 && out[0] == '\0');
	assert(obt_hci_env("H4BC:POSIX", out, sizeof(out)) == 1 && !strcmp(out, "BT_HCI_TRANSPORT=H4BC:POSIX"));
	assert(obt_hci_env("H5:POSIX:/dev/cu.bluetooth", out, sizeof(out)) == 1 &&
	    !strcmp(out, "BT_HCI_TRANSPORT=H5:POSIX:/dev/cu.bluetooth"));
	/* bluetoothd's own lookup would fail on these: the default instead */
	assert(obt_hci_env("H4", out, sizeof(out)) == 3 && !strcmp(out, "BT_HCI_TRANSPORT=H4:POSIX"));
	assert(obt_hci_env("H4,POSIX", out, sizeof(out)) == 3);
	assert(obt_hci_env("H4:UART", out, sizeof(out)) == 3);
	assert(obt_hci_env("H:POSIX", out, sizeof(out)) == 3);
	assert(obt_hci_env("H4:POSIX:dev", out, sizeof(out)) == 3);
	assert(obt_hci_env("H4:POSIX:/dev/a:b", out, sizeof(out)) == 3);
	assert(obt_hci_env("H4:POSIX:/dev/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", out, sizeof(out)) == 3);
	assert(obt_hci_env("", out, 16) == 0);                 /* no room: nothing */
	/* the longest value that fits leaves the NUL in the buffer */
	{
		char v[64] = "H4:POSIX:/";
		while (strlen(v) + sizeof(OBT_HCI_ENV_KEY) < OBT_HCI_ENV_MAX) {
			strcat(v, "a");
		}
		assert(obt_hci_env(v, out, sizeof(out)) == 1 && strlen(out) == OBT_HCI_ENV_MAX - 1);
	}
}

static void
vsc(void)
{
	struct obt_shim s = { 0 };
	uint8_t ev[OBT_LOCAL_EVENT_MAX];
	const uint8_t wr_addr[] = { 1, 0x06, 0xfc, 6, 1, 2, 3, 4, 5, 6 };   /* 0xfc06: BTVC's Write BD_ADDR */
	const uint8_t unknown[] = { 1, 0x99, 0xfd, 1, 7 };                   /* 0xfd99: in no table */
	const uint8_t reset[] = { 1, 0x03, 0x0c, 0 };

	/* iOS 16's table: unknown vendor commands get 0x01 and 8 bytes */
	assert(obt_local_answer(&s, unknown, sizeof(unknown), ev) == 15 && ev[1] == 0x0e && ev[2] == 12 && ev[6] == 0x01 &&
	    ev[7] == 7);
	assert(obt_local_answer(&s, reset, sizeof(reset), ev) == 0);
	/* bluetoothd's virtual controller: every vendor command Command Complete, status 0, no parameters */
	s.vsc_empty = true;
	assert(obt_local_answer(&s, unknown, sizeof(unknown), ev) == 7);
	assert(ev[0] == 4 && ev[1] == 0x0e && ev[2] == 4 && ev[3] == 1 && ev[4] == 0x99 && ev[5] == 0xfd && ev[6] == 0);
	assert(obt_local_answer(&s, wr_addr, sizeof(wr_addr), ev) == 7 && ev[6] == 0 && ev[4] == 0x06 && ev[5] == 0xfc);
	assert(obt_local_answer(&s, reset, sizeof(reset), ev) == 0);        /* standard commands go to the controller */
	{
		const uint8_t ext[] = { 1, 0x4a, 0x20, 0 };                   /* 0x204a stays answered here */
		assert(obt_local_answer(&s, ext, sizeof(ext), ev) == 8);
	}
}

static void
dup_bypass(void)
{
	struct obt_shim s = { 0 };
	uint8_t ev[OBT_LOCAL_EVENT_MAX];
	const uint8_t bypass_on[] = { 1, 0xe2, 0xfc, 8, 0x1e, 0, 0, 0, 0x01, 0, 0, 0 };
	const uint8_t bypass_off[] = { 1, 0xe2, 0xfc, 8, 0x1e, 0, 0, 0, 0x00, 0, 0, 0 };
	uint8_t scan_leg[] = { 1, 0x0c, 0x20, 2, 0x01, 0x01 };
	uint8_t scan_ext[] = { 1, 0x42, 0x20, 6, 0x01, 0x01, 0, 0, 0, 0 };
	uint8_t le_host[] = { 1, 0x6d, 0x0c, 2, 0x01, 0x01 };

	s.vsc_empty = true;
	/* Without bypass, Filter_Duplicates stays untouched; 0x0c6d still clears Simultaneous_LE_Host. */
	assert(obt_fix_command(&s, scan_leg, sizeof(scan_leg)) == 0 && scan_leg[5] == 1);
	assert(obt_fix_command(&s, scan_ext, sizeof(scan_ext)) == 0 && scan_ext[5] == 1);
	assert(obt_fix_command(&s, le_host, sizeof(le_host)) == 1 && le_host[5] == 0);

	/* 0xfce2 sub-op 0x1e non-zero mask enables bypass; both legacy and extended scan clear Filter_Duplicates. */
	assert(obt_local_answer(&s, bypass_on, sizeof(bypass_on), ev) == 7 && ev[6] == 0 && s.dup_bypass);
	assert(obt_fix_command(&s, scan_leg, sizeof(scan_leg)) == 1 && scan_leg[5] == 0);
	assert(obt_fix_command(&s, scan_ext, sizeof(scan_ext)) == 1 && scan_ext[5] == 0);

	/* Zero mask turns bypass back off. */
	scan_leg[5] = 1;
	scan_ext[5] = 1;
	assert(obt_local_answer(&s, bypass_off, sizeof(bypass_off), ev) == 7 && ev[6] == 0 && !s.dup_bypass);
	assert(obt_fix_command(&s, scan_leg, sizeof(scan_leg)) == 0 && scan_leg[5] == 1);
	assert(obt_fix_command(&s, scan_ext, sizeof(scan_ext)) == 0 && scan_ext[5] == 1);

	/* HCI Reset (0x0c03) clears dup_bypass while still letting Reset reach the controller (returns 0). */
	const uint8_t reset[] = { 1, 0x03, 0x0c, 0 };
	assert(obt_local_answer(&s, bypass_on, sizeof(bypass_on), ev) == 7 && s.dup_bypass);
	assert(obt_local_answer(&s, reset, sizeof(reset), ev) == 0 && !s.dup_bypass);
}

static void
coex_le_scan(void)
{
	struct obt_shim s = { 0 };
	/* Legacy LE Set Scan Parameters (0x200b): passive (0), interval 64 (40 ms), window 48 (30 ms) -> 75% duty */
	uint8_t passive_75[] = { 1, 0x0b, 0x20, 7, 0x00, 0x40, 0x00, 0x30, 0x00, 0x00, 0x00 };
	/* Legacy LE Set Scan Parameters (0x200b): active (1), interval 48 (30 ms), window 48 (30 ms) -> 100% duty */
	uint8_t active_100[] = { 1, 0x0b, 0x20, 7, 0x01, 0x30, 0x00, 0x30, 0x00, 0x00, 0x00 };
	/* Legacy passive 30/600 ms (48/960 slots, 5%): window clamped to 16 slots, interval scaled to 320 (keeps 5%) */
	uint8_t passive_5[] = { 1, 0x0b, 0x20, 7, 0x00, 0xc0, 0x03, 0x30, 0x00, 0x00, 0x00 };
	/* Legacy passive already compliant: 10/100 ms (16/160 slots, 10%) */
	uint8_t ok_10[] = { 1, 0x0b, 0x20, 7, 0x00, 0xa0, 0x00, 0x10, 0x00, 0x00, 0x00 };
	/* Extended LE Set Extended Scan Parameters (0x2041): PHYs = 0x05 (1M + Coded),
	 *   PHY 0 (1M): passive 48/64 -> 16/160
	 *   PHY 2 (Coded): active 48/48 -> 16/80 */
	uint8_t ext_dual[] = {
		1, 0x41, 0x20, 13,
		0x01, 0x00, 0x05,
		0x00, 0x40, 0x00, 0x30, 0x00,
		0x01, 0x30, 0x00, 0x30, 0x00,
	};

	/* While AWDL is inactive, scan parameters are untouched. */
	assert(obt_fix_command(&s, passive_75, sizeof(passive_75)) == 0);
	assert(obt_le16(passive_75 + 5) == 64 && obt_le16(passive_75 + 7) == 48);
	assert(obt_fix_command(&s, ext_dual, sizeof(ext_dual)) == 0);

	/* While AWDL is active, windows clamp to <=16 slots (10 ms) and <=10% passive / <=20% active. */
	s.awdl_active = true;
	assert(obt_fix_command(&s, passive_75, sizeof(passive_75)) == 1);
	assert(obt_le16(passive_75 + 5) == 160 && obt_le16(passive_75 + 7) == 16);

	assert(obt_fix_command(&s, active_100, sizeof(active_100)) == 1);
	assert(obt_le16(active_100 + 5) == 80 && obt_le16(active_100 + 7) == 16);

	assert(obt_fix_command(&s, passive_5, sizeof(passive_5)) == 1);
	assert(obt_le16(passive_5 + 5) == 320 && obt_le16(passive_5 + 7) == 16);

	assert(obt_fix_command(&s, ok_10, sizeof(ok_10)) == 0);
	assert(obt_le16(ok_10 + 5) == 160 && obt_le16(ok_10 + 7) == 16);

	assert(obt_fix_command(&s, ext_dual, sizeof(ext_dual)) == 1);
	assert(obt_le16(ext_dual + 8) == 160 && obt_le16(ext_dual + 10) == 16);
	assert(obt_le16(ext_dual + 13) == 80 && obt_le16(ext_dual + 15) == 16);
}

int
main(void)
{
	env();
	vsc();
	dup_bypass();
	coex_le_scan();
	printf("drivers: bluetooth env, vendor answers, BLE dup-bypass, and AWDL coex scan shaping ok\n");
	return 0;
}
