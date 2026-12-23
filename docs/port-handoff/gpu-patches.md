# iDroid GPU patch inventory

## GPU compatibility at the December 21 iDroid update

The [iDroid 40914818 lock](https://github.com/tiann/iDroid/blob/409148180bd899feae6a7394d98bbe96addc552f/gpu/sources.lock)
includes the [December 21 rebase](https://github.com/tiann/iDroid/pull/4215).
The builder applies the full manifests and each local mail patch in order.

| Component | Upstream base | iDroid | Runtime | Userland | Patches |
| --- | --- | ---: | ---: | ---: | ---: |
| [Reims](https://github.com/steelbrain/reims-vgpu/commit/e343e4c18365b9e0fcd17b6f6b4bdc8f9fa9fbf1) | `e343e4c1` | 56 | 24 | 3 | 83 |
| [Metal2Vulkan](https://github.com/steelbrain/metal2vulkan/commit/e57bd01c3643bb89bf70814d7563ec0b1d899fa2) | `e57bd01c` | 92 | 37 | 8 | 137 |
| [Mesa Turnip](https://gitlab.freedesktop.org/mesa/mesa/-/commit/fe24cbaefe403aad62f8f4705612a68cbf68cc9a) | `fe24cbae` | 1 | 11 | 0 | 12 |

Reims also has a separate preparation commit enabling its Linux configuration
on Android. The [Reims mapping](../../runtime/ikernel-gpuhost/patches/reims-vgpu/README.md)
and [Metal2Vulkan mapping](../../runtime/ikernel-gpuhost/patches/metal2vulkan-base/README.md)
list the superseded and adapted overlays. [Maps](https://github.com/tiann/iDroid/pull/4083)
and [XR10](https://github.com/tiann/iDroid/pull/4099) now use the upstream entries.
[ReplayKit](https://github.com/tiann/iDroid/pull/4075) and
[AirPlay](https://github.com/tiann/iDroid/pull/4136) use Metal entries 86 and 92.
They store both planes of explicit YCbCr targets and use 32-bit arithmetic where
the conversion bounds permit. The host keeps the two-plane and Main10 adaptations.
The [S23 Ultra overlays](../../runtime/ikernel-gpuhost/patches/metal2vulkan/README.md#ordered-input-barriers-on-the-galaxy-s23-ultra)
from [OneiOS #472](https://github.com/akshaynexus/OneiOS/pull/472) remain
separate patches 0041 and 0042 after the manifest.

### Verification

Clean `oneios-tool build ikernel gpu --gpu-parts sources` replay produced these
Git trees. The second column includes Reims preparation where applicable.

| Component | End of manifest | After local patches |
| --- | --- | --- |
| Reims | `8876856c6500fc1d6ade6fbb5545b1ecb28a7572` | `595d57de933f2a153cc1439156a72b587e880a89` |
| Metal2Vulkan | `6d9b25bdfaeaeef5693a9042a3c4e133778fbfca` | `11b81db9d9898b09823f70d64e41f78333b31811` |
| Mesa | `91a6dd8d579d2aac3cb0e64817798cbaca0dbe6d` | `10c68ecfb9c3014b0b11a5c22198a697e0f74b7c` |

The Rust GPU host wire test passed against these Reims headers. The translator
passed 2,792 tests with 18 ignored using `--test-threads=1`. A parallel run
exposed interference on the shared relocation counter. The Metal2Vulkan runtime
passed 395 tests with two ignored. The signed guest build
includes `metalroute`, `metalrecord` and `metalxr`.
`oneios-tool build ikernel gpu --gpu-parts lib,host,record,driver,bundle`
built the Android library and compiler, host and recorder, Turnip and the signed
79-object wire-v3 bundle. On the combined Metal2Vulkan tree, 91 Vulkan tests
passed on lavapipe and the same 91 passed on the Radeon RX 6900 XT and
GeForce RTX 2070 SUPER run. The selection covered framebuffer fetch, pass
counts and two-plane YCbCr render targets. No phone boot.

## GPU compatibility at the December 20 iDroid update

`oneios-tool build ikernel gpu` reads the [iDroid 60710777 source lock](https://github.com/tiann/iDroid/blob/60710777dd401b5d7846961d7ba6aebc6b7b0851/gpu/sources.lock).
The upstream bases are the same as at `ab9709aa`. The [port notes](idroid-225b97ce.md) cover the rest
of the update.

| Component | Upstream base | iDroid | Runtime | Userland | Total |
| --- | --- | ---: | ---: | ---: | ---: |
| [Reims](https://github.com/steelbrain/reims-vgpu/commit/35ae0d81e4ed4563c852cbee201f7913cca32817) | `35ae0d81` | 64 | 22 | 3 | 89 |
| [Metal2Vulkan](https://github.com/steelbrain/metal2vulkan/commit/13d88d6e636b3b8052906604d8ec29a11eb212ec) | `13d88d6e` | 114 | 26 | 5 | 145 |
| [Mesa Turnip](https://gitlab.freedesktop.org/mesa/mesa/-/commit/fe24cbaefe403aad62f8f4705612a68cbf68cc9a) | `fe24cbae` | 1 | 11 | 0 | 12 |

The new upstream entries include a [cache of permanent pipeline failures](https://github.com/tiann/iDroid/pull/3663),
[fewer cold-boot pipeline cache rewrites](https://github.com/tiann/iDroid/pull/3005),
[cached clean chunks for slow Shared reads](https://github.com/tiann/iDroid/pull/3006), and
[single-sample 2D render attachments in the Metal test model](https://github.com/tiann/iDroid/pull/3903). On PanVK, colour
images no longer use AFBC ([#3818](https://github.com/tiann/iDroid/pull/3818)), which put 16x16 tile noise on
icons; only Mali phones that run PanVK take that path.
The [Metal2Vulkan mapping](../../runtime/ikernel-gpuhost/patches/metal2vulkan-base/README.md) lists the six rebased overlays;
overlay `0005` also aligns swizzled `MTLTextureUsageUnknown` checks (`texel_view`, `unstored`, `metal_usage`) and the
`sampled_view_tests::swizzled_render_target...` unit test.

### Verification

A clean replay applied every patch (`89` Reims commits, `145` Metal2Vulkan patches, `12` Mesa Turnip patches). The
Metal2Vulkan runtime test suite passes `sampled_view_tests::swizzled_render_target...` (368 passed, 1 pre-existing
upstream failure `the_product_sources_take_one_path_for_every_device`, 2 ignored; tree `7135d4ca`). The signed graphics
bundle (`reims-graphics.bundle`) includes `clock_icon_ticks.o` (`#2808`). No phone ran this revision.

## GPU compatibility at the December 18 iDroid update

At that update, `oneios-tool build ikernel gpu` read the [iDroid ab9709aa source lock](https://github.com/tiann/iDroid/blob/ab9709aa20dbaf95ee869b212f636d0078855cc0/gpu/sources.lock).
The pinned Reims, Metal2Vulkan and Mesa commits are the same as at `c554e1d0`. The lock adds a
`panvk` line that has no patch series. The [port notes](idroid-ab9709aa.md) list each changed patch.

| Component | Upstream base | iDroid | Runtime | Userland | Total |
| --- | --- | ---: | ---: | ---: | ---: |
| [Reims](https://github.com/steelbrain/reims-vgpu/commit/35ae0d81e4ed4563c852cbee201f7913cca32817) | `35ae0d81` | 54 | 21 | 3 | 78 |
| [Metal2Vulkan](https://github.com/steelbrain/metal2vulkan/commit/13d88d6e636b3b8052906604d8ec29a11eb212ec) | `13d88d6e` | 98 | 26 | 5 | 129 |
| [Mesa Turnip](https://gitlab.freedesktop.org/mesa/mesa/-/commit/fe24cbaefe403aad62f8f4705612a68cbf68cc9a) | `fe24cbae` | 1 | 11 | 0 | 12 |

- **Reims.** The [Reims mapping](../../runtime/ikernel-gpuhost/patches/reims-vgpu/README.md)
  records the three rebased patches and the new userland 0003. That patch keeps
  [iDroid #3422](https://github.com/tiann/iDroid/pull/3422)'s submission-time presents behind
  `IKERNEL_QUEUE_DISPLAY=1` on Android.
- **Metal2Vulkan.** The [migration table](../../runtime/ikernel-gpuhost/patches/metal2vulkan-base/README.md)
  records the 13 reworked patches and runtime 0025, which upstream replaced.

### Verification

A clean replay of `ab9709aa` applied all 207 Reims and Metal2Vulkan patches with no skipped
entries. Reims ended at tree `da97ad8c` and Metal2Vulkan at `89244936`. The Mesa fetch was not
replayed here, and its series did not change. Host checks passed for the Metal2Vulkan runtime
and translator test builds and for 85 runtime unit tests. The Reims library passed an
`aarch64-linux-android` check. No Android library was linked and no phone ran this revision.

## GPU compatibility at the December 16 iDroid update

At that update, `oneios-tool build ikernel gpu` read the [iDroid c554e1d0 source lock](https://github.com/tiann/iDroid/blob/c554e1d05e7e70794c91dd455c6fee82175e46c1/gpu/sources.lock).
The host, recorder, Vulkan shim and bundle headers use that same checkout.
The [manifest format](https://github.com/tiann/iDroid/pull/2130) defines upstream order.
Sorting the upstream filenames would change it. Each entry applies as its own
commit, followed by the numbered runtime patches, then the userland patches.

| Component | Upstream base | iDroid | Runtime | Userland | Total |
| --- | --- | ---: | ---: | ---: | ---: |
| [Reims](https://github.com/steelbrain/reims-vgpu/commit/35ae0d81e4ed4563c852cbee201f7913cca32817) | `35ae0d81` | 35 | 21 | 3 | 59 |
| [Metal2Vulkan](https://github.com/steelbrain/metal2vulkan/commit/13d88d6e636b3b8052906604d8ec29a11eb212ec) | `13d88d6e` | 47 | 27 | 5 | 79 |
| [Mesa Turnip](https://gitlab.freedesktop.org/mesa/mesa/-/commit/fe24cbaefe403aad62f8f4705612a68cbf68cc9a) | `fe24cbae` | 1 | 11 | 0 | 12 |
| [libadrenotools](https://github.com/bylaws/libadrenotools/commit/8fae8ce254dfc1344527e05301e43f37dea2df80) | `8fae8ce2` | 0 | 0 | 0 | 0 |

- **Reims.** The builder prepares 286 Android configuration sites before counting patches.
  The [Reims mapping](../../runtime/ikernel-gpuhost/patches/reims-vgpu/README.md)
  lists replacements for 0008, 0009 and 0020, the remaining Main10 check in 0010,
  and the local KMS, queue and Turnip changes.
- **Metal2Vulkan.** The [migration table](../../runtime/ikernel-gpuhost/patches/metal2vulkan-base/README.md)
  maps the retired 23 local replacements to upstream entries. All 47 upstream patches now
  apply in full. Driver decisions use Metal2Vulkan's workaround table, and the device
  caches its shader-dump setting. Device loss is handled for both timeline and sync-file waits.
- **Android drivers.** The [Vulkan shim](https://github.com/tiann/iDroid/pull/1550)
  links `vulkan_adapt.c` alongside `vulkan_shim.c`. Mesa takes iDroid's Gralloc
  modifier fix as well as the existing OneiOS mapper and memory patches.
- **Rust GPU host.** The [host](../../runtime/ikernel-gpuhost/src/host.rs) uses
  [peer disconnect notifications](https://github.com/tiann/iDroid/pull/1829)
  with a timed fallback. [Heap texture queries](https://github.com/tiann/iDroid/pull/2124)
  use the direct C API when available and fall back to the control ring.
  The [context-close fix](https://github.com/tiann/iDroid/pull/1989) covers a different teardown
  order. OneiOS already closes the context before releasing its last surface blocks
  and quarantines a block still refused by the device.

### Verification

Two independent replays of `c554e1d0` applied all 149 patches
in sequence, with no skipped entries. They produced identical trees at
each step. The build from the pinned archive matched all three final trees.
Reims ended at `ddf60149`, Metal2Vulkan at `944af2d2` and Mesa at `10c68ecf`.
Two host tests checked the driver table, including 65 IDs across seven versions.
The Linux build produced the Android library and compiler, signed graphics
bundle and 108 guest test executables. The tests were cross-compiled only.
The [December 16 S24 Ultra run](../gpu.md#s24-ultra-swap-pacing) used
`a4b53295`. The December 15 measurements below used `c5efe1f5`.

Use the [wire comparison](../gpu.md#native-android-gpu-port-15-december-2026)
after preparing sources. For an independent replay, set `IDROID_GPU_SRC` to a
second source directory and repeat `oneios-tool build ikernel gpu --gpu-parts sources`.
Compare `git rev-parse 'HEAD^{tree}'` between the two copies of each repository
and `git rev-list --count refs/idroid/base..HEAD` against the totals for each patched tree.

On December 16 [Reims patch 0022](../../runtime/ikernel-gpuhost/patches/reims-vgpu/0022-ios-preflight-private-xr-srgb-textures.patch)
added an early check for refused BGR10_XR_sRGB textures, including the private
images backing shared surfaces. The 56-patch Reims tree was `d4da5f00`.
[Reims 0023](../../runtime/ikernel-gpuhost/patches/reims-vgpu/0023-ios-decode-xr-capture.patch)
adds a GPU decode pass for the refused wallpaper capture. The signed arm64e
bundle built on Linux from tree `f17c52c1`. A host harness passed 171 checks,
including the capture command order and lifetime tests.
[Metal2Vulkan 0025](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0025-skip-inactive-xr-filter-arithmetic.patch)
skips inactive XR math for fixed texture slots with constexpr fragment samplers.
It preserves derivatives by keeping the sample outside the branch. The Android
library and compiler built from tree `1257ef51` with cache semantics 2479.
The targeted host tests passed 90 cases. Three macOS compiler checks were skipped.

[OneiOS Metal2Vulkan 0026](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0026-lower-undefined-arena-pointer-phi-inputs.patch)
lowers undefined or poison threadgroup arena pointer phi operands to offset zero, keeping the
private-arena null rule. This is the MPS `cnnConvArray` lowering refusal seen in
`PhotosPosterProvider`.

[Turnip 0011](../../runtime/ikernel-gpuhost/patches/mesa/0011-turnip-block-emulated-timeline-wait-any.patch)
blocks on the first emulated timeline for up to 1 ms between checks of the
whole wait set. A probe of an unsubmitted point with an expired deadline
returns immediately. The native multi-wait path is unchanged. The 12-patch
Mesa tree was `10c68ecf`. The Android driver built and 18 host checks
covered deadlines, wakeups, pending work, native waits and device loss.

On December 15 the two builds matched on all four trees. Repeating source preparation with
`--src "$PWD/external/ikernel-oneios"` also matched. The patched trees were `e53d5850`
(Reims), `188e6df2` (Metal2Vulkan) and `ce317f95` (Mesa). Host checks passed
for the 91 Rust GPU host and wire tests, 332 active CLI, package and phone
tests, 21 Reims queue and memory tests, 329 Metal runtime tests and five
strict render-constant tests. Five optional tool tests and two runtime tests
were ignored. One parallel run of a V54 fixture hit `Text file busy`.
The full tool suite passed with `RUST_TEST_THREADS=1`. Strict Clippy still
reports three existing warnings in the scanout code.

Software Vulkan (lavapipe) passed three Main10 tests and five Metal tests
covering immutable tables, driver selection, ordered inputs, two-plane fetches
and command tracking after device loss. The optional validation layer was
unavailable. A separate wait-failure test timed out before injecting a
failure. It could not observe the completion thread entering its GPU wait.
The timing diagnostic remains unverified.

### S24 Ultra validation

On December 15 the SM-S928B ran the 24B156 iPhone18,2 guest. The Linux build
used the xtool SDK. `oneios-tool build ikernel all --out out/gpu-c5` built all
six targets, including the signed arm64e bundle. Staging used
`IKERNEL_DIR="$PWD/out/gpu-c5" oneios-tool build runtime --with-ikernel out/gpu-c5-stage`.
All 15 dynamic ELF checks passed. The phone retained its image and settings.

- **Initial boots.** The first boot replaced 12 GPU files on the installed 0.1.92
  runtime. The second added the [previously tested Rust kernel and xnuhost](idroid-next.md).
  Both displayed iOS. The camera service repeatedly hit the same Metal assertion during
  shader prewarming. The first run completed a Control Center cycle with a 208.846 ms
  opening interval. The second run reported an interrupted opening. One UI returned
  in place with SELinux enforcing in 73 seconds each time.
- **Cause and fix.** The [Reims serializer](https://github.com/steelbrain/reims-vgpu/blob/35ae0d81e4ed4563c852cbee201f7913cca32817/guest/bundle/src/RgfxSerializer.cpp)
  now batches buffer creation. The Rust host rejected command 516, so flushing held
  creates failed before the next compute request could post. The guest reported
  `MPSMatrixCholeskyPivot` and `create did not fit the ring` in `cameracaptured`.
  The [batch gate](../../runtime/ikernel-gpuhost/src/rgfx.rs) now accepts the 48-byte
  record with the normal context checks. A mixed create/destroy test and the header
  comparison both failed before the fix and passed afterward. The latter covers all
  239 command IDs between queue creation and context close. The fix preserves batching.
- **Corrected boot.** Running `oneios-tool build ikernel gpuhost --out out/gpu-c5`
  and restaging the runtime changed only `bin/ikernel-gpuhost` on the phone
  (SHA-256 prefix `7729d13cf7d5`). The Rust kernel was `17d00666fb0d`, xnuhost
  `401b4a733b76` and the Reims library `57aff2b404b6`. The direct six-buffer
  gralloc window used 1440×3120, modifier `0x0500000000000001`. The log showed
  `Turnip active`, `screen refresh=120000 mHz source=kms-ready` and
  `guest ready: first frame (it has content)` at +12.93 s. The last captured
  framebuffer report read `GPU presents 3099 attempted 3099 ok 0 failed`.
- **Camera.** The log showed one camera service launch, GPU completions for the
  same client and no guest breakpoints or SIGTRAP exits. The earlier
  `postDemosaicProcStage_dotFix` refusal for texture slot 3 remains, also seen in
  the pre-migration `idroid-next/interaction-end.log`. This check covers
  prewarming. It does not verify lens previews, capture or recording.
- **Interaction.** Guest overlay visibility and animation events confirmed both
  Control Center open/close cycles. The first open had a longest KMS interval of
  88.328 ms. The following five-second touch test injected 600 moves without
  missing a slot. Three complete windows delivered 359 frames in 3.02 s
  (118.87 FPS) with zero drops or release waits and a 43.340 ms maximum KMS
  interval. These are short-run observations. Cache state, temperature and
  gesture cadence differed between runs.
- **Health.** HangTracer emitted three records for the same 0.54 s launch stall.
  The captured log had no watchdog kills, jetsam events or crashes. Peak sampled
  temperatures were 97.0 °C SoC and 43.9 °C case. The thermal policy stayed enabled.
- **Return and rollback.** One UI returned in place in 77 seconds with SELinux
  enforcing. After USB ADB disconnected, the already-paired wireless connection
  identified the same device and its staged hashes matched. `phone ikernel update`
  restored the 14 original runtime files, then `phone ikernel prepare-v54`
  reapplied the installed kit. The complete `phone sums` output and all 31 files
  from a second `phone ikernel backup` matched the originals. Final status
  reported `session none returned` and `ready 1`.

The final run used the commands below with `D=out/session-logs/gpu-c5/fixed`
and the matching local 24B156 cache. The host checks are in `../host-final.log`
and `../final-replay.log` relative to that directory. The regression failed
in `../batch-before.log` and passed in `../batch-after.log`.

```sh
oneios-tool phone switch
# End the follow after the first frame and two fresh thermal samples with headroom.
oneios-tool phone log --follow --grep 'guest ready:|thermal: sample-ms|Turnip active'
oneios-tool phone ikernel transitions control-center --cycles 2 --period-ms 2200 --unlock --save "$D/cc.log"
oneios-tool phone ikernel bench --seconds 5 --save "$D/touch-full.log"
oneios-tool phone pull-log "$D/ios" --native --keep --dyld-cache "$PWD/out/dsc-24B156/dyld_shared_cache_arm64e"
oneios-tool phone ikernel transition-evidence "$D/ios/ioslog.txt"
oneios-tool phone log --save "$D/boot-end.log" --grep 'guest ready:|thermal: sample-ms|ikernel: framebuffer:|panic:|fatal:|kernel lock'
oneios-tool phone return
```

## Original source pins

The pins and series below are from iDroid commit [3bf37771](https://github.com/tiann/iDroid/blob/3bf37771725bf09e4e95c1e4a2e5e5575ac6e889/gpu/sources.lock) (58 patches total: 20 `reims-vgpu`, 38 `metal2vulkan`; no `libadrenotools` or `mesa` patches in `gpu/patches/`). File paths are relative to each upstream root. Line counts give insertions and deletions summed across each patch using Git numstat.

| Upstream | Source URL | Commit |
| --- | --- | --- |
| reims-vgpu | https://github.com/steelbrain/reims-vgpu | `abc5591f05303feed659d4236edfdef15c03aec7` |
| metal2vulkan | https://github.com/steelbrain/metal2vulkan | `ea3ae5c095719234b213ec521b67e16b5dffc6d5` |
| libadrenotools | https://github.com/bylaws/libadrenotools | `8fae8ce254dfc1344527e05301e43f37dea2df80` |
| mesa | https://gitlab.freedesktop.org/mesa/mesa.git | `fe24cbaefe403aad62f8f4705612a68cbf68cc9a` |

The local [Turnip memory changes](s26-compile.md) follow the pinned iDroid
series. Reims overlay 0016 introduced background heap reclamation on the
Adreno 840. Overlay 0017 defers overlapping speculative render work under
pressure. Overlay 0018 extends reclamation to the same Android Turnip driver
scope and retries a refused cleanup thread. Overlay 0019 checks even a
single speculative finish and can reclaim unused pages during compilation.
[Mesa overlay 0008](turnip-loop-expansion.md) applies IR3's existing loop
expansion budget to indirectly indexed locals. The upstream counts below
exclude these OneiOS overlays.

## reims-vgpu

| Patch file | Purpose | Files touched | Lines (+/−) |
| --- | --- | --- | ---: |
| `0001-Build-against-the-metal2vulkan-working-copy-beside-t.patch` | Build against the metal2vulkan working copy beside this one | `Cargo.toml` | +7 / −0 |
| `0002-Android-what-bionic-and-the-libc-crate-lack-beside-L.patch` | Android: what bionic and the libc crate lack beside Linux's | `crates/reims-vgpu-vulkan/src/core/testkit/death/sys/linux.rs`<br>`crates/reims-vgpu-vulkan/src/gpu/resource.rs`<br>`crates/reims-vgpu-vulkan/src/os/linux/threads.rs` | +41 / −3 |
| `0003-Surface-pages-on-a-host-whose-page-is-smaller-than-c.patch` | Surface pages on a host whose page is smaller than core's mapping length | `crates/reims-vgpu/src/graphics/decode/surface_pages.rs` | +6 / −1 |
| `0004-Android-the-display-s-window-is-the-host-s-ANativeWi.patch` | Android: the display's window is the host's ANativeWindow | `crates/reims-vgpu-c/include/reims_vgpu.h`<br>`crates/reims-vgpu-c/src/window.rs`<br>`crates/reims-vgpu-vulkan/src/os.rs`<br>`crates/reims-vgpu-vulkan/src/os/linux.rs`<br>`crates/reims-vgpu-vulkan/src/os/wsi.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/swapchain.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/texture.rs`<br>`crates/reims-vgpu-vulkan/src/swapchain.rs`<br>`crates/reims-vgpu-window/src/lib.rs`<br>`crates/reims-vgpu-window/src/native.rs`<br>`crates/reims-vgpu-window/src/native/android.rs`<br>`crates/reims-vgpu-window/src/told.rs`<br>`crates/reims-vgpu/src/lib.rs`<br>`docs/api.md` | +648 / −64 |
| `0005-A-command-buffer-is-not-held-for-an-event-wait-alrea.patch` | A command buffer is not held for an event wait already reached | `crates/reims-vgpu/src/graphics/decode/cmdbuf.rs` | +23 / −3 |
| `0006-Android-the-compile-helper-is-found-under-a-library-.patch` | Android: the compile helper is found under a library's name too | `crates/reims-vgpu-vulkan/src/rt_platform/stage.rs` | +5 / −0 |
| `0007-bundle-on-iOS-the-device-is-an-A15-s-to-the-system-s.patch` | bundle: on iOS the device is an A15's to the system's frameworks | `guest/bundle/src/RgfxFeatureProfile.hpp`<br>`guest/bundle/src/RgfxMetalDevice.mm` | +52 / −3 |
| `0008-bundle-textures-laid-out-and-made-over-bytes-in-the-.patch` | bundle: textures laid out and made over bytes in the GPU's own layout | `guest/bundle/src/RgfxMetalDevice+Resources.mm`<br>`guest/bundle/src/RgfxMetalDevice.mm`<br>`guest/bundle/src/RgfxTexture.h`<br>`guest/bundle/src/RgfxTexture.mm`<br>`guest/bundle/tests/protocol_members.txt` | +303 / −5 |
| `0009-bundle-a-texture-over-a-surface-turned-for-a-landsca.patch` | bundle: a texture over a surface turned for a landscape display (sample landscape backdrops from the rotated framebuffer, iDroid `#976`) | `guest/bundle/src/RgfxCommandObjects.mm`<br>`guest/bundle/src/RgfxMetalDevice+Resources.mm`<br>`guest/bundle/src/RgfxRotatedSurface.h`<br>`guest/bundle/src/RgfxRotatedSurface.mm`<br>`guest/bundle/src/RgfxTexture.h`<br>`guest/bundle/src/RgfxTexture.mm` | +359 / −12 |
| `0010-The-window-s-draw-says-which-display-image-it-read-f.patch` | The window's draw says which display image it read, for its early release | `crates/reims-vgpu-graphics/src/device.rs`<br>`crates/reims-vgpu/src/graphics.rs`<br>`crates/reims-vgpu/src/graphics/rt_window.rs` | +142 / −6 |
| `0011-A-Mac-without-Xcode-s-Metal-toolchain-builds-from-th.patch` | A Mac without Xcode's Metal toolchain builds from the committed metallibs | `crates/reims-vgpu-vulkan/build.rs` | +77 / −2 |
| `0012-A-two-plane-YCbCr-texture-s-planes-are-no-shader-s-t.patch` | A two-plane YCbCr texture's planes are no shader's to write | `crates/reims-vgpu-vulkan/src/rt_platform/texture.rs` | +20 / −2 |
| `0013-A-device-the-runtime-does-not-open-says-why-on-stder.patch` | A device the runtime does not open says why on stderr | `crates/reims-vgpu-vulkan/src/rt_platform/device.rs` | +1 / −0 |
| `0014-Android-the-display-s-window-can-be-replaced-while-i.patch` | Android: the display's window can be replaced while it draws | `crates/reims-vgpu-c/include/reims_vgpu.h`<br>`crates/reims-vgpu-c/src/window.rs`<br>`crates/reims-vgpu-window/src/lib.rs`<br>`crates/reims-vgpu-window/src/native.rs`<br>`crates/reims-vgpu-window/src/native/android.rs`<br>`crates/reims-vgpu/src/lib.rs` | +112 / −13 |
| `0015-rt-YCBCR8_420_2P-500-over-a-surface-s-two-planes.patch` | rt: YCBCR8_420_2P (500) over a surface's two planes | `crates/reims-vgpu-vulkan/src/rt_platform/buffer.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/unbuilt.rs` | +30 / −26 |
| `0016-Declare-escaped-non-coherent-host-pointer-imports-to.patch` | Declare escaped non-coherent host-pointer imports to rt for Coherence | `crates/reims-vgpu-vulkan/src/core/platform/resource.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/buffer.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/command.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/copied.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/heap.rs`<br>`crates/reims-vgpu/src/graphics/decode/mod.rs` | +282 / −37 |
| `0017-No-process-s-compiles-take-the-pool-s-last-thread.patch` | No process's compiles take the pool's last thread | `crates/reims-vgpu/src/graphics/compile.rs` | +200 / −26 |
| `0018-Android-defer-compute-pipeline-Vulkan-creation-to-fi.patch` | Android: defer compute pipeline Vulkan creation to first dispatch | `crates/reims-vgpu-vulkan/src/rt_platform/pipeline.rs` | +34 / −4 |
| `0019-A-buffer-bound-to-a-slot-an-index-buffer-and-a-textu.patch` | A buffer bound to a slot, an index buffer and a texture over a buffer sync their own bytes | `crates/reims-vgpu-vulkan/src/rt_platform/command.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/copied.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/texture.rs` | +85 / −20 |
| `0020-A-copy-s-syncs-announce-their-writes-to-rt-so-a-text.patch` | A copy's syncs announce their writes to rt, so a texture over it copies in after one alone | `crates/reims-vgpu-vulkan/src/rt_platform/buffer.rs`<br>`crates/reims-vgpu-vulkan/src/rt_platform/copied.rs` | +123 / −5 |

## metal2vulkan

| Patch file | Purpose | Files touched | Lines (+/−) |
| --- | --- | --- | ---: |
| `0001-Qualcomm-a-fill-the-driver-skips-is-recorded-as-an-u.patch` | Qualcomm: a fill the driver skips is recorded as an update | `crates/metal2vulkan-runtime/src/blit.rs`<br>`crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/fill.rs`<br>`crates/metal2vulkan-runtime/src/submit.rs`<br>`crates/metal2vulkan-runtime/src/tests/memory.rs` | +95 / −8 |
| `0002-Android-a-driver-s-pipeline-compile-that-faults-fail.patch` | Android: a driver's pipeline compile that faults fails the pipeline alone | `crates/metal2vulkan-runtime/src/driver_guard.rs`<br>`crates/metal2vulkan-runtime/src/lib.rs`<br>`crates/metal2vulkan-runtime/src/pipeline.rs` | +188 / −1 |
| `0003-A-pipeline-the-driver-does-not-make-is-described-M2V.patch` | A pipeline the driver does not make is described; M2V_DUMP_SPIRV keeps the modules | `crates/metal2vulkan-runtime/src/render.rs` | +34 / −2 |
| `0004-A-colour-the-pass-does-not-load-begins-cleared.patch` | A colour the pass does not load begins cleared | `crates/metal2vulkan-runtime/src/pass.rs` | +14 / −0 |
| `0005-In-place-reads-in-primitive-order-VK_EXT_rasterizati.patch` | In-place reads in primitive order: VK_EXT_rasterization_order_attachment_access | `crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_pass.rs` | +72 / −0 |
| `0006-The-rendering-s-first-in-place-read-pays-the-load-to.patch` | The rendering's first in-place read pays the load-to-read barrier | `crates/metal2vulkan-runtime/src/render_encoder.rs` | +4 / −1 |
| `0007-Own-inputs-a-single-sample-pass-of-several-colours-l.patch` | Own inputs: a single-sample pass of several colours loads in a subpass of its own | `crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_pass.rs`<br>`crates/metal2vulkan-runtime/src/tests/render_pass.rs` | +110 / −16 |
| `0008-BGR10_XR-blends-through-its-first-output-s-alpha-whe.patch` | BGR10_XR blends through its first output's alpha where dual-source cannot | `crates/metal2vulkan/src/cache/codec.rs`<br>`crates/metal2vulkan/src/lower/stage_io/extended_unorm_color.rs`<br>`crates/metal2vulkan/src/pipeline/color_writes.rs`<br>`crates/metal2vulkan/src/pipeline/compile.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend/tests.rs`<br>`crates/metal2vulkan/src/pipeline/link/graphics.rs`<br>`crates/metal2vulkan/src/pipeline/lower_inputs.rs`<br>`crates/metal2vulkan/src/pipeline/testing.rs`<br>`crates/metal2vulkan/src/tests/engine_fragment.rs` | +210 / −21 |
| `0009-An-extended-range-colour-the-pass-does-not-load-clea.patch` | An extended-range colour the pass does not load clears to Metal's zero | `crates/metal2vulkan-runtime/src/pass.rs` | +8 / −0 |
| `0010-RGB10A8_2P_XR10-s-alpha-plane-is-fetched-through-an-.patch` | RGB10A8_2P_XR10's alpha plane is fetched through an input attachment | `crates/metal2vulkan-runtime/src/pass.rs`<br>`crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/render_pass.rs`<br>`crates/metal2vulkan-runtime/src/tests/indirect.rs`<br>`crates/metal2vulkan-runtime/src/tests/render_pass.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan/src/lower/fragment/color.rs`<br>`crates/metal2vulkan/src/pipeline/color_writes.rs`<br>`crates/metal2vulkan/src/tests/engine_fragment.rs` | +278 / −64 |
| `0011-The-pipeline-cache-is-written-where-it-grew-by-a-qua.patch` | The pipeline cache is written where it grew by a quarter | `crates/metal2vulkan-runtime/src/cache.rs` | +21 / −8 |
| `0012-A-device-that-does-not-calibrate-its-clock-is-above-.patch` | A device that does not calibrate its clock is above the floor, untimed | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/times.rs`<br>`crates/metal2vulkan-validation/profiles/runtime-floor.json` | +63 / −58 |
| `0013-Without-rasterization-order-a-draw-that-fetches-in-p.patch` | Without rasterization order, a draw that fetches in place is issued a triangle at a time | `crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/tests/fetch.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/indirect.rs`<br>`crates/metal2vulkan-runtime/src/visibility.rs` | +256 / −6 |
| `0014-BGR10_XR-blends-through-its-first-output-s-alpha-in-.patch` | BGR10_XR blends through its first output's alpha in any pass of several colours | `crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend/tests.rs` | +17 / −3 |
| `0015-The-two-subpass-own-inputs-form-is-Qualcomm-s-driver.patch` | The two-subpass own inputs form is Qualcomm's driver's alone | `crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/render_pass.rs` | +5 / −1 |
| `0016-With-rasterization-order-only-the-first-in-place-rea.patch` | With rasterization order, only the first in-place read pays a barrier | `crates/metal2vulkan-runtime/src/render_encoder.rs` | +23 / −6 |
| `0017-Five-features-leave-the-floor-ARM-s-Mali-G715-and-Ma.patch` | Five features leave the floor: ARM's Mali-G715 and Mali-G2 Ultra NX are above it | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/tests/copy_over.rs`<br>`crates/metal2vulkan-runtime/src/tests/device.rs`<br>`crates/metal2vulkan-runtime/src/tests/draw.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/indirect.rs`<br>`crates/metal2vulkan-runtime/src/tests/layered.rs`<br>`crates/metal2vulkan-runtime/src/tests/narrow.rs`<br>`crates/metal2vulkan-runtime/src/tests/nil_slots.rs`<br>`crates/metal2vulkan-runtime/src/tests/opengl_mode.rs`<br>`crates/metal2vulkan-runtime/src/tests/patch.rs`<br>`crates/metal2vulkan-runtime/src/tests/resolve.rs`<br>`crates/metal2vulkan-runtime/src/tests/srgb_twin.rs`<br>`crates/metal2vulkan-runtime/src/tests/viewports.rs`<br>`crates/metal2vulkan-runtime/src/tests/visibility.rs`<br>`crates/metal2vulkan-validation/profiles/runtime-floor.json`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/opened_chains.txt`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/tests.rs`<br>`crates/metal2vulkan-validation/src/coverage/tests.rs`<br>`crates/metal2vulkan/src/device/tests/description.rs`<br>`crates/metal2vulkan/src/device/tests/profile.rs`<br>`crates/metal2vulkan/src/pipeline/compile/tests.rs`<br>`crates/metal2vulkan/src/pipeline/facts.rs`<br>`crates/metal2vulkan/src/pipeline/lower_inputs.rs`<br>`crates/metal2vulkan/src/tests/engine_depth_range_fold.rs`<br>`crates/metal2vulkan/src/tests/engine_identity_spill.rs`<br>`crates/metal2vulkan/src/tests/engine_simd_partly_live.rs`<br>`crates/metal2vulkan/src/tests/engine_stage_io.rs`<br>`crates/metal2vulkan/src/tests/engine_stage_io_tail.rs`<br>`crates/metal2vulkan/tests/golden_hashes.tsv`<br>`crates/metal2vulkan/tests/public_fixture_expectations_engine.tsv`<br>`scripts/regen-device-profiles/regen_device_profiles.py` | +1319 / −666 |
| `0018-A-two-plane-YCbCr-texture-declared-written-or-render.patch` | A two-plane YCbCr texture declared written or rendered beside ShaderRead is sampled | `crates/metal2vulkan-runtime/src/texture.rs` | +29 / −10 |
| `0019-A-small-floor-for-a-guest-that-draws-with-less-M2V_S.patch` | A small floor for a guest that draws with less (M2V_SMALL_FLOOR) | `crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/one_path.rs` | +77 / −1 |
| `0020-Uncovered-RGB10A8_2P_XR10-and-BGR10_XR-blends-are-lo.patch` | Uncovered RGB10A8_2P_XR10 and BGR10_XR blends are lowered in the fragment shader | `crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/fragment/fetch.rs`<br>`crates/metal2vulkan/src/lower/stage_io/extended_unorm_color.rs`<br>`crates/metal2vulkan/src/lower/stage_io/mod.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend.rs`<br>`crates/metal2vulkan/src/pipeline/link.rs`<br>`crates/metal2vulkan/src/pipeline/link/graphics.rs`<br>`crates/metal2vulkan/src/tests/engine_extended_range/targets.rs` | +709 / −42 |
| `0021-BGRA8Unorm-storage-through-an-RGBA8-view-where-the-d.patch` | BGRA8Unorm storage through an RGBA8 view, where the device stores no BGRA8 | `crates/metal2vulkan-runtime/src/encoder.rs`<br>`crates/metal2vulkan-runtime/src/kernel_map.rs`<br>`crates/metal2vulkan-runtime/src/pipeline.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan/src/lower/texture/mod.rs`<br>`crates/metal2vulkan/src/lower/texture/slot.rs`<br>`crates/metal2vulkan/src/pipeline/api_tests.rs`<br>`crates/metal2vulkan/src/pipeline/compile/key.rs`<br>`crates/metal2vulkan/src/pipeline/compile/tests.rs`<br>`crates/metal2vulkan/src/pipeline/lower_inputs.rs`<br>`crates/metal2vulkan/src/tests/engine_rgbx_storage.rs` | +464 / −32 |
| `0022-A-single-sample-R32Float-colour-that-cannot-blend-ad.patch` | A single-sample R32Float colour that cannot blend adds through an ordered attachment read | `crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/opened_chains.txt`<br>`crates/metal2vulkan/src/cache/codec.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/device/enables.rs`<br>`crates/metal2vulkan/src/device/tests/enables.rs`<br>`crates/metal2vulkan/src/error/mod.rs`<br>`crates/metal2vulkan/src/lower/stage_io/color_write.rs`<br>`crates/metal2vulkan/src/lower/stage_io/plan.rs`<br>`crates/metal2vulkan/src/pipeline/color_writes.rs`<br>`crates/metal2vulkan/src/pipeline/compile.rs`<br>`crates/metal2vulkan/src/pipeline/link/graphics.rs`<br>`crates/metal2vulkan/src/pipeline/lower_inputs.rs`<br>`crates/metal2vulkan/src/tests/engine_extended_range/targets.rs` | +204 / −24 |
| `0023-shaderOutputViewportIndex-leaves-the-floor-PowerVR-s.patch` | shaderOutputViewportIndex leaves the floor: PowerVR's C-Series is above it | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/viewports.rs`<br>`crates/metal2vulkan-validation/profiles/runtime-floor.json`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/opened_chains.txt`<br>`crates/metal2vulkan/src/pipeline/testing.rs`<br>`crates/metal2vulkan/src/tests/engine_stage_io_tail.rs`<br>`crates/metal2vulkan/src/tests/engine_target_indices.rs`<br>`crates/metal2vulkan/tests/golden_hashes.tsv`<br>`scripts/regen-device-profiles/regen_device_profiles.py` | +174 / −65 |
| `0024-R10Unorm_PACKED-and-RG10Unorm_PACKED-compile-pass-re.patch` | R10Unorm_PACKED and RG10Unorm_PACKED compile pass-refused render pipelines | `crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/metal/format/mod.rs`<br>`crates/metal2vulkan/src/metal/format/tests.rs`<br>`crates/metal2vulkan/src/pipeline/color_writes.rs`<br>`crates/metal2vulkan/src/pipeline/link/graphics.rs`<br>`crates/metal2vulkan/src/pipeline/link/tests/render.rs` | +128 / −20 |
| `0025-YCBCR8_420_2P-is-held-as-its-R8Unorm-and-RG8Unorm-pl.patch` | YCBCR8_420_2P is held as its R8Unorm and RG8Unorm planes | `crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/texture/planes.rs`<br>`crates/metal2vulkan/src/metal/format/planes.rs`<br>`crates/metal2vulkan/src/metal/resource_word.rs`<br>`crates/metal2vulkan/tests/resource_words.tsv` | +26 / −9 |
| `0026-A-kernel-s-volatile-images-take-the-Vulkan-memory-mo.patch` | A kernel's volatile images take the Vulkan memory model where the device has it | `crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/sync/memory_model.rs`<br>`crates/metal2vulkan/src/lower/texture/slot.rs`<br>`crates/metal2vulkan/src/tests/engine_atomics.rs`<br>`crates/metal2vulkan/src/tests/engine_handles.rs`<br>`crates/metal2vulkan/tests/golden_hashes.tsv` | +107 / −45 |
| `0027-A-compressed-texture-takes-no-attachment-usage-and-a.patch` | A compressed texture takes no attachment usage, and a pass refuses one | `crates/metal2vulkan-runtime/src/error.rs`<br>`crates/metal2vulkan-runtime/src/pass.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/metal/format/mod.rs` | +22 / −7 |
| `0028-Guard-unowned-texture-descriptors-when-the-device-la.patch` | Guard unowned texture descriptors when the device lacks native nulls | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/arrays.rs`<br>`crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/pipeline.rs`<br>`crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/submit.rs`<br>`crates/metal2vulkan-runtime/src/tests/arrays.rs`<br>`crates/metal2vulkan-runtime/src/tests/draw.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/null_descriptor.rs`<br>`crates/metal2vulkan-runtime/src/tests/translate.rs`<br>`crates/metal2vulkan-validation/profiles/runtime-floor.json`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/opened_chains.txt`<br>`crates/metal2vulkan/src/cache/codec.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/device/profile.rs`<br>`crates/metal2vulkan/src/lower/fragment/mod.rs`<br>`crates/metal2vulkan/src/lower/sampler/emit.rs`<br>`crates/metal2vulkan/src/lower/sampler/extended.rs`<br>`crates/metal2vulkan/src/lower/sampler/select.rs`<br>`crates/metal2vulkan/src/lower/sampler/shared.rs`<br>`crates/metal2vulkan/src/lower/simd/mod.rs`<br>`crates/metal2vulkan/src/lower/texture/atomic.rs`<br>`crates/metal2vulkan/src/lower/texture/emit.rs`<br>`crates/metal2vulkan/src/lower/texture/mod.rs`<br>`crates/metal2vulkan/src/lower/texture/planes.rs`<br>`crates/metal2vulkan/src/lower/texture/slot.rs`<br>`crates/metal2vulkan/src/lower/texture/words.rs`<br>`crates/metal2vulkan/src/pipeline/link.rs`<br>`crates/metal2vulkan/src/pipeline/link/contract.rs`<br>`crates/metal2vulkan/src/pipeline/link/tests.rs`<br>`crates/metal2vulkan/src/pipeline/mod.rs`<br>`crates/metal2vulkan/src/pipeline/sym.rs`<br>`crates/metal2vulkan/src/spirv/interp/sched.rs`<br>`crates/metal2vulkan/src/spirv/requirements/own_pixel.rs`<br>`crates/metal2vulkan/src/spirv/requirements/own_pixel/tests.rs`<br>`crates/metal2vulkan/src/tests/engine_bicubic.rs`<br>`crates/metal2vulkan/src/tests/engine_fragment.rs`<br>`crates/metal2vulkan/src/tests/engine_handles.rs`<br>`crates/metal2vulkan/src/tests/engine_heap_texel_buffers.rs`<br>`crates/metal2vulkan/src/tests/engine_identity.rs`<br>`crates/metal2vulkan/tests/api_signatures.tsv`<br>`crates/metal2vulkan/tests/api_surface.rs`<br>`scripts/regen-device-profiles/regen_device_profiles.py` | +2232 / −238 |
| `0029-Allow-non-coherent-host-pointer-imports-on-aarch64-A.patch` | Allow non-coherent host-pointer imports on aarch64 Android Mali via Coherence | `crates/metal2vulkan-runtime/src/block.rs`<br>`crates/metal2vulkan-runtime/src/buffer.rs`<br>`crates/metal2vulkan-runtime/src/coherence.rs`<br>`crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/import.rs`<br>`crates/metal2vulkan-runtime/src/memory.rs`<br>`crates/metal2vulkan-runtime/src/tests/coherence.rs`<br>`crates/metal2vulkan-runtime/src/tests/host_in_place.rs`<br>`crates/metal2vulkan-runtime/src/tests/import.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs` | +647 / −55 |
| `0030-A-Shared-block-whose-host-writes-are-announced-copie.patch` | A Shared block whose host writes are announced copies its textures in only after one | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/buffer.rs`<br>`crates/metal2vulkan-runtime/src/error.rs`<br>`crates/metal2vulkan-runtime/src/error/basis.rs`<br>`crates/metal2vulkan-runtime/src/export.rs`<br>`crates/metal2vulkan-runtime/src/memory.rs`<br>`crates/metal2vulkan-runtime/src/submit.rs`<br>`crates/metal2vulkan-runtime/src/tests/announced_overs.rs`<br>`crates/metal2vulkan-runtime/src/tests/mod.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan/src/cache/mod.rs` | +284 / −9 |
| `0031-Coherent-in-place-color-reads-via-VK_EXT_shader_tile.patch` | Coherent in-place color reads via VK_EXT_shader_tile_image | `crates/metal2vulkan-runtime/src/device.rs`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/render.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/tests/feature_enables.rs`<br>`crates/metal2vulkan-runtime/src/tests/fetch.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables.rs`<br>`crates/metal2vulkan/src/ash_interop/query.rs`<br>`crates/metal2vulkan/src/cache/codec.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/device/enables.rs`<br>`crates/metal2vulkan/src/device/khronos.rs`<br>`crates/metal2vulkan/src/device/requirements.rs`<br>`crates/metal2vulkan/src/lower/fragment/color.rs`<br>`crates/metal2vulkan/src/lower/fragment/input.rs`<br>`crates/metal2vulkan/src/lower/fragment/mod.rs`<br>`crates/metal2vulkan/src/lower/sampler/mod.rs`<br>`crates/metal2vulkan/src/lower/texture/emit.rs`<br>`crates/metal2vulkan/src/lower/texture/mod.rs`<br>`crates/metal2vulkan/src/pipeline/api_tests.rs`<br>`crates/metal2vulkan/src/pipeline/compile.rs`<br>`crates/metal2vulkan/src/pipeline/compile/key.rs`<br>`crates/metal2vulkan/src/pipeline/compile/stage_bound.rs`<br>`crates/metal2vulkan/src/pipeline/compile/tests.rs`<br>`crates/metal2vulkan/src/pipeline/link/contract.rs`<br>`crates/metal2vulkan/src/pipeline/lower_inputs.rs`<br>`crates/metal2vulkan/src/spirv/builder/module.rs`<br>`crates/metal2vulkan/src/spirv/builder/ops/atomic.rs`<br>`crates/metal2vulkan/src/spirv/builder/ops/image.rs`<br>`crates/metal2vulkan/src/spirv/interp/eval.rs`<br>`crates/metal2vulkan/src/spirv/interp/image.rs`<br>`crates/metal2vulkan/src/spirv/ir/module.rs`<br>`crates/metal2vulkan/src/spirv/ir/types.rs`<br>`crates/metal2vulkan/src/spirv/requirements/mod.rs`<br>`crates/metal2vulkan/src/spirv/serialize/mod.rs`<br>`crates/metal2vulkan/src/spirv/serialize/non_writable.rs`<br>`crates/metal2vulkan/src/spirv/verify/effects.rs`<br>`crates/metal2vulkan/src/spv.rs`<br>`crates/metal2vulkan/src/tests/engine_fragment.rs`<br>`scripts/regen-spirv-grammar/items.txt` | +459 / −65 |
| `0032-Translator-a-fetch-read-through-a-tile-image-notes-i.patch` | Translator: a fetch read through a tile image notes its value undefined in helpers | `crates/metal2vulkan-conformance/src/degradation.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan-validation/src/observation_contract/comparison.rs`<br>`crates/metal2vulkan-validation/src/observation_contract/comparison/tests.rs`<br>`crates/metal2vulkan-validation/src/observation_contract/words.rs`<br>`crates/metal2vulkan/src/cache/codec.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/fragment/color.rs`<br>`crates/metal2vulkan/src/pipeline/artifact.rs`<br>`crates/metal2vulkan/src/tests/engine_fragment.rs`<br>`crates/metal2vulkan/tests/api_signatures.tsv`<br>`crates/metal2vulkan/tests/golden_hashes.tsv`<br>`docs/API.md` | +1358 / −1294 |
| `0033-Blend-two-plane-XR10-masks-without-ordered-attachmen.patch` | Blend two-plane XR10 masks without ordered attachment reads | `crates/metal2vulkan-runtime/src/tests/two_plane_targets.rs`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/stage_io/extended_unorm_color.rs`<br>`crates/metal2vulkan/src/pipeline/extended_blend.rs`<br>`crates/metal2vulkan/src/tests/engine_extended_range/targets.rs`<br>`docs/API.md` | +120 / −22 |
| `0034-logicOp-and-dualSrcBlend-leave-the-floor.patch` | logicOp and dualSrcBlend leave the floor | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/floor.rs`<br>`crates/metal2vulkan-runtime/src/tests/floor.rs`<br>`crates/metal2vulkan-validation/profiles/runtime-floor.json`<br>`crates/metal2vulkan-validation/src/candidate/platform/enables/opened_chains.txt`<br>`crates/metal2vulkan/src/tests/engine_extended_range/blended_pipelines.rs`<br>`crates/metal2vulkan/tests/golden_hashes.tsv`<br>`crates/metal2vulkan/tests/public_fixture_expectations_engine.tsv`<br>`scripts/regen-device-profiles/regen_device_profiles.py` | +118 / −64 |
| `0035-Runtime-render-into-RGB8_444_2P-two-plane-textures-v.patch` | Runtime: render into RGB8_444_2P two-plane textures via RGBA32Float backing target | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/error.rs`<br>`crates/metal2vulkan-runtime/src/over.rs`<br>`crates/metal2vulkan-runtime/src/own.rs`<br>`crates/metal2vulkan-runtime/src/pass.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/tests/real_size_renders.rs`<br>`crates/metal2vulkan-runtime/src/tests/ycbcr_planes.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan/src/metal/format/mod.rs`<br>`crates/metal2vulkan/src/pipeline/mod.rs`<br>`crates/metal2vulkan/src/pipeline/own.rs`<br>`crates/metal2vulkan/src/pipeline/own/samples.rs`<br>`crates/metal2vulkan/tests/api_signatures.tsv`<br>`crates/metal2vulkan/tests/api_surface.rs` | +903 / −55 |
| `0036-Render-into-RGB8_420_2P-two-plane-textures-through-t.patch` | Render into RGB8_420_2P two-plane textures through their image of floats | `crates/metal2vulkan-runtime/README.md`<br>`crates/metal2vulkan-runtime/src/error.rs`<br>`crates/metal2vulkan-runtime/src/over.rs`<br>`crates/metal2vulkan-runtime/src/own.rs`<br>`crates/metal2vulkan-runtime/src/pass.rs`<br>`crates/metal2vulkan-runtime/src/render_encoder.rs`<br>`crates/metal2vulkan-runtime/src/tests/ycbcr_planes.rs`<br>`crates/metal2vulkan-runtime/src/texture.rs`<br>`crates/metal2vulkan-validation/runtime-sources.sha256`<br>`crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/pipeline/own.rs`<br>`crates/metal2vulkan/src/pipeline/own/samples.rs` | +546 / −73 |
| `0037-Own-inputs-use-two-subpasses-for-single-colour-passe.patch` | Own inputs: use two subpasses for single-colour passes on Qualcomm proprietary driver too (iDroid `#890`) | `crates/metal2vulkan-runtime/src/render_pass.rs`<br>`crates/metal2vulkan-runtime/src/tests/render_pass.rs` | +9 / −5 |
| `0038-An-unsigned-integer-narrower-than-its-container-conv.patch` | An unsigned integer narrower than its container converts to float as signed (Adreno 750 u8/u16 float comparisons, iDroid `#957`) | `crates/metal2vulkan/src/cache/mod.rs`<br>`crates/metal2vulkan/src/lower/arith/ops.rs`<br>`crates/metal2vulkan/src/lower/arith/tests.rs` | +54 / −2 |

## libadrenotools

| Patch file | Purpose | Files touched | Lines (+/−) |
| --- | --- | --- | ---: |
| None | No iDroid patch series | — | 0/0 |

## mesa

| Patch file | Purpose | Files touched | Lines (+/−) |
| --- | --- | --- | ---: |
| None | No iDroid patch series | — | 0/0 |

OneiOS's overlays (`runtime/ikernel-gpuhost/patches/mesa/`, applied by `oneios-tool build ikernel gpu` after iDroid's
series with `git am`; their bytes are in the source stamp, so a change re-prepares Mesa). They are the hosted
runtime's Adreno 750 Turnip fixes (`userland/metal/turnip-*.patch`) ported to Mesa `fe24cba`; the hosted runtime
fixed its Control Center and Liquid Glass open/close glitches with them (`0cc96d48`):

| Patch file | Hosted origin | Purpose |
| --- | --- | --- |
| `0001-turnip-a750-sysmem-prim-mode.patch` | `turnip-a750-sysmem-prim-mode.patch` | `FLUSH_PER_OVERLAP` for dynamic feedback and input-attachment draws on non-raster-order pipelines |
| `0002-turnip-dynamic-feedback-gmem.patch` | `turnip-dynamic-feedback-gmem.patch` | a feedback loop re-dirtied at each pass begin (a split pass stays in sysmem), UCHE invalidate and blit-cache clean before feedback reads on dynamic rendering, GMEM off whenever `feedback_loops != 0`, the pass's pending flushes kept at `vkCmdEndRendering` |
| `0003-turnip-a750-sysmem-clear-coherency.patch` | `turnip-a750-sysmem-clear-coherency.patch` | CCU flush before `BLIT_EVENT_CLEAR` in sysmem, `FD_CCU_CLEAN_BLIT_CACHE` at the end of a sysmem pass that cleared or blitted |
| `0004-turnip-gmem-mutable-swap.patch` | `turnip-gmem-mutable-swap.patch` (KGSL hunks) | no double R/B swap of BGRA8 when a frame mixes GMEM and sysmem passes, no swapped clear colour, exact-texel loads and stores of unpadded linear surfaces, GMEM for memoryless attachments |

Check: `cargo test -p oneios-tool turnip_overlays` (names, markers, `git apply --numstat`); the series applies with
`git am` on `fe24cba` (2026-12-13).

## How iDroid applies and builds them

Run `scripts/gpu-sources.sh` to prepare sibling checkouts in `work/src` (override with `IDROID_GPU_SRC`). It checks out each pin on branch `idroid` and initializes submodules. For reims-vgpu it first runs `prepare.sh` and commits the mechanical changes extending Linux target conditions to Android. It records the prepared HEAD in `refs/idroid/base`, then applies numbered patches in order with `git am -q -3 --keep-cr --committer-date-is-author-date --whitespace=nowarn`. The sibling directory name `metal2vulkan` is required by the Cargo path overrides. `scripts/gpu-sources.sh save` exports commits after the base as patches.

`scripts/build-gpu.sh` defaults to `lib bundle host`. Optional targets are `record` and `driver`. Outputs go under `build/gpu`. The default NDK version is `29.0.14206865` (override its path with `ANDROID_NDK`). The library and host use the Android API 33 AArch64 Clang drivers and LLVM archiver. Linux uses committed metallibs. On macOS, `RVG_COMMITTED_METALLIBS=1` selects them explicitly.

**Library.** From reims-vgpu, using its pinned Rust toolchain, the script builds the shared library and compile helper with these options.

```sh
T=aarch64-linux-android
cargo rustc --release --target $T -p reims-vgpu-c --lib --crate-type cdylib \
    --no-default-features --features vulkan -- -C link-arg=-Wl,-soname,libreims_vgpu.so
cargo build --release --target $T -p reims-vgpu-c -p reims-vgpu-vulkan \
    --no-default-features --features reims-vgpu-c/vulkan --bin reims-vgpu-compile
```

**Bundles.** The iPhone build selects the iPhoneOS SDK with `-arch arm64e -miphoneos-version-min=$MIN -std=c++17 -Os` and uses ARC for Objective-C++. Defaults are `IOS_MIN=27.0` and `JOBS=10`. It links with `-Wl,-objc_stubs_small -bundle -undefined dynamic_lookup` against Metal, Foundation, IOKit, IOSurface and the IOGPU stub. The watch bundle relinks the objects with the watch compatibility object and sets the platform using `vtool -set-build-version watchos` with `${WATCHOS_MIN:-27.0}` for both minimum and SDK. Both bundles are ad hoc signed. The macOS bundle uses `make -C "$SRC" -j"$JOBS" BUILD="$M/build" PACKAGE_ARCHS="arm64e arm64" package`.

**Host and recorder.** The host uses `-std=c++17 -O2 -g -Wall -Wextra -Werror -Wno-unused-parameter`, links `-lreims_vgpu -lmediandk -lnativewindow -landroid -static-libstdc++`, and sets its runpath to `$ORIGIN/../lib:$ORIGIN`. The recorder uses `-std=c11 -O2 -Wall -Wextra -Werror`, links `-lreims_vgpu`, and sets its runpath to `$ORIGIN/../lib`.

**Optional driver.** libadrenotools uses `-G Ninja -DCMAKE_BUILD_TYPE=Release -DCMAKE_TOOLCHAIN_FILE="$NDK/build/cmake/android.toolchain.cmake" -DANDROID_ABI=arm64-v8a -DANDROID_PLATFORM=android-29`. The script stages four hook libraries and the Vulkan shim. For Turnip it generates an Android AArch64 cross file and runs the following commands, skipping setup for an existing build directory. Alternatively, `TURNIP=FILE` and `TURNIP_NOTICES=FILE` supply a prebuilt driver and its notices.

```sh
meson setup "$M/build" "$GPU_SRC/mesa" \
        --cross-file "$M/cross.txt" -Dbuildtype=release -Db_ndebug=true -Dplatforms=android \
        -Dplatform-sdk-version=33 -Dandroid-stub=true -Dandroid-libbacktrace=disabled \
        -Dgallium-drivers= -Dvideo-codecs= -Dvulkan-drivers=freedreno -Dfreedreno-kmds=kgsl \
        -Degl=disabled -Dzstd=disabled -Dandroid-strict=false
meson configure "$M/build" -Dandroid-strict=false
ninja -C "$M/build" src/freedreno/vulkan/libvulkan_freedreno.so
```
