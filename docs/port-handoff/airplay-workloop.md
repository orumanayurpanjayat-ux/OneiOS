# AirPlay route change and pending workloop requests

The S24 Ultra native trace on 2026-12-16 and the corresponding host log show
the following sequence in UTC. The trace came from the iKernel root and used
the matching 24C69 shared cache. The hosted Data image covered another run.

- At 11:08:02.475, `mediaplaybackd` (239) started resynchronization for
  `LatencyChanged`. Its audio queue stopped with last consumed PTS 47.974.
  Following disposal and a client flush, at 11:08:02.527 the render synchronizer
  entered its low-level rate-zero operation. The usual audio renderer rate
  change for that player is missing.
- At 11:09:25 the service processed another synchronizer's requests. At
  11:09:42 the original service terminated on CoreMedia's 100-second
  `samplebufferrendersynchronizer.xpc` watchdog for opcode `stra`
  (SetRateAndAnchorTime) from WebKit GPU 267. PID 328 started a new listener.
- At termination the host snapshot showed one enabled active event in
  that process. Workloop 145 had a pending thread request with flags
  `0x191`, zero deliveries, no requested worker and no servicer. Its cached
  owner was serving workloop 225, where another thread was waiting.
  The snapshot lacks the live dispatch lock word. It cannot confirm that
  this owner had unlocked the queue or identify the queue as the renderer.

## Correction

[The event queue](../../runtime/ikernel/src/kevent.rs) used to keep a
discovered owner even after the same dispatch state word showed an unlocked
queue. That prevented both activation and the existing stalled-workloop retry.
Owner discovery and the change's masked comparison now use one sample.
An unlocked word releases the recorded owner only when the address matches.
If there is no further change, the existing watchdog checks that word on
a pending thread request. A failed copy, stale request, other state word,
explicit owner or live lock cannot trigger this recovery. The usual retry
still requires two passes. CoreMedia's timeout is unchanged.

## Validation

Run the event queue tests on Linux with self-process memory reads and
loopback sockets available.

```sh
cd runtime/ikernel
cargo fmt --all --check
cargo test --locked kevent::tests
```

The host run passed 28 tests with one ignored. The regression exercises the
pending request through a lock handoff and a stale state, then verifies one
delivery after the matching unlock without another change. The baseline
phone trace predates the fix. To verify on a receiver, use the
[native log](native-pull-log.md) and confirm the same service completes
the rate change, stays alive past 100 seconds and continues through a new
track. Check playback on the receiver itself.

### First retest on 24C69

The same timeout recurred on the S24 Ultra after the workloop fix.
At 11:28:47 UTC the TV accepted the connection, but the synchronizer
stalled at rate zero. The original media daemon terminated at 11:30:27
on `stra`. Its replacement terminated 100 seconds later while creating
an audio renderer (`crea`). The first watchdog snapshot had no active
undelivered knote. Workloop recovery alone does not resolve this stall.
The [playback and clock thread stacks](media-waits.md#playback-and-clock-thread-stacks)
later identified a [clock service startup wait](boot42-clock.md#native-24c69-clock-daemon).
