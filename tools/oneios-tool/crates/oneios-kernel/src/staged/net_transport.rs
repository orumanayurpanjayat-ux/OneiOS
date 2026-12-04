// From build-oneios-net.py (stage_transport), written out by a helper of the port and kept by hand since.
/// DroidVMVirtioNet.c's lines that change: multicast RX filter and jumbo 0x88b5 AWDL control frames on TX.
pub const NET_TRANSPORT: &[(&str, &str)] = &[
    ("            if (broadcast || ours) {\n",
     "            if (broadcast || ours || (dst[0] & 1)) {   // OneiOS (build-oneios-net.py): multicast too\n"),
    ("    if (!droidvm_net.up || length == 0 || length > DROIDVM_NET_FRAME) { droidvm_net_tx_drops++; return -1; }\n",
     "    const uint8_t *raw = (const uint8_t *)frame;\n    const unsigned max_len = (raw && length >= 14 && raw[12] == 0x88 && raw[13] == 0xb5) ? (DROIDVM_NET_BUFFER - DROIDVM_NET_HDR) : DROIDVM_NET_FRAME;\n    if (!droidvm_net.up || !raw || length == 0 || length > max_len) { droidvm_net_tx_drops++; return -1; }\n"),
];
