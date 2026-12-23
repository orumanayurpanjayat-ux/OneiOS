# Native iKernel backport review through iDroid c5efe1f5

The [new reference range](https://github.com/tiann/iDroid/compare/3bf37771725bf09e4e95c1e4a2e5e5575ac6e889...c5efe1f58703263a01c37bf9b2a7309d6f10f957)
contains 377 commits, 152 touching `kernel/`. Since the [previous review](idroid-60c27551.md)
through [73f15079](https://github.com/tiann/iDroid/compare/73f15079015a0111d2484b004e13c243246275c9...c5efe1f58703263a01c37bf9b2a7309d6f10f957)
there are 193 commits, 71 touching `kernel/`. This is a targeted comparison with
[OneiOS 0d770207](https://github.com/akshaynexus/OneiOS/commit/0d7702078db000a93301b1d206256d936cbe0dc7).
Moving the reference checkout does not update the Rust implementation.

The existing S24 Ultra 24B156 capture `out/session-logs/wall326/final13.log` reached
`guest ready` at +12.9 s and later entered 1 Hz AOD. Its last framebuffer report
recorded 16,293 successful GPU presents and zero failures. The [wallpaper tests](wallpaper-guest.md)
did not reproduce the reported jetsam burst. [Safari and Camera logs](safari-boot47.md)
show Mach semaphore failures and socket registration errors. None of these logs
attributes a phone failure to the candidate changes below.

## Backported to Rust

* [POSIX semaphore count, #478](https://github.com/tiann/iDroid/commit/49602c173388570a60310478a40a4c4e57d09cc8).
  [`do_sem_op`](../../runtime/ikernel/src/bsd_fs.rs) and [`wake_all`](../../runtime/ikernel/src/shm.rs)
  each incremented the same counter. A single post must allow exactly one wait,
  with a second try returning `EAGAIN`. This path is separate from Mach semaphores.
* [Mach handle lifetime, #1748](https://github.com/tiann/iDroid/commit/7731da3ad16d33f261a9700720ea02739d32dcfb).
  [`handle_object`](../../runtime/ikernel/src/ipc.rs) omitted work intervals and audit
  sessions, so `fixed_kobj` kept their last send right. The host tests cover 65,536
  deallocations per kind, duplicate rights, negative reference changes and a copied
  right surviving the producer's exit.

## Phone verification

On 2026-12-15 an SM-S928B with the 24B156 iPhone18,2 root ran the same signed
[`ipccheck`](../../runtime/ikernel/tests/ipccheck.c) before and after replacing
only `runtime/bin/ikernel`. The executable exercised guest POSIX calls and Mach
port reference queries directly, with iOS stopped. The installed 0.1.92 binary
(`a8cd550ab3d3`) failed all three checks. The new Rust binary (`3844aab4fda0`)
passed them, plus `clockcheck` and `aiocheck`.

```text
ipccheck fail semaphore=extra-permit work_interval=retained-name audit_session=retained-name
ipccheck ok permits=1 work_interval=retired audit_session=retired
```

For the subsequent boot the [new V54 audio and camera binaries](idroid-guest-c5efe1f5.md)
were staged alongside the Rust fix. The GPU host, Reims, Turnip, xnuhost and device
settings stayed as installed. `guest ready: first frame` appeared at +11.2 s.
The last captured `ikernel: framebuffer:` line showed `GPU presents 2564 attempted 2564 ok 0 failed`.
The five-second touch test injected 600 moves. Three complete scanout windows averaged
83.55 FPS with no drops or release waits, but the longest KMS interval was 265.6 ms.
Two `thermal: heavy` samples (95.7 and 95.0 C SoC) returned to nominal on the next sample.
These observations do not establish a performance change.

`phone return` reported `One UI restored in place (Enforcing)`. The original three
files were restored and `phone ikernel prepare-v54` reapplied the installed kit.
The complete `phone sums` output and the 22-file backup checksums matched their
pre-test values. Final status reported `session none returned` and `ready 1`.
Local evidence is under `out/session-logs/idroid-c5efe1f5/` in `phone-before.log`,
`phone-after.log`, `boot-final.log`, `boot-activity.log`, `return.log` and `restore.log`.

The [host procedure](../building.md#native-runtime-build-ikernel-and-phone-ikernel)
passed 807 tests across iKernel (382 unit and six integration), the GPU host (87 plus
the separate wire comparison), the CLI (84), phone tools (230) and package tools (17).
Ten tests remained ignored. `oneios-tool build ikernel all` built all six targets.
That build skipped four guest shader tests. The [follow-up build](idroid-next.md)
uses the xtool SDK and includes all four.
The C++ reference and optional Go fwprep were built for comparison. Neither ran
on the phone. Formatting and repository invariants passed. Strict Clippy still
reports existing warnings in the tool workspace.

## Original findings before the second pass

The following sections record the comparison at `0d770207`. See the
[second pass](idroid-next.md) for the implemented fixes, differences from
upstream and validation against this list.

1. **Queue lifetime and aliases** ([#1756](https://github.com/tiann/iDroid/pull/1756),
   [#2022](https://github.com/tiann/iDroid/pull/2022)). In [kevent.rs](../../runtime/ikernel/src/kevent.rs),
   `fd_closed` marks the queue descriptor as `-2` and removes its edge watches. The queue
   stays used and other registrations can remain attached. `kqueue_create` skips used
   slots and `kq_from_fd` knows just one descriptor. Retire on last alias close, wake
   waiters with `EBADF` and defer reuse until active calls finish. Preserve the existing
   Mach watch tokens. Test 6,000 open/close cycles against 4,096 slots, dup2, a blocked
   waiter, overlapping registrations and immediate descriptor reuse.
2. **Virtual memory** ([#1777](https://github.com/tiann/iDroid/pull/1777)).
   [`map_anon`](../../runtime/ikernel/src/vm.rs) reserves an ANYWHERE range before
   `mmap` and leaves its bitmap set on failure. Return that reservation, check absolute
   alignment and reject overflowing masks and lengths. Test forced mapping failure,
   8 GiB alignment and zero-length unaligned `protect` and `deallocate` preserving the page.
3. **Mach handoff and exit** ([#1965](https://github.com/tiann/iDroid/pull/1965),
   [#1659](https://github.com/tiann/iDroid/pull/1659), [#2174](https://github.com/tiann/iDroid/pull/2174)).
   [mach.rs](../../runtime/ikernel/src/mach.rs) signals before validating the wait right
   and ignores the signal result. Test invalid rights and nanoseconds, same-object
   zero-time polls and interruption. Separately, [`on_exit`](../../runtime/ikernel/src/proc.rs)
   tears down the task while siblings can still run. Test concurrent exit with blocked
   waiters, nested shared locks and deferred IPC wakes. Reset exit state after fork.
4. **Socket readiness** ([#1883](https://github.com/tiann/iDroid/pull/1883),
   [#1643](https://github.com/tiann/iDroid/pull/1643), [#650](https://github.com/tiann/iDroid/pull/650)).
   `socket_duplicated` already copies connect state, but the bitmap ends at fd 1023.
   Test higher aliases and a reset while an accepted socket's dispatch watch is disabled.
   `produce` still returns zero writable bytes. Test send-buffer room and read/write
   re-registration. [bsd_net.rs](../../runtime/ikernel/src/bsd_net.rs) already handles
   `recvmsg_x`, `SO_NREAD` and `SO_NWRITE`. Check the missing `sendmsg_x` path separately.
   For [#2023](https://github.com/tiann/iDroid/pull/2023), `apply` overwrites the original
   `EVFILT_USER` clear mode. Verify both reads for all four initial and replacement modes.
5. **Workgroups and one-time initialization** ([#2176](https://github.com/tiann/iDroid/pull/2176),
   [#1334](https://github.com/tiann/iDroid/pull/1334)). [`bsdthread_ctl`](../../runtime/ikernel/src/bsd.rs)
   applies QoS changes but returns zero for the maximum parallelism query. Check the
   upstream `workgroup` test against the online CPU count. [commpage.rs](../../runtime/ikernel/src/commpage.rs)
   leaves the CPU quiescence counter at zero. Check the `once` test and multilingual
   typing. Preserve the [existing clock epoch and timebase](boot42-clock.md).

### Performance findings

* [#1828](https://github.com/tiann/iDroid/pull/1828), [#2100](https://github.com/tiann/iDroid/pull/2100)
  and [#2053](https://github.com/tiann/iDroid/pull/2053) target separate costs in
  `kevent.rs`. The timer bitmap already skips unarmed slots, but `timer_main` still
  wakes at least once per second. `proc_main` waits on global process events even
  in leaf processes. Gate each wake source on demand, including OneiOS's
  `EVFILT_MEMORYSTATUS` subscriptions and PID 1 pressure checks. Verify the first
  child, first NECP registration and earlier timer insertion all wake a parked
  watcher. Read the deadline clock only for a positive timeout.
* [#1749](https://github.com/tiann/iDroid/pull/1749) avoids touching large pages that
  [`shm::free`](../../runtime/ikernel/src/shm.rs) already discarded. `alloc` currently
  clears the entire recycled block. Preserve zeroing on discard failure and test
  page residency and zero contents after reuse. [#2024](https://github.com/tiann/iDroid/pull/2024)
  can reduce mapping churn in [`copy_bytes`](../../runtime/ikernel/src/memobj.rs)
  above 16 KiB. Check overlapping, concurrent and faulting copies before caching pages.
* [#1638](https://github.com/tiann/iDroid/pull/1638) adds the missing syscall 534
  (`memorystatus_available_memory`). First adapt the `TASK_VM_INFO` part of
  [#1362](https://github.com/tiann/iDroid/pull/1362). [`task_info`](../../runtime/ikernel/src/mig.rs)
  currently returns zero-filled data for that flavor. Check that both APIs report
  consistent headroom within host availability and the return reserve.
  Assess [#1862](https://github.com/tiann/iDroid/pull/1862)
  separately. `shed_under_pressure` treats all extensions alike. The wallpaper report
  does not justify changing WebKit priority or lowering recovery headroom.

### Existing coverage and deferred work

* [Thread-port identity](https://github.com/akshaynexus/OneiOS/commit/bb59cd9749858692e7768553bca56c49ea263873)
  already protects recycled names including semaphores ([#1986](https://github.com/tiann/iDroid/pull/1986)).
  [Signal delivery on destruction](https://github.com/akshaynexus/OneiOS/commit/4110c6cc589c92114892d85702ee05514af05af9)
  and [TCP half-close handling](https://github.com/akshaynexus/OneiOS/commit/1bc9838fa98e5df5f58b29bf903d63b01ef35aca)
  have separate regressions. Keep them when adapting newer changes.
  [#1755](https://github.com/tiann/iDroid/pull/1755) extends registry port reuse beyond
  the 8,192 entries in `io_object_id`. Test node 40,000 and recycled generations.
* [IOSurface ownership](https://github.com/akshaynexus/OneiOS/commit/4fb8741ce2a70341ebc55c8472a1b4947eb46dfb)
  tracks each task, and trap 1 already decrements atomically. For [#1776](https://github.com/tiann/iDroid/pull/1776)
  race trap 5 against lookup and teardown before changing release accounting.
  [Selector 27](../../runtime/ikernel/src/iosurface.rs) handles bulk attachments.
  [#776](https://github.com/tiann/iDroid/pull/776) still needs cross-process keyed
  set/get/remove tests for selectors 9–11. For [#2167](https://github.com/tiann/iDroid/pull/2167),
  `linear_format` lacks `&20h`. Verify the `2C0h` layout against the pinned GPU consumer.
* [GPU event ports](../../runtime/ikernel/src/gpu.rs) already borrow pooled sockets.
  Check fork during a borrowed exchange ([#2056](https://github.com/tiann/iDroid/pull/2056)).
  The large reply path still allocates per call ([#1758](https://github.com/tiann/iDroid/pull/1758)).
  Keep the native KMS presenter and [independent graphics series](gpu-patches.md).
  Defer macOS desktop changes and [xzm reclamation](https://github.com/tiann/iDroid/pull/1761)
  until an iPhone workload demonstrates a need.

### Original validation plan

The outstanding items above are source findings. For each runtime adaptation, add its
regression, run `bash runtime/ikernel/test-host.sh -- --test-threads=8`, rebuild with
`oneios-tool build ikernel rust` and stage `bin/ikernel` on the stopped test phone.
Compare matched idle, AOD, wake, Safari and Camera runs using `guest ready`,
`ikernel: framebuffer:`, `touch:`, `thermal:`, `ikernel: jetsam:` and guest process exits.
Verify the volume-key return to One UI. A successful boot alone cannot establish the
semaphore counts, port lifetime or wakeup reduction.
