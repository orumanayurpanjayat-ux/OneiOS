# Real local clocks on native iPhone

The [Boot 42 trace](airplay-ptp.md) separated network activation from
buffered playback. Activation over the LAN completed in 1.855 seconds.
The subsequent media process exhausted nine clock-manager lookups.
The same runtime mapped both Mach clocks to the same port. It also
reused a boot identifier and reported an inconsistent epoch to the
shared page and sysctl callers. Those defects affected both media
timing and the attribution of log records to a boot.

## Clock sources

The [comm page](../../runtime/ikernel/src/commpage.rs) derives the 24 MHz
guest counter from the ARM counter and the host frequency. The kernel
takes a wall-clock sample bracketed by two counter reads, selects the
tightest bracket, and initializes one epoch and one new boot identifier
before forking. Direct reads and the kernel path share their origin.
Calendar reads follow the host real-time clock. System-clock reads use
elapsed ticks, with 125/3 nanoseconds per guest tick.

The two Mach clock services now have distinct ports. Absolute waits
use the remaining interval and round up to avoid an early return.
Timer registration validates the requested units and deadline before
replacing a timer. Absolute wall deadlines are translated at registration.
See [XNU timer validation](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/kern/kern_event.c#L1316-L1487).

The [local TimeSync provider](../../runtime/ikernel/src/iokit/time_sync.rs)
exposes the clock manager and its base and translation clocks. Both
convert the same real counter. They report no external synchronization.
Unsupported network clock operations return an error. The implementation
does not make up a grandmaster, assert peer lock or change Apple binaries.

## Native 24C69 clock daemon

On 2026-12-16 the S24 Ultra still reproduced a CoreMedia watchdog after
the [workloop correction](airplay-workloop.md). Two guest stack snapshots
18.8 seconds apart showed the same route-change thread in
`FigBufferedAirPlayOutputCreate`, waiting for the clock daemon's synchronous
reply while the renderer waited for the routing queue. A second playback
process had shown the same wait earlier. The daemon itself had one parked
worker. Its main thread was waiting on the initial service-match semaphore
before starting the listener for `com.apple.timesync.expositor`.

The iPhone registry now publishes `IOTimeSyncDaemonService` and
`IOTimeSyncgPTPManager` alongside the local clock manager. The daemon checks
all three at startup. The daemon user client registers processes, opens
local clock clients by registry entry ID and forwards their scalar calls to
the same Mach clock implementation as direct clients. Handles belong to one
connection. Closing a client or unregistering its process retires the handles.
The port manager exposes no external domain or network ports. Local clock
rates and lock state stay constant, so no state-change notification is sent.

Five TimeSync host tests passed. The extended [guest test](clockcheck.md)
built and passed signing, Mach-O and stopped-root checks on the S24 Ultra.
On the next boot
the daemon matched its service at 12:07:44.765 UTC, the clock manager at
12:07:44.766 and the port manager at 12:07:44.772. Its XPC listener started
at 12:07:44.798. This run also exposed failed clock subscriptions, service
acquisitions and audio domain mappings.

The subsequent fix counts manager acquisitions and releases (selectors
5 and 6) per handle. Selectors 3 and 4 map and release the two local clocks
in one CoreAudio domain because both use the same counter. Clock clients
of type 42 use selectors 6 and 7 for notifications. Sync clients of type 24
use selectors 0 and 1. The port manager's periodic interface statistics
request remains unsupported because it has no gPTP interface.

Seven TimeSync host tests passed. The expanded guest test built and passed
signing, Mach-O and stopped-root checks. During the first live test the
receiver started buffered audio at 12:14:10.873 UTC, about 330 ms after
preroll began. Safari's video was still decoded locally. Sustained playback
past the 100-second watchdog and a remote track change are separate checks.
The final 24C69 phone log contained only the unsupported statistics call
(selector 9) among daemon client method errors. It showed no recurrence
of the earlier subscription or mapping failures.

## Verification on the S24 Ultra

The [clockcheck fixture](clockcheck.md) failed on the old Mach ports and
passed three times before Boot 43. The new live trace had a unique session
and a boot epoch within the launch interval. The media clock notification
found one manager. Boot 44 and Boot 45 stopped-root checks measured
10,102 and 10,081 µs for a requested 10,000 µs, each with zero reported
boot gap.

YouTube Music in Safari played through the local speakers on Boot 43.
Between 910.3 and 990.3 seconds of the audio session, the played count
advanced by 3,838,016 frames. Left and right samples differed. There were
no new underruns, drops or sample slips in that interval. Receiver
activation, remote playback and clock synchronization with a peer
remain separate tests.
