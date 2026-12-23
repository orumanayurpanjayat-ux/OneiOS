# Second iDroid backport pass for native iKernel

This follows the [December 15 comparison](idroid-c5efe1f5.md) through
[c5efe1f5](https://github.com/tiann/iDroid/commit/c5efe1f58703263a01c37bf9b2a7309d6f10f957).
The links below identify upstream changes. The implementation here is in
[OneiOS's Rust iKernel](../../runtime/ikernel/src/). This pass kept the installed
GPU stack. The [subsequent GPU migration](gpu-patches.md) uses the same iDroid revision.

## Changelog

- **Queues and sockets.** Closing the last kqueue alias wakes blocked callers
  with `EBADF` and defers slot reuse until active calls finish. Duplicates,
  replacement by `dup2` and the initial `EVFILT_USER` clear mode survive
  descriptor changes and re-registration. See [#1756](https://github.com/tiann/iDroid/pull/1756),
  [#2022](https://github.com/tiann/iDroid/pull/2022) and [#2023](https://github.com/tiann/iDroid/pull/2023).
  Readiness now covers high descriptors, accepted sockets reset during a
  disabled dispatch watch and writable buffer space. See [#1643](https://github.com/tiann/iDroid/pull/1643),
  [#1883](https://github.com/tiann/iDroid/pull/1883) and [#650](https://github.com/tiann/iDroid/pull/650).
  UDP `sendmsg_x` sends up to 256 messages and reports partial completion.
- **Idle work.** Timer and process watchers park when unused. Earlier deadlines,
  NECP registration, child events and pressure subscriptions wake the relevant
  watcher. PID 1 keeps its pressure checks. Only positive timeouts need a
  deadline clock read. See [#1828](https://github.com/tiann/iDroid/pull/1828),
  [#2100](https://github.com/tiann/iDroid/pull/2100) and [#2053](https://github.com/tiann/iDroid/pull/2053).
- **Memory.** Anonymous allocations honor absolute alignment, wrap the search
  within the requested range and release failed reservations. Zero-length
  operations leave pages intact. Recycled shared blocks skip clearing only
  after successful discard. Large VM copies reuse staging space.
  See [#1777](https://github.com/tiann/iDroid/pull/1777),
  [#1749](https://github.com/tiann/iDroid/pull/1749) and [#2024](https://github.com/tiann/iDroid/pull/2024).
- **Memory reporting and pressure.** Task memory flavors and syscall 534 share
  a sample cached for up to 50 ms per calling thread for the current process.
  Available bytes are capped by both the task budget (half of memory or
  1536 MiB, whichever is larger, less RSS) and host availability less the
  [configured return reserve](../booter.md#210-ikernel-mode-engineikernel---mode-ikernel).
  Both calculations saturate at zero. RSS approximates physical footprint
  and the region count is an estimate of 256. See [#1362](https://github.com/tiann/iDroid/pull/1362)
  and [#1638](https://github.com/tiann/iDroid/pull/1638). The adaptation of
  [#1862](https://github.com/tiann/iDroid/pull/1862) prefers other restartable
  extensions before WebKit WebContent, Networking and GPU helpers. Those
  helpers remain eligible under severe pressure or when the return reserve
  is at risk. Thresholds, cooldowns and recovery headroom stay unchanged.
- **Mach and process lifetime.** Check both rights before a semaphore handoff
  and sample a zero-time wait before its own signal. Registry ports support
  high node IDs and check recycled generations. One exiting thread owns
  teardown, siblings park and shared critical sections get a bounded 50 ms
  drain including deferred wakes. Fork resets this state. See
  [#1965](https://github.com/tiann/iDroid/pull/1965), [#1755](https://github.com/tiann/iDroid/pull/1755),
  [#1659](https://github.com/tiann/iDroid/pull/1659) and [#2174](https://github.com/tiann/iDroid/pull/2174).
- **Workgroups and initialization.** Parallelism queries use the CPU count
  advertised to the guest. A shared commpage counter advances for deferred
  one-time initialization, sampled every 16 traps and rate-limited to one
  update per 4 ms across forks. The guest mapping stays read-only. The
  24 MHz clock and epoch are unchanged. See [#2176](https://github.com/tiann/iDroid/pull/2176)
  and [#1334](https://github.com/tiann/iDroid/pull/1334).
- **IOSurface and GPU.** Release respects in-flight lookups. Selectors 9–11
  share keyed attachments across processes with a 4 MiB per-surface bound.
  Bulk attachments remain separate. Linear `&20h` maps to four-byte `2C0h`
  (RG16Float). See [#1776](https://github.com/tiann/iDroid/pull/1776),
  [#776](https://github.com/tiann/iDroid/pull/776) and [#2167](https://github.com/tiann/iDroid/pull/2167).
  Fork accounts for idle, connecting and borrowed GPU event sockets.
  Large replies reuse thread-local storage while honoring each call's
  exact receive limit. See [#2056](https://github.com/tiann/iDroid/pull/2056)
  and [#1758](https://github.com/tiann/iDroid/pull/1758).

## Build and regression checks

On Linux, use the [native build procedure](../building.md#native-runtime-build-ikernel-and-phone-ikernel)
and the freshly built CLI. These are the separate build and test invocations.

```sh
cargo build --release --manifest-path tools/oneios-tool/Cargo.toml --locked --offline -p oneios-tool
T=tools/oneios-tool/target/release/oneios-tool
"$T" build ikernel all --out out/idroid-next
"$T" build runtime out/idroid-next-host
bash runtime/ikernel/test-host.sh -- --test-threads=8
cargo test --manifest-path runtime/Cargo.toml --locked --offline -p xnuhost --lib ikernel_host::run
cargo test --manifest-path tools/oneios-tool/Cargo.toml --offline --locked -p oneios-tool --bin oneios-tool
cargo test --manifest-path tools/oneios-tool/Cargo.toml --offline --locked -p oneios-phone -p oneios-package --lib
```

All six native targets built. The final Rust kernel was rebuilt with
`"$T" build ikernel rust --out out/idroid-next`. Host tests passed for iKernel
(410 unit and 6 integration), the supervisor (13 selected), CLI (84), phone
tools (231) and packaging (17), totaling 761 passes and 10 ignored.
The xtool SDK build compiled and signed 114 guest binaries. The four shader
tests each embedded the same 6,119 bytes as the pinned `metaltri.metal`,
verified by extracting `__DATA,__oneios_msl` and comparing byte for byte.
Their runtime shader compilation still needs a separate guest test.

## S24 Ultra verification

On December 15, 2026 the SM-S928B used its installed 0.1.92 runtime and
iPhone18,2 iOS 27.2.1 (24B156) takeover root. We backed up the runtime and
compared the same signed [backportcheck](../../runtime/ikernel/tests/backportcheck.c)
with the root stopped. The installed kernel `a8cd550ab3d3` returned exit 1
with all five fields zero. The final kernel `17d00666fb0d` and supervisor
`401b4a733b76` were the only files changed in the staged checksums.

```sh
"$T" phone ikernel backportcheck --from out/idroid-next
"$T" phone ikernel ipccheck --from out/idroid-next
"$T" phone ikernel clockcheck --from out/idroid-next
"$T" phone ikernel aiocheck --from out/idroid-next
```

```text
backportcheck ok handoff=1 alignment=1 memory=1 udp=1 queues=1
workgroup ok
once ok
kqclear ok
exitquiet ok
ipccheck ok permits=1 work_interval=retired audit_session=retired
clockcheck ok tb=125/3 wait_us=10085 system_span_ns=3541 wall_span_us=2 boot_gap_us=0 uuid_stable=1 local_clocks=2
aiocheck ok writes=2 reads=2 wait_ms=10 reuse=2
```

The queue test keeps an alias alive across close and cycles 6,000 queues.
The VM test requests 8 GiB alignment in the heap range because the shared
cache can occupy the only aligned address in the default range.

The first `phone switch` logged eight CPUs, a 1792 MiB return reserve and
`guest ready: first frame (it has content)` 10.9 s after xnuhost started.
The last captured framebuffer report showed `GPU presents 24921 attempted 24921 ok 0 failed`.
The thermal guard stopped the app test before injection at 45.3 °C case and
88.4 °C SoC. `phone return` reported `One UI restored in place (Enforcing)`
in 75 s. No thermal settings were changed.

The second boot used the same pair. The first frame arrived at +12.0 s.
The saved Home layout put Safari in the second of four dock positions.
The transition check started at 41.4 °C case and 89.6 °C SoC. These commands
use the SM-S928B's measured input coordinates and this particular dock layout.

```sh
D=out/session-logs/idroid-next
"$T" phone ikernel transitions apps --icon 1560,3740 --cycles 1 --period-ms 2500 --unlock --save "$D/apps.log"
"$T" phone ikernel bench --seconds 5 --save "$D/touch-full.log"
"$T" phone pull-log "$D/ios" --native
"$T" phone ikernel transition-evidence "$D/ios/ioslog.txt"
"$T" phone return
```

- **Guest activity.** At 17:08:18 UTC the guest logged `Successfully spawned MobileSafari[210]`
  and `service state: running`. The 51 s unified log contained unresolved shared strings.
  `transition-evidence` returned exit 1 with no complete Home → app → Home
  layout cycle. App visibility and the return gesture remain unverified.
  The health report counted zero hangs, watchdog kills, jetsam events or crashes
  in the captured interval.
- **Touch and display.** The injector sent 600 moves in five seconds with zero
  missed slots. Four complete scanout windows recorded 477 frames over 4.02 s
  (118.66 FPS), zero drops and zero release waits. The longest display commit
  interval was 64.593 ms. The final captured framebuffer line reported
  `GPU presents 4151 attempted 4151 ok 0 failed`.
- **Thermal and return.** The second session reached `thermal: heavy` at 95.4 °C
  SoC and the touch run ended at 44.2 °C case. One UI returned in place with
  SELinux enforcing in 77 s.
- **Rollback.** After return, `phone ikernel update` restored both originals
  from the pre-test backup and `phone ikernel prepare-v54` reapplied the installed
  kit. The complete `phone sums` output and all 22 files in the two backup
  manifests matched. Final status reported `session none returned` and `ready 1`.

Local evidence in `out/session-logs/idroid-next/` includes `original-check.log`,
`phone-final.log`, `boot-final.log`, `apps-test.log`, `return.log`,
`switch-interaction.log`, `touch.log`, `transition-evidence.log`,
`interaction-end.log`, `interaction-return.log` and `restore.log`. The raw
guest log and backups stay local.

These checks do not measure a performance improvement or exercise deliberate
memory pressure. The [GPU dependency migration](gpu-patches.md), macOS desktop
changes and [xzm reclamation](https://github.com/tiann/iDroid/pull/1761) remain
outside this pass.
