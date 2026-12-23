# Native screen mirroring and recording

## Network policy handoff

For the [iDroid sender](https://github.com/tiann/iDroid/commit/2ec513e1),
[NECP](../../runtime/ikernel/src/bsd_net/delegation.rs) retains the original
parameters on ADD (one to 2048 bytes). COPY_PARAMETERS returns the whole
value without consuming notification state. CLAIM requires the guest
unique ID in TLV 210, the same ID as `PROC_PIDUNIQIDENTIFIERINFO`.
Only root or an executable carrying
`com.apple.private.network.socket-delegate` can name another process.

A local claim transfers the unread state, flows and the native socket
aliases. An inherited descriptor shares its mapping. For other processes
the session has 32 offers in a 72 KiB shared slot. Claiming one recreates
the recipient's policy from the original parameters with an unread result.
The producer reconciles the transfer on its next NECP call or route tick,
even when the route and DNS haven't changed. Removal and last close
withdraw offers. A dead producer's unclaimed offer cannot be redeemed.
The existing Wi-Fi route, local-peer selection and QUIC checks still apply.

From `runtime/ikernel`, `cargo test --offline --locked -- bsd_net:: proc::tests::process_table_lifecycle`
passed 62 tests with four separate network fixture or benchmark cases ignored.
This includes a real host fork through the guest process code, a shared
descriptor, same-process socket aliases, denied delegation, offer capacity,
cleanup and eventfd readiness. Android compilation passed. Host only,
not booted. On a staged runtime, check AirPlay pairing, continued video and
a clean second connection after the first sender disconnects.

## Video datagrams

[iDroid's sender](https://github.com/tiann/iDroid/commit/2ec513e1)
attaches a video traffic class to UDP packets. The native
[socket layer](../../runtime/ikernel/src/bsd_net.rs) used to reject
that ancillary data with `ENOTSUP`. IPv4 and IPv6 datagrams now skip
unsupported queue hints while Linux schedules the packet. An unknown
IPv6 option on IPv6 still fails. A short header, invalid packet-info
payload and invalid local ancillary data remain errors. Converted
loopback UDP omits control messages. File descriptor checks still apply
to local rights transfers.

For a blocked send, Network.framework can set `SO_SNDLOWAT` to the
packet size. Linux rejects this setting, so the guest retains the mark
and Linux readiness still controls sends. Receive marks also take
effect on the host. The default marks are 2048 bytes for sending and
one byte for receiving. Lowering the guest buffer lowers the mark
permanently. The reported guest size caps at the 8 MiB
`kern.ipc.maxsockbuf`, independent of TCP autotuning, the UDP floor and
Linux bookkeeping. The settings follow tracked local duplicates.

From `runtime/ikernel`, `cargo test --offline --locked -- bsd_net::tests bsd_sysctl::tests`
passed 59 tests. The separate Wi-Fi namespace test was ignored.
IPv4 and IPv6 loopback delivered the payloads, and TCP readiness changed
when the receive buffer shrank. Android compilation passed. Host only,
not booted. Check continuing receiver motion through a brief network
stall with the new runtime staged.

## Android encoder output

The [guest codec](airplay-codec.md#negotiated-hevc-frames) carries the
negotiated final byte, requests a fresh picture after loss and reads the
actual HEVC bit depths. ReplayKit samples retain their original framing.

[Packed AVC](https://github.com/tiann/iDroid/commit/89f12b6e) and
[HEVC](https://github.com/tiann/iDroid/commit/2ec513e1) use the existing
`oneios-encoder` binary. The [MediaCodec backend](../../runtime/bridges/encoder/backend_ndk.rs)
reads the format while it owns it, accepts a split or packed AVC pair and
a complete HEVC triple, and accounts for both three- and four-byte start
codes. An absent or malformed format leaves the original in-band path
available. The host suite checks offsets, unchanged inputs, duplicate and
truncated sets, first-picture timing, a separate configuration packet,
a short destination and output release.

The existing codec socket advertises the configured formats. OneiOS has
one VideoToolbox service for the encoder and decoder. It does not install
the APK's second camera socket endpoint or register a competing encoder.
The Android 16 helper checks hardware acceleration and the NV12 format
with the actual coded size, rate and bitrate at open. The existing vendor
selection remains available if a query or hardware configure fails.
This also covers AVC recording while leaving P010 and still pictures alone.

From `runtime`, `cargo test --offline --locked -p oneencoder` passed 65
checks with one ignored. Host and Android Clippy passed with warnings
denied. Both Android arm64 encoder binaries linked. The encoder bridge has not been phone-booted in this update.

## VideoProcessing rate control

[The upstream sender](https://github.com/tiann/iDroid/commit/2ec513e1)
needs HEVC stream rate control to run on the phone encoder. Apple's
VideoProcessing stream controller expects Apple per-frame statistics.
MediaCodec cannot supply them, so this path rejects the frame with `-12902`.
[The earlier S24 measurements](airplay-codec.md) include a separate AVC
stream and do not establish an HEVC failure on OneiOS.

[The loader](../../runtime/ikernel/src/loader/airplay.rs) makes this change
after exec, including a reused cache, before the first guest instruction.
It requires the stock `/usr/libexec/avconferenced` executable or its
Cryptex path, a configured live codec socket path, an exact cache UUID,
and a 196-byte SHA-256 match spanning the selection and both branches.
Only the private mapping of this sender changes. The normal MediaCodec
controls remain in effect. A subsequent exec remaps a dirty cache.
No firmware reinstall is needed. Reverting the runtime restores the old
behaviour on the next session.

| V54 build | VideoProcessing subcache | HEVC decision | Ordinary encoder path |
| --- | --- | --- | --- |
| 24B156 | `.38` | `0x22c7a5298` | `0x22c7a5314` |
| 24C69 | `.40` | `0x230435f28` | `0x230435fa4` |

On the host, the two locally supplied cache files have the same decision
and destination relative to one another, with different relocated calls.
Both match the original instruction digest in iDroid's phone-11 change.
The two cache UUIDs differ from the upstream iPhone 14 cache. Unknown
caches and modified code remain untouched. The [ReplayKit codec preference](fwprep.md#replaykit-recording-on-updated-roots)
selects AVC independently.

Host only, not booted. From `runtime/ikernel`, run `cargo test --locked --
loader::airplay`. To include the stock-cache check, set
`ONEIOS_TEST_CACHE_24B156` and `ONEIOS_TEST_CACHE_24C69` to private directories
containing each main cache and the indicated subcache and add
`--include-ignored` after the test filter. All three tests passed on this
host, including both local caches and altered bytes at the destination.

With a matching runtime staged, select a nearby receiver and start mirroring.
Check for `ikernel: avconferenced: using host rate control for HEVC streams`,
an actual mirror-size encoder session and increasing receiver bytes.
Verify motion through a rotation and a refresh, stop, reconnect and return to
One UI. The rate-control line alone proves no video was delivered.
