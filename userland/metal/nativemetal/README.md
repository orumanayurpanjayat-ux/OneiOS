# NativeMetal (`UniXNU/NativeMetal`, `NativeAdrenoMetalV2`)

Standalone native **Metal -> Adreno 740/750** GPU runtime for hosted XNU (`xnuhost`), replacing
`metal2vulkan-rt` + Mesa Turnip as the default hosted Metal runtime (`--metal-runtime nativemetal`).

## Pipeline

```
iOS process (backboardd / SpringBoard / apps)
  -> NativeAdrenoMetal.bundle (`NativeAdrenoMetalV2.mm`, OneiOS hooks)
  -> `cpp/air-to-nir` (direct AIR 2.9 -> NIR -> Adreno IR3 + atomic v3 disk cache; static Mesa NIR/IR3 libs only)
  -> `rust/metal-plan` + `cpp/pm4-a740` (Adreno 740/750 PM4 indirect buffers, UBWC 4.0)
  -> `rust/backend-xnu-adreno` (`VirtGpuChannel` over `AGXDeviceUserClient` `0x4149` / `DROIDVM_VIRTGPU_*`)
  -> `DroidVMVirtioGpu3D` -> `virtio-gpu` -> `xnuhost` (`drm2kgsl`) -> `/dev/kgsl-3d0`
```

Zero `metal2vulkan`, zero Vulkan/Turnip (`libvulkan_freedreno.dylib`), and zero `libLLVM` are linked into
the bundle.

## Pinned sources (`scripts/setup/get-references.sh`)

- `external/UniXNU-NativeMetal`: `https://github.com/UniXNU/NativeMetal.git` at `24d15979cf470f90b312c2c5db42f41a80638e0b` (BSD-2-Clause-Patent)
- `external/mesa-unixnu`: `https://gitlab.freedesktop.org/mesa/mesa.git` at `85fda3b36405bcaea8bffc64aa4f2651dc90770d` (MIT/Mesa, static NIR & freedreno IR3 compiler archives only)

## Patch series (`userland/metal/nativemetal/patches/`)

Each logical change is kept in its own reviewable patch applied in filename order by
`oneios-tool build guest metal`:

1. `0001-xnuhost-virtgpu-transport.patch`: adds `rust/backend-xnu-adreno/src/virtgpu.rs` (`VirtGpuChannel`
   implementing `XnuAdrenoTransport` over `DROIDVM_VIRTGPU_OPEN_TYPE` `0x4149` + `MSM_CCMD_*`, mirroring
   Turnip's `tu_knl_darwin_virtgpu` contract) and falls back cleanly in `IoKitAdrenoTransport::open` when
   bare-metal `0x4147` is unavailable (`ONEIOS_NM_VIRTGPU=1|0` overrides auto-detection). Includes end-to-end
   host unit tests over `MockVirtGpuOps` for Adreno 750 (`0x43051401`).
2. `0002-ios27-compat-publish-and-clients.patch`: adapts `NativeAdrenoMetalV2.mm` for the iOS 27 SDK
   (`MTLBarrierScopeRenderTargets`, `MTLResourceStorageModeManaged`, `textureBarrier`), supports flat iOS
   bundle paths (`.../NativeAdrenoMetal.bundle/NativeAdrenoMetal`) in `nm_check_publish_marker()`, and
   honors OneiOS hosted 0039's sibling `NativeAdrenoMetal.clients` allowlist.

Runtime-independent OneiOS iOS 27 hooks (`BacklightMode.inc`, `DisplayWide.inc`, `ScreenRecord.inc`,
`DisplayLinks.inc`, `SnapshotFormat.inc`) are compiled alongside the upstream frontend via
`userland/metal/nativemetal/OneiOSHooks.mm` using target addresses from `userland/metal/hooks/<target>.json`.

## Build and fallback commands

```sh
# Fetch pinned sources
scripts/setup/get-references.sh UniXNU-NativeMetal mesa-unixnu

# Run UniXNU/NativeMetal Rust workspace + VirtGpuChannel unit tests on the host
oneios-tool build guest nativemetal test

# Build default UniXNU/NativeMetal bundle + NGPUADD2 boot addon for iOS 27.2.1 (24B156)
oneios-tool build guest metal --build 24B156

# Explicit fallback to metal2vulkan-rt + Turnip
oneios-tool build guest metal --build 24B156 --metal-rt
oneios-tool build all --profile 24B156 --metal-rt
oneios-tool release VERSION --skip-tests --metal-rt
```

## Rollback and device validation

- Pass `--metal-rt` (or `--metal-runtime rt`) to `build guest`, `build all`, or `release` to revert to
  `metal2vulkan-rt` + Turnip at any time.
- **Validation status:** host-tested (Rust workspace + `VirtGpuChannel` A750 tests + `oneios-tool` suite)
  and cross-compiled/signed/macho-checked for `arm64e-apple-ios27.0` (`24B156`); **not yet phone-booted**
  on an S24 Ultra. Per the S24 Ultra default-flip rule, run an A/B phone boot comparing `frame:`, `touch:`,
  and `thermal:` lines before publishing a tagged release with this default.
