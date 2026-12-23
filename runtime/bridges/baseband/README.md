# Native baseband transport

The [native radio in PR 275](https://github.com/akshaynexus/OneiOS/pull/275)
uses separate QRTR sockets for platform discovery and guest QMUX traffic.
The host calls `Backend::try_set_native_power` on the native worker. Acceptance
means that the power request entered the queue. This API never resets or
power-cycles the Android modem.

## Discovery and guest clients

Power-on opens a private QMUX1 proxy. Once QRTR advertises NAS, the worker
allocates a temporary client, reads Get Serving System and releases the client.
The proxy continues listening for NAS removal and reannouncement. A failed
exchange discards the proxy and restarts discovery without retrying the exchange.
Private replies never enter the guest queues. Only a validated reply supplies
a serving sample, which expires after 30 seconds. Guest QMUX1 serving reports
can refresh it. NAS removal clears it even if another socket still advertises NAS.

Guest interfaces 4 and 5 have independent proxies and client ID tables.
A close frees the corresponding clients, including any unreleased by the guest.
Closing both interfaces leaves powered discovery intact. Repeated online
requests reuse the watcher. Explicit off releases it. With no watcher, open
guest channels report their own QRTR availability. Session reset and shutdown
release all three proxies. Hosted XNU keeps its per-open behavior.

The [firmware handoff](../../../docs/cellular.md#host-managed-modem-startup)
requires a live physical modem response. A searching modem can answer with no
active subscription. Neither transport discovery nor a successful QMUX exchange
proves carrier registration. The native guest's eUICC restrictions apply on
both interfaces.

## S25 Ultra session ownership

The [native packet data worker](../../../docs/cellular.md#s25-ultra-native-packet-data)
owns the WDS client and cleanup for the whole backend generation. It binds
only the selected SIM. Discovery has no PDN pointer. Guest interfaces borrow
the session until their readers exit. The packet reader never changes link flags.

`vendor/baseband/pdn_net.c` records link state before changing it and deletes
only addresses, routes and rules created by that transaction. An exclusive
add returning `EEXIST` grants no ownership. Partial setup failures and normal
shutdown use the same cleanup. Only the worker's own resolver and uplink files
are restored. Run `sh runtime/tests/pdn.sh` from the repository root to exercise
the transactions and concurrent handoff without a modem. The revised S25
Ultra code has not been phone-booted.

## Boot 37 and validation

On the S24 Ultra, `boot37/before-return.log` lines 310–324 show a reset request,
two PCI closes, link down, another private NAS exchange and 12 startup callbacks.
One online request produced 1,693 private exchanges. Later resets continued
without further link drops. This change addresses the repeated discovery and
link transitions. The initial reset remains unexplained.

Host-tested only, **not booted**. From `runtime`, the following checks passed.

```sh
cargo test --locked --offline -p onebridges -p xnuhost --lib baseband
cargo clippy --locked --offline -p onebridges --all-targets -- -D warnings
cargo check --locked --offline -p onebridges --lib --target aarch64-linux-android
```

Stage the rebuilt `bin/xnuhost` with the host power-request integration.
Check for one `native QMUX1 startup NAS serving` per uninterrupted online period,
bidirectional `guest QMUX` traffic and no `host state: link 0` caused by a PCI
close alone. Check `ResetModem unsupported` separately.
