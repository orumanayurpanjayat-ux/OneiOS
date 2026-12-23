# Native iKernel update to iDroid ab9709aa

The [reference range](https://github.com/tiann/iDroid/compare/c554e1d05e7e70794c91dd455c6fee82175e46c1...ab9709aa20dbaf95ee869b212f636d0078855cc0)
has 363 commits, 170 of them touching `kernel/`. The submodule `external/ikernel-oneios` and
`IDROID_COMMIT` both move to `ab9709aa` (2026-12-18). Nothing in this update ran on a phone.

## Backported to Rust

Each fix keeps the upstream behavior and has a host test where one is practical.

* [Signal range in kill, #3246](https://github.com/tiann/iDroid/commit/59f50eb).
  [`kill`](../../runtime/ikernel/src/proc.rs) refuses a Darwin signal of 32 or more with `EINVAL`.
* [Darwin's RLIM_INFINITY, #3328](https://github.com/tiann/iDroid/commit/5fa7444).
  [`do_rlimit`](../../runtime/ikernel/src/bsd.rs) converts `INT64_MAX` and the host's
  `RLIM_INFINITY` both ways. V8 checks that `RLIMIT_DATA` is not -1.
* [NULL guest paths, #3291](https://github.com/tiann/iDroid/commit/22b4498).
  `access` and `readlink` answer `EFAULT` for a NULL path, as XNU does.
* [Invalid fcntl lock types, #2731](https://github.com/tiann/iDroid/commit/14abd4a).
  [`do_fcntl_lock`](../../runtime/ikernel/src/bsd_lock.rs) no longer turns an unknown type into an
  unlock. A bad descriptor still answers `EBADF` first. `F_UNLCK` in a query reports writers.
* [Sub-millisecond lock timeouts, #2561](https://github.com/tiann/iDroid/commit/7eb13ce).
  `F_SETLKWTIMEOUT` counts monotonic time from the first conflict in nanoseconds.
* [Task self port on MOVE_SEND, #3324](https://github.com/tiann/iDroid/commit/90b1a78).
  [`copyin`](../../runtime/ikernel/src/ipc.rs) moves the last reference of the task's own port as a
  copy and keeps the name. Chromium helpers send `mach_task_self()` this way.
* [SO_ERROR read-once, #2571](https://github.com/tiann/iDroid/commit/4ddd52d).
  [`socket_error`](../../runtime/ikernel/src/bsd_net.rs) reads the length first, consumes the error
  once and copies the requested prefix. A short or zero length is no longer `EINVAL`.
  The NECP readiness probe on a zero error is unchanged.
* [mprotect alignment, #2999](https://github.com/tiann/iDroid/commit/1d7b922).
  [`mprotect_range`](../../runtime/ikernel/src/vm.rs) refuses an unaligned start and a size that
  wraps. It no longer rounds an unaligned address down.

[#3247](https://github.com/tiann/iDroid/commit/a42c10b) (far `mach_wait_until` deadlines) needed
no change: [`tick_time`](../../runtime/ikernel/src/commpage.rs) does not wrap.
[#2716](https://github.com/tiann/iDroid/pull/2716) (stale kevent readiness) is already in main
through [#384](https://github.com/akshaynexus/OneiOS/pull/384).

## Not ported

Most of the other kernel commits touch macOS guests, Bluetooth, input, video, sandboxing,
code signing or performance paths. The Rust port does not share their code, or the change needs
a phone A/B run. Candidates for a later pass are
[#3249](https://github.com/tiann/iDroid/commit/257a7a5) (a full port table fails the call),
[#3248](https://github.com/tiann/iDroid/commit/72d455f) (descriptor checks against message size),
[#3224](https://github.com/tiann/iDroid/commit/e462df8) (16 KiB tail zero-fill on 4 KiB hosts),
[#3303](https://github.com/tiann/iDroid/commit/fb97072) (negative select timeouts) and
[#3330](https://github.com/tiann/iDroid/commit/c9902c2) (rusage values).

## GPU patches

The [patch inventory](gpu-patches.md#gpu-compatibility-at-the-december-18-idroid-update) has the
counts and trees. [iDroid #3422](https://github.com/tiann/iDroid/pull/3422) shows a present once
its writers are submitted. On Android, OneiOS kept that behind `IKERNEL_QUEUE_DISPLAY=1`, set for the
S24 Ultra only, and did not send the frame's event. Both came with the
[225b97ce update](idroid-225b97ce.md): every phone has it, and the swap's event goes with the present.

## Guest sources

`build_ikernel_guest.rs` patches three upstream guest files at build time. Two of them changed.

* Camera provider: [#2842](https://github.com/tiann/iDroid/commit/218c9cd) builds the output list
  in `stream_outputs()` and refreshes it while the stream runs. The S24 Ultra standby-port return now
  comes before that call. The OneiOS pump keeps its feedback, raw sensor, still queue and metadata
  paths, and takes the upstream changes: refreshed outputs, pool allocation limits, the NV12 format
  check and the stop check after each handler.
* Camera encoder: [#2746](https://github.com/tiann/iDroid/commit/889bb6c) adds `encoder.m`, which opens
  `/dev/idroid-camera-encoder`. The Rust iKernel has no such device. So the camera unit leaves
  `encoder.m` out, and `cameraEncoderStarting()` always answers false. The provider gets `base.h`
  next to it.
* DNS bridge: the UDP bridge takes the retry after a failed UDP bind
  ([#2565](https://github.com/tiann/iDroid/commit/b611f72)). It leaves out the host resolver list from
  `net.idroid.dns4` ([#2317](https://github.com/tiann/iDroid/commit/2efbaf1)) and the proxy publisher
  ([#3358](https://github.com/tiann/iDroid/commit/a4f6873)), because the OneiOS publisher in
  `userland/ikernel-dns/lease.inc` replaces the upstream one.
* Installer: the unit stamp also hashes the three new installer headers.

## Verification

* `runtime/ikernel`: `cargo test --locked` passed 456 unit tests (5 ignored) and 6 root checks. The two failures need IPv6,
  which the build container does not have (`EAFNOSUPPORT`).
* `oneios-tool`: the pin, gitlink and GPU patch tests pass.
* Metal2Vulkan: runtime and translator test builds pass, with 85 runtime unit tests. The cache
  tests that call `llvm-as` failed only because the local `llvm-as` rejects `captures(none)`.
* Reims: the library passes `cargo check --target aarch64-linux-android`.

## Needs a phone

* The S24 Ultra swap path with the new Reims and Metal2Vulkan series.
* The Metal2Vulkan rebases of runtime 0004, 0005 and 0008, and rendering 0001, 0003 and 0005.
* Chromium-based apps after the task self port fix.
* Camera preview, video recording and stills with the rebased camera provider.
* Any guest code that calls `mprotect` on an unaligned address now gets `EINVAL`.
