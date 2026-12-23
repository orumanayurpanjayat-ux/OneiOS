# Galaxy S25 FE port assessment

**2026-12-21 · Experimental hosted-2D host profile added (host-tested only, awaiting first phone boot on SM-S731B).**
Initial assessment: 2026-12-15 ([OneiOS main at 0d770207](https://github.com/akshaynexus/OneiOS/commit/0d7702078db000a93301b1d206256d936cbe0dc7)).
Target: **SM-S731B, hosted XNU, iPhone18,2 iOS 27.2.1 (`24B156`), 2D CPU composition over shared memory**.
The existing guest build is a credible starting point. The first port needs strict device selection,
a working SurfaceFlinger session and a proven way back. Accelerated graphics and native iKernel
each need separate work.

## Implementation status (2026-12-21)

- **Done (host-tested, not yet phone-booted):**
  - Added strict `galaxy-s25-fe` matching requiring exact `SM-S731B` + `r13s` + `s5e9945` together (excluding the row from generic candidate sets, rejecting missing/conflicting identities and the documented A56 model spoof) in [host_device.rs](../../runtime/bridges/hw/host_device.rs) and [host.rs](../../tools/oneios-tool/crates/oneios-phone/src/host.rs).
  - Configured hosted-only 2D defaults (`gpu=2d`, `session-mode=hosted`, `panel-fallback=1080x2340@120`, `width=720`, `height=1560`, `scale=2`, `hz=60`, `takeover: false`).
  - Added the hardware record [host-galaxy-s25-fe-s5e9945.toml](../../profiles/host-galaxy-s25-fe-s5e9945.toml) capturing the confirmed issue #432 facts (`SM-S731B`, `r13s`, `s5e9945`, `erd9945`, kernel `6.1.162-android14-11`, `card1-DSI-1` `1080x2340@120hs`/`60hs`/`60phs`, Samsung Xclipse 940 on Vulkan 1.3.304 ANGLE).
  - Added `galaxy-s25-fe` in [devices.rs](../../tools/oneios-tool/crates/oneios-phone/src/devices.rs) (`tested=false`, `takeover=false`, offering `24B156` only with an experimental hosted-only warning) and regenerated [devices.json](../../devices.json).
- **Remaining before claiming a mainline boot:** on-device baseline capture and first boot on `SM-S731B`, plus follow-up patches for xnuhost 3D/image guards, `verify-host.sh`, CFMS stand-in (if needed on mainline), and OneOS app alignment.

## Evidence and its limits

- Samsung identifies the [SM-S731B and 1080 × 2340 display](https://www.samsung.com/uk/smartphones/galaxy-s/galaxy-s25-fe-jetblack-256gb-sm-s731bzkgeub/).
  Its [launch specifications](https://news.samsung.com/in/meet-samsung-galaxy-s25-fe-the-gateway-to-the-galaxy-ai-and-flagship-essentials)
  give 8 GB RAM, 60/120 Hz and Exynos 2400. [Samsung Semiconductor](https://semiconductor.samsung.com/processor/mobile-processor/exynos-2400/)
  identifies the ten-core CPU and AMD RDNA 3-based **Xclipse 940**. Panel refresh says nothing about guest frame rate.
- The [pinned OneOS Android profile](https://github.com/akshaynexus/OneOS/blob/143078659e9ca030425e0884398423b881d4badd/app-android/core/model/src/main/kotlin/com/fahadali/oneos/core/model/Profiles.kt#L1297-L1304)
  and [a fork's SM-S731B capture](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/devices/s25-fe.md#L7-L25)
  agree on `r13s` and `ro.soc.model=s5e9945`. The fork reports `ro.board.platform=erd9945`,
  Android 17 build `S731BXXU9CZIF`, kernel `6.1.162-android14-11`, PAC, 4 A520 + 5 A720 + 1 X4,
  `card1-DSI-1`, backlight `panel` max 9180 and `sec_touchscreen`. Recheck on the intended firmware.
  OneOS also records an A56 identifying itself as SM-S731B. Model alone is insufficient.
- [The fork inventory](../forks.md) lists [i72882055-beep's unbooted row](https://github.com/i72882055-beep/OneiOS/commit/d18be2a604deb58c7916a94f7c1e4de6a6b168fa).
  A different, now [deprecated fork](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/README.md)
  reports [v0.1.74, based on OneiOS 0.1.72](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/releases.md#L45-L47),
  reaching the **2D Lock Screen and returning in place**. Its [session notes](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/devices/s25-fe.md#L59-L76)
  distinguish a visible lock screen from a first frame. They establish neither a mainline boot nor stable Home Screen use.
- **Local checks only.** The existing host binary's `oneios-tool devices --json` matched
  [devices.json](../../devices.json) byte for byte. None of 21 rows matched the four identifiers.
  [verify-host.sh](../../scripts/port/verify-host.sh) with a stand-in property reader returned
  `unsupported model` (exit 2). No FE capture surfaced in the local session text logs.
  The loose `phone-hw/props.txt` identifies SM-S928B. No build, full test suite or device operation was run.

## What transfers

| Reference | Reuse and boundaries |
| --- | --- |
| [S26 Exynos](../../profiles/host-galaxy-s26-exynos-s5e9965.toml) | Closest iOS 27 policy example. Hosted-only 2D, FHD+ fallback, ten physical cores. Its Xclipse 960, haptics choice and CPU policy are unverified for the FE. |
| [A55](../a55.md) and [A56](../a56-gpu.md) | Similar Samsung panel, 720 × 1560 at 2× and 60 Hz guest geometry, and experience with sgpu/amdgpu. Their iOS 16.5 image, A55 heap choice and A56 Xclipse 540 plug-in are device-specific. |
| [A35](../a35.md) and [S22+](../s22.md) | Examples of strict tuple matching. [A35 PR #261](https://github.com/akshaynexus/OneiOS/pull/261) also covers hosted-only restrictions and tests. |
| [S25, S25+ and Ultra](../s25.md) | SM8750/Adreno phones. Keep their KGSL, Turnip, takeover, thermal and clock settings out of the FE row. |

Reuse [the 24B156 guest profile](../../profiles/ios-27.2.1-iPhone18,2.toml) and
[the Rust build flow](../building.md#build-from-one-cli) with `oneios-tool build all --profile 24B156`.
The profile selects Apple's guest build. The Samsung host is detected at run time. Keep the matching
hosted kernel, prelink, image and add-ons together. No new IPSW, board kernel, flash or VM is
indicated for the first milestone. A runtime-only change can reuse a verified matching image.
Keep Apple inputs and products local. Reuse the [session and bridge architecture](../architecture.md)
for evdev, AAudio, Wi-Fi, battery, brightness and haptics, testing each independently. Use
[Treble](../treble.md) per bridge where the Samsung path fails. Qualcomm modem and sensor
transports provide no evidence of Exynos support.

## Proposed changes in separate patches

1. **Match the actual phone.** Add `galaxy-s25-fe` to the fixed-size table and `host_match` in
   [host_device.rs](../../runtime/bridges/hw/host_device.rs) and mirror it in `TABLE` and `matched`
   in [host.rs](../../tools/oneios-tool/crates/oneios-phone/src/host.rs). Require exact
   `SM-S731B` + `r13s` + `s5e9945` together initially. Record `erd9945` as corroboration.
   Exclude this row from both generic candidate sets. Ordinary matching prefers a model prefix with
   supporting hardware, then a model alone, codename, SoC/machine, platform or device-tree match.
   A broad row would catch unrelated Exynos 2400 phones. `host-device=NAME` forces selection,
   `none` skips it and `auto` is the acceptance case. Add `profiles/host-galaxy-s25-fe-s5e9945.toml`
   as a [hardware record](../hardware.md#7h-the-host-device-host-device-2026-11-21), never as a runtime selector.
2. **Keep the first session hosted.** Propose `takeover: false`, `gpu=2d` and
   `panel-fallback=1080x2340@120`. Test the [fork's smaller guest frame](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/devices/s25-fe.md#L27-L57)
   with `width=720 height=1560 scale=2 hz=60`. Use `engine=xnu session-mode=hosted display=shm`.
   [config.rs](../../runtime/xnuhost/src/config.rs) merges explicit settings above device defaults.
   Inspect the effective config, including the mutable `config/xnuhost.conf`. A row default alone
   cannot prevent `gpu=auto` from reaching a renderer. As on A35, keep auto on 2D for this
   profile and reject an explicit unsupported 3D request clearly before GPU setup. Preserve user
   files and unrelated choices. Keep the [switch and return guards](../../runtime/scripts/oneios_switch.sh).
   The switch launches even hosted XNU with `--mode takeover`. Its separate
   `--set session-mode=hosted` keeps SurfaceFlinger running and touch nonexclusive.
3. **Align all entry points.** In [devices.rs](../../tools/oneios-tool/crates/oneios-phone/src/devices.rs)
   give the row a warning and explicitly offer only `24B156` initially. The catch-all also offers
   `24A446`. Assert `tested=false` and `takeover=false`. Regenerate the root manifest using the
   rebuilt CLI, `oneios-tool devices --json > devices.json`. [build_package.rs](../../tools/oneios-tool/crates/oneios-tool/src/build_package.rs)
   generates `lib/devices.json` independently. Update the shell preflight's tuple, supported list,
   and A55/A56 render-node branch with [stand-in tests](../../scripts/port/test-verify-host.sh).
   A missing render node need not fail 2D.
4. **Coordinate OneOS separately.** Its Android profile `s25-fe` exists outside the built-in iOS
   allowlist. [OneiosSystem](https://github.com/akshaynexus/OneOS/blob/143078659e9ca030425e0884398423b881d4badd/app-android/core/model/src/main/kotlin/com/fahadali/oneos/core/model/Oneios.kt#L215-L264)
   can offer iOS from a fetched, cached or staged row using model prefix and SoC. Only A35
   currently checks codename there. Mirror the strict FE check and keep the experimental warning.
   [OneiosImageChoice.choicesOf](https://github.com/akshaynexus/OneOS/blob/143078659e9ca030425e0884398423b881d4badd/app-android/core/model/src/main/kotlin/com/fahadali/oneos/core/model/OneiosTool.kt#L526-L544)
   still offers both 27 builds independently of manifest `images`. Align it and
   [OneiosJob.kt](https://github.com/akshaynexus/OneOS/blob/143078659e9ca030425e0884398423b881d4badd/app-android/app/src/full/kotlin/com/fahadali/oneos/session/OneiosJob.kt#L991-L1011)
   with the staged runtime, build and engine before stopping Android. Check the native picker
   (`OneiosActions.kt`) and prompt (`OneiosIkernelPromptDialog.kt`) even when native binaries
   are packaged. For a hard image restriction on direct
   starts, mirror the A35 check in [session/board.rs](../../runtime/xnuhost/src/session/board.rs).
5. **Prevent stalled presentation.** The [fork's display measurements](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/devices/s25-fe.md#L78-L94)
   trace repeated five-second buffer waits to SurfaceFlinger looking up
   `CustomFrequencyManagerService` after `system_server` stops. Main's display helper lacks the
   [fork's CFMS implementation](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/runtime/display/src/cfms.rs).
   Review a session-scoped, FE-only no-boost stand-in in `runtime/display/src/cfms.rs`, wired via
   [lib.rs](../../runtime/display/src/lib.rs), [jni.rs](../../runtime/display/src/jni.rs) and
   [OneiOSDisplay.java](../../runtime/display/java/OneiOSDisplay.java). Leave an existing service
   alone, handle registration failure and prove the helper exits before One UI restores its service.

Document each change with its patch. Add the device record in `docs/s25-fe.md` and update
[Devices](../../README.md#devices), [hardware](../hardware.md), [display](../../runtime/display/README.md),
[booter](../booter.md) and [CLI documentation](../../tools/oneios-tool/README.md) as applicable.
Keep the OneOS changes and pin update separately reviewable.

## Two later graphics milestones

**Hosted Metal.** The [fork's driver report](https://github.com/obviouslyvoid/obviouslydarwin/blob/6896b02bf687320dbd981ef5fc13b61ba219cc25/docs/devices/s25-fe.md#L96-L116)
records amdgpu 3.42, family 147, ID `0x73a0`, external revision `0x02600200`.
[gpu3d_amdgpu.rs](../../runtime/xnuhost/src/gpu3d_amdgpu.rs) labels that shared device ID as 540.
Use revision-aware identification and fixtures. **Avoid unqualified `gpuctl amdgpu` and udmabuf
imports on this target.** The fork reports a phone freeze. Review [selftest.rs](../../runtime/xnuhost/src/gpu3d_amdgpu/selftest.rs),
safe buffer ownership, coherence and fence retirement before any submission. The fork's
[userptr and split RAM changes](https://github.com/obviouslyvoid/obviouslydarwin/commit/90ab26c9193539793fb30b01b528af4271182802)
are absent here. Do not copy those switches into a profile.

[build_guest.rs](../../tools/oneios-tool/crates/oneios-tool/src/build_guest.rs) validates Radeon bundles
against `iPhone10,3 20F66`. [build_all.rs](../../tools/oneios-tool/crates/oneios-tool/src/build_all.rs)
with `--with-radeon` still invokes that builder. A real port needs a build-specific arm64e
24B156 Radeon add-on, target checks through packaging and [loading](../../runtime/xnuhost/src/gpu3d_amdgpu/addon.rs),
and separate Mesa/AIR changes beyond [the 540 patch](../../userland/metal-amd/patches/mesa/0007-amdgpu-xclipse540.patch)
and [shader cache PR #287](https://github.com/akshaynexus/OneiOS/pull/287). The [fork's Metal run](https://github.com/obviouslyvoid/obviouslydarwin/commit/660ebd80020464db0b52f60c25c5db889cfd01cc)
reached Settings with touch, then rebooted after GPU resets. Its [subsequent fix](https://github.com/obviouslyvoid/obviouslydarwin/commit/d0945e8bc55460d895dd73ab7dede70f3ad46ab7)
still needed device verification. Require actual compositor submissions, retired fences, correct
frames through Settings and repeated clean returns without resets, faults or timeouts.

**Native iKernel.** The switch forces takeover and DRM and requires `takeover=yes`.
[Native tooling](../../tools/oneios-tool/crates/oneios-phone/src/ikernel.rs) defaults to SM-S928.
[gpuhost](../../runtime/ikernel-gpuhost/src/main.rs) can skip Turnip without KGSL and try vendor
Vulkan. Validate vendor extensions, gralloc/DMA-BUF import, modifiers, fences, panel ownership and
restoration independently. [Samsung KMS](../../runtime/xnuhost/src/display.rs) opens card0 by default.
[Treble discovery](../../runtime/bridges/hw/treble.rs) can find card1. A connected connector alone
does not establish scanout or a safe return.

## Acceptance checklist for a future implementation

- **Host.** Exercise both matchers and update the literal host list in
  [test_hw_backend.rs](../../runtime/bridges/hw/test_hw_backend.rs) and
  [config tests](../../runtime/xnuhost/src/config/tests.rs). Reject FE selection on missing fields,
  other suffixes, `a56x/s5e8855`, S24/S24+ `e1s/e2s`, S24 FE `r12s`, Flip7 FE `b7r` and
  SoC/platform/DT alone. Preserve existing S24 Ultra and S25 matches. Test CLI/table parity,
  packaged manifest equality, overrides, wrong images, 3D and takeover refusal, CFMS lifecycle
  and OneOS online/offline gates. Run the [focused host commands](../porting.md#4-test-and-submit-evidence),
  `cargo test --locked --manifest-path runtime/Cargo.toml -p oneios-display`, OneOS
  `:core:model:test`, and the fast [runtime](../../runtime/host-tests.sh) and [kernel](../../kernel/tests/host.sh)
  host suites before a device run.
- **Baseline.** On an authorized, backed-up FE with working root and a recovery path, collect
  [phone status, hw and cpu](../porting.md#1-record-the-exact-device-and-collect-a-baseline) outside a session.
  Keep raw data local. Record firmware, root tools, kernel/page size, PAC, available RAM and storage,
  actual thermal sources and units, display modes, touch axes, key capabilities and HALs.
  [hw.rs](../../tools/oneios-tool/crates/oneios-phone/src/hw.rs) reads only card0-DSI-1 modes and
  CPU registers 0–7, and omits `ro.soc.model` from `props.txt`. [cpu.rs](../../tools/oneios-tool/crates/oneios-phone/src/cpu.rs)
  also stops at CPU7. Cover card1, CPU8–9 and the SoC property with bounded named reads and fixtures.
  [Topology](../../runtime/bridges/cpu/topology.rs) supports 16 host slots and eight guest vCPUs.
  Check all ten host cores remain available, including CPU9.
- **Boot.** Stage the matching runtime and verified 24B156 set with rollback copies. Check
  `phone sums`, `phone image-check`, `phone conf show` and [`xnuhost --selftest`](../../runtime/xnuhost/src/session/host.rs)
  (executable shared memfd, seccomp and `selftest: this host can run xnuhost`). Require unforced
  `xnuhost --host-info` to report `device=galaxy-s25-fe takeover=untested`. Confirm the effective `host:`
  line at launch. Verify `ram=auto`, `ram-giveback=0`, full prefault and `mlock` in `memory:`, no swapping
  and adequate return reserve. Keep thermal limits and recovery armed. Capture `phone log --follow --markers`
  and the complete session log. Check XNU, launchd, backboardd, SpringBoard, `gpu: 2D:`,
  `guest ready:`, `oneios-display: first frame posted` and sustained posts without five-second waits
  in `phone log --file display`. Reject an all-black ready timeout as evidence of usable output.
- **Usability and recovery.** Verify Lock Screen and Home Screen visually, unlock, keyboard, touch
  at the edges, rotation, wake and buttons. Compare `frame:`, `input: touch:`, `thermal:` and
  memory at matched load. Test `phone return` and both volume keys held for three seconds on
  separate boots, with no exclusive side-key grabs. Require [`One UI restored in place`](../../runtime/scripts/oneios_return.sh),
  `phone log --file outcome` showing `inplace`, unchanged boot ID, responsive Android, restored
  display, brightness, USB, root and services. A restart fails this check. Record per-feature
  results and redacted logs before changing any support claim.
