# Handoff: GPU host port (`runtime/ikernel-gpuhost/`)

One-to-one Rust port of iDroid's `gpu/host` (tiann/iDroid `3bf37771`: `gpu-host.cpp`, `display_out.hpp`,
`frame_hint.hpp`, `vulkan_shim.c`), plus the scanout backend that hands each presented frame to xnuhost as a dma-buf
with no copy (`runtime/ikernel-gpuhost/PROTOCOL.md`).

The [c5efe1f5 GPU update](gpu-patches.md) extends that port with peer disconnect
notifications, direct heap texture queries and the new Reims callback layout.
See [the Android GPU guide](../gpu.md#native-android-gpu-port-15-december-2026)
for the matching headers, build and validation.

## Done

- `PROTOCOL.md`: the scanout link (GPU host -> xnuhost: HELLO, BUFFER with dma-buf, FRAME with acquire fence,
  FORGET; xnuhost -> GPU host: READY, RELEASED with release fence). The xnuhost side is implemented from it.
- The crate builds (`cargo check`, tests, clippy, `--target aarch64-linux-android` for `-p ikernel-gpuhost`); `wire.rs`, `gpulink.rs`, `display_link.rs` (the kernel headers' wire), `vulkan-shim/` (`vulkan_shim.c`, Rust cdylib; its Android link needs `ADRENOTOOLS_DIR`).
- `src/frame_hint.rs` implements the iDroid frame hint worker (#2618, #3081, #3623, [#4143](https://github.com/tiann/iDroid/pull/4143)).
  It uses Android NDK `performance_hint` with direct vendor `IPower/default` HAL fallback (`onehal::power`) when
  `system_server` is stopped. Active vGPU workers outrank sleeping queues. A separate `gpulink::FRAME_THREAD`
  session covers the compositor, newest SpringBoard and app main threads. Each session takes at most 31 threads.
  The worker checks for exits before shrinking a refused roster to the advertised limit and then halving it.
  It batches reports, guards against realtime promotion and closes on `SIGHUP` or `SIGTERM`.
  Enabled by default in `xnuhost` (`ikernel-features=-frame-hint` passes `--no-frame-hint`).
- `src/scanout.rs`: the PROTOCOL.md sender: `fd:N`, `@name` or path addresses; HELLO at connect; per presented image a BUFFER (dma-buf as SCM_RIGHTS, once per connection) and a FRAME (acquire fence as SCM_RIGHTS); READY and RELEASED on the link's own thread; at most `--scanout-images` frames held (a condition wait, not a poll); reconnect at a frame at most once every 500 ms (never for `fd:N`); every held frame handed back at the link's end; the once-a-second `the scanout:` line. Images are a trait (`Image::release(fence)`), so display_out.rs plugs in its AImage. Tested over a socketpair standing in for xnuhost (buffer once, fences both ways, the ring's wait, a protocol error ending the link).
- `src/rgfx.rs`: one-to-one port of the reims-vgpu `guest/kext/src` headers (`RgfxContextSlots.hpp`, `RgfxIdChunks.hpp`, `RgfxRegionSpans.hpp`, `RgfxSubmitGate.hpp`, `RgfxQueuePublish.hpp`, `RgfxSharedEventPorts.hpp`, `RgfxFeatures.hpp`) plus wire byte field helpers, with unit tests.
- `src/rvg.rs`, `src/ndk.rs`: lazy `dlopen` function tables and `#[repr(C)]` ABI mirrors for `libreims_vgpu.so` (verified against `wire.rs` offsets/sizes), `libmediandk.so`, and `libnativewindow.so` (including `AHardwareBuffer_getNativeHandle` and `native_handle_dmabuf`).
- `src/display_out.rs`: port of `display_out.hpp` supporting both `--scanout` (zero-copy `AImage` -> `AHardwareBuffer_getNativeHandle` dma-buf -> `scanout::Scanout` via `scanout::Image`, with `AImage_deleteAsync` release fence handoff and no CPU pixel copies or acquire-fence polling) and `--display RELAY` (iDroid app relay via `display_link.rs`, `replace_reader`, `AHardwareBuffer_sendHandleToUnixSocket`, and Mali/PanVK linear usage + unlocked 500 ms monotonic-deadline acquire-fence polling with `panvk_polling` barrier in `replace_reader`, iDroid #730 / #3591).
- `src/host.rs`: one-to-one port of `gpu-host.cpp` (`Host`, `GpuPerf`, control ring service loop, clients, region block allocator/coalescing with dedicated `blocks_lock` keeping `madvise(MADV_REMOVE)` reclamation off `Host::lock` and unwatched submit/complete rings on `Free` `#1039` / `fe56b724`, `Submit` with two-generation bucket-retaining size cache `#1028` / `105fea0b` and refusal cache, `SubmitBatch` with queue-destroy routing and `rgfx_queue_publish`, completion delivery latency histogram `#707` / `bab8d819`, shared event ports, surfaces in place, `gpulink::FRAME_THREAD` (17) peer-validated guest frame-thread registration, display events & present wired to `display_out.rs` + zero-copy `scanout.rs` + `frame_hint.rs`, verbose/trace accounting, SIGUSR1 ring/state dump), with unit/integration tests over socketpair + mock memfd device. Note: `bb5e85dd` (`#894` IOSurface linear alignment) touched only `kernel/` and `tests/host/iosurfacetest.cpp` (no `gpu/host/` changes).
- `src/main.rs`: one-to-one port of `gpu-host.cpp` `main`, CLI flags (`-v`, `--trace`, `--trace-draws`, `--scanout`, `--scanout-images`, `--scanout-modifier`, `--display`, `--mode`, `--surface-ram`, `--env`, `--no-batch`, `--no-frame-hint`, `--driver`), `SIGHUP` frame-hint session close and `SIGTERM` frame-hint close + quiesce-and-exit thread, SIGUSR1 ring dump and SIGUSR2 per-thread stack dump (`_Unwind_Backtrace` + `dladdr`), `SOCK_SEQPACKET` listener loop, and CLI parsing unit tests.
- Zero `todo!()` remaining in `runtime/ikernel-gpuhost/src/`.

## Android validation

The [S24 Ultra migration test](gpu-patches.md#s24-ultra-validation) exercises the
Rust host, updated GPU library, compiler, Turnip, loader hooks and guest bundle.
The [wire comparison](../gpu.md#native-android-gpu-port-15-december-2026)
now checks the entire lifecycle batch size table against the paired Reims gate.
Strict Clippy still reports existing warnings in `scanout/changes.rs` and
`scanout_window.rs`.

## Test commands

```sh
cd runtime/ikernel-gpuhost
cargo fmt --all --check
cargo test --offline
cargo clippy --all-targets --offline -- -D warnings
cargo build --release --offline --target aarch64-linux-android -p ikernel-gpuhost
```
