# Turnip shader scratch memory and cache lookups

## Evidence

In the December 15 report on runtime 0.1.92, a graphics pipeline first
reported `metal2vulkan-degrade-function-storage-assumed` at 21241.450.
Three `CollectionsPoster` processes requested display information within
14 ms. By 21248.157 iKernel was shedding processes with 1026184 KiB
available. Three calls to `vkCreateGraphicsPipelines` ended with signals
6, 11 and 6 at 21249.696–697. The GPU host reported allocation failures
and exited with signal 6.

[Report #326](https://github.com/akshaynexus/OneiOS/issues/326) also
logged that storage note before shedding processes. Its GPU host ended with
signal 9. The note identifies a vertex or fragment function whose translator
estimated more than 16 KiB of private storage per invocation. Optimizations
and register spills can change the actual scratch requirement. Neither
report identifies the shader, its final allocation or the cause of each
driver signal.

## Concurrent graphics compilation

A memory sample can show room to each of three workers before any has
allocated its working set. Reims also cannot defer a required first draw
through its speculative finish check. [Reims overlay 0021](../../runtime/ikernel-gpuhost/patches/reims-vgpu/0021-coordinate-android-turnip-large-render-compiles.patch)
enables a per-device check in [Metal overlay 0017](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0017-coordinate-large-cold-turnip-render-compiles.patch)
for Android Turnip. It covers graphics stages above the translator's
private storage floor or its existing inlined kernel weight bound.
These criteria estimate risk. They do not measure resident memory.

When one large graphics compile is active, another large request tries
the Vulkan pipeline cache with compilation forbidden. A hit completes
immediately. Only a compile-required result waits and retries normally.
The first such collision logs `waiting for a large cold graphics compile`.
The waiter holds no pipeline cache lock. A recovered driver signal also
releases the slot. Whole pipelines and shader libraries use the same check.
Light work, linking, compute, GPU submissions and the number of workers
are unchanged. A cold first draw may wait longer for another large shader.

## Driver changes

[Mesa overlay 0009](../../runtime/ikernel-gpuhost/patches/mesa/0009-turnip-grow-private-scratch-safely.patch)
changes the private memory buffer shared by shaders of the same layout.
Turnip used to publish the new capacity and release the old buffer before
requesting its replacement. A failed allocation left later shader uploads
able to select a null or released buffer.

The cache now publishes the buffer and layout together after allocation.
An idle buffer can be released before growth. If another shader still uses
the buffer, a failed growth leaves its old capacity available. A failed
shader upload releases its variant data and suballocation through the
shader destructor. An interrupted multi-stage compile drops the references
it acquired, including those to previously cached stages.

For the first request above 16 KiB, Turnip uses the 512-byte stride required
by IR3. Small requests and further increases while a large buffer is still
shared use geometric growth to avoid retaining a buffer per size step.
The per-SP size remains aligned to 4 KiB and the per-wave doubling quirk
still applies. The driver checks the field widths in Mesa's
`src/freedreno/registers/adreno/a6xx.xml` and computes the total in 64 bits.
With six shader processors and 4096 fibers each, a 17000-byte request in
the host test takes a 17408-byte stride and requests 408 MiB, down from
768 MiB with a 32768-byte stride. Those numbers describe a synthetic
request. No allocation of that size was measured in the supplied log.

[Mesa overlay 0010](../../runtime/ikernel-gpuhost/patches/mesa/0010-turnip-release-partial-cache-probes.patch)
handles a graphics pipeline lookup with
`VK_PIPELINE_CREATE_FAIL_ON_PIPELINE_COMPILE_REQUIRED_BIT`. When a later
stage or retained NIR misses, the driver releases references to earlier
hits before returning `VK_PIPELINE_COMPILE_REQUIRED`. Successful lookups
and regular compiles retain their usual ownership.

## Reproduction and verification

Build from the pinned source without a prebuilt `TURNIP` override. The
[host test](../../runtime/ikernel-gpuhost/tests/turnip_scratch.cc) uses the
actual setup function and cache-only refusal branch from the prepared
driver, with simulated allocation failures and reference counts.

```sh
oneios-tool build ikernel gpu --gpu-parts sources,lib,driver
(cd out/ikernel-cache/gpu/src/metal2vulkan && cargo test --offline -p metal2vulkan-runtime --lib large_render_tests)
src=out/ikernel-cache/gpu/src/mesa/src/freedreno/vulkan
dest=$(mktemp -d)
sed -n '/^tu_setup_pvtmem(/,/^}/p' "$src/tu_shader.cc" > "$dest/tu_setup_pvtmem.inc"
sed -n '/^   if (!cache_hit) {$/,/^      }$/p' "$src/tu_pipeline.cc" > "$dest/tu_cache_probe.inc"
c++ -std=c++17 -Wall -Wextra -Werror -pedantic -fsanitize=undefined \
  -I"$dest" runtime/ikernel-gpuhost/tests/turnip_scratch.cc -o "$dest/test"
"$dest/test"
```

The old files failed the first allocation rollback assertion and, with
`"$dest/test" --probe`, the partial-hit reference check. Both passed with
the overlays applied. The test also checks shared and idle growth, retry,
zero scratch, layout separation, register limits, a total above 4 GiB and
ordinary cache hits. These are host checks. On hardware, repeat
Settings > Wallpaper with cold previews, check for successful presents, and compare
GPU host memory, guest jetsam, temperature and the return to One UI.
To isolate the driver changes, rebuild the pinned driver through overlay
0008 and keep the rest of the runtime identical. To remove the compile
coordination, omit Reims 0021 and Metal 0017 and rebuild the library
and compiler helper together.

### December 15 test on SM-S928B

The pinned Android builds included Metal 0017, Reims 0021 and Mesa
0009–0010. Both shared libraries exported the same symbols as 0.1.92.
The complete patched Metal runtime suite passed 323 tests with two
ignored. The three new cases cover shader selection, a warm hit and
real failure under contention, and three simultaneous cold requests
where the first returns a driver error.

With Earth Detail active on iOS 27.2.1 (24B156), both graphics caches
and three saved Mercury preview caches were parked. In Settings the
tester opened Wallpaper and tapped Add New Wallpaper about two seconds
later. GPU host delivery showed 16, 16 and 17 completions from three
Mercury clients at 443779.735, 443779.746 and 443779.786. Available
memory measured 5212, 5277 and 5552 MiB during entry and the next few
seconds. GPU host anonymous RSS was 194.9 and 194.7 MiB in the last
two samples. Neither the large-storage warning nor the wait message
appeared in this sequence. This exercises the original concurrent
preview path but does not prove the reported allocation burst is fixed.

After dimming and wake, Aegir submitted work again. At 443973.512 the
framebuffer reported 16293 successful GPU presents in 16293 attempts.
The session had no jetsam, GPU host abort or wallpaper pipeline refusal.
An unrelated camera compute pipeline was refused. The peak sampled
SoC and case temperatures were 96.5 °C and 44.0 °C. The S24 Ultra uses
the existing 5 s sensor cadence. One UI returned in place with SELinux
enforcing, then all three preview caches and both graphics caches were
restored. The reporting S25 Ultra still needs a cold-cache comparison.

## Shared render tables

The phone run above predates this change. A synthetic, dynamically
indexed vertex table reproduced the reported storage note on the pinned
iKernel Metal translator through overlay 0017. Reinterpreting the same
size of data as bytes instead hit the module constant limit. The logs do
not identify the failing shader. Writable private arrays can produce
the same note and still use the regular scratch path.

| Host input | Through 0017 | With 0018–0020 |
|---|---|---|
| 16 KiB typed table | 16 KiB private, no warning | Same |
| 32 KiB typed table | 32 KiB private, storage warning | 0 private bytes, no storage warning |
| 192 KiB typed table | 192 KiB private, storage warning | 0 private bytes, no storage warning |
| 192 KiB byte-addressed vertex table | Refused with `Identity(ConstantBlob)` | 300 SPIR-V words, 0 private bytes |

Private bytes are the translator's estimate. Driver RAM, temperature and
frame time still require device measurements. The bytes of the tables
remain in the cached pipeline and take space on the GPU.

Metal [0018](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0018-back-large-render-blobs-with-device-addresses.patch)
uses a bounds-checked device address for large constant blobs in vertex
and fragment stages. The linked pipeline holds the original bytes.
On [Metal2Vulkan 13d88d6e](https://github.com/steelbrain/metal2vulkan/commit/13d88d6e636b3b8052906604d8ec29a11eb212ec)
the patch raises the semantics version from 2477 to 2478 and the artifact
format from 633 to 634. The content digest covers the table even when two stages
emit identical shader code. An update can therefore trigger cold compiles.

[0019](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0019-bind-render-tables-for-the-pipeline-lifetime.patch)
uploads each stage's table in coherent GPU memory once per compiled
pipeline. The final vector is zero-padded. The shader checks against the
unpadded length. Submission retains the allocation until completion.
[0020](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0020-share-large-indexed-render-tables.patch)
routes dynamically indexed read-only arrays through that same path
when their total exceeds 16 KiB. The per-stage upload limit is 1 MiB.
Compute, thread-local writes and ordinary small constants keep their
existing storage rules.

### Reproduce on the host

Use LLVM's `llvm-as`, SPIRV-Tools and Mesa lavapipe. The last command
uses the local lavapipe ICD path and runs without the optional Vulkan
validation layer. The translator cases separately run `spirv-val`.

```sh
oneios-tool build ikernel gpu --gpu-parts sources,lib
cd out/ikernel-cache/gpu/src/metal2vulkan
ONEIOS_REQUIRE_RENDER_TEST_TOOLS=1 cargo test --offline -p metal2vulkan --test render_constants
cargo test --offline -p metal2vulkan-runtime --lib
VK_DRIVER_FILES=/usr/share/vulkan/icd.d/lvp_icd.json METAL2VULKAN_TEST_UNVALIDATED=1 \
  RUSTFLAGS='--cfg m2v_cpu_icd' cargo test --offline -p metal2vulkan-runtime --lib \
  every_device_draws_with_immutable_render_constants -- --nocapture
```

The five translator cases check exact table contents, cache round trips,
the 16 KiB and 1 MiB boundaries, two 12 KiB arrays sharing a 24 KiB
buffer and compute limits.
Metal 0021 updates the older device tests for the pinned test interfaces.
The draw in 0022 reads different tables in two pipelines, drops the caller's
handles before submission and compares every returned pixel. It passed on
lavapipe. [0023](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0023-address-aligned-render-constant-loads.patch)
fixes whole-word loads to read the word containing the requested bytes
instead of the table base. [0024](../../runtime/ikernel-gpuhost/patches/metal2vulkan/0024-use-narrow-render-table-loads.patch)
reads aligned byte and halfword entries directly where supported and pads
one zero vector after each table so a bounded out-of-range load needs only
an address selection. The Android library and compile helper built together. The
library retained all 33 exported symbols. No phone ran 0018–0024.

With the shared graphics overlays applied, 324 runtime tests passed
and two were ignored. Of 18 selected lavapipe checks, 17 passed.
The triangle check expected one barrier and counted three on both
the previous build and this build. Both used the test API corrections
in 0021.

The wider translator suite before the shared overlays passed 2,729
tests with 18 ignored and 11 failures. The same two-plane blend refusal,
51 differences across eight fixture tests and 674 changed golden cells
appeared through 0017. The remaining test counts relocations across the
whole process. It passed alone with one test thread. No reference data
or expected counts were changed.

For a device check, stage `libreims_vgpu.so` and `reims-vgpu-compile`
together. Repeat the cold Settings > Wallpaper > Add New Wallpaper
sequence with a saved demanding pair, then lock and wake. Check the
preview images, GPU completions, storage warnings, available memory,
jetsam, SoC and case readings, and the return to One UI. To roll back,
omit Metal overlays 0018–0024 and rebuild both artifacts from the same
revision. No guest image or thermal threshold change is required.
