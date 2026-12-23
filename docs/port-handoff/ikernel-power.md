# Native iKernel interactive power controls

## Evidence before the change

In [issue 314](https://github.com/akshaynexus/OneiOS/issues/314), the Galaxy S25 Ultra
running 0.1.90 had CPU frequency ranges of 384–3532 MHz and 1017–4473 MHz after takeover.
The first two 30-second windows put those policies at the top for 46% and 29% of the
first window, then 99% and 95% of the second. The latter included 486% system CPU out
of 800%. At 25135.241 the case reached 49.5 °C and the KGSL boost target returned to
the saved floor at index 14. At 25136.017 the host still confirmed CPU minima of 768
on 53 threads and 512 on 131. The CPU boost ignored the same critical state.

In a separate Galaxy S24 Ultra session on 0.1.89, CPU policy 0 averaged 865 of 2265 MHz
with zero time at the top at 85125.261. At 85185.453 it averaged 2263 MHz with 98% busy
and 100% at the top. At 85229.139, 46.5 °C case temperature selected the Hot GPU floor
at index 8. The measurements show substantial differences with load. They cannot
isolate the cost of boosts from rendering or memory pressure, or explain the GPU exit.

## What the host changes

- iKernel maps Darwin thread QoS to Linux nice values. On each existing active refresh
  (at most once per five seconds), `xnuhost` can now lower or remove its `uclamp.min`
  as well as raise it. A thread name no longer overrides a guest background demotion.
  Interactive poster work still qualifies at nice +4. The host saves each original minimum
  and restores only unchanged values on normal `SCHED_OTHER` threads.
- KGSL reports busy time for the entire GPU. A saturated poster can keep one extra
  configured hold. Each further renewal needs new guest input or frames. A guest
  `IDPW` mode transition discards pending busy requests. Isolated AOD updates more
  than 250 ms apart cannot start a hold. Animations, accepted wake gestures and the
  lock transition retain their boost paths. Scheduler work counts toward the deadline.
- [Report 467](https://github.com/akshaynexus/OneiOS/issues/467) showed repeated bursts on the
  S24 Ultra during continuous 120 Hz redraws. One late commit no longer clears the two-second
  steady state. A gap of more than 250 ms since the most recent fast flip ends it. A busy GPU
  can renew its own hold or re-enter during steady redraws without raising the UI thread
  minima. Only measured load qualifies. Touch restores those minima immediately when cool.
- The existing critical threshold of 49 °C case or 52 °C battery releases the host's
  CPU boost along with KGSL's floor. The existing 2 °C hysteresis governs recovery.
  A failed KGSL release remains pending for the next watchdog event or shutdown.
  CPU-only boosting also checks enclosure temperatures with `gpu-level=governor`.
- Follow-up thermal and efficiency pass ([ikernel-thermal-efficiency.md](ikernel-thermal-efficiency.md)):
  eliminates 20 Hz PMIC thermal sysfs reads during continuous touch drags by consuming
  `ThermalAlsLink`'s cached readings atomically, adds SoC-aware KGSL floor relaxation
  at 78 / 85 / 90 °C (5 °C hysteresis, never capping `max_gpuclk`), raises idle slow-frame
  `BUSY_KEEP_PCT` from 10% to 25%, excludes `rvg-compile-*` and `ikernel-gpuhost`
  housekeeping workers from `UiClamp`, and disables `UiClamp` and `BgThermalBackoff`
  permanently on `E2BIG`/`EOPNOTSUPP`/`EINVAL`. Host-tested only.

These changes use the existing display, frame and scheduling signals. The iOS
Low Power Mode switch has no new protocol here. Maximum frequency, available cores,
background thermal protections and kernel thermal limits are unchanged.
`gpu-level=governor` skips the KGSL boost and `IKERNEL_UI_UCLAMP=0` in the
host environment skips the optional UI CPU boost.

## Validation

From `runtime/` run

```sh
cargo test --locked --offline -p xnuhost --lib -- --test-threads=1
cargo check --release --locked --offline -p xnuhost --target aarch64-linux-android
cargo clippy --locked --offline -p xnuhost --lib --tests --no-deps
cargo fmt --all --check
```

All three new regressions failed before the change. The repaired suite passed 640
tests with three ignored, including the 22 KGSL and UI tests. The Android target
check and host Clippy passed. Host-tested only. The separate graphics-library phone
test did not exercise this change.

The later report 467 replay failed on the previous host when the first 29.081 ms gap
restarted the boost. It passes with six recorded gaps, a missing busy sample and a fresh
animation after quiet ticks. Host-tested only. Compare several four-second intervals of
untouched continuous redraws for recurring boosts, then check touch during GPU load.

Stage only the updated `bin/xnuhost`. Compare `oneios-tool phone ikernel bench --seconds 30`
at comparable case temperatures, followed by idle, lock, AOD clock updates and wake.
Check `gpu boost: hold released`, `thermal: 30 s clocks`, `ui uclamp: burst` and
scanout drops, release waits and late presents. On a naturally occurring critical
transition, check the saved KGSL minimum and CPU thread minima against their pre-burst
values. CPU summary logging is rate limited, so silence alone cannot prove release.
Confirm that return to One UI restores the original clock settings.
