# Pending signals in native iKernel

[iDroid #4134](https://github.com/tiann/iDroid/pull/4134) changed the
[reference implementation](https://github.com/tiann/iDroid/commit/5ab5cddb665d6cf4b673a23b446f3225501189d6)
of Darwin `sigpending`. The Rust implementation also returned zero for
every call. The host regression reproduced a missing blocked `SIGUSR2`
at BSD call 52.

The [signal code](../../runtime/ikernel/src/signals.rs) now combines
signals queued for the calling thread and process with those still held
by Linux. It translates Linux signal numbers into the guest's numbering
and reports only deliverable signals blocked by the caller. Reading the
set leaves the queues and signal mask intact. The
[BSD call](../../runtime/ikernel/src/bsd_misc.rs) writes exactly four
bytes using checked guest memory access. A null, out-of-range or
read-only destination returns `EFAULT`.

## Verification

```sh
runtime/ikernel/test-host.sh sigpending -- --test-threads=8
(cd runtime/ikernel && cargo check --locked --target aarch64-linux-android)
```

All three regression tests passed on Linux, and the Android arm64 check
passed. Tests include a real blocked `SIGUSR1` sent to the calling
thread, repeated queries, internal signal filtering, overlapping queue
bits and an unaligned output buffer with sentinel bytes on both sides.
The Linux test consumes its own test signal and restores the original mask.

Running `runtime/ikernel/test-host.sh -- --test-threads=8 signals:: bsd_misc::`
alone exposed a separate test setup error. Even an unknown thread port
requires the IPC tables during name lookup. The suspension test now
initializes those tables under the shared test lock. It passed alone and
as part of the 15 focused tests.

Phone not booted. Sessions 63, 65 and 66 contain no `sigpending` trace
that ties this compatibility fix to a reported phone symptom. To verify
on a phone, stage the matching runtime including `bin/ikernel` and check
that the guest sees a blocked self-sent signal until it consumes it.
