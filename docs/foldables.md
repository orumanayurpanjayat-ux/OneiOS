# Foldable Devices and Experimental iPhone Duo (`iPhone19,4`) Support

**Experimental.** The unfolded Galaxy Z Fold5 booted iOS 27.2.1 `24B156` with iKernel in
[report #453](https://github.com/akshaynexus/OneiOS/issues/453). Live cover switching, Fold6 and Fold7
boots and the iPhone Duo (`iPhone19,4`, `V68AP`, `24B91034`) guest remain unverified.

If you own a rooted Galaxy Z Fold5, Fold6, Fold7, or Galaxy Z Flip5, Flip6, Flip7 and can run a probe or test
session, please report what works and what fails using the Tester Feedback Checklist at the end of this document.

## Why Book-Style Foldables Target iPhone Duo (`iPhone19,4`)

OneiOS splits Android foldables into two form-factor families that map to different Apple IPSW targets:

- **Book-style foldables (Galaxy Z Fold5 / Fold6 / Fold7)** open from a narrow portrait cover screen into a wide,
  near-square inner display (roughly 6:5 / 7:6 aspect ratio). Running a tall portrait slab-phone IPSW (`iPhone18,2`,
  9:19.5) on a near-square inner panel forces severe pillarboxing or distorted UIKit metrics. Apple's foldable
  **iPhone Duo (`iPhone19,4`, board `V68AP`, SoC `T8160`)** ships iOS 27.2.1 (`24B91034`) with foldable-aware
  layout traits and dual-geometry framework support, making it the natural experimental guest target for book-style
  Android foldables (`profiles/ios-27.2.1-iPhone19,4.toml`).
- **Clamshell foldables (Galaxy Z Flip5 / Flip6 / Flip7)** open into a tall portrait main display (1080x2640 or
  1080x2520, ~9:22) and only use the small outer screen as an auxiliary cover display. They continue to target the
  standard portrait **iPhone 17 Pro Max (`iPhone18,2`, `V54AP`, `24B156`)** IPSW
  (`profiles/ios-27.2.1-iPhone18,2.toml`). See [flip6.md](flip6.md) for the SM-F741B hardware probe.

## Host Device Matrix

All foldable host rows live in `runtime/bridges/hw/host_device.rs` (source of truth) and are documented by the
matching `profiles/host-*.toml` records. Marks follow [s25.md](s25.md): `[F]` measured on hardware, `[I]` inferred
from SoC family / published specs, `[U]` unverified until probed on a phone.

| Device | Models / Codename | SoC / GPU | Inner / Main Panel | Cover Panel | Target IPSW Profile | Status |
|---|---|---|---|---|---|---|
| Galaxy Z Fold5 | `SM-F946` / `q5q` | SM8550 / Adreno 740 | `2176x1812@120` [F] | `904x2316@120` [F] | `profiles/ios-27.2.1-iPhone19,4.toml` (`24B91034`) | Unfolded `24B156` verified, Duo untested |
| Galaxy Z Fold6 | `SM-F956` / `q6q` | SM8650 / Adreno 750 | `1856x2160@120` [I] | `968x2376@120` [I] | `profiles/ios-27.2.1-iPhone19,4.toml` (`24B91034`) | Experimental -- not booted |
| Galaxy Z Fold7 | `SM-F966` / `q7q` | SM8750 / Adreno 830 | `1968x2184@120` [I] | `1080x2520@120` [I] | `profiles/ios-27.2.1-iPhone19,4.toml` (`24B91034`) | Experimental -- not booted |
| Galaxy Z Flip5 | `SM-F731` / `b5q` | SM8550 / Adreno 740 | `1080x2640@120` [I] | `720x748@60` [I] | `profiles/ios-27.2.1-iPhone18,2.toml` (`24B156`) | Experimental -- not booted |
| Galaxy Z Flip6 | `SM-F741` / `b6q` | SM8650 / Adreno 750 | `1080x2640@120` [F] | `720x748@60` [F] | `profiles/ios-27.2.1-iPhone18,2.toml` (`24B156`) | Probed; not booted |
| Galaxy Z Flip7 | `SM-F766` / `b7r`, `b7q` | Exynos / Snapdragon | `1080x2520@120` [I] | [U] | `profiles/ios-27.2.1-iPhone18,2.toml` (`24B156`) | Experimental -- not booted |

Host profile records:

- `profiles/host-galaxy-fold5-sm8550.toml`
- `profiles/host-galaxy-fold6-sm8650.toml`
- `profiles/host-galaxy-fold7-sm8750.toml`
- `profiles/host-galaxy-flip6-sm8650.toml`

## Unlisted Foldables (Automatic Profile Similar-Base Matching)

Unlisted book-style and clamshell foldables with a full Android identity (for example, Galaxy Z Fold8 `SM-F976` / `q8q`
or non-Samsung foldables exposing dual built-in DRM connectors or a near-square inner panel) receive an untested
automatic profile instead of falling back to an unrelated slab row:

- **Form-factor detection (`runtime/bridges/hw/host_device.rs`)**: `SM-F9*` / `q<digit><q|s|r>` selects `fold-book`,
  `SM-F7*` / `b<digit><q|s|r>` selects `fold-flip`, and non-Samsung multi-panel or near-square inner panels
  (`min(w,h) >= 1200` and `min(w,h) * 100 >= max(w,h) * 72`) classify as `fold-book` (or `fold-flip` for dual-panel
  clamshells). `treble::discover_drm_cards` probes all connected built-in connectors so both inner and cover modes are
  reported in `panels=`.
- **Similar-base matching**: unlisted Samsung book/flip foldables pick the newest Samsung foldable row of the same
  form factor (`galaxy-fold7` or `galaxy-flip7`, `base-by=fold-family`); non-Samsung foldables match `form-factor+soc`
  when the SoC is in the table, or fall back to the newest foldable row (`base-by=form-factor`).
- **Safe portable defaults only**: an automatic foldable profile applies `hw-backend=samsung|treble`,
  `hw-backend-haptics=treble`, `hw-backend-fallback=1`, its probed `panel-fallback` (falling back to the similar base's
  `panel-fallback` only when DRM is unreadable), `sensors-hz=20`, and `ram-session-reserve=2048M`. It never inherits
  `takeover: true`, `ipsw-profile=24B91034`, `panel-rotate`, `gpu=2d`, `clocks-top=oneui`, `boot-args-add`, `pen=auto`,
  or brightness caps.
- **Diagnostics**: `xnuhost --host-info`, `oneios_switch.sh --check` (`Host profile:`), `xnuhost.log`, and
  `oneios-tool log summary` all record the automatic profile tokens (`form-factor=`, `base=`, `base-by=`, `panels=`,
  `touch=`, `isa=`, `ram-mib=`, `backlight=`, `wifi=`, `udmabuf=`, `soc=`, `platform=`) for issue reports.

## Galaxy Z Fold5 measurements

[Issue #453](https://github.com/akshaynexus/OneiOS/issues/453) records the following One UI mappings.
Both panels expose command modes at 120, 96 and 60 Hz. Both touch devices report X and Y in `0..4095`.

| Panel | Connector and CRTC | Native mode | Backlight and maximum | Touch device |
|---|---|---|---|---|
| Inner | `card0-DSI-1`, 181 | `2176x1812` | `panel0-backlight`, 765 | `sec_touchscreen`, event8, `tsp1` |
| Cover | `card0-DSI-2`, 243 | `904x2316` portrait | `panel1-backlight`, 765 | `sec_touchscreen2`, event13, `tsp2` |

One UI reported `SW_LID` on `flip` (event2) and a `1 → 0` transition in `hall_ic/flip_status`.
Panel and touch handover took about 2.4 seconds. Half-fold information appeared only through
the sensor hub (`65686`, hinge angle type 36 and `65695`). These observations do not establish guest switching.
The 0.1.108 session log shows `KMS atomic modeset 2176x1812@120` on CRTC 181 and
`panel-rotate: iOS draws 1812x2176` with a 270-degree clockwise rotation.

## iPhone Duo (`iPhone19,4`, `V68AP`) IPSW Profile

`profiles/ios-27.2.1-iPhone19,4.toml` pins the live Apple `iPhone19,4_27.2.1_24B91034_Restore.ipsw` metadata
(13 of 188 ZIP members, 11.16 GiB selected out of 12.81 GiB uncompressed; verified against Apple's ZIP directory
and `BuildManifest.plist` identity `"Customer Erase Install (IPSW)"` for `v68ap` without storing any Apple files
in git):

- Device / board / platform: `iPhone19,4`, `v68ap` (`V68AP`), `t8160` (`chip_id = 0x8160`, `board_id = 0x0E`, `arm64e`)
- iOS version / build: `27.2.1` (`24B91034`, signed as of 2026-12-13)
- KernelCache member: `kernelcache.release.v6x-pandia`
- DeviceTree member: `Firmware/all_flash/DeviceTree.v68ap.im4p`
- OS / SystemOS / AppOS volumes: `141-28898-100.dmg.aea`, `141-28400-104.dmg.aea`, `141-28395-112.dmg`

Verify the live pins against Apple's CDN without downloading the full IPSW:

```sh
oneios-tool image profile profiles/ios-27.2.1-iPhone19,4.toml --members
oneios-tool image check-ipsw profiles/ios-27.2.1-iPhone19,4.toml
```

## How Existing `oneios-fwprep` and `ikernel` Patches Apply to `V68AP`

The native runtime (`ikernel` + `ikernel-gpuhost`) and `oneios-fwprep` were built to generalize beyond `V54AP`
(`iPhone18,2`):

1. **Dynamic camera configuration (`oneios-fwprep/src/camera.rs`)**: `camera_profile_path` reads `target_type` and
   `board` from `System/Library/Caches/idroid/identity`, strips the `AP` / `DEV` suffix, and resolves
   `System/Library/PrivateFrameworks/CMCapture.framework/<TARGET>/AVCaptureSession.plist` (plus directory scan
   fallback). For `V68AP` this targets `CMCapture.framework/V68/AVCaptureSession.plist`, stripping `deviceInfoBase`
   sidecar references and disabling ANE/Apple-ISP/shader-prewarm keys so `cameracaptured` stays within jetsam limits.
2. **IOKit registry pruning (`oneios-fwprep/src/registry.rs`)**: `build_registry_with_identity` already drops
   unemulated `wlan`, `baseband`, `dispext0`, `dispext1`, `dart-dispext0`, `dart-dispext1`, and any
   `ext-display-subsystem` nodes so `IOMobileFramebuffer` does not stall `backboardd` for 30 s waiting on external
   display pipes. Adding `DeviceKind::PhoneV68` (modeled on `PhoneV54`) applies the same `exclaves-enabled` /
   `has-exclaves` removal on `/product`, publishes `AppleARMBacklight` and `AppleSPUHapticsAudioDriver`, and fills
   `V68AP` (`chip_id = 0x8160`, `board_id = 0x0E`) syscfg placeholders.
3. **120 Hz KMS / linear SDR scanout**: The Fold5, Fold6, and Fold7 rows set `panel-fallback` to each device's
   portrait fallback at 120 Hz (`1812x2176@120`, `1856x2160@120`, `1968x2184@120`). `oneios-display` and
   `ikernel-gpuhost` negotiate 256-byte row-aligned linear SDR surfaces while keeping `takeover: false` (hosted
   SurfaceFlinger composition) until fold-safe DRM ownership is tested.
4. **Adreno 740 / 750 / 830 GPU stack (Turnip / KGSL)**: Fold5 (SM8550 / Adreno 740), Fold6 (SM8650 / Adreno 750),
   and Fold7 (SM8750 / Adreno 830) all share SoC and KGSL/Turnip GPU architectures already exercised on the Galaxy
   S23, S24 Ultra, and S25 series (`gpu=auto` -> `drm2kgsl` / `reims-graphics` + Turnip).
5. **Project Treble `onebridges` and safe return**: Each foldable row sets `hw-backend-haptics=treble` with
   `hw-backend-fallback=1` and `ram-session-reserve=2048M`. Side keys are never grabbed, so the return path to One UI
   remains intact even if an experimental `V68AP` session stalls.

## What Is Still Unverified (Known Open Work)

Before any Galaxy Z Fold or iPhone Duo profile can move out of experimental status, the following items must be
probed and validated on physical hardware:

- **Cover / inner display switching**: Dynamically transitioning the active scanout, orientation, and UIKit scale
  when folding or unfolding during a live session is not implemented yet. First bring-up targets the unfolded inner
  panel only.
- **Hinge angle and lid / hall sensors**: Reading Samsung's fold/hall evdev and IIO hinge-angle sensors (e.g.
  `flip`, `certify_hall`, `akm-digital-hall`) and translating them into the `V68AP` HID / sensor events iOS expects
  is unimplemented and untested.
- **Dual-display `IOMFB`**: `oneios-fwprep` currently publishes a single primary `IOMobileFramebufferShim` under
  `disp0`. Whether `V68AP`'s `backboardd` / `SpringBoard` expects a second internal framebuffer node for the cover
  panel or boots cleanly with a single `disp0` pipe has not been verified on a live `24B91034` image yet.
- **First-boot `V68AP` dyld shared cache (`DSC`) patches**: `oneios-fwprep/src/cache.rs` pins the `24B156`
  `iPhone18,2` shared-cache UUID and `QuartzCore` (`AccelServer::renderer`, `CAMetalContextCreate`) patch offsets.
  The `24B91034` (`iPhone19,4`) DSC UUID and patch offsets have not yet been extracted from a decrypted `systemos.img`.
- **Dual touchscreens and S Pen Fold Edition**: Verifying the Fold6 and Fold7 inner and cover touch mappings
  (so touch input does not bind to the wrong panel), and verifying whether Fold5 / Fold6 inner S Pen digitizer
  events match the S24 Ultra pen bridge (pen stays disabled by default on foldables).
- **Backlight caps and thermal zones**: Measuring Fold6 and Fold7 backlight maxima and
  skin/SoC thermal trip points on Fold5 / Fold6 / Fold7 (SM8750 Oryon thermal trips on Fold7 in particular).
- **Hosted XNU vs native `ikernel` kernel bring-up**: `24B91034` ships `kernelcache.release.v6x-pandia` (`T8160`),
  whose prelink and `xnu` patch compatibility have not been tested; native `ikernel` bring-up is the expected
  fastest path for `V68AP`.

## Tester Feedback Checklist

We do not have a Galaxy Z Fold5, Fold6, or Fold7 on the test bench yet. If you have a rooted Galaxy Z Fold5
(`SM-F946`), Fold6 (`SM-F956`), Fold7 (`SM-F966`), or Galaxy Z Flip5 / Flip6 / Flip7 and want to help complete
foldable support, please open an issue on `akshaynexus/OneiOS` (and update your device entry on the iOSOnAnd
tracker at <https://hackios.appaiproxy.com> once a boot log exists) with the following facts:

1. **Device probe archive (no iOS boot needed yet)**:
   - Run `tools/probe/s25-probe.sh` on the phone (unfolded, and note cover-panel behavior) and attach the sanitized
     probe output (no IMEI, serial number, or personal identifiers).
   - Confirm `ro.product.model`, `ro.product.device`, `ro.soc.model`, `ro.board.platform`, Android / One UI build,
     kernel version (`uname -r`), `MemTotal`, and root method (KernelSU / Magisk).
2. **Display and backlight nodes**:
   - DRM connectors (`card0-DSI-1`, `card0-DSI-2`, reported modes/Hz) and `dumpsys display` for both inner and cover
     panels.
   - Backlight sysfs paths (`panel0-backlight`, `panel1-backlight`) and `max_brightness` vs One UI manual max.
3. **Input and hinge nodes**:
   - `/proc/bus/input/devices` showing inner vs cover touchscreens (`sec_touchscreen*`), S Pen digitizer (Fold5/Fold6),
     vibrator (`sec_vibrator_inputff`), side keys, and lid/hall/hinge sensor devices.
4. **If attempting an experimental boot**:
   - State which runtime (`xnuhost` hosted vs `ikernel`), which IPSW profile (`24B91034` iPhone Duo vs `24B156`
     `iPhone18,2`), and whether the device started unfolded or folded.
   - Report what worked and what failed: display output, touch alignment, GPU acceleration, audio/haptics, Wi-Fi,
     camera, thermals, and return to One UI.
   - Attach `oneios-tool phone status`, `xnuhost.log` (`oneios-tool phone log --save xnuhost.log`), and if iOS
     reached userspace, `oneios-tool phone pull-log <dir>`.
