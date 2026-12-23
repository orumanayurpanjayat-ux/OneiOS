# Metal guest build

The OneiOS-owned Metal orchestration is in `oneios-tool build guest metal`. The default hosted Metal
runtime for `xnuhost` is **`UniXNU/NativeMetal`** (`NativeAdrenoMetalV2`, `--metal-runtime nativemetal`):
direct `AIR -> NIR -> IR3` + Adreno 740/750 PM4 over `xnuhost`'s `0x4149` virtio-gpu/`drm2kgsl`
transport, with zero `metal2vulkan`, Turnip/Vulkan, or `libLLVM` linkage (see
[nativemetal/README.md](nativemetal/README.md)).

`metal2vulkan-rt` + Mesa Turnip remains available as an explicit fallback (`--metal-rt` or
`--metal-runtime rt`), and legacy `624bab3` remains available only through `--no-metal-rt` /
`--metal-runtime 624bab3` (never selected silently).

```sh
oneios-tool build guest metal                         # default: UniXNU/NativeMetal (stage, Mesa IR3 + Rust FFI, bundle, checks, addon)
oneios-tool build guest nativemetal test              # host Rust workspace + VirtGpuChannel A750 unit tests
oneios-tool build guest metal --metal-rt              # fallback: metal2vulkan-rt + Turnip
oneios-tool build guest metal --component stage
oneios-tool build guest metal --component turnip,plugin
oneios-tool build guest metal --component finish,addon
oneios-tool build guest metal-rt check                # host m2v-rt-check + abi_smoke
oneios-tool build guest metal-rt test                 # explicit RT unit tests
oneios-tool build guest metal-rt ios --out OUT.a      # arm64e static bridge
```

`--build 24A446|24B156`, `--out DIR`, `--work DIR`, and `--external DIR` select the target and paths.
`JOBS=N` or top-level `--jobs N` bounds the work. On the default `nativemetal` path, Mesa's static
NIR/IR3 compiler archives (`external/mesa-unixnu`) and `native-metal-v2-ffi` compile independently and
split the same budget; on `--metal-rt`, Turnip and the RT iOS bridge split it. A normal component build
does **not** run test suites.

The staged source keeps patch-list checksums and resets a work tree when a patch or its list changes.
The finish step verifies the bundle Mach-O(s) against the guest stubs (SDK stubs only when guest stubs are
unavailable), verifies zero Vulkan/Turnip/metal2vulkan/LLVM linkage on `nativemetal`, writes
`NativeAdrenoMetal.build.json` and `NativeAdrenoMetal.runtime`, and creates the NGPUADD2 addon with
CDHashes. Target/runtime marker mismatches are errors.

`build guest all` uses this default path and also requires camera, the complete sapd kit, and the local
FairPlay/CoreFP materials unless `--no-camera`, `--no-sapd`, or `--no-fairplay` is explicit. Kernel and
image FairPlay wiring remain in their own build commands. `oneios-tool release` continues to control
publication policy; this module never publishes a legacy addon.

The old `userland/metal/build.sh` and `userland/metal/rt/build.sh` entry points are compatibility
launchers only; they contain no build orchestration. See `nativemetal/README.md` for `UniXNU/NativeMetal`
details and `rt/README.md` for the `metal2vulkan-rt` fallback.
