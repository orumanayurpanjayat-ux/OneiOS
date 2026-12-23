# Releases

## v0.1.114

Stop iOS and install **OneOS 0.5.221** (versionCode **350**, [app pin](https://github.com/akshaynexus/OneOS/commit/1fbb07d0dd8259af75e80d5b2b37a0cd7c051ce7)) together with **OneiOS runtime 0.1.114**. Keep your existing iKernel image and data. Named device profiles (including Galaxy S24 Ultra) keep their existing defaults unchanged.

- **Wi-Fi ([#478](https://github.com/akshaynexus/OneiOS/issues/478), [#473](https://github.com/akshaynexus/OneiOS/issues/473))** — [Native Wi-Fi fixes](https://github.com/akshaynexus/OneiOS/commit/729f129e): restored `Answer::Bytes` for `IOC_CARD_CAPABILITIES` (`rq.req_len = 12` and 0-length size probes), enabled required 802.11w PMF (`ieee80211w=2`) in `plan_join()` when scanned WPA2/transition BSSes advertise `pmf_required`, decoded 64-byte ASCII hex PSKs into 32-byte `KEY_PMK`, forwarded directed SSID probes on `IOC_SCAN_REQ`, fixed 6 GHz channel 2 (`5935 MHz`) frequency conversion, added `NL80211_BSS_BEACON_IES` fallback in `nl80211_dump_scan`, and added secret-free `IOC_ASSOCIATE` rejection and `scan done:` band/security diagnostics.
- **Automatic host profiles and foldables ([#479](https://github.com/akshaynexus/OneiOS/issues/479))** — [Similar-base matching and diagnostics](https://github.com/akshaynexus/OneiOS/commit/7a0b456a): infers `form-factor` (`slab`, `fold-book`, `fold-flip`) and matches unlisted phones to the closest tested base (`form-factor+soc`, Samsung `fold-family` such as Fold8 `SM-F976B`/`q8q` -> `galaxy-fold7`, `soc`, or `form-factor`) applying only portable safe defaults (`hw-backend-haptics=treble`, `hw-backend-fallback=1`, probed/base `panel-fallback`, safe `sensors-hz`/`ram-session-reserve`). Logs `host:` unconditionally at the start of every iKernel session, prints `Host profile: host-info: ...` during switch preflight, surfaces `host:` in `oneios-tool log summary`, and explicitly diagnoses `host-device=none` blocking automatic detection.
- **OneOS device-test gating and private profile reporting ([#480](https://github.com/akshaynexus/OneiOS/issues/480), [#481](https://github.com/akshaynexus/OneiOS/issues/481))** — [OneOS 0.5.221](https://github.com/akshaynexus/OneOS/commit/1fbb07d0dd8259af75e80d5b2b37a0cd7c051ce7): gates **Report a device test** behind a staged runtime, staged iOS image, a completed return (`lastReturn != null`), all four basic checks (Home Screen, display, touch, safe return), and redacted session logs; captures `host-info` in `oneios_root.sh status` plus safe Android hardware facts; attaches private `profile_info` and `session_info` to `POST /api/reports` (kept private on the iOSOnAnd tracker, never posted to public GitHub issues); and adds standalone **Send private profile & session info** (`POST /api/device-profiles` with `X-OneiOS-Profile`, PoW attestation, and server-side redacted ZIP log verification).

### Validation

**Host-tested only. Phone not booted.** Passed `cargo fmt --all --check` (`runtime`, `runtime/ikernel`, `tools/oneios-tool`), `onebridges` (319 passed), `xnuhost` (761 passed), `ikernel` Wi-Fi (24 passed), `oneios-log` (43 unit + 15 integration passed), `test-cpu-cap.sh`, `test-gunyah-engine.sh`, `.github/scripts/check-invariants.sh`, and Android Gradle unit tests (`:core:model:test`, `:core:root:testDebugUnitTest`, `:app:testFullDebugUnitTest`).

## v0.1.113

Stop iOS and install **OneOS 0.5.220** (versionCode **349**, [OneOS #39](https://github.com/akshaynexus/OneOS/pull/39), [app pin](https://github.com/akshaynexus/OneOS/commit/0d97452c24f6b3a64234f4ddd43e07fd353f710f)) together with **OneiOS runtime 0.1.113**. Keep your existing iKernel image and data. Named device profiles keep their existing behavior unchanged.

- **Device detection** — [Runtime profile selection](https://github.com/akshaynexus/OneiOS/commit/21147f03) and [phone status](https://github.com/akshaynexus/OneiOS/commit/f1e153ff) keep an identified, unlisted ARM64 phone separate from a tested model sharing its chipset and generate an experimental automatic profile from its detected hardware.
- **Graphics and startup guard** — [Switch preflight](https://github.com/akshaynexus/OneiOS/commit/f1accb66) and [hardware Metal readiness](https://github.com/akshaynexus/OneiOS/commit/1146e38b) require native iKernel, DRM takeover, and a hardware Vulkan device on automatic profiles. Software-only rendering and missing or incompatible GPU helpers fail setup cleanly and restore Android. Ship the switch script, `xnuhost`, GPU host, Reims library, and guest bundle together.
- **OneOS** — [Automatic profile offer](https://github.com/akshaynexus/OneOS/commit/50b13f5f) requires a matching runtime with iKernel and hardware Metal and retains both untested warnings. After returning to Android, [Report a device test](https://github.com/akshaynexus/OneOS/commit/90d89e87) prepares an editable GitHub support request with separate boot, display, touch, GPU, and return fields; GPU acceleration starts as unknown until confirmed, and promotion to a named profile remains separate.

### Validation

**Host-tested only. Phone not booted.** Validated with host fixtures (including simulated Galaxy A57 properties and S24 Ultra chipset-collision checks), Android ARM64 builds, 860 OneOS unit tests (7 skipped), the full Rust workspace and GPU tests, and all 43 packaging checks. No change to the public support table. See the [device test checklist](../CONTRIBUTING.md#report-a-device-test).

## v0.1.112

Stop iOS and install **OneOS 0.5.217** (versionCode **346**,
[OneOS #38](https://github.com/akshaynexus/OneOS/pull/38)) before updating
the **OneiOS runtime to 0.1.112**. Keep your existing iKernel image and data.
The order matters on a phone built with an older app that missed the Weather service kit.

This release includes [the S23 Ultra, display and microphone fixes in #472](https://github.com/akshaynexus/OneiOS/pull/472)
and [the Wi-Fi, screen capture and iDroid updates in #475](https://github.com/akshaynexus/OneiOS/pull/475).

### Galaxy S23 Ultra · SM-S918U1 · 24C69

- **Weather and lock screen** ([#469](https://github.com/akshaynexus/OneiOS/issues/469),
  [#470](https://github.com/akshaynexus/OneiOS/issues/470)) — [Wait for BackBoard to start presenting](https://github.com/akshaynexus/OneiOS/commit/7b3f8967)
  before the first widget display query and [use the priorities iOS assigns](https://github.com/akshaynexus/OneiOS/commit/8bfd9dbc)
  when choosing among processes eligible for memory reclaim. OneOS can [recover a missing service kit](https://github.com/akshaynexus/OneOS/commit/2aa02527)
  on eligible installs. Explicitly disabled services stay disabled.
- **Unlock and notification shade** — [Apply the existing wake boost to verified display threads first](https://github.com/akshaynexus/OneiOS/commit/8d0692f5).
  [Avoid redundant Vulkan barriers](https://github.com/akshaynexus/OneiOS/commit/1dba7a41) when drawing the foreground
  leaves a Liquid Glass backdrop untouched. [Test visibility queries](https://github.com/akshaynexus/OneiOS/commit/7fd79335)
  on ordered input and feedback paths. The thermal limits and the 55 °C battery return with its latched CPU cap are unchanged.
- **Settings and shutdown** — The watchdog ended Settings while it was waiting for Bluetooth in the background.
  [Handle controllers that reject a reporting option during initialization](https://github.com/akshaynexus/OneiOS/commit/ccbf72bd).
  The report did not record the controller's reply, so the connection to the hang needs a device check.
  [Finish a separate guest shutdown through normal cleanup](https://github.com/akshaynexus/OneiOS/commit/7ae8c0a0)
  and [distinguish app watchdogs from shutdown failures in log summaries](https://github.com/akshaynexus/OneiOS/commit/8b5f571b).

### OLED Always On Display

[Keep a late lock fade from blanking the clock](https://github.com/akshaynexus/OneiOS/commit/ac4fcb31)
on the S24 Ultra and other detected OLED panels. [Keep clock updates live at 1 Hz guest VSync](https://github.com/akshaynexus/OneiOS/commit/5feb7635)
during the hold, skip interactive performance hints and resume normal timing on wake.
[Pause unused motion sensors](https://github.com/akshaynexus/OneiOS/commit/db4ab00c) while retaining
orientation and wake inputs. [Keep short brightness ranges above the off step](https://github.com/akshaynexus/OneiOS/commit/d12b240e)
and [recognize localized model names](https://github.com/akshaynexus/OneiOS/commit/8a79592e).
[Samsung LCDs](https://github.com/akshaynexus/OneiOS/commit/336e7665) and
[disabled AOD](https://github.com/akshaynexus/OneiOS/commit/0d071408) stay dark on lock.
The physical panel still chooses its own supported refresh rate.

### Audio

[Prepare one stopped Android recording input](https://github.com/akshaynexus/OneiOS/commit/e8dfc51e)
[during iKernel startup](https://github.com/akshaynexus/OneiOS/commit/70d85342). The route uses
48 kHz mono PCM16 and the same voice-recognition source as
[iDroid](https://github.com/tiann/iDroid/blob/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1/app/src/dev/idroid/panel/MicLink.java).
Recording starts on guest demand, stops after about 200 ms of inactivity and discards unread audio
before the next recording. A request during initial preparation can still wait for Android.

[Pause playback after the speaker queue drains](https://github.com/akshaynexus/OneiOS/commit/acaa21ca)
and retain the next audio packet across resume.

### Wi-Fi

- **Joining after entering a password** — iOS [gets the association result immediately](https://github.com/akshaynexus/OneiOS/commit/dca81b31)
  and [reads a fresh result](https://github.com/akshaynexus/OneiOS/commit/6b831535) while the host obtains an address.
  A new attempt [ignores callbacks from the old one](https://github.com/akshaynexus/OneiOS/commit/c86874f4),
  [including a callback already being processed](https://github.com/akshaynexus/OneiOS/commit/6196c8c4).
  A WPA2 join can [choose a compatible radio](https://github.com/akshaynexus/OneiOS/commit/69b836ee)
  when another band with the same network name requires WPA3. An explicit access point choice still wins.
- **Control Center and Settings** — A tap in Control Center [disconnects from the network](https://support.apple.com/en-us/102412).
  The Wi-Fi switch stays on in Settings. The [host](https://github.com/akshaynexus/OneiOS/commit/4111b916)
  and [guest](https://github.com/akshaynexus/OneiOS/commit/09e7417d) now report that change to both clients
  before a new scan. [Carrier](https://github.com/akshaynexus/OneiOS/commit/4c699b84) and
  [address queries](https://github.com/akshaynexus/OneiOS/commit/e4693bce) no longer keep a disconnected network active.
  Turning Wi-Fi off in Settings powers down the radio. Leaving or retrying
  [interrupts a pending DHCP exchange](https://github.com/akshaynexus/OneiOS/commit/d08a5925).
  [Separate scan readers](https://github.com/akshaynexus/OneiOS/commit/943c0908) can finish their own network lists.
  Each client [drops its old list on power-off](https://github.com/akshaynexus/OneiOS/commit/acb04038),
  even if it [misses both switch changes](https://github.com/akshaynexus/OneiOS/commit/8839aa2b).

### Screen recording and AirPlay

- **Recording** — [Restore missing screen service listeners](https://github.com/akshaynexus/OneiOS/commit/0e434cc8)
  and [default ReplayKit to H.264](https://github.com/akshaynexus/OneiOS/commit/f7a094bc) when the preference is absent.
  The encoder [checks the requested hardware format](https://github.com/akshaynexus/OneiOS/commit/0e66496f)
  and [accepts split or packed video headers](https://github.com/akshaynexus/OneiOS/commit/ff62a3ca).
- **Mirroring** — Adapt [iDroid's AirPlay sender](https://github.com/tiann/iDroid/commit/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1)
  to the existing OneiOS encoder. [Transfer network policy between sender processes](https://github.com/akshaynexus/OneiOS/commit/51ba0238),
  [carry video traffic settings](https://github.com/akshaynexus/OneiOS/commit/a000e3f0),
  [use hardware rate control on matching firmware](https://github.com/akshaynexus/OneiOS/commit/e86e979f),
  [follow the negotiated frame rate](https://github.com/akshaynexus/OneiOS/commit/a0540e1b) and
  [recover from missing slices](https://github.com/akshaynexus/OneiOS/commit/c905a244).
  HEVC streams [keep the negotiated final byte](https://github.com/akshaynexus/OneiOS/commit/b19bf4d5)
  and [describe the actual bit depth](https://github.com/akshaynexus/OneiOS/commit/80747c03).

### Native runtime and graphics

- [Update the iDroid pin](https://github.com/akshaynexus/OneiOS/commit/f8384dc6) from
  [60710777 through 40914818](https://github.com/tiann/iDroid/compare/60710777...40914818).
  The Android build uses these guest sources and graphics libraries with the OneiOS Rust kernel.
  Changes specific to iDroid's Android app stay in the reference checkout.
- [Update Reims, Metal2Vulkan and Turnip](https://github.com/akshaynexus/OneiOS/commit/baa806ca) for
  [Maps routes](https://github.com/tiann/iDroid/pull/4083), [App Library transparency](https://github.com/tiann/iDroid/pull/4099)
  and [two-plane video](https://github.com/tiann/iDroid/pull/4075). Keep the
  [S23 Ultra drawing fixes](https://github.com/akshaynexus/OneiOS/commit/b9123d84).
  [Refresh performance hints](https://github.com/akshaynexus/OneiOS/commit/c868a169) when app threads exit.
- [Space out repeated memory-pressure restarts](https://github.com/akshaynexus/OneiOS/commit/556f020b)
  and [keep IOKit replies separate across threads](https://github.com/akshaynexus/OneiOS/commit/df306445).
  Older ARM CPUs can run [additional load and store instructions](https://github.com/akshaynexus/OneiOS/commit/5e54892e)
  and [scalar rounding instructions](https://github.com/akshaynexus/OneiOS/commit/8dbc16cc) in software.
- With CarPlay enabled, [route receiver touches to their own display](https://github.com/akshaynexus/OneiOS/commit/93d5aef3).
  A receiver reconnect leaves the phone's touchscreen alone.
- [Refresh the GPU core selection when available CPUs change](https://github.com/akshaynexus/OneiOS/commit/3eb7a595).
  The host still skips repeated scans during bursts of queue creation.
- [Check archive boundaries](https://github.com/akshaynexus/OneiOS/commit/6e255fbe) before extracting data,
  [allow a stopped V54 icon cache to be rebuilt with rollback](https://github.com/akshaynexus/OneiOS/commit/b941842e)
  and [combine repeated Mac pointer motion](https://github.com/akshaynexus/OneiOS/commit/00b4061f) while preserving button presses.

### Validation

**Host-tested only. Phone not booted.** Both S23 reports contained the same session.
Host replays covered kit recovery, the watchdog and later shutdown, S24 and S23 OLED brightness ranges,
the power socket, and two short recordings with a simulated 5.194 s input setup.
The ordered rendering test reduced eight barriers to two over nine reads with both textures pixel-exact.
Device checks remain for Weather data, repeated Settings transitions, frame pacing, audible playback,
clock visibility past the next minute, physical refresh rate and power consumption.

All 64 paired Wi-Fi runs passed with a simulated radio, including a rejected password,
a successful retry, a disconnect during DHCP and a rapid off/on in Settings.
The S23 Ultra and S24 Ultra logs only showed successful joins. The reported manual
join failure and stuck Wi-Fi indicator still need confirmation on a phone.
The GPU stack passed 91 Vulkan tests on each of two configurations. Four HEVC test
clips decoded with all 24 frame hashes intact. Physical microphone capture, screen
recording with audio and playback on an AirPlay receiver remain unverified.

## v0.1.111

Install **OneOS 0.5.217** (versionCode **346**, [OneOS #38](https://github.com/akshaynexus/OneOS/pull/38),
[app pin](https://github.com/akshaynexus/OneOS/commit/e8cfa2206f95f30702643803edd35819e04c85d1)) before
updating the **OneiOS runtime to 0.1.111**. Stop iOS first. The new app checks for missing native services
during the update. An existing iKernel installation can keep its image and data.

### Galaxy S24 Ultra · SM-S928B · 24B156 ([#467](https://github.com/akshaynexus/OneiOS/issues/467))

- **Heat and frame pacing** — [Stop one late frame from restarting CPU and GPU boosts](https://github.com/akshaynexus/OneiOS/commit/867a61d7) during continuous 120 Hz redraws. After the burst, GPU demand can keep the GPU clock up while the CPU thread minimums return to normal. Touch and wake still boost immediately. The 55 °C battery return and latched 60% CPU ceiling remain in force.
- **True Tone** — [Keep the white point neutral when the light sensor reports zero lux](https://github.com/akshaynexus/OneiOS/commit/52d9cd7b). Auto-brightness still sees the original reading.
- **AirDrop and Quick Share** — [Listen during both halves of the discovery schedule](https://github.com/akshaynexus/OneiOS/commit/dbeb849b) when sharing a channel with Wi-Fi, with the same time away from the Wi-Fi network.

### Recording on both devices

- **Voice Memos** — [Try low-latency microphone input on demand](https://github.com/akshaynexus/OneiOS/commit/79c818bd) with shared AudioRecord as the fallback. Both reports showed recording attempts ending before the microphone opened.
- **Camera audio** — [Use the microphone layout the bridge supplies](https://github.com/akshaynexus/OneiOS/commit/43bcbdda) so duplicated mono samples stay out of the unsupported cinematic microphone-array path.

### Galaxy S26 Ultra · SM-S948B · 24C69 ([#468](https://github.com/akshaynexus/OneiOS/issues/468))

- **Camera and flashlight** — [Reopen the rear camera when switching from Photo to fixed-rate Video](https://github.com/akshaynexus/OneiOS/commit/0e2a17b6) and [keep torch control with Samsung’s camera helper](https://github.com/akshaynexus/OneiOS/commit/b2eb9ab0).
- **Weather** — [OneOS #38](https://github.com/akshaynexus/OneOS/pull/38) [restores a missing service kit on update](https://github.com/akshaynexus/OneOS/commit/2aa02527) for eligible phone-built images and [protects the installed kit during cleanup](https://github.com/akshaynexus/OneOS/commit/6c569291). The runtime and updater respect [disabled image overlays](https://github.com/akshaynexus/OneiOS/commit/7392b969) and [explicit configuration](https://github.com/akshaynexus/OneiOS/commit/caf439cc). Both reports from this phone showed the service off with no kit staged.
- **Maps 3D** — Corrected Vulkan [attachment layouts](https://github.com/akshaynexus/OneiOS/commit/9e3ac685), [pixel barriers](https://github.com/akshaynexus/OneiOS/commit/5e2d1dbc), [two-plane texture reads](https://github.com/akshaynexus/OneiOS/commit/fc719ed3) and [stale vertex data](https://github.com/akshaynexus/OneiOS/commit/4fbd9111). The log did not tie the refused draw to the Colosseum scene. That scene still needs a visual check.

### Validation

**Host-tested only. Phone not booted.** The kernel and runtime suites passed, including the battery return,
[Android lint](https://github.com/akshaynexus/OneiOS/commit/fb8ce6ed), package reproducibility,
[speaker timing](https://github.com/akshaynexus/OneiOS/commit/42691c40) and the six-gap S24 Ultra replay. The tooling and OneOS tests passed.
The iKernel camera provider was cross-built. All 159 Metal patches applied to the pinned source, then the
[35 focused and 57 broader tests](https://github.com/akshaynexus/OneiOS/commit/f71f47ca) passed on software and hardware Vulkan with no validation errors.

On the S24 Ultra, compare case temperature and frame timing during unattended redraws and touch, then
check True Tone and Quick Share discovery. On both devices, save and play a short Voice Memo. On the
S26 Ultra, check rear video with sound, sustained torch, Weather and the Colosseum in 3D.

## v0.1.110

**Fixes Dynamic Island / Now Playing / SpringBoard stalls and S25 Ultra thermal backoff oscillation ([#463](https://github.com/akshaynexus/OneiOS/issues/463)), `reims-vgpu`/`metal2vulkan` integer imageblock slice specialization for `postDemosaicProcStage_dotFix` ([#463](https://github.com/akshaynexus/OneiOS/issues/463)), Google Maps 3D `FetchedAttachment` refusals and Apple/Google Maps CPU+GPU acceleration ([#464](https://github.com/akshaynexus/OneiOS/issues/464)), quiet iKernel speaker audio / system sound and cancelled slow microphone opens ([#463](https://github.com/akshaynexus/OneiOS/issues/463), [#464](https://github.com/akshaynexus/OneiOS/issues/464)), Weather / `weatherd` `LaunchEvents` and native SAPD staged-kit fallback ([#464](https://github.com/akshaynexus/OneiOS/issues/464)), Galaxy S26 Ultra haptics ([#464](https://github.com/akshaynexus/OneiOS/issues/464)), and rear camera video / `DeviceConfiguration` preparation ([#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Update the OneiOS runtime (`0.1.110`); OneOS APK remains at the latest `oneios` commit (`0.5.214`, versionCode `343`, [OneOS 35760d13](https://github.com/akshaynexus/OneOS/commit/35760d13)). **Host-tested and cross-built only; not yet booted on a phone.**

### GPU, Maps Rendering & Display ([#466](https://github.com/akshaynexus/OneiOS/pull/466))

- **Integer imageblock compute slice specialization ([f6db6a6f](https://github.com/akshaynexus/OneiOS/commit/f6db6a6f), [907b7991](https://github.com/akshaynexus/OneiOS/commit/907b7991), [5fe84e88](https://github.com/akshaynexus/OneiOS/commit/5fe84e88), [#463](https://github.com/akshaynexus/OneiOS/issues/463)).** Added `metal2vulkan` patches `0027`–`0029` to resolve signed/unsigned storage texture types from bound compute views at dispatch (fixing `NeedsInput(StorageTextureFormat)` refusals on `H13FastPostDemosaicProc::postDemosaicProcStage_dotFix`) and route the Mali subpass workaround through the driver table.
- **Google Maps 3D `FetchedAttachment` & Maps route rendering ([b238c7a7](https://github.com/akshaynexus/OneiOS/commit/b238c7a7), [7bd6bd07](https://github.com/akshaynexus/OneiOS/commit/7bd6bd07), [6bdc4f27](https://github.com/akshaynexus/OneiOS/commit/6bdc4f27), [448a8b46](https://github.com/akshaynexus/OneiOS/commit/448a8b46), [7d8b3f07](https://github.com/akshaynexus/OneiOS/commit/7d8b3f07), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Added `metal2vulkan` patches `0030`–`0036` and `reims-vgpu` patches `0026`–`0028` to preserve input-attachment capability on linear buffer-backed render targets (including late layout retries, fixing `Unsupported(Draw { kind: FetchedAttachment })`), pull scaled integer vertex attributes for Maps routes, avoid PowerVR multisample tile reads alongside the Mali driver table, and preserve App Library XR10 IOSurface alpha across views.
- **GPU completion reply stall fix ([9afe2ba3](https://github.com/akshaynexus/OneiOS/commit/9afe2ba3), [#463](https://github.com/akshaynexus/OneiOS/issues/463)).** Allowed interrupt replies to proceed while a presenter waits for control-ring space, preserving frame order and preventing stale blank requests.

### Maps CPU/GPU Scheduling, Memory & Thermal Stability ([#466](https://github.com/akshaynexus/OneiOS/pull/466))

- **ADPF frame hints & CPU/GPU scheduling ([2212d2af](https://github.com/akshaynexus/OneiOS/commit/2212d2af), [20a7b794](https://github.com/akshaynexus/OneiOS/commit/20a7b794), [53d15ebe](https://github.com/akshaynexus/OneiOS/commit/53d15ebe), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Ported upstream iDroid v0.11.0 ADPF frame-hint accounting for participating app main-thread CPU time (`frame_hint/guest.rs`), panel-derived ADPF targets, the 31-thread ADPF binder cap, and direct-present hints without copy notices.
- **Memory & GPU lifetime fast paths ([d01ba278](https://github.com/akshaynexus/OneiOS/commit/d01ba278), [4f8b9e7e](https://github.com/akshaynexus/OneiOS/commit/4f8b9e7e), [46f82db5](https://github.com/akshaynexus/OneiOS/commit/46f82db5), [69ce4156](https://github.com/akshaynexus/OneiOS/commit/69ce4156), [f72c456f](https://github.com/akshaynexus/OneiOS/commit/f72c456f), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Reused fresh anonymous region metadata for `VM_SHARE` and `mach_vm_region`, deferred busy IOSurface retirement off the guest thread, retired small in-place GPU blocks on device confirmation, verified present wait wire fields against Reims headers, and answered IOGPU role, KGSL `gpubusy`, and tickless `NO_HZ_IDLE` `processor_load` queries.
- **Foreground media protection & S25 Ultra thermal backoff hysteresis ([dfe1d946](https://github.com/akshaynexus/OneiOS/commit/dfe1d946), [141efbb7](https://github.com/akshaynexus/OneiOS/commit/141efbb7), [177e4b6c](https://github.com/akshaynexus/OneiOS/commit/177e4b6c), [#463](https://github.com/akshaynexus/OneiOS/issues/463)).** Excluded 10 foreground media, Now Playing, Live Activity/widget, camera, and audio processes from background clamps, required 1 s sustained S25 Ultra HEAVY pressure with 5 s cooldown hysteresis (keeping TRAPPING and the 55 C battery safeguard immediate), and moved `/proc` descendant scans onto a dedicated worker thread.

### Audio & Haptics ([#466](https://github.com/akshaynexus/OneiOS/pull/466))

- **iKernel speaker volume pinning & system sound ([6ce79e89](https://github.com/akshaynexus/OneiOS/commit/6ce79e89), [#463](https://github.com/akshaynexus/OneiOS/issues/463), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Pinned Android's live speaker media index to maximum during iKernel takeover (recovering muted 0/15 and restarted `audioserver` policies) and restored One UI's exact original index on exit or signal, applying iOS `IDVL` gain once with no double attenuation.
- **Close cancelled slow microphone opens before `requestStart` ([f5fdae49](https://github.com/akshaynexus/OneiOS/commit/f5fdae49), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Avoids wasted Android 17 `audioserver` `requestStart`/`requestStop` binder timeouts when the guest stops capture during a slow input open.
- **Galaxy S26 Ultra haptics ([932a3d28](https://github.com/akshaynexus/OneiOS/commit/932a3d28), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Restored router-shaped `on(ms) + setAmplitude()` transients as default on Treble `IVibrator` HALs (gating `compose()` behind `ONEIOS_HAPTIC_COMPOSE=1` with a 0.20 scale floor, S24 Ultra `evdev` defaults unchanged) and fixed premature `VIB_SET_AMPLITUDE` before `VIB_ON` on transient-to-sustain transitions.

### Weather, SAPD, Camera & Firmware Preparation ([#466](https://github.com/akshaynexus/OneiOS/pull/466))

- **Weather `weatherd` `LaunchEvents` & native SAPD fallback ([322d5d38](https://github.com/akshaynexus/OneiOS/commit/322d5d38), [ff739b55](https://github.com/akshaynexus/OneiOS/commit/ff739b55), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Preserved and restored `com.apple.weatherd` firmware `LaunchEvents` across fresh and upgraded iPhone roots (`p1-2-v30`), added `/data/sapd-kit` fallback and explicit `ikernel: sapd:` diagnostics, added `WeatherFace.appex` and `WeatherWidget.appex` to `mescal_client`, and updated `patches` reporting for `24C69` native sets.
- **Rear camera video & `DeviceConfiguration` ([9d53ad52](https://github.com/akshaynexus/OneiOS/commit/9d53ad52), [b4cb8bdd](https://github.com/akshaynexus/OneiOS/commit/b4cb8bdd), [#464](https://github.com/akshaynexus/OneiOS/issues/464)).** Preserved V54 rear video modes, supported 4:3 MultiCam back-camera formats, microphone presets, and existing-root `prepare-v54`/`sync-v54` refresh, and restored `DeviceConfiguration` services on demand.

## v0.1.109

**Fixes iKernel microphone open-flag translation ([#453](https://github.com/akshaynexus/OneiOS/issues/453), [#460](https://github.com/akshaynexus/OneiOS/issues/460)), iKernel camera video geometry and live graph output alignment ([#453](https://github.com/akshaynexus/OneiOS/issues/453), [#460](https://github.com/akshaynexus/OneiOS/issues/460)), bounded same-connection RAW16-to-YUV camera recovery ([#452](https://github.com/akshaynexus/OneiOS/issues/452)), Galaxy S26 Ultra boot ceiling fallback ([#451](https://github.com/akshaynexus/OneiOS/issues/451)), Galaxy S25 Ultra CPU restore failsafe false positives ([#449](https://github.com/akshaynexus/OneiOS/issues/449)), misleading `xnuhost.conf` error reporting ([#425](https://github.com/akshaynexus/OneiOS/issues/425)), Gunyah temproot late-load preflight ([#431](https://github.com/akshaynexus/OneiOS/issues/431)), hosted XNU clean shutdown/restart ([#459](https://github.com/akshaynexus/OneiOS/issues/459)), `backboardd` post-HID zero-swaps recovery ([#414](https://github.com/akshaynexus/OneiOS/issues/414)), and adds the experimental Galaxy S25 FE (`SM-S731B`) hosted-2D host profile ([#432](https://github.com/akshaynexus/OneiOS/issues/432)).** Update the OneiOS runtime (`0.1.109`); OneOS APK remains at the latest `oneios` commit (`0.5.214`, versionCode `343`, [OneOS 35760d13](https://github.com/akshaynexus/OneOS/commit/35760d13)). **Host-tested and cross-built only; not yet booted on a phone.**

### iKernel Microphone, Camera Video & Foldables ([#461](https://github.com/akshaynexus/OneiOS/pull/461))

- **Microphone open-flag translation ([82ca4a58](https://github.com/akshaynexus/OneiOS/commit/82ca4a58), [#453](https://github.com/akshaynexus/OneiOS/issues/453), [#460](https://github.com/akshaynexus/OneiOS/issues/460)).** Removed the duplicate Darwin `dflags` match arms in `runtime/ikernel/src/bsd.rs` so `/dev/oneios-mic` and `/dev/oneios-mic-demand` receive Linux-translated `lflags` (`O_NONBLOCK`), fixing `audiomxd: pcm REFUSED: iOS has no microphone (errno 13)` on iKernel boots.
- **iKernel camera video geometry & live graph outputs ([c2eedf7d](https://github.com/akshaynexus/OneiOS/commit/c2eedf7d), [#453](https://github.com/akshaynexus/OneiOS/issues/453), [#460](https://github.com/akshaynexus/OneiOS/issues/460)).** Fixed iKernel video format descriptions, compatible live Photo/Video graph transitions, partial output updates, and stale callback handling in `userland/ikernel-camera/formats.inc` and `build_ikernel_guest.rs` while preserving high-resolution stills.
- **Bounded same-connection RAW16-to-YUV camera recovery ([99fc53b9](https://github.com/akshaynexus/OneiOS/commit/99fc53b9), [#452](https://github.com/akshaynexus/OneiOS/issues/452)).** Retries a timed-out automatic RAW16 camera start once in YUV on the same connection in `camera_link.rs`, preserving explicit RAW settings and S24 Ultra defaults.
- **Galaxy Z Fold5 panel, touch, and hinge evidence ([e41dea06](https://github.com/akshaynexus/OneiOS/commit/e41dea06), [#453](https://github.com/akshaynexus/OneiOS/issues/453)).** Recorded verified One UI inner/cover DRM, CRTC, backlight, touch (`tsp1`/`tsp2`), `SW_LID`, and hinge measurements in `docs/foldables.md` and updated `docs/hardware.md`.

### Takeover CPU Caps, Return Failsafe, Config Errors & Gunyah Temproot ([#461](https://github.com/akshaynexus/OneiOS/pull/461))

- **Galaxy S26 Ultra boot ceiling fallback ([8195828f](https://github.com/akshaynexus/OneiOS/commit/8195828f), [#451](https://github.com/akshaynexus/OneiOS/issues/451)).** Scoped to `S26_SOC_POLICY=1` in `oneios_switch.sh`: defers releasing Samsung `cpufreq_max_limit` until per-policy `scaling_max_freq` writability is verified, falls back to `cpufreq_max_limit` for boot ceilings and thermal caps when per-policy writes return `Permission denied`, and still returns safely if verified readbacks fail. Battery >= 55 C return and 60% cap latch are unchanged.
- **Galaxy S25 Ultra CPU restore failsafe ([8195828f](https://github.com/akshaynexus/OneiOS/commit/8195828f), [#449](https://github.com/akshaynexus/OneiOS/issues/449)).** `oneios_return.sh` restores `cpufreq_max_limit`/`cpufreq_min_limit` first, retries failed `scaling_max_freq` writes once, and avoids false failsafes when verified readbacks already meet or exceed One UI's saved frequency while keeping the failsafe whenever a policy remains capped or unreadable.
- **Surface `xnuhost.conf` parse errors verbatim ([8195828f](https://github.com/akshaynexus/OneiOS/commit/8195828f), [#425](https://github.com/akshaynexus/OneiOS/issues/425)).** `oneios_switch.sh` preserves raw `xnuhost --host-info --config` diagnostics and prints `bad setting` errors (with a `boot-args-add=` hint for `oneios-*` keys) instead of misdiagnosing them as an old runtime.
- **Gunyah temproot late-load hugepage preflight ([2c580ba2](https://github.com/akshaynexus/OneiOS/commit/2c580ba2), [#431](https://github.com/akshaynexus/OneiOS/issues/431)).** `oneios_gunyah.sh` attempts synchronous runtime loading of `gh_hugepage_reserve.ko` and bounded live acquisition on Switch when the module was not loaded at early boot, keeping the 288 MiB and Stage-2 safety limits and updating `docs/gunyah.md`.

### Hosted XNU, Device Profiles & `backboardd` Recovery ([#461](https://github.com/akshaynexus/OneiOS/pull/461))

- **Hosted XNU clean shutdown and restart ([c3e0515b](https://github.com/akshaynexus/OneiOS/commit/c3e0515b), [#459](https://github.com/akshaynexus/OneiOS/issues/459)).** Added `kernel/patches/oneios-hosted/0135-hosted-halt-restart.patch` so hosted XNU hands off guest shutdown/restart to `hosted_halt(XH_HALT_OFF / XH_HALT_RESTART, 0)` after PM quiescence instead of hitting the 30 s `Halt/Restart Timed Out @IOPlatformExpert.cpp:892` panic (`exit 4`) on newly built hosted kernels.
- **Experimental Galaxy S25 FE (`SM-S731B` / `r13s` / `s5e9945`) hosted-2D host profile ([279a278f](https://github.com/akshaynexus/OneiOS/commit/279a278f), [#432](https://github.com/akshaynexus/OneiOS/issues/432)).** Added strict exact-tuple matching, `profiles/host-galaxy-s25-fe-s5e9945.toml`, `devices.json` entry (`24B156`, experimental/untested, takeover off), and unit tests.
- **`backboardd` post-HID zero-swaps recovery ([fcc8c7ae](https://github.com/akshaynexus/OneiOS/commit/fcc8c7ae), [#414](https://github.com/akshaynexus/OneiOS/issues/414)).** Extended `ikernel`'s bounded single-restart startup recovery to also dump stacks and restart once if `backboardd` opens HID yet still produces zero display swaps after a 12 s grace window.

## v0.1.108

**Fixes iOS 27.3 (`24C69`) on-device image builds ([#442](https://github.com/akshaynexus/OneiOS/issues/442), [#445](https://github.com/akshaynexus/OneiOS/issues/445), [#446](https://github.com/akshaynexus/OneiOS/issues/446), [#448](https://github.com/akshaynexus/OneiOS/issues/448), [#450](https://github.com/akshaynexus/OneiOS/issues/450)) and `24C69` iKernel root preparation, and includes Galaxy Z Fold5 ([#444](https://github.com/akshaynexus/OneiOS/issues/444)) camera/torch, mic, Bluetooth Skywalk, PCC, pacing, and profile fixes.** Update both the OneOS APK (`0.5.214`, versionCode `343`) and the OneiOS runtime (`0.1.108`). **Host-tested and cross-built only; not yet booted on a phone.**

### iOS 27.3 (`24C69`) Image Build & iKernel Preparation

- **Root tweaks accept iOS 27.3 (`24C69`) without `--any-version` ([afce2fbb](https://github.com/akshaynexus/OneiOS/commit/afce2fbb), [#443](https://github.com/akshaynexus/OneiOS/pull/443)).** Added `"24C69" = "27.3"` to `userland/config/device-iphone18,2.toml` `[builds]`, enabled `24C69` for `--camera-most-compatible`, and recorded `24C69`'s verified QuartzCore `preferredScale` offset (`0x3fd8e44`). Fixes the `make-image` `step tweaks` failure on `v0.1.107` ([#442](https://github.com/akshaynexus/OneiOS/issues/442), [#445](https://github.com/akshaynexus/OneiOS/issues/445), [#446](https://github.com/akshaynexus/OneiOS/issues/446), [#448](https://github.com/akshaynexus/OneiOS/issues/448), [#450](https://github.com/akshaynexus/OneiOS/issues/450)); users whose earlier run stopped at `step tweaks` automatically reuse their decrypted `24C69` images in `make/inputs/`.
- **Fixed `24C69` `image/manifest.json` schema check in iKernel `prepare-v54` & repair ([ae9fff8a](https://github.com/akshaynexus/OneiOS/commit/ae9fff8a)).** `prepare_v54::staged_volume_pins` now reads top-level `name`/`format`/`build`/`device` from `image/manifest.json` (matching `oneios-image`'s actual manifest format rather than nested `os.{build,device}`), unblocking first-time iKernel root preparation and repair on staged `24C69` images.
- **Updated `devices.json` / `lib/devices.json` catalog for `24C69` ([ae9fff8a](https://github.com/akshaynexus/OneiOS/commit/ae9fff8a)).** Added iOS 27.3 (`24C69`) to `oneios-tool devices --json` and regenerated the committed `devices.json`.

### Galaxy Z Fold5 & Device Profiles ([215f17f4](https://github.com/akshaynexus/OneiOS/commit/215f17f4), [#447](https://github.com/akshaynexus/OneiOS/pull/447), [OneOS 35760d13](https://github.com/akshaynexus/OneOS/commit/35760d13))

- **Galaxy Z Fold5 (`#444`) hardware & runtime fixes ([#447](https://github.com/akshaynexus/OneiOS/pull/447)).** Added HIDL camera sensor/torch support, microphone link fixes, Bluetooth Skywalk nexus support in `ikernel`, display KMS CTM / PCC and frame pacing improvements, and host profile updates.
- **Registered Fold5/6/7, Flip5/6/7, and S23+/S23U profile IDs in OneOS ([OneOS 35760d13](https://github.com/akshaynexus/OneOS/commit/35760d13), [OneOS#36](https://github.com/akshaynexus/OneOS/pull/36)).** Ensures those models resolve their built-in OneOS profile IDs cleanly.

## v0.1.107

**iKernel is now the recommended default runtime engine on supported iOS 27 phones, and Gunyah is clearly marked very experimental / not recommended and opt-in only.** Update the OneOS APK (`0.5.213`, versionCode `342`) and OneiOS runtime (`0.1.107`). **Host-tested and cross-built only; not yet booted on a phone.**

### Runtime Engine Defaults & Picker ([f292c19c](https://github.com/akshaynexus/OneiOS/commit/f292c19c), [OneOS 5d7e3128](https://github.com/akshaynexus/OneOS/commit/5d7e3128))

- **iKernel (`Native`) recommended and selected by default on supported iOS 27 phones.** On supported iOS 27 devices (Galaxy S24 Ultra, S25/S25+/S25 Ultra, S26/S26 Ultra, S23 series, Z Fold5/6/7, Z Flip5/7, and compatible devices), OneOS automatically selects **iKernel (Native) · Recommended** as soon as a runtime with `bin/ikernel` and `bin/ikernel-gpuhost` is staged, without overriding explicit Hosted XNU or Gunyah choices. Hosted-only devices (Galaxy A35, A55, A56, S22+, or `20F66` images) stay on **Hosted XNU**.
- **Engine picker reordered to match stability.** **Runtime engine** now lists **iKernel (Native) · Recommended** at the top, **Hosted XNU** in the middle above Gunyah, and **Gunyah (native VM · Very experimental · Not recommended)** at the bottom.
- **Gunyah is opt-in only and clearly warned everywhere.** Removed automatic Gunyah selection on every phone (including Galaxy S25), enabled the one-time experimental/not-recommended disclaimer on all phones before first opt-in, and hid **Prepare Gunyah guest** on the main iOS page unless Gunyah is explicitly selected.

### Included from `v0.1.106`

- iOS 27.3 (`24C69`) default image across Hosted XNU and iKernel, direct `24C69` iKernel preparation, overhauled iOS storage management, `#436` AppUpdater busy-check fix, and `#435` Gunyah hugepage preflight/early-boot settings & plain-English error messages.

## v0.1.106

**iOS 27.3 (`24C69`) is now the default image across Hosted XNU and iKernel, iOS storage management lets you see and delete unused images/engines cleanly, and fixes for in-app update errors ([#436](https://github.com/akshaynexus/OneiOS/issues/436)) and Gunyah hugepage preflight ([#435](https://github.com/akshaynexus/OneiOS/issues/435)).** Update both the OneiOS runtime (`0.1.106`) and the OneOS APK (`0.5.212`, versionCode `341`). **Host-tested and cross-built only; not yet booted on a phone.**

### iOS 27.3 (`24C69`) Default & Engine Alignment

- **iOS 27.3 (`24C69`) is the default image for every engine ([120c5105](https://github.com/akshaynexus/OneiOS/commit/120c5105), [OneOS a4d8fe5f](https://github.com/akshaynexus/OneOS/commit/a4d8fe5f)).** Both OneOS's **Make iOS image** flow and `oneios-tool serve` now default to iOS 27.3 (`24C69`, falling back to `24B156` only on older runtimes without `24C69`), and `oneios-image` accepts `24C69` / `ios-27.3-24C69` profile aliases.
- **iKernel prepares directly from `24C69` images ([120c5105](https://github.com/akshaynexus/OneiOS/commit/120c5105)).** `oneios-phone`'s `ikernel prepare-v54` and repair flows now accept staged `24C69` images directly (verifying `manifest.json`, `image.sha256`, Apple's pinned `24C69` `os.root_hash`/`system.root_hash` SHA-384s, `DeviceTree.v54ap.im4p`, and `SystemVersion.plist`), removing the old two-stage `24B156` -> `24C69` setup mismatch where iKernel booted iOS 27.3 while Hosted XNU stayed on an older build.
- **One-tap alignment when Hosted XNU and iKernel differ ([OneOS a4d8fe5f](https://github.com/akshaynexus/OneOS/commit/a4d8fe5f)).** `OneiosActivity` and the **iOS storage** dialog now clearly show when Hosted XNU and iKernel are on different iOS builds and offer a direct **Update Hosted XNU to iOS 27.3** action so both engines share the same iOS 27.3 image.

### iOS Storage Management

- **See and delete unused builds, old engine copies, and caches on every engine ([OneOS a4d8fe5f](https://github.com/akshaynexus/OneOS/commit/a4d8fe5f)).** `oneios_root.sh` (`do_status`, `storage show`, `storage clean`, `remove-old-ios`) and `OneiosUsageDialog` now report `native <build>` and replaced native copies on every engine (not only when iKernel is selected) and break down space clearly into active iOS image, Hosted XNU data, iKernel copy, old/replaced iOS builds (including leftover `.v54-*` firmware `.dmg.aea`, `disks`, `.removing-*`, `.prepare`), downloads/build caches (including inactive `kb-*`, `image.old-*`, `runtime.old-*`, `.ikernel-*` repair dirs, `sapd-kit`), kept older kernel, and Gunyah guest.
- **Safe deletion of inactive engine copies.** You can delete the unused iKernel copy while using Hosted XNU/Gunyah, or delete unused Hosted XNU data while using iKernel/Gunyah, without touching your active iOS installation.

### App Updater Fix ([#436](https://github.com/akshaynexus/OneiOS/issues/436))

- **Fix false `"OneOS is busy"` error when tapping Download & Install ([c39f28e3](https://github.com/akshaynexus/OneiOS/commit/c39f28e3), [OneOS e3dd3ee8](https://github.com/akshaynexus/OneOS/commit/e3dd3ee8)).** `AppUpdater.install()` previously blocked whenever any background job was active — including automatic read-only status, stage, and log checks (`StageCheck`, `OneiosJob` checks, read-only `oneios-tool` queries, `LogJob`, `OldStagesJob` listing) that start on resume right as the update banner appears. Installing an APK update now ignores read-only checks and only blocks while an actual mutating setup, write, delete, resize, or switch job is running.

### Gunyah Hugepage Preflight & Error Messages ([#435](https://github.com/akshaynexus/OneiOS/issues/435))

- **Complete early-boot `gh-hugepage-reserve` settings and automatic repair ([c39f28e3](https://github.com/akshaynexus/OneiOS/commit/c39f28e3)).** `gh-hugepage-reserve` now ships full early-boot reservation defaults (`pool_want=512`, `pool_want_with_cma=2048`, `cma_reservoir_floor_mb=1536`, `cma_movable_lever=hook`, `system_reserve_mb=768`, `boot_acquire=3`, `boot_acquire_runs=3`, `boot_acquire_wait=25`), and `oneios_gunyah.sh` automatically repairs legacy 3-line `settings.prop` files and clears stale `disable`/`crash`/`stamp` markers on Switch while staying read-only on status polls.
- **Wait for active `boot_acquire`, try a bounded live harvest, and report diagnostics ([c39f28e3](https://github.com/akshaynexus/OneiOS/commit/c39f28e3)).** When `gh_hugepage_reserve` is already loaded with fewer than 144 pages (288 MiB), Switch preflight waits briefly if early-boot `acquire_active=1` is still running, attempts a bounded live `acquire` pass (`3 -> 2 -> 1`) before stopping One UI, and includes `boot_acquire`, `acquire_mode`, and `acquire_stop_reason` in any refusal. Stage 1 post-One-UI harvest also falls back cleanly to `acquire=1`.
- **Plain-English Gunyah preflight messages in OneOS ([OneOS e3dd3ee8](https://github.com/akshaynexus/OneOS/commit/e3dd3ee8)).** Added dedicated `OneiosPlain` mappings for Gunyah hugepage, reboot, device, runtime, and guest preflight refusals instead of falling back to generic `"OneiOS reported an error"`.

### Hosted XNU Metal

- Continues shipping `UniXNU/NativeMetal` (`NativeAdrenoMetalV2`, direct `AIR -> NIR -> IR3` + Adreno PM4 across `24C69`, `24B156`, and `24A446`; [908a51db](https://github.com/akshaynexus/OneiOS/commit/908a51db)).

## v0.1.105

**Hosted XNU (`xnuhost`) switched to `UniXNU/NativeMetal` (`metal2vulkan-rt` disabled for `xnuhost`) and full iOS 27.3 (`24C69`) hosted runtime support.** Update both the OneiOS runtime (`0.1.105`) and the OneOS APK (`0.5.210`, versionCode `339`). **Host-tested and cross-built/audited only; not yet booted on a phone.**

### Hosted XNU Metal (`UniXNU/NativeMetal`, [#428](https://github.com/akshaynexus/OneiOS/pull/428))

- **Default `xnuhost` Metal runtime switched to `UniXNU/NativeMetal` (`NativeAdrenoMetalV2`); `metal2vulkan-rt` disabled for `xnuhost` ([1cf270fb](https://github.com/akshaynexus/OneiOS/commit/1cf270fb), [#428](https://github.com/akshaynexus/OneiOS/pull/428)).** Hosted XNU (`24B156`, `24A446`, and `24C69`) now ships `NativeAdrenoMetal.bundle` built directly from pinned `UniXNU/NativeMetal` (`24d15979`) + static Mesa `NIR -> IR3` compiler archives (`mesa-unixnu` `85fda3b3`), emitting Adreno 740/750 PM4 over `xnuhost`'s `AGXDeviceUserClient` (`0x4149`) -> `drm2kgsl` -> `/dev/kgsl-3d0` with zero `metal2vulkan`, Turnip/Vulkan (`libvulkan_freedreno.dylib`), or `libLLVM` runtime linkage. `iKernel` continues to use `reims-graphics` + `ikernel-gpuhost`. `--metal-rt` remains available as an explicit build-time fallback.
- **Clean sidecar upgrades from `metal2vulkan-rt` to `UniXNU/NativeMetal`.** `oneios-tool image addon-merge --replace` (`oneios-ios` `addon::replace`) now drops stale members of any replaced `addons/<Name>.bundle/` (such as leftover `libvulkan_freedreno.dylib`), and `build_package.rs` refuses mixing `UniXNU/NativeMetal` and `metal2vulkan-rt` bundles across builds in one runtime archive.

### Hosted XNU iOS 27.3 (`24C69`) support

- **Hosted `24C69` XNU kernel (`kernel/24C69/xnu.macho`) pinned and packaged.** Added `0134-ios273-launch-constraint-data.patch` (iOS 27.3 AMFI launch-constraint accessors under `#if XNU_HOSTED`), enabled `oneios-tool build kernel --profile 24C69`, and published/pinned [`kernel-xnu-12377.121.6-ios-27.3-24C69-ded473287616`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.3-24C69-ded473287616) (prelink audit against `24C69` kernelcache: 2712 paired, 666 good stubs, 0 failures) alongside `24B156` and `24A446` in `kernel/release-kernel.txt`.
- **Hosted `24C69` boot add-on, guest plug-in, prelink KB, and `@3x` UI scale fixups.** Packaged `kernel/24C69/gpuaddon` (with `UniXNU/NativeMetal` + compat dylibs), `lib/guest/24C69/NativeAdrenoMetal.bundle`, and `lib/kb/24C69/` in the runtime archive so existing `24C69` images boot with `xnuhost` and can update kernels on-device; added verified `24C69` `-[CADisplayMode preferredScale]` offsets (`3fd8e94`, `3fd8ea8`) to `xnuhost` `SCALE_FIXUPS_3X`.
- **OneOS APK (`0.5.210`, [782ecb62](https://github.com/akshaynexus/OneOS/commit/782ecb62)).** `OneiosImageChoice` now recognizes `24C69` (`IOS_27_3`, `ios-27.3-iPhone18-2.toml`) for staged 27.3 image metadata and on-device kernel updates while preserving existing 24B156 + iKernel 27.3 upgrade flows.

## v0.1.104

**Gunyah early-boot hugepage preflight ([#433](https://github.com/akshaynexus/OneiOS/issues/433)) and AirDrop Wonder 1.6 schedule fix ([#415](https://github.com/akshaynexus/OneiOS/issues/415)).** Update the OneiOS runtime to `0.1.104` (OneOS APK remains `0.5.209`). Host-tested and cross-built only; not yet booted on a phone by the maintainers (report #433 confirmed `v0.1.102` iKernel booted in 8.3 s and ran 28 minutes with 0 crashes on Galaxy S26 Ultra).

### Gunyah

- **Check and stage `gh-hugepage-reserve` BEFORE stopping One UI ([#433](https://github.com/akshaynexus/OneiOS/issues/433), [#431](https://github.com/akshaynexus/OneiOS/issues/431)).** `oneios_gunyah.sh --check-stage` now checks `/sys/module/gh_hugepage_reserve/parameters` (`pool_avail + pool_cma >= 144` pages = 288 MiB) while One UI is still running. On Switch, if `/data/adb/modules/gh-hugepage-reserve` is missing, preflight installs it right away and asks you to reboot once so KernelSU reserves 2 MiB hugepages at early boot — avoiding a wasted One UI teardown, soft-reboot, and false crash report. On status polls (`ONEIOS_CHECK_QUICK=1`), it stays read-only. Setting `gunyah-force=1` overrides the preflight guard.
- **Silence `/dev/watchdog: Device or resource busy` shell stderr noise** in `oneios_gunyah.sh` on GKI 6.12 kernels.

### AirDrop / AWDL

- **Fix `SET_CHANNEL_SCHEDULE_REQ failed (Argument list too long)` (`-E2BIG`) on Wonder 1.6+ radios ([#415](https://github.com/akshaynexus/OneiOS/issues/415), spotted in report 44 on S26 Ultra).** `PhoneWonder::vendor` and `Genl::request` in `runtime/bridges/wifi/wlan.rs` capped vendor payloads at 208 B and netlink requests at 512 B, rejecting the 16-slot AWDL channel schedule (~520 B vendor data / ~596 B netlink message) before it ever reached the Wi-Fi driver. Raised `VENDOR_NL_BUF` to 1088 B and `GENL_REQUEST_MAX` to 2048 B so Wonder 1.6 radios actually receive the full 16-slot schedule.

## v0.1.103

**Gunyah S25 Ultra OOM, unwanted reboot, and HAL-free audio fixes ([#431](https://github.com/akshaynexus/OneiOS/issues/431)).** Update the OneiOS runtime to `0.1.103` (OneOS APK remains `0.5.209`). Host-tested and cross-built only; not yet booted on a phone by the maintainers.

### Gunyah

- **Prevent Stage-2 OOM (`Out of memory (os error 12)`) when 2 MiB hugepages are scarce ([#431](https://github.com/akshaynexus/OneiOS/issues/431)).** `oneios_gunyah.sh` previously forced `--mem 2048` even when `gh_hugepage_reserve` only harvested 60 MiB of 2 MiB folios, pushing 1926 MiB of 4 KiB pages past Gunyah SM8750's ~1536 MiB Stage-2 wall. It now enforces a 1408 MiB 4 KiB tail ceiling (`compute_gunyah_mem_mib`), clamps auto and `gunyah-mem-mib` requests to the safe budget, honours `gunyah-mem-mib` and `gunyah-vcpus` from `xnuhost.conf`, auto-stages `gh-hugepage-reserve` into `/data/adb/modules/gh-hugepage-reserve` when missing, stops `load.sh` from spawning a racing background `boot_acquire` loop during on-demand load, and refuses cleanly before `crosvm` when hugepages are too scarce (telling the user to reboot once so early-boot reservation runs).
- **Restore One UI in place instead of hard-rebooting when the Gunyah VM fails to start ([#431](https://github.com/akshaynexus/OneiOS/issues/431)).** `restore_oneui()` now skips `/system/bin/reboot` whenever `crosvm` never started the guest (`console.log` empty) and restores One UI in place.
- **Fix Gunyah HAL-free audio bridge (`dlopen(libagm.so)` failed with `libdl.a is a stub`).** `oneios-gunyah` is now linked dynamically against Android's `libc.so` + `libdl.so` instead of statically (`tools/oneios-tool` `build_runtime.rs`), allowing `oneios-gunyah hw-bridge` to open `/vendor/lib64/libagm.so`.

## v0.1.102

**Hotfix for the `v0.1.101` iKernel immediate boot crash (`xnuhost exit 4` / `launchd ended (signal 11)`).** Update the OneiOS runtime to `0.1.102` (OneOS APK stays on `0.5.209`). Host-tested and cross-built only; not yet booted on a phone by the maintainers.

### iKernel

- **Fix immediate `SIGSEGV` on `launchd` startup (`xnuhost exit 4`) on every phone ([#429](https://github.com/akshaynexus/OneiOS/issues/429), [#430](https://github.com/akshaynexus/OneiOS/issues/430)).** In `0.1.101`, `host_thread_main` (which runs on a 64 KiB detached bionic pthread stack) called `wq_regs` -> `ikernel::signals::current_thread()`, which dereferenced `*(sp & !(256 KiB - 1))` to probe `ThreadHost::kMagic` and faulted on Android bionic's `PROT_NONE` stack guard page. `current_thread()` and `idroid_thread_host_for_enter()` now read a lock-free, allocation-free raw `pthread_key_t` (`pthread_getspecific`) set in `thread_prepare()` and cleared in `retire()`, `trap::dispatch` takes `th` directly on the fast-syscall path, and a deterministic guarded-256 KiB-boundary pthread regression test covers it on host.

## v0.1.101

**Update both the OneOS APK and the OneiOS 0.1.101 runtime.** Host-tested and cross-built only, except where noted: the OneiOS maintainers did not boot this release on a phone.

### iKernel sync to iDroid 60710777 ([#422](https://github.com/akshaynexus/OneiOS/pull/422))

All applicable changes from iDroid `ab9709aa..60710777` are on by default on every phone (including the Galaxy S24 Ultra). Higher-risk features can be turned off individually under OneOS -> Switches -> iKernel (`ikernel-features=-NAME`): `port-limit`, `fault-handlers`, `export-remap`, `queued-present`, `qos-policy`, `compass-motion`, `soft-pacga`, `home-cores`, `tsd-reads`, `frame-hint`. The 55 C battery return with its 60% cap, thermal limits, realtime bounds, and the way back to One UI are unchanged. ([c308bbee](https://github.com/akshaynexus/OneiOS/commit/c308bbee), [98d3be83](https://github.com/akshaynexus/OneiOS/commit/98d3be83), [port notes](port-handoff/idroid-225b97ce.md))

- **Performance and frame pacing:** GPU swap presents queue behind their renders (`queued-present`); performance hint sessions run via Android's `performance_hint` or directly over the vendor `IPower/default` HAL (`frame-hint`, closing cleanly on `SIGHUP`/`SIGTERM` when returning to One UI); thread nice follows Mach QoS policies (`qos-policy`); SpringBoard's main thread boosts to faster cores from touch to next frame (`home-cores`); and PanVK acquire-fence polling drops the display lock on Mali phones.
- **Night Shift, True Tone and display:** `IOMobileFramebufferSetMatrix` streams colour matrices over `IDCO`/`IDCX` to `xnuhost` (applied via DRM CRTC `CTM` with guaranteed reset-to-identity on return to One UI, or parallel CPU LUTs on fallback frames); CIE 1931 XYZ ambient light streams on sensor 6; the Home Screen Clock icon ticks once per second (`clock_icon_ticks.m` in `reims-graphics.bundle`); and MobileGestalt caches reset automatically when panel shape changes (Ultras and `UltraIslandTweak.m` untouched).
- **Networking, Wi-Fi, Siri and DNS:** `AF_MULTIPATH` streams over TCP for Siri; guest Wi-Fi switch hardening and strict `IOC_POWER` validation; `dnsproxyd` CNAME draining, unreachable global IPv6 fast-fail, `net.idroid.dns4` forwarding, and real `en0` system proxy mirroring.
- **Compatibility, Mach/BSD and `oneios-fwprep`:** 9-axis compass motion (`compass-motion`), software PACGA where CPU cores disagree (`soft-pacga`), `x18`-free shared-cache TSD reads (`tsd-reads`), Mach queue limits & `MACH_SEND_TIMEOUT` (`port-limit`), app fault handlers (`fault-handlers`), private shared-memory copies (`export-remap`), `mach_vm_remap_new`, `exec` thread termination and script checks, `proc_info` fd counts & TCP endpoints, GPU parent PCI IDs, `healthd`/`deviceaccessd` on-demand, absent ANE omission + ARKit ANE opt-out, VGA/1080p/4K camera preset geometry, App cryptex installation, and Metal2Vulkan overlay `0005` + guest `kqclear.c` test fixes.

### Gunyah guest setup

- **Setup uses the iOS image already on your phone.** It no longer downloads and builds a second one. The guest runs your image's iOS version and shares its files, so the system images take no extra storage. Only the small kernel files are fetched from Apple. ([dd5c8973](https://github.com/akshaynexus/OneiOS/commit/dd5c8973))
- **iOS 27.3 is the default.** The guest now has a kernel and graphics plug-in for iOS 27.3, 27.2.1 and 27.0.1. Without an installed image, setup gets 27.3. ([e33a09de](https://github.com/akshaynexus/OneiOS/commit/e33a09de), [a938b234](https://github.com/akshaynexus/OneiOS/commit/a938b234))
- **"No such file or directory ... v54ap.im4p" and kernel linking fixed.** ([82862e37](https://github.com/akshaynexus/OneiOS/commit/82862e37), [f5f52a1e](https://github.com/akshaynexus/OneiOS/commit/f5f52a1e))
- **"Gunyah setup is already running" fixed**, plus **Reset Gunyah setup** to clear a failed setup while keeping your iOS image. ([58857e94](https://github.com/akshaynexus/OneOS/commit/58857e94))

Setup ran end to end on a PC against real iOS 27.3 from Apple and stand-in 27.2.1 images; the guest itself was not booted on a phone. Gunyah remains alpha.

### Galaxy S26 Ultra camera & performance

- **Very slow graphics (10 FPS) fixed.** A 32-bit arithmetic overflow in the takeover GPU cap held the GPU at 160 MHz. ([#419](https://github.com/akshaynexus/OneiOS/pull/419), [2ec80b75](https://github.com/akshaynexus/OneiOS/commit/2ec80b75), [#417](https://github.com/akshaynexus/OneiOS/issues/417))
- **Rear camera lenses** from [ymgpwcca](https://github.com/ymgpwcca)'s [#366](https://github.com/akshaynexus/OneiOS/pull/366) (who took rear photos with an earlier build on an S26 Ultra): zoom stops at 0.6x, 1x, 2x, 3x, 5x and 10x with 4000x3000 stills ([d9be07b6](https://github.com/akshaynexus/OneiOS/commit/d9be07b6), [#342](https://github.com/akshaynexus/OneiOS/issues/342)). Video sound, 10x and low-light 5x are not yet verified on phone.

### All phones

- **Boot loop after turning cellular off.** CommCenter stayed enabled after cellular was disabled and crashed every few seconds without a modem. It is now turned off whenever cellular is off. ([ad5c01a4](https://github.com/akshaynexus/OneiOS/commit/ad5c01a4), [#423](https://github.com/akshaynexus/OneiOS/issues/423))
- **Waking the panel.** Waiting for the first frame after screen-off now retries on a monotonic deadline instead of hanging. ([#418](https://github.com/akshaynexus/OneiOS/pull/418), [e3f2fbcd](https://github.com/akshaynexus/OneiOS/commit/e3f2fbcd))
- **AirDrop reception.** Handing the radio the full channel sequence at once removes the 50 ms late channel switch. Not yet tried on a phone. ([b90291fa](https://github.com/akshaynexus/OneiOS/commit/b90291fa), [#415](https://github.com/akshaynexus/OneiOS/issues/415))
- **iKernel switches in catalog.** `ikernel-features`, `ikernel-realtime`, and `ikernel-hdr` now appear in `lib/switches.json` and OneOS -> Switches -> iKernel. ([98d3be83](https://github.com/akshaynexus/OneiOS/commit/98d3be83))

### OneOS app ([3e64523b](https://github.com/akshaynexus/OneOS/commit/3e64523b))

- **Reports & issue progress UI + full comment threads.** Dedicated One UI **Reports & issue progress** screen (`OneiosReportsActivity`) and **Issue & comments** thread viewer (`OneiosIssueDetailActivity`) with unified `Report #` + `GitHub #` cards, **Fixed / Maintainer replied / Being worked on / Open / Closed** badges, latest-comment previews, and up to 30 thread comments with highlighted maintainer tags.
- **3-step reporting progress bar.** Live step-by-step submission dialog with a progress bar and MB/percentage counter during redacted log ZIP upload.
- **Automatic & 1-tap failure and crash reporting.** Opt-in automatic reporting now covers Gunyah setup, Make iOS image, iKernel setup/repair, switch/boot failures, and crashed iOS session fallbacks when returning to OneOS (including all active non-identity `xnuhost.conf` arguments with all `identity*`/serial/IMEI/MLB/ECID/keystore alias fields stripped, plus redacted private logs). Error dialogs and cards now include a 1-tap **Report error** action, and crashed sessions show a 1-tap crash banner when auto-reporting is off.
- **iKernel switches checklist.** Friendly 10-feature toggle checklist + raw text fallback for `ikernel-features` in **Switches**.
- **iOS storage & Gunyah logs.** Storage management works across all three engines ([c2657c79](https://github.com/akshaynexus/OneOS/commit/c2657c79)), and reports include the last Gunyah session's logs ([83208539](https://github.com/akshaynexus/OneOS/commit/83208539), [050d6095](https://github.com/akshaynexus/OneiOS/commit/050d6095), [#420](https://github.com/akshaynexus/OneiOS/issues/420)).

### Known issues

- The share sheet on the Galaxy S24 Ultra ([#415](https://github.com/akshaynexus/OneiOS/issues/415)). If it hangs, send a report from OneOS: the log now shows where.
- A Galaxy S23 can still stop at the Apple logo with iKernel. Use the 0.1.96 runtime there and send a report ([#414](https://github.com/akshaynexus/OneiOS/issues/414)).
- Gunyah black screen on Galaxy S25 Ultra ([#420](https://github.com/akshaynexus/OneiOS/issues/420)); reports now include Gunyah logs to diagnose it.

## v0.1.100

**Update both the OneOS APK and the OneiOS 0.1.100 runtime.** Host-tested only: nothing new here was booted on a phone.

### iOS on iKernel

- **Microphone, Voice Memos and Siri: second fix.** 0.1.99 did not fix recording on the Galaxy S24 Ultra. Before it records, iOS writes its list of microphone sources to the audio driver and waits for the change. Our driver refused that list. It now has the sources of an iPhone's microphone, takes any list and reports the change. That this is the cause is inferred from iOS's own audio plug-in, so please try Voice Memos and send a report if it still stops. ([1c948918](https://github.com/akshaynexus/OneiOS/commit/1c948918), [#415](https://github.com/akshaynexus/OneiOS/issues/415))
- **Apps that hang.** When iOS ends an app that stopped answering, the log now says why and where it hung. This is for the share sheet on the Galaxy S24 Ultra, which is not fixed. ([94f47386](https://github.com/akshaynexus/OneiOS/commit/94f47386))

### Galaxy Z Fold5 ([#416](https://github.com/akshaynexus/OneiOS/issues/416))

- **Sound.** When the phone's fast audio path does not start, sound plays through the normal one. ([8012a504](https://github.com/akshaynexus/OneiOS/commit/8012a504))
- **Rear camera.** It no longer asks for RAW photos, the step where it appears to hang. On any phone, a camera start with RAW that hangs turns RAW off for that session. ([4f1f61e2](https://github.com/akshaynexus/OneiOS/commit/4f1f61e2), [e46aa59d](https://github.com/akshaynexus/OneiOS/commit/e46aa59d))
- **Flashlight.** It uses the camera helper first, as on the Galaxy S24 Ultra. ([7cc60326](https://github.com/akshaynexus/OneiOS/commit/7cc60326))

### Gunyah guest setup

- **Setup no longer ends with "root did not answer in time".** It downloads several gigabytes and said nothing while it did, so OneOS stopped it. It now shows the share done and the time left. ([798249a5](https://github.com/akshaynexus/OneiOS/commit/798249a5))
- **Trying again works.** Setup refused a folder that already had a Gunyah guest in it. A complete guest is now taken as ready, and an incomplete one is finished. Your iOS data disk is kept. ([798249a5](https://github.com/akshaynexus/OneiOS/commit/798249a5))
- **Clearer message.** A step that stops responding is no longer shown as missing root access. ([721bd323](https://github.com/akshaynexus/OneOS/commit/721bd323))

### Galaxy S23 on Hosted XNU

- **Heat limits** now match the Galaxy S24 Ultra's, from [julfy-0](https://github.com/julfy-0)'s [#402](https://github.com/akshaynexus/OneiOS/pull/402). The return to One UI at a 55 C battery and its 60% limit are unchanged. ([96dcc7df](https://github.com/akshaynexus/OneiOS/commit/96dcc7df))

### Known issues

- Receiving AirDrop and the share sheet on the Galaxy S24 Ultra ([#415](https://github.com/akshaynexus/OneiOS/issues/415)).
- A Galaxy S23 can still stop at the Apple logo with iKernel. Use the 0.1.96 runtime there and send a report ([#414](https://github.com/akshaynexus/OneiOS/issues/414)).

## v0.1.99

**Update both the OneOS APK and the OneiOS 0.1.99 runtime.** Host-tested only: nothing new here was booted on a phone.

### iOS on iKernel

- **Microphone, Voice Memos and Siri.** iOS's input device had no volume range, so its audio server dropped it and recordings stopped at once. The service that records for Siri and dictation was also disabled. Both are fixed, and the services the newer Siri asks for start on demand again. Siri's on-device AI models still need a Neural Engine, which these phones do not have. ([2bcd9dc1](https://github.com/akshaynexus/OneiOS/commit/2bcd9dc1), [#415](https://github.com/akshaynexus/OneiOS/issues/415), [details](hardware.md))
- **Galaxy S23 stuck on the Apple logo.** iOS's `backboardd` hung before it opened its input devices. iKernel now logs its stacks and restarts it once, and a stack limit change from 0.1.97 is undone. The cause inside `backboardd` is not proven, so this may not fix every case. If it still stops at the logo, send a report from OneOS and use the 0.1.96 runtime, which booted on that phone. ([3a580453](https://github.com/akshaynexus/OneiOS/commit/3a580453), [#414](https://github.com/akshaynexus/OneiOS/issues/414), [details](native-runtime.md))

### Galaxy S23 on Hosted XNU

From [julfy-0](https://github.com/julfy-0)'s [#402](https://github.com/akshaynexus/OneiOS/pull/402), which booted these on an S23. The merge here is host-tested only. They do not change iKernel.

- **CPU placement and frame rate.** Virtual CPUs fall back to their cluster when the phone refuses a single core (about 1.5 to 20 fps in the contributor's log). ([4072e063](https://github.com/akshaynexus/OneiOS/commit/4072e063), [9bd94445](https://github.com/akshaynexus/OneiOS/commit/9bd94445), [86cdde6d](https://github.com/akshaynexus/OneiOS/commit/86cdde6d), [d501b08c](https://github.com/akshaynexus/OneiOS/commit/d501b08c))
- **GPU memory.** A reused GPU address is unmapped first. ([617936fd](https://github.com/akshaynexus/OneiOS/commit/617936fd))
- **Less idle work.** More background jobs are off on the S23. Siri's services stay on. ([9f16a785](https://github.com/akshaynexus/OneiOS/commit/9f16a785), [11d57f59](https://github.com/akshaynexus/OneiOS/commit/11d57f59), [15ed4bb0](https://github.com/akshaynexus/OneiOS/commit/15ed4bb0))

### OneOS app

- **iOS 27.3 is the first choice for a new install.** It makes iOS 27.2.1, selects iKernel and updates to 27.3. Existing installs are not moved. iOS 27.3 has booted only on the Galaxy S24 Ultra. ([a6e537ed](https://github.com/akshaynexus/OneOS/commit/a6e537ed))
- **Delete the old iOS 27.2.1 copy** after updating to 27.3, from the iOS page. ([656a1fd4](https://github.com/akshaynexus/OneiOS/commit/656a1fd4), [a6e537ed](https://github.com/akshaynexus/OneOS/commit/a6e537ed))
- **Gunyah's text is clear.** Gunyah runs its own separate iOS 27.0.1 test guest. It does not change or downgrade the iOS you use with iKernel or Hosted XNU. ([a6e537ed](https://github.com/akshaynexus/OneOS/commit/a6e537ed))

### Known issues

- AirDrop receiving and the share sheet on the Galaxy S24 Ultra are not fixed ([#415](https://github.com/akshaynexus/OneiOS/issues/415)).

## v0.1.98

**Update both the OneOS APK and the OneiOS 0.1.98 runtime.**

### Known issue

- **A Galaxy S23 was reported stuck on the Apple logo after updating.** The cause is not confirmed: there is no log from that phone yet. The main suspect is the iKernel graphics and iDroid update that 0.1.97 brought in ([#394](https://github.com/akshaynexus/OneiOS/pull/394)), which no phone had run. This release still contains it. If iOS stops at the logo, return to One UI, send a report from OneOS and install the 0.1.96 runtime.

### Gunyah (alpha) on every phone

- **Any phone with `/dev/gunyah` can pick Gunyah.** OneOS marks the engine Alpha and shows one disclaimer, once, that it is not tested on that phone. It replaces the tick on every switch. The Galaxy S25 (SM-S931B) is still the only phone it was tested on and the only one that selects it by itself. A phone without `/dev/gunyah` is told so in the picker.
- **Host modules for 6.1 and 6.12 kernels.** The runtime carried only the Galaxy S25's 6.6 modules, so a phone on another kernel could not start the VM. It now carries all three and loads the phone's own. An unsupported kernel is refused before One UI stops.
- **A probe stops phones that cannot run it.** Before One UI stops, and before the guest download, the runtime checks the phone without starting a VM. Locked Samsung SM8650 firmware (Galaxy S24 series, Fold6, Flip6) is blocked, because it refuses these VMs and one attempt reset a Galaxy S24 Ultra. On any other untested phone, a start that is refused or restarts the phone turns Gunyah off there until a firmware update. The first start on an untested phone can still fail. [Details](gunyah.md#5-building-the-native-vm-xnu-kernel-and-format-1-image-set)
- **The thermal guard works on other chips.** CPU caps follow each phone's own clusters, and the battery temperature falls back to the power supply's reading. A session that cannot read the battery does not start. [Details](gunyah.md#5-building-the-native-vm-xnu-kernel-and-format-1-image-set)

Host-tested only. Nothing here was booted on a phone, including the probe.

## v0.1.97

**Update both the OneOS APK and the OneiOS 0.1.97 runtime.** With both in place, OneOS can prepare the separate Gunyah guest on the phone.

### Gunyah guest setup kit

The runtime can now carry a Gunyah guest setup kit: source-built EFI loaders and a native XNU seed for iOS 27.0.1 (24A446). It contains no finished boot disk and nothing extracted from Apple firmware. The optional `--gunyah-guest-kit` release lane builds it, and the package checks the seed build record and file hashes before publication. With a matching OneOS app, **Prepare Gunyah guest** runs `oneios-tool build gunyah prepare` on the phone, which fetches and verifies the pinned IPSW members, builds and signs the guest images, prelinks the native kernel and publishes the stage under `/data/local/tmp/oneos-ios` only after assembly succeeds. [Setup and validation](gunyah.md#on-phone-setup-with-the-guest-kit)

### Galaxy Z Fold5 display rotation

- **Upright inner display (issue 396).** A new `panel-rotate` setting turns iKernel's picture in the GPU host's existing direct-window pass when a panel's KMS mode is sideways. The Galaxy Z Fold5 profile defaults to `270` degrees (90 degrees counter-clockwise); the cover screen and portrait panels stay unturned. Host-tested only; the Fold5 default awaits a phone boot A/B. [Details](gpu.md#upright-display-on-a-sideways-panel-galaxy-z-fold5-inner-screen-issue-396)

### Kernel builds

- **Linux shims without overlayfs.** The hosted and Gunyah kernel builds now provide the temporary `/usr/bin` shims through a read-only bubblewrap bind of a symlink tree instead of an overlay mount, so build hosts whose kernel has no overlayfs can compile them.

### Validation

Host-tested only. The kit build, packaging and preparation flow and the panel-rotate unit tests passed on the host; neither this release nor the on-phone setup was booted on a phone.

## v0.1.96

**Update both the OneOS 0.5.197 APK (version code 326) and the OneiOS 0.1.96 runtime.** On a base Galaxy S25, you can now keep using your configured engine while preparing the separate Gunyah guest.

### Galaxy S25 engine selection

- **Automatic selection** now waits for OneOS to confirm that `/dev/gunyah`, the runtime components and the guest files are present on an SM-S931 series phone. If the check is incomplete or unavailable, OneOS uses the configured Hosted XNU or iKernel engine. Other models keep their existing defaults. [OneOS change](https://github.com/akshaynexus/OneOS/commit/4fe0b42d65b750b6591c0b85f47ce9288771b972) · [App update](https://github.com/akshaynexus/OneiOS/commit/22d94e4682c21a4fb05bed4a1e4cc3e612378767)
- **Manual choices take priority.** If you select Gunyah and a required file is missing, the runtime stops before shutting down One UI, names the missing component and explains how to proceed. First boot can still create `data.img`. If an existing data disk is invalid, restore a verified backup before switching. [Runtime checks](https://github.com/akshaynexus/OneiOS/commit/eb24106f12300d510f9233065d5d9f71cb09782f) · [Switch preflight](https://github.com/akshaynexus/OneiOS/commit/467b9812b8c9c6d20cb8e6a15d260c50eb39f448)

### What you need for Gunyah

The runtime includes the host components. You still need to build the iOS guest locally and run `oneios-tool build gunyah stage` to install the guest files under `/data/local/tmp/oneos-ios`. No Apple firmware is bundled. [Build and staging guide](https://github.com/akshaynexus/OneiOS/blob/v0.1.96/docs/gunyah.md#the-build-in-order)

### Release builds

- [APK content checks](https://github.com/akshaynexus/OneiOS/commit/2a2c220bccc8e5de8c9d0be020730c7e951cd6df) now scan entries in parallel and keep diagnostics in entry order. Set `JOBS` to limit concurrency.
- [The release script](https://github.com/akshaynexus/OneiOS/commit/396c8e78b4c609675e8ecdd4a18f89fe921fc5e9) starts the APK build while preparing the host `oneios-tool` once for the runtime and SAPD kit. The Android CLI still builds separately.
- This release reuses the [hosted kernel pins](https://github.com/akshaynexus/OneiOS/blob/v0.1.96/kernel/release-kernel.txt) for 24A446 and 24B156 and the Gunyah host bundle from v0.1.95. The host build inputs are unchanged.

### Validation

No automated test suites or phone boots were run for this release. The [earlier Galaxy S25 boot](https://github.com/akshaynexus/OneiOS/blob/v0.1.96/docs/s25.md) predates these changes.

[All OneiOS changes](https://github.com/akshaynexus/OneiOS/compare/v0.1.95...v0.1.96) · [All OneOS changes](https://github.com/akshaynexus/OneOS/compare/73fcc6b9...4fe0b42d)

## v0.1.95

**Update both the OneiOS 0.1.95 runtime and [OneOS 0.5.196](https://github.com/akshaynexus/OneOS/commit/73fcc6b919129ebecfb7d93f13c2b212676c3020) (version code 325)** to use Android takeover on phones that previously blocked it. This release also bundles the Galaxy S25 Gunyah host components and addresses GPU failures reported on the Galaxy Z Fold5 and A55.

### Android takeover and iKernel

OneOS now offers takeover on every phone. On models without a recorded takeover test, the Switch screen asks you to acknowledge a warning before proceeding. This also applies when iKernel selects takeover automatically. **An available switch does not guarantee a successful boot or return to Android.** Older runtimes that report `takeover=no` still block the switch, including on the Fold5. [OneOS #34](https://github.com/akshaynexus/OneOS/pull/34) · [OneiOS #393](https://github.com/akshaynexus/OneiOS/pull/393) · [Fold5 report #390](https://github.com/akshaynexus/OneiOS/issues/390)

### Galaxy S25 and Gunyah

- **Included in the runtime** are the OneiOS Gunyah launcher and session scripts, crosvm, edk2 firmware, GKI 6.6 host modules and hugepage reservation support. OneOS now points to this integrated runtime. Gunyah remains the default engine only on the base Galaxy S25 (`SM-S931*`). [OneiOS #385](https://github.com/akshaynexus/OneiOS/pull/385) · [OneiOS #392](https://github.com/akshaynexus/OneiOS/pull/392) · [OneOS #33](https://github.com/akshaynexus/OneOS/pull/33)
- **Still required locally** are the iOS guest images, native kernel, loaders, device tree, trust cache and boot disk. The release contains no Apple firmware. Follow the [Gunyah build and staging guide](https://github.com/akshaynexus/OneiOS/blob/v0.1.95/docs/gunyah.md#the-build-in-order) before switching.

### Kernel builds

The runtime packages the checksum-pinned hosted XNU builds for iOS 27.2.1 (24B156) and 27.0.1 (24A446). The hosted pins are the same as 0.1.94. The Gunyah guest kernel source adds storage integration for the guest data disk and is built locally with the guest inputs. [Kernel pins](https://github.com/akshaynexus/OneiOS/blob/v0.1.95/kernel/release-kernel.txt) · [Gunyah kernel changes](https://github.com/akshaynexus/OneiOS/pull/385)

### GPU fixes

- **Galaxy Z Fold5** retries GPU memory mappings when the driver temporarily holds an address range. This targets the allocation failure that could terminate `backboardd`. [Report #389](https://github.com/akshaynexus/OneiOS/issues/389) · [Fix #393](https://github.com/akshaynexus/OneiOS/pull/393)
- **Galaxy A55** — Fixed a 0.1.94 regression where OneOS’s GPU check aborted with signal 6 before testing the Xclipse 530. [Report #391](https://github.com/akshaynexus/OneiOS/issues/391) · [Fix #393](https://github.com/akshaynexus/OneiOS/pull/393)

### Validation

- **Earlier phone boot** — [Cris’s Galaxy S25 test](https://github.com/akshaynexus/OneiOS/blob/v0.1.95/docs/s25.md) reached the iOS 27.0.1 Home Screen at 120 Hz on an SM-S931B and returned to One UI. Heavy blur and some animations can still stutter.
- **Host-tested only** — the integrated Gunyah launcher, takeover changes and both GPU fixes. The 0.1.95 release skipped the standalone test lane and Gradle unit tests. This release has not been phone-booted. Gunyah remains unverified on the S25 Ultra and other models.

[All OneiOS changes](https://github.com/akshaynexus/OneiOS/compare/v0.1.94...v0.1.95) · [All OneOS changes](https://github.com/akshaynexus/OneOS/compare/a22cd1d6...73fcc6b9)

## v0.1.94

**OneiOS runtime 0.1.94** pairs with **OneOS 0.5.194** (Android version code 323). Update both to get the new upgrade checks and engine selection. [OneOS source](https://github.com/akshaynexus/OneOS/commit/a22cd1d6042166e85be2ac45a24e4f0bc57e6a10)

> [!IMPORTANT]
> The App Store supports basic browsing while signed out. Apple ID sign-in and verification, App Store downloads and purchases, and FairPlay-protected playback remain unsupported. [Known limitations](https://github.com/akshaynexus/OneiOS/pull/386)

### Upgrading iOS

- OneOS checks prerequisites before an iKernel upgrade. The runtime checks for enough space to keep a rollback copy **before downloading** and preserves hard links when migrating data. [OneOS #27](https://github.com/akshaynexus/OneOS/pull/27) · [#356](https://github.com/akshaynexus/OneiOS/pull/356) · [#355](https://github.com/akshaynexus/OneiOS/pull/355)
- Upgrade progress works on older Android shells. If an upgrade fails, you can opt in to a report that distinguishes copying errors from rollback failures. OneOS also flags known Apple ID and FairPlay issues before previewing a report and keeps your draft. [OneOS #28](https://github.com/akshaynexus/OneOS/pull/28) · [OneOS #27](https://github.com/akshaynexus/OneOS/pull/27) · [OneOS #31](https://github.com/akshaynexus/OneOS/pull/31)

### Galaxy devices

- **Galaxy S25 (SM-S931 series)** defaults to Gunyah in OneOS. The S25 Ultra and other models keep their existing defaults. Gunyah requires a separately staged launcher and is marked untested on other phones. [Setup and requirements](https://github.com/akshaynexus/OneiOS/blob/v0.1.94/docs/gunyah.md) · [#382](https://github.com/akshaynexus/OneiOS/pull/382) · [OneOS #32](https://github.com/akshaynexus/OneOS/pull/32)
- **Galaxy S25 Ultra** keeps Wi-Fi traffic on Wi-Fi when the cellular fallback route is active. [#379](https://github.com/akshaynexus/OneiOS/pull/379)
- **Galaxy S26 Ultra** recognizes swipes that start just inside the top or bottom edge. Still photos use processed YUV by default. S Pen fixes improve hover exit and preserve the order of side-button events. [#347](https://github.com/akshaynexus/OneiOS/pull/347) · [#352](https://github.com/akshaynexus/OneiOS/pull/352) · [#350](https://github.com/akshaynexus/OneiOS/pull/350)
- **Galaxy A55 (experimental)** tries Xclipse 530 3D acceleration automatically and falls back to 2D if the plug-in is missing or the self-test fails. The GPU check now runs that test on the A55. [#383](https://github.com/akshaynexus/OneiOS/pull/383)

### Audio, connectivity and reliability

- iKernel takeover can map iOS speaker volume to verified Android media steps. The handoff checks the active route and attempts to restore the original volume on exit. [#353](https://github.com/akshaynexus/OneiOS/pull/353)
- Bluetooth keeps existing links and scan state if a reset fails. Wi-Fi joins with a password now report WPA2 or WPA3 Personal correctly. [#351](https://github.com/akshaynexus/OneiOS/pull/351) · [#381](https://github.com/akshaynexus/OneiOS/pull/381)
- iKernel rechecks whether a socket is ready before delivering an event. SAPD kit discovery now handles release lists sent without a content length. [#384](https://github.com/akshaynexus/OneiOS/pull/384) · [#378](https://github.com/akshaynexus/OneiOS/pull/378)

### Build and validation
- **Release validation.** This build was not booted on the S24 Ultra. The speaker handoff was covered by host mocks and still needs on-device route and restore verification.

- CI runs more Android builds and tests in parallel and verifies reused artifacts before packaging. [#364](https://github.com/akshaynexus/OneiOS/pull/364) · [#368](https://github.com/akshaynexus/OneiOS/pull/368) · [#372](https://github.com/akshaynexus/OneiOS/pull/372)
- **Earlier phone tests** on the [S26 Ultra](https://github.com/akshaynexus/OneiOS/blob/v0.1.94/docs/s26.md) covered S Pen hover, the original edge gestures and JPEG output from five camera routes. Final edge calibration and telephoto quality still need review. [Cris’s S25 test](https://github.com/akshaynexus/OneiOS/blob/v0.1.94/docs/s25.md) reached the Home Screen at 120 Hz and returned to One UI using the fork’s Gunyah launcher.
- **Host tests only** for Bluetooth reset handling and the standalone Gunyah binary. The A55’s new graphics default still needs a phone boot. The earlier device results do not validate this exact release.

[Full runtime changelog](https://github.com/akshaynexus/OneiOS/compare/v0.1.93...v0.1.94) · [Full OneOS changelog](https://github.com/akshaynexus/OneOS/compare/fa6445de...a22cd1d6)

## Unreleased native runtime

- **iDroid 60710777.** The reference, guest sources and [native GPU build](port-handoff/gpu-patches.md)
  move to [iDroid 60710777](https://github.com/tiann/iDroid/commit/60710777dd401b5d7846961d7ba6aebc6b7b0851).
  The Rust iKernel, GPU host, `xnuhost`, guest DNS bridge, and `oneios-fwprep` take the full `ab9709aa..60710777`
  sync (on by default on every phone, with `ikernel-features=-NAME` off switches for higher-risk changes):
  `AF_MULTIPATH` for Siri, `exec` thread termination and target checks, fault handlers, Mach queue limits and
  `MACH_SEND_TIMEOUT`, private copies of shared memory, `mach_vm_remap_new`, QoS/nice policies, task roles,
  queued swap presents, vendor `IPower` frame hints with `SIGHUP`/`SIGTERM` teardown, PanVK unlocked acquire-fence
  polling, 9-axis compass motion, software PACGA, SpringBoard touch-to-frame core boost, `x18`-free shared-cache
  TSD reads, Night Shift and True Tone (IOMFB colour matrix over DRM CRTC `CTM` + CIE XYZ ambient light),
  guest Wi-Fi switch hardening, `proc_info` TCP endpoints, dnsproxyd CNAME draining and unreachable IPv6 fast-fail,
  system proxy mirroring, ticking Home Screen Clock icon, `healthd`/`deviceaccessd` on-demand, App cryptex
  installation, and GPU parent PCI IDs. The speaker stays at 16-bit PCM.
  [Port notes](port-handoff/idroid-225b97ce.md). Host-tested only.

- **iDroid ab9709aa.** The reference, guest sources and [native GPU build](port-handoff/gpu-patches.md)
  move to [iDroid ab9709aa](https://github.com/tiann/iDroid/commit/ab9709aa20dbaf95ee869b212f636d0078855cc0).
  The Rust kernel takes eight upstream fixes: `kill` signal range, Darwin `RLIM_INFINITY`, NULL paths,
  fcntl lock types and timeouts, the task's own port on `MOVE_SEND`, `SO_ERROR` and `mprotect` alignment.
  On Android, presents at their writers' submission stay behind the S24 Ultra opt-in.
  [Port notes](port-handoff/idroid-ab9709aa.md). Host-tested only.

- **GPU check on the A55.** The OneOS GPU check runs `gpuctl` with no argument. On a phone without KGSL,
  0.1.94's whole run read the words after the first one with `args[2..]`, which panicked there, so
  `gpuctl` ended with signal 6 before any GPU work (issue 391). The run now reads them safely and still adds
  `--heap` on the A55. Host-tested only.

- **GPU maps on the Fold5.** A BO's GPU map now tries again when KGSL answers `ENOMEM` for a range it
  still holds, as it did for `EEXIST`, with the flush of every context and four short waits
  ([gpu.md](gpu.md)). This is for the Fold5 report of issue 389 (backboardd ends after GPU page faults
  and "has no GPU memory"). Host-tested only.

- **Takeover on every phone.** The host table no longer refuses `session-mode=takeover` (and so iKernel) on a
  phone. `xnuhost --host-info` prints `takeover=untested` for a phone where it was not tested, the switch and
  the session log a warning, and the switch still refuses the `takeover=no` of a runtime up to 0.1.94. The
  Galaxy Fold5 report of issue 390 was this refusal. Host-tested only ([booter.md](booter.md) 2.9d).

- **OneiOS companion.** The [native installer](https://github.com/akshaynexus/OneiOS/commit/eb4ddc12b19e1827ba70172e14ecfc2c634f3e04)
  places the signed UIKit app in `/Applications/OneiOS.app`. The local and CI release checks require its
  executable, Info.plist, both icons, the Ultra layout helper and the 27.3
  firmware profile. Older runtime kits remain readable. The companion is
  separate from the Android OneOS APK and the SAPD kit. Host-tested only.

- **Storage.** Update `bin/ikernel` and `bin/oneios-tool` together for
  [native storage reporting](native-runtime.md#native-iphone-storage-reporting).
  The [OneOS editor](https://github.com/akshaynexus/OneOS/commit/b8792adb39c83c361e51719f2b04c5ebc84541c1)
  and [CLI](https://github.com/akshaynexus/OneiOS/commit/4dd054da14753cee6e528ddd2e3adb939ceb01de)
  share [automatic and custom totals](building.md#native-ios-storage)
  on the default 24B156 iPhone root. No image rebuild is needed.
  The v3 record splits auxiliary volume usage. iKernel exposes the containing
  disk and answers [read-only directory size requests](https://github.com/akshaynexus/OneiOS/commit/313154ce2a1b6e6b1f268f0088772a4da6b3a9a9) on copy-backed storage.
- **Accounts and input.** [Firmware preparation v27](https://github.com/akshaynexus/OneiOS/commit/8692df488638ac4e0a75f75dc0eab66a1482af86) retains the v24
  [stock App Store and Music dependencies](userland.md#native-app-store-and-music-service-audit)
  and their download and subscription wakeups. It also restores the Screen Time
  dependency `dmd` on demand. It restores the previous native H2 policy after
  repeated immediate exits on the S24 Ultra. Native process queries now return
  the [executable UUID](native-runtime.md#executable-uuids-in-native-process-queries).
  The matching host and Android tools support `phone inject text --check` and a
  hidden terminal prompt for [`phone inject text`](https://github.com/akshaynexus/OneiOS/commit/a2fd0a1ff13c43d893d7bed82538f5aebb5c99e4).
- **Software Update.** The native iPhone policy restores Apple's update service
  on demand. The phone tool preserves the Automatic Updates setting. The
  supported native firmware remains 24B156.
- **S24 Ultra validation.** On 24B156, the account sheet opened on v22 and
  keyboard preflight passed. On v24 the service migration and executable UUIDs
  were verified. Software Update saw 21.39 GB free. On v25 the
  [guest passcode state](native-runtime.md#native-iphone-passcode-state)
  changed to no passcode and Screen Time reached `dmd`. The storage service
  returned a 48.76 GB total and nonzero app sizes. The owner confirmed the
  passcode prompt was gone. On v26 the owner confirmed the catalog loaded
  and SAPD recorded eight successes. On v27, [Software Update](native-runtime.md#native-iphone-software-update)
  completed the 27.3 download. Installation preparation failed when the
  updater could not find `EmbeddedDeviceTypeRoot`. After the [iKernel fix](https://github.com/akshaynexus/OneiOS/commit/79709311ad52a6ce88206f6d5e98f53ae10e3f43),
  the retry resolved the boot disk in under a millisecond. The next
  media scan failed and the phone stayed on 24B156. Apple Account
  verification and protected playback remain unverified.
- **APFS metadata.** The [follow-up](https://github.com/akshaynexus/OneiOS/commit/8cb35f176e042fdfbbbdcf09004e61b9761f4e44)
  supplies the physical store hint, container superclass and snapshot leaf
  flag. Host tests passed with a generated 24B156 registry. On the S24 Ultra
  the updater located Preboot and created the Update directory hierarchy.
  Package verification failed when iKernel reported `source/` as a symlink.
- **Native 27.3 upgrade.** The [directory lookup correction](https://github.com/akshaynexus/OneiOS/commit/d403a1c30c0af076b87f3bdf15201c1c6ee956a0) got the S24 Ultra
  to the installed-system `pre.bom` check. The stock delta requires the
  original system. The [separate 24C69 stage](building.md#stage-a-native-273-upgrade)
  uses pinned firmware and a local copy of guest data. The S24 Ultra booted
  24C69 after the [framebuffer decoder](https://github.com/akshaynexus/OneiOS/commit/a6d448a8f10e69b5d814f3fd879d949b7e033dc7) learned the larger swap record. The
  default hosted image remains 24B156. Settings OTA installation is incomplete.
  Preserving the [original System `/.file` entry](https://github.com/akshaynexus/OneiOS/commit/23b8f7db89611030a3481292c220f0aa5598b1cc) is host-tested only.
- **Firmware storage.** [Staging and cleanup](https://github.com/akshaynexus/OneiOS/commit/b2a628d7ee9b961badbee90a84c52f3cd7678956)
  remove the redundant SystemOS transfer after verifying the published
  guest and matching firmware. The live S24 Ultra regained 2.48 GB.
- **Hello animation.** [Swap pacing](https://github.com/akshaynexus/OneiOS/commit/436c158f52aac21b2ebd3a1e162c451882a6ec7b) and
  [texture preflight](https://github.com/akshaynexus/OneiOS/commit/227cb5f74eabf48b37d81ab5b1c44393da91e3a0)
  removed repeated invalid-resource failures on the S24 Ultra. The four
  ten-second windows measured 770 screen flips in total, up from 71.
  The owner still saw lag during Setup Assistant.
- **Native display and heat.** The [GPU changes](port-handoff/gpu-patches.md#verification)
  cover [packed wallpaper capture](https://github.com/akshaynexus/OneiOS/commit/78454c948ab58258cdea624928e1afb7b9d82715),
  [fixed sampler arithmetic](https://github.com/akshaynexus/OneiOS/commit/5fcebad771ee89ce6c8eb1c6afeadb05aa8b4cdf) and
  [completion worker waits](https://github.com/akshaynexus/OneiOS/commit/13207aa998b01a14df27065554ed0237d8e142b5). The S24 Ultra logged
  [120 Hz Lock Screen commits](gpu.md#s24-ultra-swap-pacing) after setup.
  Some Settings transitions still missed frames.
- **Home Screen.** The [Ultra helper](../userland/ultra-island/README.md#home-screen-grid)
  ships in new native guest kits, including the split CI build. Old kits
  without it remain supported. The correction is limited to the compact
  root icon grid on the S24 Ultra. Set `ikernel-home-grid=0` for stock layout.
  The [layout correction](https://github.com/akshaynexus/OneiOS/commit/c148b2c1bb731526273e73c00964facbb815fccd)
  restored the 105 px margin on the SM-S928B. The [guest kit](https://github.com/akshaynexus/OneiOS/commit/af8a44a29d1ea9337a9ce5f0b6cab6d379c0fbb8)
  preserves manual Island settings.
- **App switching.** The [RunningBoard memory query](https://github.com/akshaynexus/OneiOS/commit/59ffbebbf345d3f4b6418a3fb2c9f7bc104825f3)
  stopped reporting zero on the S24 Ultra. [Measurements](https://github.com/akshaynexus/OneiOS/commit/5a1299eb575bd807ef0b4e54e7dbd8466ff4f65e)
  still show missed frames.
- **Cellular.** The [native modem handoff](https://github.com/akshaynexus/OneiOS/commit/a00c162851684a1a76bae3f5f22f8c71251027f1)
  restored the Mav25 Preboot path on 24C69. Both QMUX channels exchanged
  traffic and CommCenter marked firmware health as passing. Both slots
  reported no SIM. Carrier registration, calls and data remain unverified.
- **Screenshots.** The [host command](https://github.com/akshaynexus/OneiOS/commit/c10b1cbe41fbdf042d4e4d88c353f0404d50d893) checks takeover readiness and display
  state without a separate temperature threshold. Verified in Settings on
  the S24 Ultra. Session thermal controls are unchanged.
- **GPU sources.** The reference, guest, package notices and [native GPU build](port-handoff/gpu-patches.md)
  share [iDroid c554e1d0](https://github.com/tiann/iDroid/commit/c554e1d05e7e70794c91dd455c6fee82175e46c1).
  Two replays matched at every step across 149 patches. The [PanVK change](https://github.com/tiann/iDroid/pull/2483)
  retains the non-coherent memory fallback on the two supported Mali drivers.
  This revision was built and host-tested only.
  The [earlier a4b53295 pin](https://github.com/akshaynexus/OneiOS/commit/7f2009217f3fe9910d9b7879e5917f87d974d98c)
  and [queue priorities](https://github.com/akshaynexus/OneiOS/commit/7b56d29dbcf96421fd9d626ff00a44402dea8f9b)
  passed two 148-patch replays. The Linux guest build, signed arm64e
  graphics bundle, Android library and shader compiler built successfully.
  The S24 Ultra booted 24C69 with this graphics build. [CommCenter](cellular.md#native-preboot-across-ios-27-updates)
  passed its firmware check again. [Settings transitions](gpu.md#s24-ultra-swap-pacing)
  still showed jitter, including a 148 ms return gap in the second run.
  The builder follows the [ordered manifests](https://github.com/tiann/iDroid/pull/2130)
  for the [Reims and Metal2Vulkan update](https://github.com/tiann/iDroid/pull/2242).
  Android patches remain individual commits. The packaged kernel and GPU host remain Rust binaries.
- **Android GPU host.** Added [peer disconnect notifications](https://github.com/tiann/iDroid/pull/1829),
  [direct heap texture queries](https://github.com/tiann/iDroid/pull/2124) and the
  [Vulkan adapter](https://github.com/tiann/iDroid/pull/1550). The phone backup now includes
  the compiler, loader hooks, shim, driver, notices and guest bundle metadata.
- **S24 Ultra GPU validation.** On [24B156](port-handoff/gpu-patches.md#s24-ultra-validation),
  a missing Reims batch command caused the camera service to abort during shader prewarming.
  The corrected Rust host accepted 48-byte buffer creates. The phone recorded two complete
  Control Center animation cycles and 3,099 successful GPU presents. The existing camera
  texture-format refusal remains. The C++ GPU host and recorder were host-built only.
- **iKernel.** The [semaphore count](https://github.com/tiann/iDroid/pull/478) and
  [Mach handle lifetime](https://github.com/tiann/iDroid/pull/1748) fixes passed a
  [before and after check](port-handoff/idroid-c5efe1f5.md#phone-verification) on SM-S928B.
  The phone boot used the new Rust kernel and updated camera and audio helpers with the installed GPU stack.
  The reference kernel and rebuilt GPU stack were host-built only.
- **Native runtime follow-up.** The [second backport pass](port-handoff/idroid-next.md)
  covers [queue lifetime](https://github.com/tiann/iDroid/pull/1756),
  [Mach handoff](https://github.com/tiann/iDroid/pull/1965),
  [memory](https://github.com/tiann/iDroid/pull/1777), sockets, workgroups, process exit,
  [IOSurface](https://github.com/tiann/iDroid/pull/1776) and GPU transport. The new
  `phone ikernel backportcheck` reproduced five failures on the installed SM-S928B kernel.
  All five passed after the update. The 24B156 boot replaced only iKernel and xnuhost.
- **Linux guest build.** With the xtool SDK, the [four Metal tests](gpu.md#native-guest-graphics-backports)
  now build and sign without Xcode by embedding shader source for guest compilation.
  These binaries were verified on the host only.

## Unreleased reporting changes

- [OneOS app](https://github.com/akshaynexus/OneOS/commit/2f859b5b) streams verified private ZIP uploads.
  Local exports have no default size cap. Tracker uploads allow 100 MB compressed and 256 MiB expanded.
- The app pin includes clearer tracker errors, a 180-second upload read timeout, and a send-without-logs
  option for reports with notes when an older runtime refuses the selected log. [OneOS report fix](https://github.com/akshaynexus/OneOS/commit/ad1be88a255307fe536e084815476d36aac322d8)
- The runtime trims sensor string padding at the source and removes stray NUL bytes from existing UTF-8 session
  logs before redaction. [OneiOS runtime fix](https://github.com/akshaynexus/OneiOS/pull/276)
- [Tracker](https://github.com/akshaynexus/iOSOnAnd/commit/3d86c8a) shows admins up to 300 samples per
  opt-in session series and a fault breakdown. Public responses keep aggregate metrics.
- Host-tested with the Android model and debug build, Rust log and serve tests, and local tracker API tests.
  No phone boot or device upload was tested.

Owner: release-kernel. Builder: `oneios-tool build package` (`build_package.rs`). Support: `runtime/package/`, `.github/workflows/release.yml`,
`.github/scripts/`, `kernel/publish.sh`.

Default local builds include the in-tree Apple ID compatibility shim and FairPlay companion in both
iOS 27 boot add-ons. Release checks name each included dylib and required hosted kernel patch
(0118 and 0124) in the logs. A normal release fails if either iOS build is missing one. CI's
development artifacts report incomplete shims; the public release job requires a refreshed, verified
guest seed. Local `--no-metal --build-only` and `--apk-only` runs log that the runtime check was skipped.
A boot add-on does not prove a successful sign-in. Standalone SAPD, Apple's daemon and firmware or
asset caches are not public runtime release contents. See [the guest build guide](sapd.md#the-build).

The gate is one implementation, `oneios-tool ios check-release-addons DIR --source REPO`
(`tools/oneios-tool/crates/oneios-ios/src/addon.rs`), called by both `check-release-runtime.sh` in CI
and `oneios-tool release` locally, so its result is the same on both paths. For each kernel
(24A446, 24B156) it reads the build record and requires hosted `0118-fairplayiokit.patch` and
`0124-sapd-dyld-inject.patch` at the exact SHA-256 of the patch in the checkout (a record built before
a patch changed is stale), and it unpacks the boot addon to confirm it really carries
`addons/liboneios-{appleid,activation,location,fairplay}.dylib` and that `gpuaddon.cdhashes` names
each one's CDHash recomputed from the addon's own bytes. A name in the list is not enough: a mismatched
addon/list pair is refused. `cargo test -p oneios-ios addon::tests::release_` covers a complete archive,
a missing dylib, a stale list and a stale patch record. Both supported build records are required,
whether 24B156 or 24A446 occupies the root; the gate does not silently accept a missing secondary kernel.

To build a local release with fresh hosted kernels before the public kernel pins are updated, set
both `ONEIOS_RELEASE_KERNEL_24A446` and `ONEIOS_RELEASE_KERNEL_24B156` to the source-built output
directories. Supply the original `xnu.macho` and its build record, not a prelinked kernelcache.
Both kernels still pass the normal package checks and the exact auth patch checks. In the current
layout, 24B156 occupies `kernel/` and `lib/guest/`, and 24A446 occupies `kernel/24A446/` and
`lib/guest/24A446/`. The first line of `kernel/release-kernel.txt` selects the default kernel;
`runtime.json` records its profile. Older releases used 24A446 at the root.

## v0.1.73 build (2026-12-11, published)

**Published** as [v0.1.73](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.73): full build with the
runtime, APK (OneOS 0.5.152, versionCode 281), and separate SAPD kit. All release lanes passed on the host
(tools workspace, runtime workspace 224/0, package 42/42, kernel host 37/37, release-gate 3/3).

- **Versions:** runtime target 0.1.73. The app checkout is already OneOS 0.5.152 (versionCode 281),
  [commit 743a2c1a](https://github.com/akshaynexus/OneOS/commit/743a2c1aadef5158f272331ce2ff5133b55d1cdb),
  newer than the published 0.5.150 APK; no extra app version bump is needed.
- **Packaging and compatibility:** 24B156 becomes the default kernel and guest plug-in layout;
  24A446 remains included in its own subdirectories. The release gate checks both supported kernel
  layouts and refuses incomplete, mismatched or stale auth materials. Selecting iOS 16.5 (20F66)
  still uses the 24A446 kernel and pairing files, independent of the archive's default.
- **Apple authentication:** both iOS 27 boot add-ons retain the Apple ID, activation, location and
  FairPlay companions, with exact hosted 0118/0124 patch checks. The separate SAPD kit remains
  enabled in the full release build. Apple's assets and daemons are not redistributed, and inclusion
  of these components is not evidence of successful sign-in or FairPlay playback.
- **Display:** includes unchanged-frame skipping and damaged-tile copies from
  [PR #227](https://github.com/akshaynexus/OneiOS/pull/227).
- **Host tests:** extends the audio test's warmup before measuring clock drift, following the
  guest-only drift correction in [PR #226](https://github.com/akshaynexus/OneiOS/pull/226), and uses
  fixed-size pixel chunks in the GPU test for current Clippy. These are test changes; the candidate's
  complete host-test and artifact results must be recorded before marking the release validated.

The packaging and test follow-ups above are committed on `main`. No A/B phone boot of the 24B156-default
layout was performed: on 2026-12-11 the owner explicitly waived the A/B boot requirement and accepted the
24B156 default unbooted.

## What a release is

Up to two assets and their checksums on a GitHub release of `akshaynexus/OneiOS`, from one run of
`.github/workflows/release.yml` (below, "CI and releases"):

```
oneios-runtime-<version>-arm64.tar.zst             the runtime package (this repository's code)
oneios-runtime-<version>-arm64.tar.zst.sha256      one sha256sum line: "<64 hex>  <file name>"
oneios-tool-<version>-android-arm64                the package's bin/oneios-tool by itself, with the runtime (from
oneios-tool-<version>-android-arm64.sha256         the release after v0.1.9; for a developer's adb push)
OneOS-oneios-<versionName>-debug.apk               the OneOS app from the app/ submodule
OneOS-oneios-<versionName>-debug.apk.sha256        one sha256sum line
```

A tag push releases both. A dispatch can release the runtime only or the APK only; a release without the runtime is
never marked latest, because the app's runtime download reads `releases/latest` and refuses a release that has no
`oneios-runtime-*-arm64.tar.zst` (the fork's `OneiosReleases.parse`). The APK's names match none of the app's
runtime patterns, so the app ignores them. A local OneiOS release has
only a changelog in its notes: every commit since the last `v` tag, each linked, plus the full-diff link. A line is
added only when the release is unusual: no runtime, no APK, no Metal plug-in, or the legacy `624bab3` Metal runtime.
The asset descriptions, CDHashes and the APK's SHA-256 and signing key are no longer repeated there: GitHub lists
the assets beside their `.sha256` files, and `runtime.json` holds the rest. After publishing, the commit list is
rewritten by hand into a categorised changelog that says for each item whether it was phone-booted (and on which
phone) or host-tested only (CLAUDE.md). A release made by CI still writes the older, longer notes.

OneOS checks the OneiOS releases for app and runtime updates and shows release notes in What's New.
In OneOS, open the iOS screen and choose Hardware options for supported switches and device defaults.
The iKernel selection verifies both the kernel and GPU host against the staged artifact hashes.
Starting in 0.1.85 the [first native switch](building.md#first-ikernel-switch-on-iphone182-24b156)
can prepare a missing default iPhone18,2 24B156 root from the installed image.
[OneOS 0.5.180](https://github.com/akshaynexus/OneOS/pull/25) adds **Repair iKernel** to
the incomplete-installation warning. Tap it to review the cause and confirm repair in One UI.
**What root said** shows the copyable reason. Install the [matching runtime](https://github.com/akshaynexus/OneiOS/pull/305)
for in-place cache repair without replacing iOS user data. Host-tested only.

**OneOS report guidance (unreleased).** The app pin includes [OneOS #31](https://github.com/akshaynexus/OneOS/pull/31):
manual reports that mention Apple ID or FairPlay in **What’s broken?** show a known-issue warning before preview.
The draft stays intact so the reporter can remove those details and report a separate bug.

**Native iOS 27.3 update (unreleased).** Pair the
[updated OneOS APK](https://github.com/akshaynexus/OneOS/commit/fa6445dedcf42c6bf8b10ec2383d5a38671fd00c)
with a [runtime containing `phone ikernel update-v54`](https://github.com/akshaynexus/OneiOS/commit/3aa7129739339a24d4611edde700b9c2984c041f).
The app can offer
**Update to iOS 27.3** for a prepared native iPhone18,2 installation
on iOS 27.2.1 (24B156). If the installed tool predates this feature,
OneOS checks for a newer runtime first. The installer fetches the pinned
Apple firmware directly on the phone. Budget about 11.9 GB of downloads
and 36 GiB of free space plus room for a separate copy of the guest's data.
The old native installation and the hosted XNU image are retained.
The [migration checks](https://github.com/akshaynexus/OneiOS/commit/159b3239cee96e29e12d5f04474aaed3aa4ac128)
verify the signed companion, compare both copied Data volumes
with the originals and record the system and disk exchange for recovery
after interruption. A failed comparison blocks the switch. OneOS explains
first-boot setup and warns that removing iOS deletes both native copies.
After verification the user can switch to 27.3 or stay in One UI.
See the [app protocol](../oneos/interface.md#native-ios-273-update).
The Android debug APK and arm64 tool built successfully. Host checks
identified both builds, rejected a mismatched device tree and stopped
an update with insufficient storage before the download. A full update
from OneOS has not been run on a phone.

[OneiOS 0.1.92](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.92)
pairs [OneOS 0.5.183](https://github.com/akshaynexus/OneOS/commit/8dad4d68b19357cb350dcc134ce98af99ca2cf17)
(Android version code 312) with the [matching SAPD kit](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.92).
Install the APK and update the runtime from One UI. Let OneOS prepare the
guest if prompted. Keep the current image, data and configuration.

- **S24 Ultra graphics.** The [Turnip shader cache](https://github.com/akshaynexus/OneiOS/commit/811498c0)
  persists across sessions. [BackBoard pacing](https://github.com/akshaynexus/OneiOS/commit/a9f8cc6d)
  limits pending work when display swaps fall behind. The experimental
  [Reims change](https://github.com/akshaynexus/OneiOS/commit/590ae462) orders window reads
  after accepted GPU writers. Its independent speed benefit was inconsistent.
- **Runtime and memory.** [iKernel](https://github.com/akshaynexus/OneiOS/commit/3b818b87)
  answers valid empty IOSurface transaction queries. The [GPU host](https://github.com/akshaynexus/OneiOS/commit/3762ebbf)
  checks free memory without allocating under pressure. [GPU reclaim and planar texture fixes](https://github.com/akshaynexus/OneiOS/commit/ba34d34e)
  address idle allocations and the pipeline format reported in [#319](https://github.com/akshaynexus/OneiOS/issues/319).
- **Display and app.** [#322](https://github.com/akshaynexus/OneiOS/pull/322)
  recovers SM8850 modesetting with an active CRTC.
  [#321](https://github.com/akshaynexus/OneiOS/pull/321) preserves the latest session
  when the telemetry preview lacks the engine name.
- **Tools.** [Transition benchmarks and Metal2Vulkan](https://github.com/akshaynexus/OneiOS/commit/e3f99e25)
  cover rapid app launches, Home and Control Center. The builder
  [replays individual Metal patches](https://github.com/akshaynexus/OneiOS/commit/563c4f83).
  [`phone prune`](https://github.com/akshaynexus/OneiOS/commit/8025167f)
  previews obsolete 24B156 backups and byte-identical image copies. Removal
  requires explicit names. Selecting `kernel.prev` discards the previous kernel fallback.
- **S24 Ultra validation.** The published [build](https://github.com/akshaynexus/OneiOS/commit/07760262)
  ran on SM-S928B with 24B156 on 15 December 2026. The app switch reported
  version code 312. The [phone log](gpu.md#s24-ultra-release-check-on-15-december-2026)
  showed `memory pressure: PSI reclaim armed`, `sapd-native: ready (image add-on)`,
  `first flip committed` and Home. Two Control Center cycles completed.
  The measured windows averaged 100 KMS commits/s opening and 95 closing.
  Case and SoC peaks were 35.7 °C and 95.4 °C. One UI returned in place
  with SELinux enforcing. Login, App Store downloads and sustained 120 FPS
  remain unverified.
- **Host tools after tagging.** [Refresh an existing SAPD kit](https://github.com/akshaynexus/OneiOS/commit/043e087b)
  from the matching release and [check Control Center evidence](https://github.com/akshaynexus/OneiOS/commit/b8f7f9da)
  even when repeated layouts are missing. Both commands were checked against this
  installation or its logs. Build the host CLI from main to use them.
- **Open reports.** The
  [S25 Ultra Settings failure](https://github.com/akshaynexus/OneiOS/issues/324)
  and [S24 Ultra sound and wallpaper report](https://github.com/akshaynexus/OneiOS/issues/325)
  still need reproduction on the affected phones. GPU memory pressure was
  present in the reports. Neither the audio symptom nor a device reboot
  has been established as a consequence of that pressure.

[OneiOS 0.1.91](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.91)
pins [OneOS 0.5.182](https://github.com/akshaynexus/OneOS/commit/ed15409e076f56edc8b2eaf6260f12fc595520c5)
at Android version code 311. The app update includes troubleshooting guidance.
Install the runtime update while iOS is stopped to pick up the fixes. Existing
images and settings can stay in place.

- **Graphics memory.** [Turnip](https://github.com/akshaynexus/OneiOS/commit/9b014a1007c45872d8dddc247220ca1d7def6361)
  avoids expanding large optional shader loops. [Reims](https://github.com/akshaynexus/OneiOS/commit/249d2bad9233f918b3670fac9f74b779649664e2)
  checks available memory before the first speculative render finish and can
  reclaim unused heap pages while compilation is still in progress.
- **Power.** [Native boost handling](https://github.com/akshaynexus/OneiOS/commit/d93d141450a754c5e21f245447b1cd942026d4c5)
  releases temporary CPU and GPU minimums at critical case or battery heat.
  GPU activity alone cannot renew the boost indefinitely. Maximum clocks and
  compiler worker counts are unchanged.
- **Validation.** The [S24 Ultra graphics test](port-handoff/s26-compile.md)
  ran the three graphics binaries on a development runtime and returned to One UI.
  The [power change](port-handoff/ikernel-power.md) was host-tested separately.
  The reporting [S25 Ultra](https://github.com/akshaynexus/OneiOS/issues/314)
  still needs verification under memory pressure. The complete release was not phone-booted.

[OneiOS 0.1.90](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.90)
pins the [merged OneOS 0.5.181 source](https://github.com/akshaynexus/OneOS/commit/9f6ab699cd68c2a2033b746b11e3be0979363ff0)
at Android version code 310. [OneOS #26](https://github.com/akshaynexus/OneOS/pull/26)
adds a **Live switch log** while One UI is still running. It shows the current
check, extraction counts and late refusals. **Copy details** and **Share**
use a filtered summary of the current attempt. The full switch log is a
separate option and can contain older sessions. The app defers its extra
status check while iKernel prepares the guest. **Edit file** checks drafts
and offers explicit values for incomplete switches such as `native-cellular`.
The [CLI repair commands](../tools/oneios-tool/README.md) also keep a backup.
The [configuration editor](https://github.com/akshaynexus/OneiOS/pull/313)
also works with the 0.1.88 runtime catalog. Host tests, S24 Ultra log replay and
APK signature and content checks passed. Phone UI verification is pending.

The same runtime adds [missing launchd repair](https://github.com/akshaynexus/OneiOS/pull/309)
for standard 24B156 installations, [shared storage reporting](https://github.com/akshaynexus/OneiOS/pull/311)
for the native iPhone Data volume and [rear camera flashlight selection](https://github.com/akshaynexus/OneiOS/pull/310)
on the base Galaxy S25. These changes have host coverage. The [GPU changes](https://github.com/akshaynexus/OneiOS/pull/312)
include [S24 Ultra measurements](port-handoff/s26-compile.md) from a development build.
The pressure threshold was never reached during that session. The [reconnect fix](port-handoff/gpu-host-reconnect.md)
was host-tested separately.

Release checks require the switch script, Android tool, V54 profile and five core guest
files alongside the native binaries and Reims bundle. OneOS installs the matching helpers
before native takeover on new and existing default V54 roots. No separate download is
needed for DNS, AirPlay policy, audio, camera or GPS. SAPD remains a separate opt-in kit.
The [S25 Ultra failure](https://github.com/akshaynexus/OneiOS/issues/299)
was reproduced at the filesystem boundary. The repair is host-tested only.
Users who opt in can choose to share eligible retained performance sessions as well as future
sessions. Each retained run uses its recorded engine and version when available.
The updated OneOS app keeps the latest session selected when the bounded preview has no engine.
The runtime can still identify the engine from the full log during attestation. This change
has JVM test coverage only.

The runtime package:

The format is the one the OneOS fork reads (`oneos/interface.md` section 1): a zstd frame (level 19, 8 MiB
window) around a ustar archive of regular files, `runtime.json` first, no top folder.

| In the package | What |
|---|---|
| `runtime.json` | manifest, below |
| iKernel GPU files in `bin/`, `lib/`, and `lib/guest/reims-graphics.bundle/` | With `--with-ikernel`, required Reims host library and shader compiler, Turnip, the Vulkan shim and four hooks, and the signed guest graphics bundle. Packaging checks the architecture and guest wire version and rejects an incomplete stack. Non-Adreno hosts use their vendor Vulkan driver. |
| `bin/xnuhost`, `bin/ikernel`, `bin/ikernel-gpuhost`, other `bin/*` | the booter, native `ikernel` runtime binaries (GPL-3.0-or-later ports of `tiann/iDroid`, built and staged by default in `.github/workflows/release.yml` and `oneios-tool release` via `oneios-tool build package --with-ikernel`), and helpers, arm64 Android, built from `runtime/Cargo.toml`, `runtime/ikernel/Cargo.toml`, and `runtime/ikernel-gpuhost/Cargo.toml` by `oneios-tool build runtime --with-ikernel` (cargo, linked by NDK 28.2.13676358's clang; [runtime/RUST.md](../runtime/RUST.md)). Without a runtime workspace: a placeholder (`runtime/package/placeholder-xnuhost.rs`, built by rustc alone, 1104 bytes; the C one was 968) that prints `xnuhost: not built yet ...` and exits 2. `bin/oneios-gunyah` (static, built when `runtime/gunyah/Cargo.toml` is present or required with `oneios-tool build package --with-gunyah`, which `.github/workflows/release.yml` and `oneios-tool release` use by default, [gunyah.md](gunyah.md)) is included when staged and recorded as `"gunyah_runner": "bin/oneios-gunyah"` in `runtime.json` (omitted when absent) |
| `bin/gpuctl`, `bin/bridgectl`, `bin/wifictl`, `bin/brightctl`, `bin/batteryctl`, `bin/thermalctl`, `bin/sensorctl`, `bin/displayctl, `bin/camctl`, `bin/encctl` | the phone checks, each a tool of its own that runs as root with One UI up (`docs/gpu.md`, `runtime/bridges/README.md`, `runtime/bridges/brightness/README.md`, `runtime/bridges/battery/README.md`, `runtime/bridges/thermal/README.md`, `runtime/bridges/sensors/README.md`, `runtime/display/README.md`, `runtime/bridges/camera/README.md`, `runtime/bridges/encoder/README.md`). The fork's **Hardware checks** screen runs them from the staged runtime (`oneios_root.sh check <id>`, the fork's `docs/oneios.md`) |
| `bin/oneios-tool` | the Rust tools (`tools/oneios-tool`) for `aarch64-linux-android`, linked for API 30 by the NDK's clang and stripped (`oneios-tool build package` step 1b, [building.md](building.md) section 4). The OneOS app runs it as root from the staged runtime, one `oneios-tool serve` per flow (`oneios_root.sh tool`, [../oneos/interface.md](../oneos/interface.md) section 9) |
| `lib/profiles/*.toml` | this repository's IPSW profiles (`profiles/`: the members' names, sizes and hashes, no Apple file), and its host records (`profiles/host-*.toml`: what is known of each host phone, read by no code; the S24 Ultra's names every model number, the SM-S928W too), for the phone's `oneios-tool serve` `fetch`: the OneOS app's Make iOS image fetches the IPSW's members with `$STAGE/runtime/lib/profiles/ios-27.3-iPhone18-2.toml` by default (27.2.1 and 27.0.1 remain selectable), and on a Galaxy A56 with `ios-16.5-a56.toml` (iOS 16.5 20F66, Apple's pins since 2026-11-23; docs/a56.md; `runtime/package/test.sh` checks it is packed) (a package path has no comma; `oneios-tool build package` step 1c) |
| `lib/switches.json` | (since 2026-11-25) xnuhost's switch catalog, `oneios-tool switches --json` of the tree the package is made from (`oneios-tool build package` step 1d; the list is `runtime/switches`, from which xnuhost's `switches:` line is made): every switch of [switches.md](switches.md) with its rule, default, off value, group, title, help and phone state, and every other key of xnuhost.conf with its rule. The OneOS app's Switches screen reads it with `bin/oneios-tool switches --json --runtime DIR` and changes the image's `overlay/userland/xnuhost.conf` with `bin/oneios-tool conf` ([tools/oneios-tool/README.md](../tools/oneios-tool/README.md) "switches and conf"); `runtime/package/test.sh` checks it is packed, version 1, and reads back as the tree's catalog. About 38 KB |
| `lib/devices.json` | (since 2026-12-03, enriched 2026-12-07) host-phone manifest (`oneios-tool devices --json`): per-device models, SoCs, platforms, `takeover`, `tested`, user-facing `note`, supported `images`, and top-level `images` catalog (`24C69`, `24B156`, `24A446`, `20F66`). Also committed at the repo root (`devices.json`) for offline/pre-stage fetch |
| `lib/checks.json` | (since 2026-12-07) hardware-check catalog (`oneios-tool checks --json`), paired with `oneios-tool checks classify <id> --exit N\|--timeout S --kv` invoked by `oneios_root.sh check` so tool-specific stdout parsing stays in OneiOS |
| `lib/kb/<build>/*` | (since 2026-12-07) prelink pairing files (`kb.json`, `profile.toml`, `reviewed.json`, `pairs.json`, `stubs.json`, `lead.json`, `user.json`, `match/fixtures/*`) for each supported Apple build (`24A446`, `24B156`, `24C69`), indexed in `runtime.json` under `"kbs"`. Replaces the ~42k lines previously bundled inside the OneOS APK (`assets/kb*`) so runtime updates carry their own pairing updates |
| `scripts/*` | `runtime/scripts/*` (`scripts/oneios_switch.sh` and `scripts/oneios_return.sh`, mode `0755`), installed atomically into `$STAGE/` by `oneios_root.sh` on runtime staging/switch |
| `kernel/xnu.macho`, `kernel/xnu.macho.build.json` | the XNU that `kernel/` builds from Apple's open source, and its build record. Only when a kernel was built |
| `kernel/gpuaddon`, `kernel/<build>/gpuaddon` and their `.cdhashes` | (since 2026-11-28, issue #86; `METAL_BOOT_ADDON=1` given to `oneios-tool build package`, which `oneios-tool release` sets) each Metal plug-in of `lib/guest/` plus `camera/H9ISP.mediacapture` plus the three in-tree `BSD-2-Clause-Patent` compatibility shims and FairPlay companion (`addons/liboneios-appleid.dylib`, `addons/liboneios-activation.dylib`, `addons/liboneios-location.dylib`, `addons/liboneios-fairplay.dylib`, built via `oneios-tool build guest compat` and signed with `oneios-tool ios sign`) as a boot addon (`oneios-tool ios addon --metal ... --camera ... --compat ...`, NGPUADD2, about 9.7 MB) with its `.cdhashes` list (including all four companion CDHashes): xnuhost hands the one for the image set's build to the kernel when the set has no `kernel.kc.gpuaddon` and trusts all listed CDHashes automatically, so a runtime update replaces the Metal plug-in, capture plug-in, and compatibility shims atomically ([gpu.md](gpu.md), "A runtime update brings its plug-in"; hosted `0031`, `0090`) |
| `lib/guest/NativeAdrenoMetal.bundle/*`, `lib/guest/NativeAdrenoMetal.build.json`, `lib/guest/camera/H9ISP.mediacapture`, `lib/guest/NOTICE` | the guest's own iOS plug-ins (since 2026-11-24, when `oneios-tool build package` is given `METAL_DIR` and `CAMERA_DIR`; `oneios-tool release` builds them from HEAD): the Metal plug-in as `userland/metal/build.sh` leaves it, with its build record (target, CDHashes, the sources' pins), and the capture plug-in. Our builds from source, linked against stubs of the SDK, signed ad hoc; no Apple code (the check below). The phone's Make iOS image seeds them into the image it makes when the bundle's `oneios-target` is that image's ([image-format.md](image-format.md), "The Metal plug-in of an image made on the phone"). `lib/guest/NOTICE`: the licences of the sources (metal2vulkan GPL-2.0-or-later or LGPL-3.0-or-later, Mesa MIT and the rest of its LICENSING.md, NativeMetal, NativeAdreno, AdrenoPM4 MIT, Droid-VM-UniXNU, NativeMobileDisplay BSD-2-Clause-Patent; their texts from `external/`) and where their source is (URL and commit). About 36 MB unpacked |
| `lib/guest/OneiOSRadeonMetal.bundle/*`, `lib/guest/OneiOSRadeonGL.bundle/*` and their `.build.json` | the Galaxy A56's GPU plug-ins for iOS 16.5 (since 2026-11-25, when `oneios-tool build package` is given `METAL_AMD_DIR`, step 3c; `oneios-tool release` builds them from HEAD, or `--metal-amd-dir DIR`, or leaves them out with `--no-metal-amd`): the Metal layer of Jesvi-iOS on Mesa radeonsi and the OpenGL ES layer (iOSPlus10's NegroniGL), each with its build record (`oneios-tool ios bundle-record`: target `iPhone10,3 20F66`, the CDHash of each Mach-O, the sources' pins). Beside the Adreno plug-in, never instead of it; checked by the same rule (our own ad hoc signed iOS code only, each file the CDHash its record lists). `lib/guest/NOTICE` adds Mesa's, Jesvi-iOS's (MIT), iOSPlus10's NegroniGL (MIT) and libdrm 2.4.133's (MIT) notices and sources. On the phone, Update the kernel (and Make iOS image) puts them into an iOS 16.5 set as `kernel.kc.gpuaddon` with their CDHashes in its `owner-trust.json` ([a56-gpu.md](a56-gpu.md) 6). About 37 MB unpacked |
| `NOTICE`, `LICENSE`, `LICENSE.ikernel` | licences (`LICENSE.ikernel` carries the GPL-3.0-or-later text for `bin/ikernel` and `bin/ikernel-gpuhost` when packaged with `--with-ikernel`); with a kernel, the APSL notice (`kernel/NOTICE.kernel`) |

## What is never in a release

Nothing of Apple's: no IPSW, no kernelcache, no cryptex or disk image, no trust cache, no kext, and no kernel
collection (the source-built XNU prelinked with Apple's kexts). Those are the **image set**, which each owner
builds on their own machine from Apple's restore files (`scripts/image/`), and which the app imports from a file.

`oneios-tool package` (`tools/oneios-tool/crates/oneios-package/src/pack.rs`; it was `runtime/package/pack.py` until
2026-11-13, and refuses exactly what that script refused: 91 frozen cases, `tools/oneios-tool/tests/packagepy`)
enforces this on every package, and `runtime/package/test.sh` tests it:

- by name: `kernelcache*`, `*cryptex*`, `.ipsw`, `.dmg`, `.aea`, `.img`, `.im4p`, `.img4`, `.kc`, `.trustcache`,
  `BuildManifest.plist` and the rest of `.gitignore`'s firmware names. Linux kernel modules (`*.ko`) are allowed: the
  Galaxy S25 Gunyah host modules go in `lib/gunyah` ([gunyah.md](gunyah.md) section 9);
- by content: IMG4/IM4P containers, AEA archives, disk images, dyld caches, and **every Mach-O**;
- the one Mach-O allowed is our own XNU: an arm64 `MH_EXECUTE` with a build record next to it
  (`<name>.build.json`) written by `oneios-tool kernel build-record`: `builder` is `oneios-kernel`, `sha256` is the file's,
  `prelinked` and `kernelcache_kexts_added` are false, `apple_binary_inputs` is empty. A kernel collection
  (`MH_FILESET`) is refused with or without a record.
- our iOS plug-ins under `lib/guest/` must be thin arm64 `MH_DYLIB` or `MH_BUNDLE` files signed ad hoc for iOS
  with an identifier outside `com.apple.*`. A file of `NAME.bundle` must have the
  CDHash that `NAME.build.json` beside the bundle lists for it. The Metal bundle goes whole (its `oneios-target`
  and a record of the same target), the capture plug-in only with it. On the bundle the laptop built on
  2026-11-24 (main c62f974) and on the capture plug-in the check passes; `oneios-package`'s tests and
  `runtime/package/test.sh` part 5 refuse a `com.apple.*` library that is not ad hoc, an executable, an unsigned
  library, a bundle file whose CDHash is not its record's, and a bundle without its record or target.
- the V54 kit also permits exactly two signed arm64e executables under `lib/guest/ikernel/24B156/usr/libexec/`.
  The packager checks the path, Mach-O type, signing identity and implementation marker of `idroid-dns`
  and `ikernel-gpsd`. Only the OneiOS GPS bridge uses the stock service identity `com.apple.gpsd`, with
  the `com.apple.gpsd.ikernel` dispatch marker. The audio bundle, its plist and the camera library also
  have fixed paths. The companion under `Applications/OneiOS.app/` has one
  signed arm64e executable with identifier `org.oneios.ControlCenter`, a matching
  Info.plist and two PNG icons. The package uses `-2x` and `-3x` in the icon
  names to fit the Android importer. The native installer restores `@2x` and
  `@3x`. An incomplete kit fails packaging.

A refusal ends with exit code 3 and no package. CI also refuses firmware-like names, Mach-O files and files over
5 MiB in git (`.github/scripts/check-tracked-files.sh`), and a package with a member outside `runtime.json`,
`NOTICE`, `LICENSE`, `bin/`, `lib/`, `scripts/` and `kernel/xnu.macho` with its record (the runtime job, which never
checks out the fork's tree `app/`).

**The APK** carries no package set, no system image and no firmware: nothing of Apple's, Samsung's, Google's or
OPPO's. The build packs the Android package sets only with `-Poneos.packSets=true`, which CI never passes; the app
downloads them by SHA-256, and the iOS image set is imported by its owner. The APK keeps its files
content-addressed (`assets/oneos/files/<sha256>`) and names them in its own lists (`assets/oneos/sets/<set>.sha256`,
and `scripts.sha256` for the session scripts). `.github/scripts/check-apk.sh APK app/app-android/packages` (the apk
job, before the upload) unpacks every entry of the APK, prints its `assets/` with their sizes and, for a
content-addressed file, the name its hash has in those lists, and refuses it (exit 3) when an entry:

- has the SHA-256 of a package set's file (the fork's `app-android/packages/<set>.sha256` lists, 373 files on
  2026-11-15; `OneOSGuest.apk`, the fork's own in-guest app, excepted);
- has, itself or by its hash in the APK's lists, a firmware, image or OTA name: Apple's (as above), `.img`,
  `.simg`, `.erofs`, `.ext4`, `payload.bin`, `.new.dat`, Samsung's `.tar.md5`, `.pit`, `.lz4`, `sboot*.bin`, OPPO's
  `.ozip`, `.ofp`, `.ops`, an image's `.apex`, `.odex`, `.vdex`, `.oat`, or a `.tar`. The sole exception is the
  model-card asset `oneos_devpics.tar`, pinned to SHA-256
  `8fc2c066c9a92862e1c1fad73ca1849144e824be44ecfecbbdecfb76d4b6b03c`; it contains only 66 PNG/WebP device
  pictures. A changed archive hash stays blocked until its contents are reviewed;
- is a Mach-O, an IMG4 container, an AEA archive, a dyld cache or an Android sparse image, or from 1 MiB an ext4,
  erofs or APFS volume or a `.dmg`. A `CAFEBABE` file is a fat Mach-O only when its next word is under 45; a Java
  class has its version there (kotlinx-coroutines' `DebugProbesKt.bin` at the APK's top, which the first run
  refused, is one);
- is over 64 MiB (the largest real entry, the debug `guest_manager.apk`, was 45,548,812 bytes in the first run;
  the first version of the check had 32 MiB and refused it).

Tested on stand-in APKs (2026-11-15, Linux): one made of the fork's `switcher/assets` and root scripts passes, and
so do a Java class, a 45 MB file and a file with `OneOSGuest.apk`'s listed hash; one each with a `system.img`, a
sparse image, a Mach-O, a fat Mach-O, an AEA file, an Odin `.tar.md5`, an `.ozip`, an ext4 volume, a 70 MB file, a
file whose hash a set list names, and a file that the APK's own list names `vendor_boot.img` is refused. On the
real APK (fork 0.5.14, versionCode 143, 2026-11-15): the first run (43705081715) refused it for the two
false refusals above; with the fix, run 43710905603 passes it: 3310 entries, every content-addressed file named
by the APK's `scripts.sha256` (the largest `guest_manager.apk`, 45,548,812 bytes), no set file among them.

## The SAPD kit

Native runtime packages carry the [SAPD session support](sapd.md#native-ikernel) in
`bin/oneios-tool`, `bin/xnuhost` and `bin/ikernel`. Update all three together. The runtime
uses the enabled kit already placed in the owner's image. Its generated scratch directory,
the guest launchd cache and Apple assets must stay outside release staging.

The SAPD kit is a release asset of its own, `sapd-kit-<VERSION>.tar.zst` with its `.sha256`, on the release
`sapd-kit-<VERSION>` of `akshaynexus/OneiOS`. It is not part of the runtime package and not part of the APK.

Why it is separate:

- **Licence.** `sapd-ios` is OneiOS's `tools/sapd` (MIT), but it links Unicorn 2.1.4 statically, and Unicorn's own
  code is GPL-2.0. A binary that links it is distributed under GPL-2.0, which the MIT runtime package does not carry.
- **The existing rule.** Standalone SAPD is not a public runtime release content (the top of this file); the kit is
  how a phone gets it, on request, instead of every runtime user carrying it.

What the archive holds. `oneios-tool release`'s kit lane calls `oneios-tool build kit VERSION`, which runs
the existing builders (`oneios-tool build guest sapd --component ios,inject` for the phone signer and the inject
and compatibility dylibs; no host binary and no asset component; then `oneios-tool build helpers core` for the
signed arm64e service manager), stages the members, checks them, packs the stage with the Rust archive helper and
`zstd -19`, and verifies the archive with the phone's own `kit-fetch` reader. The same command is a lane of
`oneios-tool build all` (`--no-kit`, or `--no-sapd`, leaves it out):

| In the archive | What |
|---|---|
| `sapd-ios` | the phone's storefront-signing service, a signed arm64 Mach-O for iOS |
| `lib/libhakios-mescal.dylib`, `lib/libhakios-store.dylib` | the inject libraries, built from hakios's pinned sources with OneiOS's compile-time fixes |
| `lib/liboneios-fairplay.dylib`, `lib/liboneios-appleid.dylib`, `lib/liboneios-activation.dylib`, `lib/liboneios-location.dylib` | OneiOS's FairPlay companion and the three compatibility shims |
| `oneios-init` | the signed arm64e service manager |
| `oneios-oslog` | the live os_log helper, only when the helpers build made one |
| `NOTICE` | the licences below |

Apple's four SAP files (`CoreFP`, `CommerceKit`, `CommerceCore`, `CoreFP.icxs`) are not in the archive and are
never in a release: the phone fetches them itself from Apple's OS X 10.9 update package and checks each one's size
and SHA-256 against the pins of `tools/sapd/src/assets.rs`. `oneios-tool sapd kit-fetch --out DIR [--release TAG]`
does both halves: it downloads the kit and its `.sha256` from the release, checks the digest before it unpacks
anything, unpacks only the kit's own files, then fetches and verifies Apple's four files into
`DIR/sapd-home/Library/Caches/ipatool/sap/apple-assets-v2/`. It writes nothing outside `DIR`, which must be absent
or empty, and prints one `@@KIT file: PATH SHA256 BYTES` line per file written and then `@@KIT placed: N files`;
`@@KIT none: WHY` (exit 0, nothing written) when no `sapd-kit-*` release is published; `@@KIT error: WHY` (exit 1)
when something is refused; exit 3 for a wrong command line.

The notice the archive carries: `tools/sapd` is MIT and links Unicorn 2.1.4 (GPL-2.0) statically; the hakios inject
sources are MIT for hakios's own work and APSL-2.0 where they extend XNU; the compatibility shims under
`tools/sapd/compat` are BSD-2-Clause-Patent. `xnuhost` also links the shared BSD-2-Clause-Patent AWDL core,
whose attribution and license are in the runtime archive's `NOTICE`. `oneios-init` and `oneios-oslog` are
OneiOS's `userland/helpers` (MIT).

The kit release is a pre-release, so it never becomes `releases/latest`, which the app reads for the runtime
package. Its notes carry the same linked changelog block as the main release (`## Changelog since <previous tag>`,
one linked line per commit, and the full-diff link), the kit description, and a line saying the kit is host-tested
only. The kit lane fails the release when the kit cannot be built or uploaded; `--no-kit` leaves it out, and the
release notes then say so.

## What a release must be able to load

A package with a library or a dynamic helper that Android's linker would refuse is refused too (exit code 3, no
package). `oneios-tool build package` runs `runtime/package/elf-check.sh` on the stage, after `oneios-tool build runtime` (which runs
it on its own stage, and fails when the check does) and before the manifest: every NEEDED library of every dynamic arm64 ELF file
(`bin/liboneios-display.so`, `bin/oneios-audio`, `bin/oneios-camera`, `bin/camctl`) must be one of the NDK's API 30
stubs or a library in the package, and every undefined symbol must be defined by one of the file's NEEDED libraries
([building.md](building.md) section 4 has the rule, the check and its tests). The host tests also verify that
`bin/oneios-drm-blit` uses `/system/bin/linker64`, reading the full program header before matching the interpreter.
The package refusal names the file, the symbol and the library that has it:

```
bin/liboneios-display.so: symbol ANativeWindow_getBuffersDataSpace is in none of its NEEDED libraries (NEEDED: libandroid.so, libm.so, libdl.so, libc.so); it is in libnativewindow.so
package: refused: Android cannot load a file of the package (the lines above; runtime/package/elf-check.sh, docs/releases.md)
```

That is the library of `1f7dd1f` (PR #15): it linked, and the phone could not load it (2026-11-14: the display helper
ended with `UnsatisfiedLinkError`, the panel stayed on the OneOS splash). No tagged release has that commit
(`git tag --contains 1f7dd1f` is empty; the last tag is v0.1.8); the phone ran a build of `main`.
`runtime/package/test.sh` makes such a library (`runtime/package/elf-fault.rs`, built by rustc as a cdylib with the
NDK's clang, without `-z defs` and without `libnativewindow`), puts it in the display helper's place and expects the refusal. The check reads the files only: what it
cannot see is in [building.md](building.md) section 4.

## runtime.json

```json
{
  "format": 1, "name": "oneios-runtime", "version": "0.1.0", "arch": "arm64",
  "session_abi": 1, "image_formats": [1], "xnuhost": "bin/xnuhost",
  "git": { "commit": "<40 hex>", "dirty": false },
  "min_oneos_fork": "0.4.74",
  "placeholder": false,
  "kernel": { "path": "kernel/xnu.macho", "build_id": "...", "sha256": "...", "xnu": "xnu-12377.121.6",
              "profile": "ios-27.2.1-24B156", "record": "kernel/xnu.macho.build.json" },
  "files": [ { "path": "bin/xnuhost", "size": 1234567, "sha256": "<64 hex>", "mode": "0755" } ]
}
```

The first seven keys and `files` are the fork's format 1. When optional `bin/oneios-gunyah` is staged (`oneios-tool build package --with-gunyah`, [gunyah.md](gunyah.md)), `"gunyah_runner": "bin/oneios-gunyah"` is also emitted right after `"xnuhost"` (omitted completely when absent so existing manifests stay backward-compatible). Added by this repository: `git` (the commit the
package was built from; `dirty` when `runtime/` or `kernel/` had uncommitted changes), `min_oneos_fork`
(`runtime/package/min-oneos-fork`: the lowest version of the fork that can run this package; the oneos agent
raises it when the session ABI or the package layout changes), `placeholder` (true while `bin/xnuhost` is the
placeholder), `kernel` (null without one), `metal` (`{"bundle": "lib/guest/NativeAdrenoMetal.bundle", "record":
"lib/guest/NativeAdrenoMetal.build.json", "target": "iPhone18,2 24B156", "cdhashes": [...]}`, null without one) and `camera`
(`{"path": "lib/guest/camera", "cdhash": "..."}`, null without one): what the phone's `serve make-image` takes; and `metal_a56`
(since 2026-11-25: `{"target": "iPhone10,3 20F66", "metal": {"bundle": "lib/guest/OneiOSRadeonMetal.bundle", "record": ...},
"gl": {"bundle": "lib/guest/OneiOSRadeonGL.bundle", "record": ...}, "cdhashes": [...]}`, null without them): the Galaxy A56's
GPU plug-ins, of which the phone makes an iOS 16.5 image's `kernel.kc.gpuaddon` ([a56-gpu.md](a56-gpu.md) 6). `files` lists every file except `runtime.json`.

Two iOS builds in one package (supported since 2026-11-25): `kernels` lists every kernel, the default's
first, each the `kernel` object plus `build`. In the current layout this is
`[{"path": "kernel/xnu.macho", ..., "build": "24B156"}, {"path": "kernel/24A446/xnu.macho", ...,
"record": "kernel/24A446/xnu.macho.build.json", "build": "24A446"}]` (`[]` without a kernel).
`metals` and `cameras` list every plug-in target, the default's first; the secondary files are
`lib/guest/24A446/NativeAdrenoMetal.bundle` and `lib/guest/24A446/camera`, each `cameras` entry
with its bundle's `target`. `kernel`, `metal` and `camera` name the default (24B156); consumers must
read these records instead of assuming the older 24A446-default layout. Selecting 20F66 preserves
its 24A446 kernel and pairing files. `oneios-tool build package` takes the others
from `KERNEL_MORE_DIRS` and `METAL_MORE_DIRS` (its header); `oneios-tool release` passes them (below).

## Versions

- `N.N.N` (semantic versioning) for releases, `N.N.N-suffix` for pre-releases (`0.1.0-rc1`); the tag is `v` + version.
- A tag push is the whole release: the tag fires `release.yml` and every job after it runs by itself; a hand
  `workflow run` dispatch only picks the runtime or the APK alone.
- The APK's versionName and versionCode need no hand bump: `app-android/app/build.gradle.kts` reads the fork's git
  history (the commits since OneiOS 0.1.10's fork commit on top of 143 for the code, the same count in the name's
  patch number), and the apk step only checks the code grew past 143 (`AppUpdate` compares codes).
- The CI caches the pinned NDK, the Rust toolchain and cargo between runs (`actions/cache`): the first run after a
  change to the pin or `Cargo.lock` saves them, the next runs restore in seconds and skip the installs.
- 0.x while nothing boots. The minor number goes up when the session ABI, the image format or the kernel-to-booter
  interface changes; the patch number for everything else.
- `session_abi` and `image_formats` are what the fork checks at run time. A package with a new `session_abi` needs a
  new fork: raise `runtime/package/min-oneos-fork` in the same commit.
- The kernel has its own identity, the **build id** `xnu-<xnu version>-<profile>-<first 12 hex of the series hash>`
  (`oneios-tool kernel build-record`). The same sources, patches and configuration give the same id on any machine.

For the OneOS APK, the archive-name check permits the hash-pinned `oneos_devpics.tar` PNG and WebP
illustrations asset at its content-addressed path. Package-set hash checks and content checks
still apply.

## Building a package on a Mac

`oneios-tool build package VERSION` runs on a Linux x86_64 PC (as CI does) and on a Mac.
Component selection is explicit: `runtime [--with-gunyah] STAGE`, `phone-tool VERSION STAGE`, or `catalogs STAGE` builds just that input; `all VERSION` (or only `VERSION`) assembles the complete package.
Independent runtime and phone-tool builds share the available CPUs with bounded job counts.
The phone-tool build uses the NDK's `llvm-ar` for its native Android dependencies.
On a Mac it takes the NDK from
`$HOME/Library/Android/sdk/ndk/28.2.13676358` (the revision is checked as on Linux) and builds with its
`darwin-x86_64` tools (the Rust builders select the host toolchain; cargo's linker `runtime/ndk-cc` retains its host fallback). The archive is always written by
the Rust `oneios-tool package archive` implementation (formerly `pack.py archive`): the same ustar layout, owner 0:0, time `SOURCE_DATE_EPOCH`; for the same files its
bytes equal GNU tar 1.35's (checked 2026-11-12). Each `.sha256` keeps the standard two-space `<hash>  <file name>` line.
The Apple-file checks are the same `package check` code. The earlier 19-test suite passed on the Mac with `pack.py` and on Linux with the first Rust command.
The current assembler suite passed **39/39 on Linux**, including a repeated-build byte comparison and every optional input above; it has **not been run on a Mac** and did not use a phone. The phone binaries built on the Mac had the same SHA-256 before and after the port's source
changes; they were not compared with a Linux build of the same commit.

```sh
runtime/host-tests.sh                                  # every runtime host test (in Apple's container on a Mac)
oneios-tool build package 0.1.7-dev                  # -> out/release/oneios-runtime-0.1.7-dev-arm64.tar.zst
```

## How the OneOS fork consumes it

1. Takes the latest release of `akshaynexus/OneiOS` (or a pinned tag), downloads the `.tar.zst` and the `.sha256`.
2. Checks the SHA-256 of the archive, unpacks it, and checks every file against `runtime.json` (size, SHA-256, mode);
   a file that is not listed, or a listed file that is missing, refuses the whole package.
3. Stages it as `/data/local/tmp/oneios/runtime/` and starts `runtime.json`'s `xnuhost` with the command line of
   `oneos/interface.md` section 4. With the placeholder the start ends at once with exit code 2 and the fork returns
   to One UI: that is the download-and-verify test.
4. "I have the file" in the app takes the same `.tar.zst` from storage (a build before a release: `oneios-tool build package
   0.1.0-dev`, then `adb push`).

## CI and releases

The "build and release" workflow, `.github/workflows/release.yml`, builds the runtime and app. It calls
`.github/workflows/metal-plugin.yml` for the native Reims guest. Manual runs of that workflow still build
the hosted Metal plug-in for a selected target.

```
plan ──┬── checks       ubuntu-24.04   submodule guard, tracked-files, invariants, bash -n, shellcheck, cargo fmt --check (~20s)
       ├── host-test-shards ubuntu-24.04 tool/iKernel tests, ELF and host scripts, runtime units/lint/ARM64 → host-tests
       ├── reims        xcode-27       signed arm64e guest for the runtime job
       ├── runtime      ubuntu-24.04   runtime/package/test.sh, oneios-tool build package, drm2kgsl/elf/members/phone-tool checks
       ├── apk          ubuntu-24.04   the OneOS app (submodule app/) and its checks (skipped unless app/ changed or release)
       ├── apk-script-tests ubuntu-24.04 all StageScriptTest and OneiosScriptTest cases across ten lanes
       ├── apk-macos    xcode-27       optional manual compatibility tests
       └─────────────── release        needs checks, host-tests, runtime and apk; a tag or a dispatch only
```

`checks`, `host-test-shards`, `reims`, `apk-build`, and `apk-script-tests` can start in parallel after `plan`.
The `apk` verdict requires both the verified build and every shell-test shard.
`runtime` requires either a successful `reims` job or verified guest files from the main cache. APK-only and docs-only runs skip both.
The Reims Mac job restores compiled Cargo inputs for its `oneios-tool` builder. On a runtime CI push to `main`,
an exact hit can also reuse the signed Reims bundle and guest helpers from a previous main run.
`.github/scripts/reims-guest-cache.sh` hashes the guest producer and its source and signing inputs, including the
shared Rust CLI and the pinned iKernel source. Unrelated Android host runtime edits do not change the key.
Only a fresh build whose Xcode, iPhoneOS SDK and Rust build IDs match the script's pin can seed the cache. If the
runner image updates, verify the new toolchain in a fresh build before updating the pin. The Linux
cache job verifies both SHA-256 manifests before forwarding the files as an artifact in the current run. Runtime
packaging verifies the manifests again and still runs all package checks. A miss or unusable cache falls back to
Xcode. Pull requests, release tags and manual release runs still require freshly built guest files.

| Trigger | Builds | Releases |
|---|---|---|
| a pull request, a push to `main` | `checks` always; `host-tests` + `runtime` when non-app/non-doc paths change; `apk` and its Linux jobs only when `app/` (or APK CI scripts) change; docs-only changes run `checks` only | nothing (the runtime package and APK are Actions artifacts) |
| a tag `vN.N.N` or `vN.N.N-suffix` on `main` | all build jobs (skipped if `release.sh` already published that tag) | the runtime and the APK on the release of the tag |
| a dispatch on `main` (Actions, "build and release", Run workflow; inputs `version` and `both` / `runtime only` / `apk only`) | `checks` plus runtime (`host-tests` + `runtime`) and/or `apk` as selected (optionally run `apk-macos`) | the release `v<version>`, its tag made at the dispatched commit when missing |
| a dispatch of `metal-plugin` (Actions; input `target`, default `iPhone18,2 24B156`) | the selected Metal plug-in on `xcode-27` | no release; a separate Actions artifact |

- **plan**: decides whether the run releases, the version (`0.0.0-ci` when not), what it builds, and `refs_key` (the
  pinned `virglrenderer` + `XnuPrelink` commits for reference caching). For a pull request or a branch push, it
  path-filters both directions: docs-only (`docs/` and top-level `*.md`) skips both runtime and APK; runtime/kernel/tools
  changes skip APK jobs; `app/`-only changes skip `host-tests` and `runtime`. A release's version must be
  `N.N.N[-suffix]` and its commit on `main`. A tag whose GitHub release already exists (published from a build machine by
  `oneios-tool release`, "Releasing from a build machine" below) skips the redundant duplicate tag build.
- **checks**: lightweight ~20s gate on every run: `app/` must be an empty submodule folder; no firmware and no Python in
  git (`check-tracked-files.sh`); key runtime, kernel, Metal, and release invariants (`.github/scripts/check-invariants.sh`);
  `bash -n` and `shellcheck -S error`; and `cargo fmt --all --check` across `runtime`, `tools/oneios-tool`,
  `tools/oneios-gui`, and `tools/sapd`.
- **reims** calls `metal-plugin` with `reims_only: true`. The Rust builder uses Xcode to compile the native guest
  and signs the Mach-O ad hoc. The job checks `CFBundleExecutable`, arm64e and the wire marker. It runs
  `codesign --verify` on a standalone copy because the guest uses an embedded executable signature without a
  macOS bundle resource seal. It then uploads only the original executable, plist, wire marker and
  SHA-256 list as `ikernel-reims` for one day. The SDK stays on macOS. Ubuntu verifies those hashes after download
  and again in the unpacked runtime. The same job publishes the audio driver and plist, ISP provider,
  DNS and GPS executables as `ikernel-guest`. Their SHA-256 list is checked at both points too.
  The native packager restricts the five guest paths and verifies the Mach-O types,
  ad hoc signing identities and service markers. The pinned hosted seed excludes Reims.
- **metal-plugin** on manual dispatch uses `xcode-27`. It fetches the pinned public sources, builds
  `NativeAdrenoMetal.bundle` and its `.gpuaddon` sidecar for the selected target, and uploads the bundle, build record,
  check report and build log as a separate artifact. It has no guest image-set input, so it accepts the absence of the
  image-specific linker stubs and uses Xcode's SDK stubs; missing Xcode SDK or linker requirements fail before the build.
  The target must have a checked-in hooks file before any toolchain fetch; a successful run verifies the target marker,
  arm64e binaries, Mach-O check, build record and sidecar, and uploads a SHA-256 manifest. Missing build outputs fail the
  job. It does not publish a release or feed the runtime job.
- A repository-owner PR with equivalent guest inputs can assemble the runtime on Linux using verified signed guest outputs from main. It still runs the full package and runtime checks. Fork PRs and releases retain fresh guest builds.
- See [CI compile caches](ci-cache.md) for the package target paths, cache keys, and timing checks.
- **host-tests** is the existing verdict check. On a runtime run, all six `host-test-shards` jobs must succeed;
  a failed or skipped matrix does not pass the gate. The shards run the same focused tools and native iKernel tests,
  ELF and kernel checks, and discover other tracked `*/tests/host.sh` scripts as before. The hosted runtime runs its
  safety scripts and complete Rust workspace unit suite, host and Android Clippy/format checks, and ARM64 smoke/link
  checks on separate runners. Only the ARM64 shard installs QEMU. Running `runtime/tests/host.sh` without arguments
  still runs everything in its original order. The ELF, kernel and other shell checks use a locally built debug host
  `oneios-tool`; the runtime release/Android build profile is unchanged. The CLI tests still validate the three pinned
  XnuPrelink fixtures, phone benchmarks, [KB pairing](port-handoff/kb-fixtures.md) and native upgrades. The iKernel
  shard still uses [eight test threads](port-handoff/awdl-test-isolation.md) and the separate
  [1,024-descriptor fileport run](port-handoff/fileport-limits.md). Host shards restore separate Cargo caches and only
  trusted main pushes save them. A cold run does not establish the warm timing.
- **runtime** uses the pinned NDK (`28.2.13676358`), Rust and pinned reference caches. The Ubuntu 24.04 jobs resolve
  QEMU and Turnip tools from Ubuntu's package sources so unrelated mirrors cannot block those installs.
  `linux-tool` compiles the non-LTO Linux builder once. The package jobs, Hosted XNU and the Android CLI producer use the
  same-run artifact after checking its checksum and commit. The Android CLI producer cross-compiles with the normal
  release profile as soon as that builder is ready, independently of the Reims Mac job. Runtime packaging verifies
  the Android artifact's checksum, commit and requested version, then applies its usual strip and ELF checks. The
  package test lane still builds its own non-LTO throwaway Android fixtures. The host Rust test and Mac builds still
  compile for their own profiles or platforms.
  The parallel `package-tests` job runs `runtime/package/test.sh`; the `runtime-package` job fetches the kernel
  archives from every pin in `kernel/release-kernel.txt` plus the SHA-256-pinned guest plug-ins defined in
  `.github/release-guest-pin.txt`, verifies the same-run Hosted XNU stage and Android GPU components [as described here](building.md#native-runtime-build-ikernel-and-phone-ikernel),
  built in parallel, and the same-run Galaxy S25 Gunyah host files of the `gunyah-host` job (`oneios-tool build gunyah
  host`: crosvm, the edk2 firmware, the GKI 6.6 host modules and gh-hugepage-reserve; a main build caches them by their
  inputs), then packages with `IKERNEL_DIR="$PWD/out/ikernel" GUNYAH_HOST_DIR=... oneios-tool build package --with-ikernel --with-gunyah <version>`, verifies `drm2kgsl`,
  `runtime/package/elf-check.sh`, archive members, and `.github/scripts/check-phone-tool.sh <version>`, and uploads the
  `oneios-runtime` artifact (`.tar.zst`, `.sha256`, `.runtime.json`, `oneios-tool-<version>-android-arm64`).
  Both the runtime job and publish job reject missing kernels, Adreno/camera bundles, GPU addons, A56 Metal/GL, and
  the Gunyah runtime (`bin/oneios-gunyah`, `"gunyah_runner"`, `lib/gunyah`'s crosvm, firmware and host modules).
  Both also check every native file in `scripts/release/ikernel-members.txt` against the manifest size and SHA-256.
  The local release script checks the same member list after extraction, including the empty wire marker.
  A new release is uploaded as a draft, then published after remote asset digests have been checked.
  The `runtime` verdict still requires both jobs. A workflow edit can change their cache keys, so a cold build is
  not a speed comparison if no compatible fallback is available.
  Dispatch with `publish=false` to verify a versioned build without creating a tag or release.
  If `docs/changelogs/v<VERSION>.md` exists, its contents are used in the release notes.
- The **Linux APK jobs** run when `app/`, APK CI scripts or the release workflow change, or for an APK release.
  Ubuntu uses the runner's Android SDK platform 37 and build-tools 37.0.0, installing missing components with
  `sdkmanager`. This avoids extracting a cache over directories owned by the runner image. Both jobs install
  `.github/scripts/gradle-central.gradle` in Gradle's `init.d` before building the guest. For the guest and host,
  the script maps versioned `org.jetbrains.kotlin.jvm` requests directly to `org.jetbrains.kotlin:kotlin-gradle-plugin`
  at the version requested by OneOS. This skips the plugin marker POM that
  [failed to resolve in the APK job](https://github.com/akshaynexus/OneiOS/actions/runs/49223084237/job/151429234884).
  [The next APK run](https://github.com/akshaynexus/OneiOS/actions/runs/49225626698/job/151437516672)
  failed on the implementation itself. Its log gives no HTTP status. A [repository transport failure](https://docs.gradle.org/current/userguide/graph_resolution.html#sec:repository-disabling)
  can stop Gradle before it tries a later mirror. Both jobs now put Google's HTTPS mirror of Maven Central
  first for Kotlin and other Central dependencies, including the plugin classpath. OneOS's repositories
  still handle missing modules. Android plugins and AndroidX go to Google Maven first. The mirror, Google
  Maven and Maven Central exclude tribalfs and SESL. Only the configured GitHub Packages repositories
  receive package credentials.
  Both jobs pass `--parallel --build-cache` plus `maxParallelForks` (via
  `.github/scripts/gradle-test-events.gradle`) so JUnit test classes run across all runner cores. `git submodule update --init
  --remote app` (the head of the branch `.gitmodules` names, `oneios`; the commit recorded in OneiOS is printed beside
  it); the token for tribalfs' packages (below); JDK 21 (Temurin); Gradle (`setup-gradle`, its open-source `basic`
  cache); Android SDK platform 37 and build-tools 37.0.0; the debug key of the secret `ONEIOS_DEBUG_KEYSTORE_B64`
  (set since 2026-11-22: the key of `secrets/oneios-debug.keystore`, "The debug key" below; without the secret a key
  of the run's own); `app/scripts/build-guest-manager.sh --debug`; mksh;
  `./gradlew test assembleFullDebug` in `app/app-android` with one worker per CPU, plain per-test start/end logs
  and a 35-minute process-group timeout (the step is capped at 40 minutes); the
  APK's versionName and versionCode from `aapt2 dump badging` (the versionCode must be `app/build.gradle.kts`'s);
  `check-apk.sh` (above). Artifact `oneos-apk`: `OneOS-oneios-<versionName>-debug.apk` and its `.sha256`.
  [OneOS `34c5c271`](https://github.com/akshaynexus/OneOS/commit/34c5c271dec8ccef18cbb06a3cdc0de9f7f53fa6)
  tests missing and mismatched native executables with both paths from the root script. Linux host validation
  for [PR #275](https://github.com/akshaynexus/OneiOS/pull/275) passed `:guest:assembleDebug`,
  `test assembleFullDebug` (765 tests, 83 skipped) and `check-apk.sh`. No phone boot.

  **Historical APK checks (November 2026)**
  The commit recorded for `app/` was `ff2e4a6` (2026-11-23: fork branch `sm8850-support` on `5568231`, for `oneios`: the tribalfs packages from their three GitHub Packages registries with the environment's token first, JitPack never asked for them (YMGPwcca/OneOS `ab28274`, `590b4a6`); an early return writes the shmem THP mode back too, which the switch now writes only under its stop lock (part of their `403d8b4`); the Galaxy S26 Ultra warned with what is known, not refused (their refusal not taken: `docs/s26.md`); Gradle tests on the build laptop (:core:model:test :core:safety:test :core:root:testDebugUnitTest): 706, 0 failures) on `5568231` (2026-11-23: fork branch `s928w-support` on `726b66a`, for `oneios`: every S24 Ultra model number, the Canadian SM-S928W with its US bootloader and vendor model too, gets the SM-S928B's iOS 27 card, gate and switch, host-tested in `OneiosTest`, `ProfilesTest` and `OneiosScriptTest`; Gradle tests on the build laptop (:core:model:test :core:safety:test :core:root:testDebugUnitTest): 703, 0 failures) on `726b66a` (2026-11-23: fork `oneios` with `0cd45ad`, the boot screen's bar, and `2ef79b6`, CI signs with the shared key, merged into the upstream merge; the merged tree's Gradle tests on the build laptop: 701, 0 failures) on `6abbf5b` (2026-11-22: upstream OneOS 0.5.32 to 0.5.35 merged into `oneios` (`925a978`: Debloat, PixelOS 17, the Z Fold8's One UI 9.5 files, Bring apps search, Wireless debugging paired in a guest; no iOS script, root verb, stage path or session ABI changed), then the core:root tests' `head` stand-in for `head -c 0` on a Mac (`6abbf5b`); version 0.5.65 (194); on the Mac `./gradlew test assembleFullDebug` built 0.5.64 (193) at `925a978`, 700 tests, 1 failure (that `head`), then `:core:root` 320 tests, 0 failures, 6 skipped; not run on the phone; before it `43fc1b3`: a check that another job blocks waits visibly and starts by itself, the button spins only while a job runs; before it `bc837b4`: status quick by the files' ids, its steps and seconds shown, 20 s without an answer from su is "Root didn't answer", the setup steps on iOS 27's page, clearer runtime and image choices, live hardware-check output, debug builds signed with the shared key; 689 tests, 0 failures, 76 skipped; before it `5ffc71c`, the CI doc on the key, and `84b0ba5`: the pairing files without XnuPrelink's Python sources, kb
  format 2, 688 tests, 0 failures, 76 skipped; before it `7e34fa4`, 2026-11-21: Make iOS image with `make-image` on a
  fresh phone, 688 tests, 0 failures, 74 skipped, an end-to-end test against the real tool; before that `53abb04`): upstream OneOS 0.5.14 to 0.5.31 merged into `oneios`
  (`2d2f26b`, `728db89`), the on-phone kernel update (`133b64a`) and Update the kernel fetching Apple's kernelcache
  on the phone (`53abb04`). Tested on the Linux PC: `./gradlew test` 679 tests, 0 failures, 75 skipped (the shell-script
  suites, which need dash, busybox or mksh, and one test gated on a real tool) and `assembleFullDebug`; not run on the
  phone.
- **apk-script-tests**: the planner resolves one exact OneOS commit for all APK jobs. Ten Linux jobs run the
  two slow root-script test classes; each checks Gradle's results for exactly its assigned tests, failing
  on missing, repeated, failed or unexpectedly skipped cases. The same three fixture-gated integrations may
  skip when their real tool or firmware profile is absent. The main Linux APK build still runs every other unit test,
  builds and verifies the APK, and publishes only if the combined APK verdict passes.
- **apk-macos**: select `macos_apk_tests` when manually dispatching an APK build to investigate host
  compatibility. It is not part of normal PR/push CI and does not change the Reims Mac build.

- **release**: needs runtime and apk (each a success, or skipped because the dispatch asked for the other only).
  Checks the commit is on `main` and that the tag, when it exists, is at the built commit (a tag is never moved);
  downloads the artifacts, checks their `.sha256` (the runtime's and the phone tool's; and that the APK is the file
  the apk job checked), writes the
  notes, creates the release (a pre-release when the version has a suffix; `--latest=false` without a runtime), or
  adds this run's notes to an existing one. Assets are added, never replaced: an asset already on the release with
  the same SHA-256 (GitHub's `digest`) is left, one with other bytes stops the job.
- Nothing of Apple's is downloaded. Actions are pinned by commit. A rerun needs Actions write, which the agents'
  token may not have; a push starts a new run.

**Cold APK dependency check.** From the repo root with JDK 21, copy the OneOS root build and catalog into
a disposable project. Give it an unreachable Central origin in both sets of repositories. The fresh Gradle
home isolates dependency resolution and leaves existing caches alone. No SDK or package credentials are needed.

```sh
mkdir -p out
d=$(mktemp -d "$PWD/out/apk-deps.XXXXXXXX") || exit 1
mkdir -p "$d/gradle" "$d/user/init.d"
cp .github/scripts/gradle-central.gradle "$d/user/init.d/"
cp app/app-android/build.gradle.kts "$d/"
cp app/app-android/gradle/libs.versions.toml "$d/gradle/"
cat > "$d/settings.gradle.kts" <<'EOF'
pluginManagement {
    repositories {
        google()
        maven { name = "MavenRepo"; url = uri("https://127.0.0.1:1/maven2/") }
        gradlePluginPortal()
    }
}
dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        google()
        maven { name = "MavenRepo"; url = uri("https://127.0.0.1:1/maven2/") }
    }
}
EOF
cat >> "$d/build.gradle.kts" <<'EOF'
val probe by configurations.creating
dependencies { probe(libs.junit) }
tasks.register("verifyClasspath") {
    val jars = probe
    doLast { println(jars.files) }
}
EOF
GRADLE_USER_HOME="$d/user" app/app-android/gradlew -p "$d" --no-daemon --no-build-cache --info verifyClasspath
```

On Linux with Gradle 9.8.0 and OneOS `34c5c271`, the old order reproduced the Kotlin plugin error. The
new order downloaded the 2.4.21 POM, module metadata, Gradle 9.6 variant JAR and JUnit from
`maven-central.storage-download.googleapis.com` and both Android 9.4.1 plugins from `dl.google.com`.
The Kotlin plugin JAR matched the SHA-256 from a separate cold Maven Central download. This checks
dependency resolution only. The two CI jobs still run the guest build and host tests.

**tribalfs' packages.** The SESL9 and oneui-design libraries come from GitHub Packages
(`maven.pkg.github.com/tribalfs`), whose Maven registry wants a login even for public packages.
`.github/scripts/packages-token.sh` (the fork's first step, shared by apk and apk-macos) tries the run's own
`GITHUB_TOKEN` (`permissions: packages: read`) on one pom, prints GitHub's answer when it is a refusal, and then
tries the optional repository secret `GH_PACKAGES_TOKEN` (a token with `read:packages`; `GH_PACKAGES_USER` with it,
else the owner's login). The fork's runs read them with their `GITHUB_TOKEN` (HTTP 200, run 43149217074,
2026-11-12). **OneiOS's own `GITHUB_TOKEN` reads them too**: HTTP 200 for the probe pom in the first runs of
this workflow (2026-11-15, runs 43705081715 and 43705167315, both the ubuntu and the macOS job), and the Gradle
builds resolved every tribalfs dependency with it. GitHub lets any repository's `GITHUB_TOKEN` read public
packages; tribalfs' are public. The secret path stays in case GitHub changes that or the packages become private;
no secret is needed today.

**macOS: the fork's unit tests** (the goal: `./gradlew test` passes on the owner's Mac, so that `oneios-tool cycle
--force app` runs there without `--no-test`). Every run of 2026-11-15 passed ubuntu's `./gradlew test
assembleFullDebug` for every fork commit below. On `macos-15` (macOS 15.8.2, Homebrew off `PATH`) every other
module's tests passed, and `:core:root:testDebugUnitTest` gave:

| Run | Fork commit | `:core:root:testDebugUnitTest` on macOS |
|---|---|---|
| 43705081715 (#43) | `820253b`, the head of `oneios` | `theLogVerbsListTheSessionLogsAndReadThemInWholeLines`, `aCheckRunsTheStagedToolAndReportsItsOutputAndExitCode` and `aProcessThatEndsLateAfterSigkillIsWaitedForAtGateA` (`OneiosScriptTest`) failed, then the task hung until the job's 60 minutes |
| 43705167315 (#44, test only) | `479d474`, `fix-macos-tests-2` (OneOS PR #7) | hung until the job's 60 minutes (no test events in the log yet) |
| 43710905603 (#43), 43710921989 (#44) | `820253b`; `479d474` | with the test events and the watchdog: PR #7 fixes the first two failures (431 passed); `aProcessThatEndsLate...AtGateA` fails on both; both hang in `aHungToolIsEndedAtTheLimitAndWhatItChangedIsPutBack`. The watchdog's process list and `jstack`: `oneios_root.sh check levels` and its stand-in `brightctl levels` still running after 25 minutes, the test reading their output |
| 43714546247 (#44) | `8c6fae1`, `fix-macos-tests-3` (OneOS PR #9: #7 and a third round: `now` without `date +%N`, a `cat` stand-in for `/proc/PID/cmdline`) | no hang: the task ran to its end, 270 tests, 4 failed (`aProcessThatEndsLate...AtGateA`, `theReturnsLogSaysWhoReturnedAndHow`, `aChatteringHoldOfTheRockerStillReturns`, `StageScriptTest.removeSystemDeletesOnlyTheSystemSetUpNow`), 2 skipped |
| 43717760387 (#44) | `406f008`, `fix-macos-tests-3` (a fourth round for those four) | 270 tests, 1 failed: `theReturnsLogSaysWhoReturnedAndHow` (the return log's lines twice); Gate A, the chatter and the `find` test pass |
| 43720242712 (#44) | `433cb0c`, `fix-macos-tests-3` (the return log) | **passes**: `./gradlew test` BUILD SUCCESSFUL on macOS, core:root's 270 tests with the 2 skipped as before. The same run's ubuntu job failed one test, `aReadyGuestIsLeftRunningPastTheDeadline` (a race of the test at its wakelock line, passed in every run before; fixed in `200263f`) |

The causes and the fixes are in OneOS PR #9 and the fork's `docs/oneios.md` ("The third round", "The fourth
round"): the tests' stand-ins and timing on a Mac, and one line of `oneios_return.sh` that is read only with a test
root (`ONEIOS_TEST_OUT_IS_LOG`, set by the test where there is no `/proc`: the return log written once); on the
phone the script is as before. The head of `oneios` stays red on
macOS until #9 (or #7 and #9) is merged; the job is no release gate.
On the owner's Mac (2026-11-22, not CI; JDK 21, dash, Homebrew's GNU tools on `PATH`), the fork at its upstream 0.5.35
merge (`925a978`): `./gradlew test assembleFullDebug` 700 tests, 1 failure, `StageScriptTest.debloatWritesTheListOrNothing`
(BSD's `head` refuses `head -c 0`, which upstream's debloat verb sends for an empty list); with the tests' `head`
stand-in (`6abbf5b`) `:core:root:testDebugUnitTest` 320 tests, 0 failures, 6 skipped.

**The 3D GPU in a release.** The runtime job fetches Droid-VM's virglrenderer (`scripts/setup/get-references.sh virglrenderer`) before the host tests and the package, on every build, and refuses a package whose `xnuhost` or `gpuctl` was built without drm2kgsl. Without that checkout both build 2D-only and only say so at run time: runtime 0.1.1 was published that way and its GPU check failed on the phone with "this build has no drm2kgsl". 0.1.3 is the first release with the check (0.1.2's run failed to link: a stale 2D-only `gpu3d.o` from the host tests beside the real drm2kgsl; the fetch now runs before the host tests and `gpu3d.o` rebuilds when the drm2kgsl setting changes). Before 2026-11-15 only the tag's run fetched it; pull requests built 2D-only.

**oneios-tool for the phone (from 2026-11-15, branch `app-oneios-tool`; no tagged release has it yet).**
`.github/scripts/check-phone-tool.sh VERSION` checks `oneios-tool-VERSION-android-arm64`: its `.sha256` line names it
and matches; it is byte for byte the package's `bin/oneios-tool`, which `runtime.json` lists with that SHA-256 and mode
0755; it is an AArch64 PIE for `/system/bin/linker64` with no `.symtab` and no DWARF section (Rust's allocated `.debug_gdb_scripts` stays). **Why in the runtime
package and not in the APK** (as `lib/arm64-v8a/liboneios-tool.so`):
- *Root's exec and SELinux:* the fork's root script already runs the staged runtime's `bin/` files as root, and only
  the one whose SHA-256 it recorded at staging (`check`: the phone checks; `tool`: this one). The same rule covers the
  tool with no new path. An APK's native folder (`/data/app/~~.../lib/arm64`, `apk_data_file`) is a second place root
  would exec from, with a label of its own and a path that changes with every install; not proven on the phone.
- *Updates apart from the app:* the tool's code lives in OneiOS and changes with the runtime and the kernel (its
  `prelink`, `image` and `ioslog` follow them); in the package it updates with each runtime release, without a new APK,
  and the version the app talks to is the one beside the xnuhost it serves.
- *Size:* 14,756,048 bytes stripped, and the `0.0.0-ci` package with it 5,709,276 bytes (CI run 43721746429 of `aad064f`, with `serve`; v0.1.9 without the tool: 805,244);
  in the APK every user would carry it, also those who never set up iOS.
- *What it costs:* no tool before a runtime is staged. The flows need a staged runtime anyway (the Make iOS image step
  starts with the runtime download), and the runtime's own import keeps root's shell checks, so no step needs the
  tool before it is there.

## The kernel in a release

Apple's kernelcache is in no release, runtime or APK. The fork's Update the kernel downloads each phone's own copy
from Apple's server with the runtime's `oneios-tool` (`fetch` of the profile's `kernelcache` member, about 23 MB,
checked against the profile's size, CRC-32 and SHA-384) and decodes it on the phone (`im4p`; the result's SHA-256
must be the fork's `kb/kb.json` `kernelcache_sha256`), then prelinks the package's `kernel/xnu.macho` into
`kernel.kc` there (`oneos/interface.md`, "Update the kernel"). So the runtime package must keep shipping
`lib/profiles/ios-27.0.1-iPhone18-2.toml`, a `bin/oneios-tool` with `fetch`, `im4p` and `prelink`, and a releasable
kernel. Measured on the Linux PC 2026-11-21: fetch 12.4 s, im4p 0.1 s, prelink 2.8 s and 698 MB; not run on a phone.

Make iOS image on the phone (fork `7e34fa4`) needs a runtime release whose `bin/oneios-tool` is built from OneiOS main at
or after `b70fa16` (`make-image` with the AEA decryption) and whose `runtime.json` has `kernel`. v0.1.12's tool has no
`make-image`, so with it the app stages the latest release and, when that is still v0.1.12, says "This runtime can't
make the image yet" (v0.1.13 is the first release with it). The app compares the release asset's version (`oneios-runtime-<version>-arm64.tar.zst`) with
`runtime.json`'s `version`; they must be the same text, or the app downloads the runtime again on every run. The APK
carries only the pairing files in `assets/kb/`, nothing of Apple's; the phone fetches the IPSW members and the AEA keys
from Apple. On the Linux PC the whole set from nothing (`oneios-tool image build`, empty inputs, the v0.1.12 kernel)
took 322 s with the download, peak 1,032 MiB, 37.1 GB asked (docs/agents.md, 2026-11-21).

The pairing files' format (2026-11-22): the fork's `assets/kb/` is format 2 (`kb.json` `"kb": 2`: `match/` holds the
reviewed fixtures alone; format 1 also carried XnuPrelink's three Python sources, which the matcher signature of the
tools up to v0.1.13 was over). A runtime's `bin/oneios-tool` reads format 2 when its `serve` hello has `"kb": 2`
(OneiOS main at or after `de6b429`; v0.1.13 and older have no `kb` and refuse a `match/`
without `fileset_match.py`). So an APK of format 2 goes with a runtime release after v0.1.13: with an older staged
runtime, Update the kernel stops with "get the latest OneiOS runtime" and Make iOS image stages the newest one.
Since 2026-11-25 the fork's pairing folders are written by `oneios-tool app kb BUILD` from this checkout's records
(`assets/kb/` for 24A446, `assets/kb-24B156/` for iOS 27.2.1); `app kb BUILD --check` before a release says whether the
fork's copy is the records' (tools/oneios-tool/README.md, "app").

Make iOS image and the packed profiles (issue 75, 2026-11-23): a runtime packs every file of `profiles/` in
`lib/profiles/` (v0.1.13 ... v0.1.15: four, v0.1.16: five, two of them host records). The app's `make-image` up to fork
`ff2e4a6` (APK 0.5.68 of v0.1.16 and the CI prereleases up to 0.5.74) named no `profile`, and the tools up to v0.1.16
take a default only from a folder of one file: every Make iOS image was refused `usage` ("holds 5 profiles: give
\"profile\"") before its download, which the app says as "OneOS and the runtime don't agree". The fork names the
profile since `62a2383`, so an APK with it works with the v0.1.16 runtime as it is; the tool after v0.1.16 also
chooses it itself (the staged kernel's iOS for iPhone18,2; `tools/oneios-tool/README.md` `make-image`). The same
screen showed "oneios-tool 0.1.0 · 8 threads": `hello`'s `tool` was the crate's version in every release up to
v0.1.16. `oneios-tool build package` now builds the phone's tool with `ONEIOS_VERSION=VERSION`, and its hello says the
release's version.

The kernel is not built in CI. A build machine builds it (`kernel/README.md`), and:

1. `kernel/publish.sh` packs a kernel folder (`xnu.macho`, its build record `xnu.macho.build.json`, the series
   report `series.txt`) as `<build id>.tar.zst` (`xnu-12377.121.6-ios-27.2.1-24B156-<12 hex>.tar.zst` for the default profile) in
   `out/kernel/publish/`, prints its SHA-256 and the line for step 2, and with `--upload` uploads it to the release
   `kernel-<build id>` of this repository. It runs the runtime package's own check first (`oneios-tool package
   check`: a record of this builder, of these bytes, not prelinked, no kernelcache kext, no restricted source).
   Which folder: `kernel/publish.sh --hosted NAME` is `out/kernel/current-hosted-NAME` (`kernel/build-hosted.sh
   HOSTED_OUT=NAME`; `--hosted lead` is `out/kernel/current-hosted`); `KERNEL_DIR=DIR` any folder; neither:
   `out/kernel/current` (the VM kernel of `kernel/build-linux.sh`, which xnuhost does not run). Before 2026-11-21
   the script still called the deleted `runtime/package/pack.py`, so it could not pack anything.
2. `kernel/release-kernel.txt` gets one line, `kernel-<build id> <sha256 of the archive>`, in a commit. Since 2026-11-25
   each line after the first is another iOS build's kernel (currently iOS 27.0.1: `kernel-xnu-12377.121.6-ios-27.0.1-24A446-...`):
   `oneios-tool release` downloads and checks each and packs it as `kernel/<build>/` (`KERNEL_MORE_DIRS`), and
   builds the Metal plug-in for every target of its `METAL_TARGETS` (`lib/guest/<build>/`). The CI runtime staging also reads every pinned kernel and requires matching guest files from its verified seed.
3. The runtime job (of every build, not only a release) downloads that archive (from the release of that tag in the
   repository the workflow runs in; a fork whose CI keeps our `kernel/release-kernel.txt` and has no such release takes it
   from akshaynexus/OneiOS, where `kernel/publish.sh` uploads it: since 2026-11-25, ported from
   orumanayurpanjayat-ux/OneiOS `79cf4fb`/`d5018d0`, CREDITS.md; not yet run in a fork's CI), checks the SHA-256, and `oneios-tool build package` checks the build record
   again before the kernel goes into the package as `kernel/xnu.macho` and `kernel/xnu.macho.build.json`;
   `runtime.json`'s `"kernel"` is then `{"path": "kernel/xnu.macho", "build_id", "sha256", "xnu", "profile",
   "record": "kernel/xnu.macho.build.json"}`, taken from the record.

Without `kernel/release-kernel.txt` the runtime package has no kernel (`"kernel": null`).

**The kernel to release is the hosted one, built with `ONEIOS_CRYPTO=original`** (the owner's call of 2026-11-21):
the OneOS app's update pulls the runtime package, pairs its `kernel/xnu.macho` with the phone's own Apple
kernelcache (`oneios-tool serve prelink`) and boots the `kernel.kc` it made. The default hosted kernel
(`ONEIOS_CRYPTO=source`) links UniXNU's source corecrypto (corecrypto-2023, Apple's Internal Use License): its
record lists it in `restricted_sources`, says `"releasable": false`, and both `kernel/publish.sh` and
`oneios-tool build package` refuses it. The steps for a release kernel:

```sh
scripts/bg.sh kernel-release env HOSTED_OUT=release ONEIOS_CRYPTO=original kernel/build-hosted.sh
#   -> out/kernel/current-hosted-release/{xnu.macho, xnu.macho.build.json, series.txt}; the build fails when the
#      record is not "releasable": true
scripts/bg.sh prelink-release env KERNEL=out/kernel/current-hosted-release/xnu.macho OUT=out/kernel/24B156-release kernel/prelink/build.sh
#   audit and stubs-check must pass; then stage out/kernel/24B156-release/kernel.kc for a phone boot (building.md section 6)
kernel/publish.sh --hosted release          # pack and check; --upload only for the build to release
```

The hosted build record (`oneios-tool kernel build-record finish --kernel FILE --post-link STEP...`, written by
`kernel/build-hosted.sh` since 2026-11-21) is the record of the file the build leaves, after `kernel hosted-fixup`
and (source only) the seal: its `sha256`, `bytes` and `macho` are that file's; `patches` are the board series and
`kernel/patches/oneios-hosted/series` in order (plus `optional/original-corecrypto-only.patch` for original);
`profile` is the OS profile (`ios-27.2.1-24B156` by default); `defconfig` `oneios_hosted_defconfig`; `hosted: true` and
`post_link` (`["hosted-fixup"]` for original, `["seal", "hosted-fixup", "seal"]` for source) are its own fields, and
the post-link steps are part of the build id. Whether the source corecrypto is linked is counted, not assumed:
`linked.XNU_SOURCE_CORECRYPTO14` gives how many of the archive's global symbols
(`tree/build/corecrypto-2023/libcorecrypto_kernel_noasm-namespaced.a`, 1191) are external symbols of the kernel
(`in_kernel`): 878 for a source kernel, 0 for original. A configuration that builds the archive is restricted when
`in_kernel` is not 0 or the archive cannot be read. The 18 `cc*` symbols an original kernel still has are XNU's own
APSL `osfmk/corecrypto` (`ccsha256_di`, `ccdrbg_*`), not the archive's.

The first release candidate (2026-11-21, not uploaded; the lead publishes it after review): build
`xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f`, `xnu.macho` 24,488,792 bytes, SHA-256
`326e2144d512d78990d6c0cd0e2c7ffdf2696b0fdb03cb05827a2be59b5a040c`, 166 patches, `"releasable": true`; archive
`out/kernel/publish/xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f.tar.zst`, line
`kernel-xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f 4cf558f572443d2f6e9f14d629ab4705fa596ec52b595861735a46b1fa61d980`.
CI's step was replayed with it (the archive unpacked, `REQUIRE_KERNEL=1 KERNEL_DIR=... oneios-tool build package
0.0.0-kcheck`): `runtime.json`'s `"kernel"` names that build id and SHA-256. An earlier build of the same day
(`...-5f699bc0f23e`) is not a candidate: it has the old hosted 0068 and dies at launchd. What was proven for it: kernel/README.md "Releases and licences".

The kernel of v0.1.16 (2026-11-23, built on the build laptop, uploaded): `xnu-12377.121.6-ios-27.0.1-24A446-776f6c56613a`,
`xnu.macho` 24,626,200 bytes, SHA-256 `b074db5e18603205d547d2ed083f7ea9be2a5dffb8f9278ef8e4ebe70035be06`, hosted patches
to 0087 (0084 MobileGestalt cache, 0085 Edge spill, 0086 Actuator chain, 0087 bluetoothd's HCI transport),
`"releasable": true`; archive 6,439,987 bytes, SHA-256 `e841b035...`, release `kernel-xnu-...-776f6c56613a`. Its prelink
(`out/kernel/24A446-release/kernel.kc`, SHA-256 `f499f3ae...`): audit 2711 paired, 93 on the stub, 0 failures;
`prelink stubs-check` 666 good, 0 bad; `kernel/tests/host.sh` 8 of 8. Not booted on the phone before the release.

The kernel of v0.1.18 (2026-11-23, built on the build laptop in the `t3/enable-jobs-0092` worktree, uploaded from the
main checkout with `kernel/publish.sh --hosted jobs --upload`): `xnu-12377.121.6-ios-27.0.1-24A446-c889b14b24f3`,
`xnu.macho` 24,608,768 bytes, SHA-256 `72b67dff4838e9677bcd65747cadff8fa89fb04ae8fc10a9c70242884b91aa88`, `main`'s hosted
series to 0092 (after v0.1.16's: 0088 the camera's model name `OneiOSAP`, the fix for no sound; 0089 the scheduler's
completion step; 0090 the boot add-on; 0091 no pull-back of spilled threads; 0092 the jobs policy), original
corecrypto, `"releasable": true`. Its `series.txt` checked against `main` before the upload: the 174 tracked patches
and the 3 generated ones (equal to v0.1.16's) all match. Archive 6,438,794 bytes, SHA-256 `60b86a55...`, release
`kernel-xnu-...-c889b14b24f3`. Its prelink (`out/kernel/jobs-24A446/kernel.kc`, SHA-256 `aef14856...`): audit 0
failures, `kernel/tests/host.sh` 8 of 8. **Booted on the phone before the release** (2026-11-23 13:45, `boot-jobs`:
0092's 134 jobs, the wallpaper gallery loads; that session ended in xnuhost's GPU renderer, the fault v0.1.18's
runtime fixes, not in the kernel).

The kernel of v0.1.22 (2026-11-24, built on the build laptop in the `release-kernel-a56` worktree and branch:
`096f1e76`, the commit that pinned c889b14b24f3, plus main's 0004 (`a59eb64`) and 0012 (`54f47be`), uploaded from
there with `kernel/publish.sh --hosted release-a56 --upload`): `xnu-12377.121.6-ios-27.0.1-24A446-7d540ae9e518`,
`xnu.macho` 24,656,672 bytes, SHA-256 `0a37d06ed64d61b7e66d13f97fd90ca97348ff57c66f0f983685d1b83d8dbdf4`, the same
hosted series to 0092 as v0.1.18's kernel, with one change: hosted 0004 runs `newfs_apfs` again without `-x` when it
exits 64 (usage). iOS 16.5's `newfs_apfs` has no `-x`, and the Galaxy A56's first boot of our image panicked with
"offline scratch Data mount failed: 5" (issue 73, [a56.md](a56.md)). 0012's hunk is moved onto that loop. Main's later
patches (0093 to 0101) are left out on purpose: the S24 Ultra keeps the kernel it booted. Original corecrypto,
`"releasable": true`, 177 patches. Archive 6,460,689 bytes, SHA-256 `4ffa3f609ff15f35c3de47d19561197629ad752c36a4c50b5819c65230cf3e64`,
release `kernel-xnu-...-7d540ae9e518`. Its prelink (`out/kernel/24A446-release-a56/kernel.kc`, SHA-256
`f5ddb36983d81c60...`): audit 2711 paired, 93 on the stub, 0 failures. **Not booted** on any phone before the release
(the owner's 2026-11-24 rule: no qemu boot; the A56 user's boot is the test).

The kernel pinned after v0.1.23 (2026-11-24, `port/a56-full`; for the next release; v0.1.23 has v0.1.22's kernel): built on the build laptop in the
`release-kernel-a56` worktree and branch (`82fa3b0`: v0.1.22's kernel, 096f1e76's series to 0092 with main's 0004 and
0012, plus the new hosted 0102-0107), `HOSTED_OUT=release-a56c ONEIOS_CRYPTO=original kernel/build-hosted.sh`, uploaded
from there with `kernel/publish.sh --hosted release-a56c --upload`: `xnu-12377.121.6-ios-27.0.1-24A446-16bd44f9d737`,
`xnu.macho` 24,675,504 bytes, SHA-256 `03a777fd9767e2c3bc89d1d84f6987c238b6fa265c5f956c346e4c25863cf5a7`, 183 patches,
`"releasable": true`. Archive 6,449,789 bytes, SHA-256
`6c198b67494ee366290bb126184a1c7d04b406d55784349ae58c05fd08736ba7` (downloaded again from the release and checked),
release `kernel-xnu-...-16bd44f9d737`. What it adds: the other Galaxy A56 fork's iOS 16.5 kernel fixes (touch 0103,
configd's IONetworkStack entitlement 0104, LaunchServices' keep 0105, logd's flush at a graceful return 0106, the
queue-head dump 0102) and 0107, iOS 27's port policy left off for an iOS 16 userland (the EXC_GUARD kills of
SpringBoard and the daemons in the A56 logs of 2026-11-24 20:05 and 20:31; [a56.md](a56.md) "The second port"). Each
is off for iOS 27: 0103-0105 act on boot arguments xnuhost adds only for a 20F66 image set, 0107 on 0068's
`oneios-legacy-registered-ports=1`, which only a 20F66 image passes, 0106 only on a graceful return (the galaxy-a56
row), so the S24 Ultra runs v0.1.22's kernel code. Main's 0093-0101 are still left out. Its prelink
(`out/kernel/24A446-release-a56c/kernel.kc`, SHA-256 `cb7d7e30287f3be5...`): audit 2711 paired, 93 on the stub, 0
failures. `kernel/tests/host.sh` 12 of 12 (with 0103's conversion test). **Not booted** on any phone. (A first build
without 0107, `...-8b2943c5003a`, was uploaded an hour before and deleted when 0107 came; nothing had pinned it.)

The kernel pinned after v0.1.24 (2026-11-24, fix/a56-ios16-faults; for the next release; v0.1.24 has `16bd44f9d737`):
built on the build laptop in the `a56-ios16-relk` worktree, branch `a56ios16/release-kernel-a56`, pushed as
`release-kernel-a56` (`0888d97`): `16bd44f9d737`'s branch (`82fa3b0`) plus main's 0108 (`b5e706a` cherry-picked as
`2786c3d`: the A56's GPU accelerator, the kernel part the a56-gpu work had prepared on `a56gpu/release-kernel-a56` as
`f8def7dad866` and not published; this kernel carries it, so there is one A56 kernel) and hosted 0109 (an iOS 16
userland's fat binaries run their arm64 slice: webbookmarksd's crash loop, [a56.md](a56.md) "The faults of the v0.1.24
boot"). `GH_TOKEN=$(gh auth token) HOSTED_OUT=a56ios16-rel ONEIOS_CRYPTO=original kernel/build-hosted.sh` (325 s; the
token because the DriverKit headers' GitHub API fetch had hit the anonymous rate limit), uploaded from there with
`kernel/publish.sh --hosted a56ios16-rel --upload`: `xnu-12377.121.6-ios-27.0.1-24A446-181d8bf2d60a`, `xnu.macho`
24,676,528 bytes, SHA-256 `3a57807cd4ec5a9e9ac93bbed620ac3bb97d23cfb921efd1623310bded645814`, 185 patches,
`"releasable": true`. Archive 6,481,558 bytes, SHA-256 `e5ec24121664951a7f6f1c71a2a49996b5244519062642fc6b864f91be5122b0`
(downloaded again from the release and checked), release `kernel-xnu-...-181d8bf2d60a`. Both new patches are off for
iOS 27: 0108 acts only with `oneios-gpu-amd=1` on an AMDGPU capset, 0109 only with 0068's
`oneios-legacy-registered-ports=1`, which only a 20F66 image passes. Its prelink
(`out/kernel/24A446-a56ios16-rel/kernel.kc`, 96,288,768 bytes, SHA-256 `0dc78acf9d5df493...`): audit 2711 paired, 93 on
the stub, 0 failures. `kernel/tests/host.sh` there 9 of 9. **Not booted** on any phone (no A56 here, no qemu boot).
The runtime half of the same fixes (the CoreImage text fixup, the iOS 16.5 product-id and serial number) is xnuhost's,
on main: the next runtime release carries both.


The A56 kernel built after v0.1.25 (2026-11-25, the a56-gpu work; **uploaded and pinned** 2026-11-25 from the build
laptop: the earlier upload attempts were refused by a session's permission check). In the `out/a56gl-relwt` worktree, branch
`a56gl/release-kernel-a56`, pushed as `release-kernel-a56` (`4140abe`, a fast-forward on `0888d97`): `181d8bf2d60a`'s
branch plus the kernel part of main's `dde7daa` (the A56's OpenGL ES for CoreAnimation: with `oneios-gpu-amd-gl=1` the
A56 accelerator names `IOGLESBundleName` `OneiOSRadeonGL`, and the `oneios-gpu-amd-cpu` processes see that key while the
Metal keys stay hidden; [a56-gpu.md](a56-gpu.md) 4a). `GH_TOKEN=$(gh auth token) HOSTED_OUT=a56gl-rel
ONEIOS_CRYPTO=original kernel/build-hosted.sh` (360 s): `xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa`, `xnu.macho`
24,656,856 bytes, SHA-256 `ce002f1cf41e9ebd01b9ad14188d0d2d684ba6d58a35e7ac1b557c0d68847d03`, 185 patches,
releasable. `kernel/publish.sh --hosted a56gl-rel` packed `out/a56gl-relwt/out/kernel/publish/xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa.tar.zst`,
SHA-256 `e64762251fb8c00a291b6295a4c13d18ee3ae817590482dc1e996350fc365a18`. Its prelink
(`out/kernel/24A446-a56gl-rel/kernel.kc`, 96,272,384 bytes, SHA-256 `f9bf8f7a82ef1d05...`): audit 2711 paired, 93 on the
stub, 0 failures. `kernel/tests/host.sh` there 9 of 9, the golden test 15 of 15. The new switch is off for iOS 27 and
for an A56 without the GL bundle (xnuhost adds `oneios-gpu-amd-gl=1` only when the gpuaddon carries it). Published on the build
laptop with `cd out/a56gl-relwt && kernel/publish.sh --hosted a56gl-rel --upload`: release
[`kernel-xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa)
(prerelease), archive 6,448,542 bytes, downloaded again with `gh release download` and checked: SHA-256
`e64762251fb8c00a291b6295a4c13d18ee3ae817590482dc1e996350fc365a18` (GitHub's asset digest agrees). `kernel/release-kernel.txt`
pins it in place of `181d8bf2d60a` (which had the Metal half, 0108, but not this GL key), so the next release's runtime
names it and Update the kernel builds the A56's kernel.kc from it. **Not booted** on any phone.

The **iOS 27.2.1 (24B156) kernel** (2026-11-25, [ios-27.2.1.md](ios-27.2.1.md); **uploaded and pinned** 2026-11-25 from the
build laptop as the second line of `kernel/release-kernel.txt`): `ONEIOS_OS_PROFILE=ios-27.2.1-24B156
ONEIOS_CRYPTO=original HOSTED_OUT=ios272 kernel/build-hosted.sh` on main's series (the same series as `5966e71ce2aa`),
`xnu-12377.121.6-ios-27.2.1-24B156-23df94f24c01`; its collection `09df2833` (prelink audit 0 failures, stubs 666 good).
`kernel/publish.sh --hosted ios272 --upload`:
[`kernel-xnu-12377.121.6-ios-27.2.1-24B156-23df94f24c01`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-23df94f24c01)
(prerelease), archive 6,463,279 bytes, SHA-256 `4d429519e9e56fb84f512fa805c7b4d0bbcf1bda51fed8ce6deb0fbfe5a20564` (downloaded
back; GitHub's digest agrees). An earlier pack of the same folder had `28a57a37…`: packing again stamps new file times in the
archive; its three files (`xnu.macho` `3439037c…`, the record, `series.txt`) are byte for byte the same. **Not booted.**

The **release kernels of main `0f4ad03`** (2026-11-25; **uploaded and pinned** from the build laptop; both lines of
`kernel/release-kernel.txt` replaced): main with fix/audio-volume-rt (`oneios-audio-rt`, `oneios-audio-curve`),
fix/codec-irq (`oneios-codec-irq`, edit 7 of the codec archive), fix/s24-fps-heat-camera (`sheng-vsync-min=60`) and
fix/sensors-als (the HID archive's SPU motion devices and light sensor) merged on the owner's word **without a phone boot
and with the merged tree's tests skipped**. `HOSTED_OUT=rel24a ONEIOS_CRYPTO=original kernel/build-hosted.sh` (314 s, 193
patches, releasable): `xnu-12377.121.6-ios-27.0.1-24A446-ec527eee8e69`, `xnu.macho` `f7ed2b9a…`, collection `4944456b…`
(`kernel/prelink/build.sh`: 2711 paired, 93 on the stub, 0 failures); `HOSTED_OUT=rel272 ONEIOS_OS_PROFILE=ios-27.2.1-24B156`:
`xnu-12377.121.6-ios-27.2.1-24B156-1ff040fc5c9b`, `xnu.macho` `e5129d1e…`, collection `4ef7fbd5…` (2710 paired, 0 failures).
`kernel/publish.sh --hosted rel24a --upload` and `--hosted rel272 --upload`:
[`kernel-…-24A446-ec527eee8e69`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-ec527eee8e69)
SHA-256 `16979b9e53977782e54d8e7f5ccb205492750f040e65d469a9655abff6611967` and
[`kernel-…-24B156-1ff040fc5c9b`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-1ff040fc5c9b)
SHA-256 `96d7b2e6ad2f263d31ac39efead6700501623c8428e28b892cf966efa36278cb` (both downloaded back: the SHA-256, GitHub's
digest and `xnu.macho` agree). The app's pairing files match these records (`oneios-tool app kb 24A446 --check`, `24B156
--check`: none changed). On the way: the toolchain layout's links now name `out/toolchain`'s real path (`598f7ce`) and
`kernel/prelink/build.sh` removes a stale `aligned-reference.json` before its weak list (`2b715ce`). **Not booted.**

The **release kernels of the motion fix** (2026-11-25; **uploaded and pinned** from the build laptop; both lines of
`kernel/release-kernel.txt` replaced; merged into main as `ccd0c1e` on the owner's word **without a phone boot**):
fix/motion-spu-clash `caf5b6a`, the fix of v0.1.29's panic ("class AppleSPUHIDDevice is a duplicate"): IOKit loads the
kext of every matching personality before it starts the best one, and `com.apple.driver.AppleSPU`'s gesture driver
matches the motion devices' `{0xff0c,3}` on the SPU transport; AppleSPU and the four kexts that link it
(AppleALSColorSensor, AppleEmbeddedLightSensor, AOPTouchKext, AppleHIDTransportSCMCommon) are left out of both
collections (`prelink roots`: 130 to 125 roots), the HID archive refuses its motion classes when AppleSPU is in the
collection, and xnuhost gives the motion device only when `kernel.kc` has no AppleSPU entry. `HOSTED_OUT=motion24a`:
`xnu-12377.121.6-ios-27.0.1-24A446-abc62d7cd36e` (`xnu.macho` `37792182…`, collection `ca2d9187…`, audit 0 failures, 82 on
the stub); `HOSTED_OUT=motion272`: `xnu-12377.121.6-ios-27.2.1-24B156-e90fb6a59da6` (`xnu.macho` `a10fe0a4…`, collection
`08f46a72…`, audit 0 failures). `kernel/publish.sh --hosted motion24a --upload`, `--hosted motion272 --upload`:
[`kernel-…-24A446-abc62d7cd36e`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-abc62d7cd36e)
SHA-256 `07d667cf74a0825fc6845c534df8e49ae800e25f3a2c8af7bc3d743521485650`,
[`kernel-…-24B156-e90fb6a59da6`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-e90fb6a59da6)
SHA-256 `e8a8b434eb08a6ac83bb6e4594102a57667ffc016c803c02c98ba4a89b27d8cf` (downloaded back: the SHA-256, GitHub's digest and
`xnu.macho` agree; both releasable). The app's pairing files do not change (`app kb --check`). **Not booted.**

The **release kernels of main `82e1d4bc`** (2026-12-07; **uploaded and pinned** from the build laptop; both lines of
`kernel/release-kernel.txt` replaced): replaces the Dec 1 `v0.1.55` kernels (`f0de0d88fa28` / `7a5d4b40cdfd`, which
stopped at patch `0115` and still advertised `{0xff0c, 3}` Wake Gesture in `DroidVMMotionHid.inc`, causing a
`CMWakeGestureManager` 3× `SIGABRT` → `launchd` `initproc exited` crash loop once `v0.1.58` turned on `product-id=auto`).
Brings hosted patches `0116`–`0126` (including `0119` `backboardd` shader-graph hotfix, `0118` FairPlayIOKit, `0121`/`0124`
sapd/oslog, `0117` malloc-reclaim, `0126` reusable-keep) and `6cc8538f` (strips `{0xff0c, 3}` and registers exact SPU
`IOHIDEventDriver` personalities). Built with `oneios-tool build kernel --profile 24A446|24B156 --out rel-20261207 --crypto original`
(210 patches, 0 source corecrypto symbols, releasable; 0 hits of `06 0c ff 09 03 a1 01 c0` in both `xnu.macho` and `kernel.kc`):
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-f3dd0cfa15c2`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-f3dd0cfa15c2),
  `xnu.macho` `2a276d2e…` (25,058,200 B), collection `89ea762a…` (`audit: 2707 paired, 82 on the stub, 9 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive 6,567,017 B, SHA-256 `5e298633ca40103ac10c8e34dea2303b2f2a25a7c06c5a7d50b55c508bf1f1b3` (GitHub digest verified). **Host-tested / prelink-audited only.**
- `24B156`: [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-099ef5dbcf66`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-099ef5dbcf66),
  `xnu.macho` `7fce3162…` (25,058,200 B), collection `5fc978bd…` (`audit: 2708 paired, 82 on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive 6,565,714 B, SHA-256 `b0d9861ec9eedd1de0e9585b463b1dfb280d272a513ee11ec2be70b0034c0607` (GitHub digest verified). Same kernel series & `6cc8538f` fix phone-booted on S24 Ultra in Boot 15k/15l (source-crypto); original-crypto build **host-tested / prelink-audited only**. Note: `app`'s `kb-24B156` assets still predate `afa7da0b` (IOSurface metaClass pairing) until the next `OneOS` app update.

The **release kernels of main `402ce695`** (2026-12-07; **uploaded and pinned** from the build laptop for `v0.1.62`; both
lines of `kernel/release-kernel.txt` replaced): brings PRs #135/#136/#137 (AWDL fixes, Apple ID/activation/location
shims, AKS selectors, `0127` Data VFS protection, `0128`), concurrent Control Center torch in `drivers/camera/`
(`oneios_camera_session_torch` + non-locking selector 0 `INFO` and standalone `ONEIOS_CAMERA_TORCH`), Wonder 1.6+
`OneiOSAwdl` updates (silent `EOPNOTSUPP` for companion Skywalk ioctl 293), and opt-in
`0129-container-map-and-dataprotect.patch` (`oneios-container-fix=0` by default). Built with
`oneios-tool build kernel --profile 24A446|24B156 --out rel-20261207-v0162 --crypto original` (213 patches, 0 source
corecrypto symbols, releasable):
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-c8f4f683cafd`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-c8f4f683cafd),
  `xnu.macho` `73c204c6…` (25,074,520 B), collection `852e0ce0…` (`audit: 2709 paired, 82 on the stub, 7 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `d2ebf742830f598a3e006ff30612d7fb7442a97bf0c172cbe1435f59e9dddee4`. **Host-tested / prelink-audited only (not phone-booted).**
- `24B156`: [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-21578d7331e6`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-21578d7331e6),
  `xnu.macho` `aa78f3b7…` (25,074,520 B), collection `e682d86c…` (`audit: 2708 paired, 82 on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `d0c4de18fcd3564c1f23363c779cfc4cdcb661970d0605ca054eadcf0f44f8ae`. **Host-tested / prelink-audited only (not phone-booted).**

The **release kernels of main `4a395318`** (2026-12-08; **uploaded and pinned** from the build laptop for `v0.1.66`;
both lines of `kernel/release-kernel.txt` replaced): bring hosted patch `0130` (a 4096-byte boot-args line and the
exported `_oneios_boot_line_length`, [PR #144](https://github.com/akshaynexus/OneiOS/pull/144),
[`e3978fb6`](https://github.com/akshaynexus/OneiOS/commit/e3978fb6)), which gives the S25 Ultra's row room for
`com.apple.biomed` and `com.apple.modelcatalogd`. Built with `oneios-tool build kernel --profile 24A446|24B156 --out
rel-20261208-v0166 --crypto original` (releasable; `_oneios_boot_line_length` in both `xnu.macho` and `kernel.kc`):
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-ecf0102bbee5`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-ecf0102bbee5),
  `xnu.macho` `fae648fa…` (25,074,600 B), collection `ac8cae88…` (`audit: 2709 paired, 82 on the stub, 7 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive 6,577,068 B, SHA-256 `6f844f171d3105f1a1a8970fef6fa0acd715af4f9ce30c65f458e590f76a4178` (GitHub digest verified).
- `24B156`: [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-7822f14e94f2`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-7822f14e94f2),
  `xnu.macho` `1332fe7b…` (25,074,600 B), collection `f4bbfcac…` (`audit: 2708 paired, 82 on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive 6,575,246 B, SHA-256 `f53a07346d34fd8ec820238593074531d15bfaadbaeb7b723b395ff854a48b3b` (GitHub digest verified).
**Host-tested / prelink-audited only (not phone-booted).** A runtime from before v0.1.66 writes the 1024-byte
boot_args to this kernel, which now reads `bootFlags`/`memSizeActual` at 0x1070/0x1078: the app's Update the kernel builds `kernel.kc`
from the runtime package's own `kernel/xnu.macho`, so only a hand-staged `kernel.kc` could pair it with an older runtime.

The **release kernels of main `552de23a`** (2026-12-11; **uploaded and pinned** from the build laptop for `v0.1.76`;
both lines of `kernel/release-kernel.txt` replaced): bring the FairPlay user-space relay & `section_64` offset fix
([PR #221](https://github.com/akshaynexus/OneiOS/pull/221), [`7b76d95c`](https://github.com/akshaynexus/OneiOS/commit/7b76d95c)),
the `ONEIOSV54AP` camera-model name ([PR #219](https://github.com/akshaynexus/OneiOS/pull/219),
[`15c317c1`](https://github.com/akshaynexus/OneiOS/commit/15c317c1)), and the `24B156` Apple ID shim shapes / selector 21
diagnostics ([PR #217](https://github.com/akshaynexus/OneiOS/pull/217), [`6cbd5ffc`](https://github.com/akshaynexus/OneiOS/commit/6cbd5ffc)).
Built with `oneios-tool build kernel --profile 24B156|24A446 --out rel-20261211 --crypto original` (217 patches, 0 source
corecrypto symbols, releasable):
- `24B156` (default): [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-2df0ba7348bb`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-2df0ba7348bb),
  `xnu.macho` `9bbfc73e…` (25,175,976 B), collection `b35a37e2…` (`audit: 2708 paired, 82 functions on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `07a212b26ea066175e2f3dc01dbf4cbabdf7d7b4eeb36e159ba11d2d0e4563a2`. **Host-tested / prelink-audited only (not phone-booted).**
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-b60344d42270`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-b60344d42270),
  `xnu.macho` `aeded70e…` (25,175,976 B), collection `4e106532…` (`audit: 2709 paired, 82 functions on the stub, 7 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `f0bf414affe4995829cec122cc59548bd374a71d3320160a25283814c51298d2`. **Host-tested / prelink-audited only (not phone-booted).**

The **release kernels of main `1e0831cc`** (2026-12-11; **uploaded and pinned** from the build laptop for `v0.1.79`;
both lines of `kernel/release-kernel.txt` replaced): PR #241's parallel DRM tile hashing + active-motion bypass,
`24B156` `gpsd` SIGABRT-loop suppression on matched S24/S25 Ultras, and the FairPlay relay served through the
Protobox-allowed `FairPlayIOKitUserClient` class ([PR #241](https://github.com/akshaynexus/OneiOS/pull/241),
[`1e0831cc`](https://github.com/akshaynexus/OneiOS/commit/1e0831cc)). Built with
`oneios-tool build kernel --profile 24B156|24A446 --out rel-20261211-v0179 --crypto original` (217 patches, 0 source
corecrypto symbols, releasable):
- `24B156` (default): [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-529782de4370`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-529782de4370),
  `xnu.macho` `7c67a0b9…` (25,180,264 B), collection `9591878f…` (`audit: 2708 paired, 82 functions on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `c4e8b04554f14724e15ea5ae27c64e5b93424fe21ded4166726c2ac40f97d74b`. **Host-tested / prelink-audited only (not phone-booted).**
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-0fe44627f0ba`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-0fe44627f0ba),
  `xnu.macho` `e77ca292…` (25,180,264 B), collection `c5f87342…` (`audit: 2709 paired, 82 functions on the stub, 7 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `c424144d41b408437443ee52be5a874181d661c133e29246cb6ad478cddb4f80`. **Host-tested / prelink-audited only (not phone-booted).**

The **release kernels of main `e02dcd50`** (2026-12-11; **uploaded and pinned** from the build laptop for `v0.1.78`;
both lines of `kernel/release-kernel.txt` replaced): bring the 256-entry virtio-net RX/TX rings, mid-loop 32-frame RX
refill, NAPI `VIRTQ_AVAIL_F_NO_INTERRUPT` suppression, normal-priority `droidvm_net_worker`, and batched
`OneiOSWifi::inputPacket(..., kInputOptionQueuePacket)` + `flushInputQueue()` ([PR #239](https://github.com/akshaynexus/OneiOS/pull/239),
[`e02dcd50`](https://github.com/akshaynexus/OneiOS/commit/e02dcd50)). Built with
`oneios-tool build kernel --profile 24B156|24A446 --out rel-20261211-v0178 --crypto original` (217 patches, 0 source
corecrypto symbols, releasable):
- `24B156` (default): [`kernel-xnu-12377.121.6-ios-27.2.1-24B156-02f0226a4a73`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-02f0226a4a73),
  `xnu.macho` `6c41db9f…` (25,183,384 B), collection `faabc790…` (`audit: 2708 paired, 82 functions on the stub, 8 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `2e3bae9ffb842c74c5b377e52f596dfde30c963304b8e5943dff79fb8992a28f`. **Host-tested / prelink-audited only (not phone-booted).**
- `24A446`: [`kernel-xnu-12377.121.6-ios-27.0.1-24A446-f325dc2711b8`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-f325dc2711b8),
  `xnu.macho` `816b2ebd…` (25,183,384 B), collection `52b47e2a…` (`audit: 2709 paired, 82 functions on the stub, 7 data unpaired; 0 failures`,
  `stubs: 666 good, 0 bad`), archive SHA-256 `82a7809fece4d712032603ea1435138d751ba226272d19ea68ab8ff8b2957cf6`. **Host-tested / prelink-audited only (not phone-booted).**

## Released

| Tag | Date | Commit | What |
|---|---|---|---|
| [`v0.1.0`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.0) | 2026-11-10 | `ba306c5` | The first release, runtime only (`"kernel": null`, `"placeholder": false`): `bin/xnuhost`, the helpers (`oneios-audio`, `oneios-net.sh`, `oneios-camera`, `oneios-display` with `liboneios-display.so` and `lib/oneios-display.dex`) and the five phone checks (`gpuctl`, `bridgectl`, `brightctl`, `displayctl`, `camctl`). 13 files, 502,337 bytes packed, `min_oneos_fork` 0.4.74. Made for the fork's Hardware checks screen (fork 0.4.75). Nothing in it has run on the phone; without an image set and a kernel collection its xnuhost boots nothing |
| [`v0.1.7`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.7) | 2026-11-12 | `8067cea` | Runtime only (`"kernel": null`): `bin/xnuhost` (deferred unmaps, `ram=auto`, the display helper's socket kept on transient send errors), the helpers and the eight phone checks (`thermalctl` and `batteryctl` beside the five of 0.1.0, and `wifictl`). 17 files, 745,405 bytes packed, `min_oneos_fork` 0.4.74. Tests before the tag on the Mac: `runtime/package/test.sh` 19 pass, `kernel/tests/host.sh` 5 pass; the release run (43269875806) passed the host tests and the drm2kgsl check. Staged on the phone with `oneios-tool phone stage runtime` from the downloaded asset (SHA-256 checked); `oneios-tool phone sums` equals every file. The first release staged on the phone; 0.1.1-0.1.6 were published (not listed here) and the phone ran local `-dev` builds until now. Not booted yet |
| [`v0.1.8`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.8) | 2026-11-12 | `ea06d46` | Runtime only (`"kernel": null`, `"placeholder": false`): 17 files, 745,567 bytes packed, `min_oneos_fork` 0.4.74. Release run 43277047626 |
| [`v0.1.9`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.9) | 2026-11-15 | `8644ae9` | Runtime only (`"kernel": null`): xnuhost and the bridges of #26-#42 (locked RAM by default, the hosted CLPC signals, the GPU level by deadline and per-context priority, the host-overhead fixes, the Wi-Fi scan reuse, the S Pen (`pen=auto`), `hw-backend=samsung|treble`). 17 files, 805,244 bytes packed, `min_oneos_fork` 0.4.74. Tests before the tag on the Mac: `elf-check-test.sh`, `runtime/package/test.sh`, `kernel/tests/host.sh` 5 of 5; the release run 43703261330 passed. Checked after it: the asset against its `.sha256`, `runtime.json` first. Not staged or booted on the phone yet |
| [`v0.1.12`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.12) | 2026-11-21 | `9288628` | The first release with a kernel: the runtime package carries the hosted XNU `xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f` (`ONEIOS_CRYPTO=original`, no source corecrypto, from the release [`kernel-xnu-...-703a6b34e73f`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f), archive sha256 `4cf558f5...`) as `kernel/xnu.macho`, `runtime.json` `"kernel"` naming it, `lib/profiles/` with the iPhone18,2 profile the phone fetches the kernelcache with, and `bin/oneios-tool` (`fetch`, `im4p`, `prelink`). 26 files, 12,197,310 bytes packed, `min_oneos_fork` 0.4.74. Beside it the APK `OneOS-oneios-0.5.46-debug.apk` (versionCode 175, 85,564,815 bytes; fork `oneios` head: upstream OneOS 0.5.31 merged, Update the kernel fetching Apple's kernelcache on the phone, `assets/kb/` with `kernelcache_sha256` `349c4692...`) and `oneios-tool-0.1.12-android-arm64`. Also in it: the host device table, the fork ports of 2026-11-21, the GPU lane fix, the image set's `bridges=`/`wifi=`/`bluetooth=`/`haptics=`, 0068 opt-in. Release run 44885786548 (the main run 44883569529 before it: the kernel downloaded, `sha256 ... OK`, packaged). Checked after it: every asset against its `.sha256`, `runtime.json`'s kernel, the APK's `aapt2 badging` and its `assets/kb/`. The kernel PC-booted to SpringBoard; not staged or booted on a phone yet |
| [`v0.1.13`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.13) | 2026-11-21 | `c92c087` | The first release whose `bin/oneios-tool` has `make-image`: a fresh phone builds the whole iOS image set itself (the IPSW members and the AEA keys fetched from Apple, the APFS copy, the Rust root tweaks, seed-pack, prelink, the lists). Same kernel as v0.1.12 (`xnu-12377.121.6-ios-27.0.1-24A446-703a6b34e73f`, `runtime.json` `"kernel"` naming `kernel/xnu.macho`). 26 files, 12,933,407 bytes packed, `min_oneos_fork` 0.4.74. Beside it the APK `OneOS-oneios-0.5.47-debug.apk` (versionCode 176, 85,603,471 bytes; fork `7e34fa4`: Make iOS image on the phone) and `oneios-tool-0.1.13-android-arm64` (17,473,936 bytes). Also in it: Python retired (serde_json, the tar crate, the plist crate), `app version` reading the fork's git-counted version, the serve request-id fix. Release run 44933682731 (the main run 44915463438 before it). Checked after it: every asset against its `.sha256`, `runtime.json`'s kernel, `make-image` in both tools, the APK's `apkanalyzer` version 0.5.47 / 176. Not staged, built or booted on a phone yet |
| [`v0.1.14`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.14) | 2026-11-22 | `7e4a41b` | The first release published from the build machine by `scripts/release/release.sh` (runtime, APK and host tests in parallel, 260 s), not by the workflow; the tag's run 45028107814 found the release already there and builds and tests only. The first runtime whose `bin/oneios-tool` reads the pairing files of kb format 2 (`serve` hello `"kb": 2`, the matcher signature over the fixtures alone, no XnuPrelink Python: `de6b429`). Same kernel as v0.1.12. Runtime `oneios-runtime-0.1.14-arm64.tar.zst`, 12,938,585 bytes, 26 files, SHA-256 `094a1272e346752c5ef5170a19fd0bf6fc6f1c17fcd62d2eda2c1f276897984b`; `oneios-tool-0.1.14-android-arm64`, 17,509,600 bytes, `d16f3013…`. APK `OneOS-oneios-0.5.49-debug.apk` (versionCode 178, fork `5ffc71c`, no `.py`), 85,581,942 bytes, `5535f6fa…`, the first signed with the shared debug key `8b3be966…` ("The debug key"): it needs one uninstall of an earlier APK. Checked after publishing: every asset downloaded, its `.sha256` and the APK's signer. Not yet run on the phone |
| [`v0.1.15`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.15) | 2026-11-22 | `7409ab6` | Published from the build machine by `scripts/release/release.sh` (the first run's tmux job ended on a hangup during the host tests before it published anything; the second ran to the end, exit 0). The app's fix for the page that stayed on "Checking" (fork `bc837b4`): root's status by the files' ids, nothing hashed (the switch still hashes); each step with its seconds and Stop; "Root didn't answer" after 20 s without su; the setup steps on iOS 27's page; the runtime and image choices as lists with the recommended way first; live hardware-check output. Same kernel and runtime code as v0.1.14. Runtime `oneios-runtime-0.1.15-arm64.tar.zst`, 12,938,616 bytes, 26 files, SHA-256 `6c5f7fc3eccdf567661d8bb9f3bf5d6e783c5c07619a1b41c18e9b640baba6fd`; `oneios-tool-0.1.15-android-arm64`, 17,509,600 bytes, `d16f3013…` (the same bytes as v0.1.14's). APK `OneOS-oneios-0.5.50-debug.apk` (versionCode 179, fork `bc837b4`), 85,631,930 bytes, `d95cb0c6…`, signed with the shared debug key `8b3be966…`: it installs over 0.5.49 without an uninstall. Checked after publishing: every asset's digest on the release against the files built here, the tag at `7409ab6`. Not yet run on the phone |
| [`v0.1.17`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.17) | 2026-11-23 | `d51efaf` | Published from the build laptop by `scripts/release/release.sh` (worktree at origin/main, exit 0). The first release with the **Rust runtime** (PR #76: xnuhost, the loader, the bridges and the display helper in Rust; the C removed), booted on the phone the same day with the 0.1.16 kernel (docs/booter.md 2.6a, "On the phone, Rust against C"; the return to One UI clean). The first with **SM-S928W support** (issue 74, `07ef2110`: every S24 Ultra model number gets the S928B's path; the app at fork `4416d6f`, which has `5568231`). Same kernel as v0.1.16 (`kernel/release-kernel.txt`). Runtime `oneios-runtime-0.1.17-arm64.tar.zst`, 13,959,885 bytes, 29 files, SHA-256 `c2cf1da836b7a42b6004cea3817a1ae9e66b940ec1729ff953b17ffa3e3e4319`; `oneios-tool-0.1.17-android-arm64`, 17,898,896 bytes, `54343f42…`. APK `OneOS-oneios-0.5.78-debug.apk` (versionCode 207, fork `4416d6f`), 85,989,977 bytes, `58e61f81…`, signed with the shared debug key `8b3be966…`: it installs over 0.5.49 and later without an uninstall. The release package itself not staged on a phone yet (the phone ran a runtime built from `00c174d`, the same runtime code) |
| [`v0.1.18`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.18) | 2026-11-23 | `973e8f7` | Published from the build laptop by `scripts/release/release.sh 0.1.18` in the main checkout at origin/main (exit 0; the first `--build-only` run failed in its runtime lane on a race between two `runtime/build.sh` at once, fixed by `973e8f7` and tested with two builds at once). **A new kernel**: `xnu-12377.121.6-ios-27.0.1-24A446-c889b14b24f3` (release `kernel-xnu-...-c889b14b24f3`, archive `60b86a55…`): `main`'s hosted series to 0092, so it brings 0088 (the camera's model name `OneiOSAP`: sound, volume and haptics, which the 0087 kernel of v0.1.16 and v0.1.17 lacked), 0089-0091 (the scheduler's completion step, no pull-back of spilled threads), 0090 (the boot add-on) and 0092 (every job but the crash loops); it is the kernel the phone booted on 2026-11-23 at 13:45. The runtime: drm2kgsl patch 0009 (a guest request naming id 0 no longer ends xnuhost: the wallpaper gallery's abort, docs/gpu.md 2.4a), each refused GPU blob logged with its check. Runtime `oneios-runtime-0.1.18-arm64.tar.zst`, 13,958,081 bytes, 29 files, SHA-256 `bfdcca48628f771a21116e1c27b4b45c81637628845ec9257a2b736a2b3e6a70`, `runtime.json` kernel `c889b14b24f3`; `oneios-tool-0.1.18-android-arm64`, 17,898,896 bytes, `20764b86…`. APK `OneOS-oneios-0.5.78-debug.apk`, the same app as v0.1.17 (versionCode 207, fork `4416d6f`), 85,997,625 bytes, `c1b4b4b6…`, the shared debug key. Checked after it: every asset against its `.sha256` (downloaded from the release), `runtime.json`'s version and kernel. The camera plug-in fix (`a5c244d`) is in the add-on, which is built on its own, not in this release. The release package itself not staged on a phone yet |
| [`v0.1.19`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.19) | 2026-11-23 | `f293cd5` | Published from the build laptop by `scripts/release/release.sh 0.1.19` (under `scripts/bg.sh`) in the main checkout at origin/main (exit 0; runtime, apk and tests lanes ok). **The switch fix**: the app at fork `6e3e387` (`oneios`), which has `6437eef`: `oneios_switch.sh` step [3/5] reads system_server's watchdog fds with one `ls -l` per process, not one `readlink` per fd (1522 fds took 48 s on the phone on 2026-11-23 18:19 with 0.5.78 and runtime 0.1.18, and the watcher returned to One UI with "the switch did not start xnuhost within 60 s"; the same script staged by hand at 18:24 booted iOS). **The versions line**: xnuhost logs `versions: runtime ... (git ...), kernel ..., kernel.kc ..., image ..., app versionCode N` at its start and again after `stopping:` ([booter.md](booter.md) 2.9b), and `oneios-tool log summary` prints it as its second line; the app passes its versionCode (`ONEIOS_APP_VERSION_CODE`, fork `6e3e387`). Same kernel as v0.1.18 (`xnu-12377.121.6-ios-27.0.1-24A446-c889b14b24f3`, `kernel/release-kernel.txt`). Runtime `oneios-runtime-0.1.19-arm64.tar.zst`, 13,963,784 bytes, SHA-256 `86c3515d710a5dc52ed2707b1e1ccb1f0915623b1e18cb2c4015cb727ef7e860`, `runtime.json` version 0.1.19, commit `f293cd5`, not dirty; `oneios-tool-0.1.19-android-arm64`, 17,906,640 bytes, `b343766a…`. APK `OneOS-oneios-0.5.80-debug.apk` (versionCode 209, fork `6e3e387`), 85,997,849 bytes, SHA-256 `71ce78ef4f12472bee768dd0c5ef2cc65f775668b57357b202e2dbc59bf5cf13`, the shared debug key `8b3be966…`. Checked after it: every asset downloaded from the release against its `.sha256`, `runtime.json`'s version, commit and kernel, the versions line's text in the packed `bin/xnuhost`. Not staged or booted on a phone yet (the Mac boots it) |
| [`v0.1.20`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.20) | 2026-11-23 | `410a6dc` | Published from the build laptop by `scripts/release/release.sh 0.1.20` (under `scripts/bg.sh`) in the main checkout at origin/main (exit 0; runtime, apk and tests lanes ok). The first two runs failed their apk lane on the fork's `OneiosScriptTest.theInnerShellWaitsForXnuhostAndRecordsHowItEnded`: SIGINT ignored in the lane, then in a Gradle daemon left by the first run. That was fixed in `3e2ee15` and `410a6dc` ("Releasing from a build machine"). For the **Galaxy A56** user of issue 73: the app at fork `47c5804` (`oneios`, which has `bd4bbf2`): the A56 path, which makes iOS 16.5 (20F66) with `lib/profiles/ios-16.5-a56.toml` (packed, the same bytes as `profiles/`). Our own 20F66 image, `image apfs-check` and `image verify` reading every compressed file as iOS does (`1b57c1a`, [a56.md](a56.md)). Since v0.1.19 also: drm2kgsl 0010 and the guest's 3D blob sizes (65532 entries, `78c4b86`); the Wi-Fi bridge's ring wait, 60 s traffic line and scans while joined (`cbf97ea`); `ram=auto` counting the iOS tasks, and a lasting host-short-of-memory line (`3b8742a`, merged to main by its helper during this release); pull-log's empty boot (`b05f335`); xnuhost's fatal-signal lines and never a kill of pid 0 (`df485a0`); the app's record of how xnuhost ended (fork `bd4bbf2`). Same kernel as v0.1.18 and v0.1.19 (`xnu-12377.121.6-ios-27.0.1-24A446-c889b14b24f3`, `kernel/release-kernel.txt`), which already has the A56 patches. **Main's later kernel changes are not in it** (0093, the Wi-Fi driver's RSSI event). Runtime `oneios-runtime-0.1.20-arm64.tar.zst`, 14,016,978 bytes, 29 files, SHA-256 `5a72d104d8bae7fb5dfe6e36581df61cbf1a41c1a54f1fd6e690844c87ef8a25`, `runtime.json` version 0.1.20, commit `410a6dc`, not dirty, kernel `c889b14b24f3` (`kernel/xnu.macho` `72b67dff…`); `oneios-tool-0.1.20-android-arm64`, 18,047,600 bytes, `fa036e3b…`. APK `OneOS-oneios-0.5.82-debug.apk` (versionCode 211, fork `47c5804`), 86,036,221 bytes, SHA-256 `353f805dc443c2bd70f4b7225b14c6ccbd7a70a31c81280475700b6995903986`, the shared debug key `8b3be966…`. Checked after it: every asset downloaded from the release against its `.sha256`; `runtime.json`'s version, commit and kernel; `lib/profiles/ios-16.5-a56.toml` in the package. The release notes carry the A56 install steps. **Nothing of it has been booted on a phone yet.** The A56 path is untested on an A56, and touch on the A56 is expected not to work (a56.md, "Not yet proven") |
| [`v0.1.21`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.21) | 2026-11-24 | `943ed26` | Published from the build laptop by `scripts/release/release.sh 0.1.21` in the main checkout at origin/main (exit 0 on the third run). The first run failed in its apk lane, with "SDK location not found" (fixed: `release.sh` exports `ANDROID_HOME`), and in its tests lane, because `encctl decode` failed 1 run in 3 (fixed: the stand-in decoder keeps a picture while every output buffer is taken, `bb41c75`). The second run failed on `cargo fmt` of that test (`943ed26`). For the **Galaxy A56** user of issue 73: the app at fork `85322d8` (`oneios`). The session's read-only remount names the source and the target, because three A56 switches stopped before xnuhost with "`mount: can't find /data/oneios_switch.sh in /proc/mounts`", status 70 ([a56.md](a56.md), "The first runs on an A56"). The two session scripts are checked read-only, and a failed remount prints its mountinfo line. Since v0.1.20, main's runtime also has the integration build of 2026-11-24 (every change behind a switch, [switches.md](switches.md)), **not yet booted on the phone**. Same kernel as v0.1.18 to v0.1.20 (`xnu-12377.121.6-ios-27.0.1-24A446-c889b14b24f3`, `kernel/release-kernel.txt`): main's hosted patches 0093 to 0101 are not in it. Runtime `oneios-runtime-0.1.21-arm64.tar.zst`, 14,133,442 bytes, SHA-256 `3df0bed069195d80e4ae534e1e1d626783bdacd01b8cd435ba27e963120ed99a`; `oneios-tool-0.1.21-android-arm64`, 18,087,056 bytes, `3155ae97…`. APK `OneOS-oneios-0.5.88-debug.apk` (versionCode 217, fork `85322d8`), 86,042,945 bytes, SHA-256 `8b652b1c2accd584ca89880d5b51c0c2618eb4386a6003bf9db27f808318bf38`, the shared debug key `8b3be966…`. Checked after it: the APK downloaded from the release against its `.sha256`, and its `assets/oneios/oneios_switch.sh` has the two-path remount. Not staged or booted on a phone yet |
| [`v0.1.22`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.22) | 2026-11-24 | `a7d059e` | Published from the build laptop by `scripts/release/release.sh 0.1.22` in the main checkout at origin/main (exit 0 on the first run). **A new kernel** for the **Galaxy A56** of issue 73: `xnu-12377.121.6-ios-27.0.1-24A446-7d540ae9e518` ("The kernel of v0.1.22" above). It is v0.1.18's series to 0092 with hosted 0004's `newfs_apfs` run again without `-x` on exit 64. iOS 16.5's `newfs_apfs` has no `-x`, and v0.1.21's A56 boot panicked with "offline scratch Data mount failed: 5" ([a56.md](a56.md)). The S24 Ultra gets the same kernel code as before, apart from that retry. The runtime is the same code as v0.1.21. The app is the same APK as v0.1.21 (`OneOS-oneios-0.5.88-debug.apk`, versionCode 217, fork `85322d8`), built again, 86,042,945 bytes. Runtime `oneios-runtime-0.1.22-arm64.tar.zst`, 14,132,703 bytes, SHA-256 `fe605ac28411ff9b18604dbdd94a9b701b2965d2f5ce58600748bae1c37b771a`, `runtime.json` version 0.1.22, kernel build id `...-7d540ae9e518` (`kernel/xnu.macho` `0a37d06e…`, with the retry's line). Checked after it: the runtime downloaded from the release against its `.sha256`, its `runtime.json` and `kernel/xnu.macho`. The A56 user takes it with Get the runtime, then Update the kernel and Activate the phone-built kernel. Not booted on a phone yet |
| [`v0.1.23`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.23) | 2026-11-24 | `4f59927` | Published from the build laptop by `scripts/release/release.sh 0.1.23 --no-metal` (exit 0 on the first run). **No Metal plug-in in the runtime** (`"metal": null`): the owner has not yet confirmed the licence terms of distributing metal2vulkan (GPL-2.0-or-later / LGPL-3.0-or-later), which `3c2be4e`'s Metal-in-the-runtime would bring. For the **Galaxy A56** of issue 73: the app at fork `976b1fc`: Update the kernel takes the A56's iOS 16.5 (20F66) set, whose kernel.kc is the 24A446 one by design (it refused "the staged image set is 20F66"); the page, the Switch button and the switching line name the staged set's iOS ("iOS 16.5 (OneiOS)"). Since v0.1.22 also: the fork orumanayurpanjayat-ux/OneiOS's scanout row reads (`6a5562d`) and the Metal target preflight with the missing-bundle refusal taken out (`a879630`, `c62f974`). Same kernel as v0.1.22 (`...-7d540ae9e518`). Runtime `oneios-runtime-0.1.23-arm64.tar.zst`, 14,160,291 bytes, SHA-256 `f7c82c11502399a22ba9f946fcd315ff1059b2ac26cc1e4aaddb1d76e2935692`; `oneios-tool-0.1.23-android-arm64`, 18,120,112 bytes. APK `OneOS-oneios-0.5.89-debug.apk` (fork `976b1fc`), 86,043,381 bytes, SHA-256 `87e3d977f3869835d7d5c38ec88f4b7485b9dd0ff400861ad4dcf30046a0649b`, the shared debug key. Checked after it: both downloaded from the release against their `.sha256`, `runtime.json`'s kernel and `metal`, the fix in the APK's dex. Not booted on a phone yet |
| [`v0.1.24`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.24) | 2026-11-24 | `6fa0b67` | Published from the build laptop by `scripts/release/release.sh 0.1.24` (exit 0 on the third run; the first stopped in the runtime lane on `cargo +1.98.0` with /usr/bin/cargo first in PATH, fixed in `fada0b6`; the second in the tests lane on test_hidl_binder's split log lines, fixed in `6fa0b67`). **The first release with the Metal plug-in in the runtime** (`lib/guest/`: NativeAdrenoMetal.bundle, its build record, the capture plug-in, NOTICE; `3c2be4e`): an image made on the phone for iPhone18,2 24A446 gets it. **A new A56 kernel** `xnu-12377.121.6-ios-27.0.1-24A446-16bd44f9d737` (v0.1.22's series plus hosted 0102-0107: touch for iOS 16.5, configd's Wi-Fi grant, the LaunchServices rule, logd's graceful stop, and 0107, iOS 16's port-policy fix for SpringBoard's EXC_GUARD kills; "The kernel of v0.1.24" above is the helper's paragraph). The second A56 port (`e3f2b86`: the 720x1560 @2x frame at 60 Hz from the galaxy-a56 row, the idle jobs, the AIDL vibrator) and the AIDL Bluetooth HAL client (`e449655`). iOS 27 on the A56 is not planned (no GPU path for the Xclipse). App unchanged (`OneOS-oneios-0.5.89-debug.apk`, fork `976b1fc`, SHA-256 `87e3d977f3869835d7d5c38ec88f4b7485b9dd0ff400861ad4dcf30046a0649b`). Runtime `oneios-runtime-0.1.24-arm64.tar.zst`, 23,645,031 bytes, SHA-256 `e548db39547ae55103537c05eb07153b852c5adf809cca0a75a891f47f4957c3`. Checked after it: the runtime downloaded from the release against its `.sha256`, `runtime.json`'s kernel, `lib/guest/`, the 0107 and oneios-hid16 strings in the kernel, the AIDL Bluetooth and iOS 16 boot-argument strings in xnuhost. Not booted on a phone yet |
| [`v0.1.25`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.25) | 2026-11-24 | `66c7cd9` | Published from the build laptop by `scripts/release/release.sh 0.1.25` (exit 0 on the first run), with the Metal plug-in in the runtime. For the **Galaxy A56** (issue 73, the v0.1.24 boot): the A56 kernel `xnu-12377.121.6-ios-27.0.1-24A446-181d8bf2d60a` (hosted 0108 and 0109: an iOS 16 userland's fat binaries run their arm64 slice, webbookmarksd's crash); for a 20F66 image xnuhost patches CoreImage's GL context maker to return none (SpringBoard's pc-0 crash with Bold Text: no GL and no Metal; `ios16-fixup=0` turns it off) and gives `/product` the iPhone X's product-id, a product-description and a made-up serial `ONEIOS16A56` (bluetoothd's chip factory, About's Model and Serial) (`a580aa4`); `oneios-tool sym find` and `sym callers` (`497a609`). App unchanged (0.5.89). Runtime `oneios-runtime-0.1.25-arm64.tar.zst`, 23,738,820 bytes, SHA-256 `1711a5d7c90862a0dcd5518f24be2b151653f8dbfa7d48e35bfa328142dd9bd7`. Checked after it: the runtime from the release against its `.sha256`, `runtime.json`'s kernel, `lib/guest/`, the 0109 string in the kernel and the 20F66 fixup and serial strings in xnuhost. Not booted on a phone yet |
| [`v0.1.26`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.26) | 2026-11-25 | `d1cd8fc` | Published from the build laptop by `scripts/release/release.sh 0.1.26 --metal-amd-dir out/metal-amd` (exit 0 on the first run; runtime, apk and tests lanes ok), with the Metal plug-in in the runtime. For the **Galaxy A56** (issue 73): **the A56's GPU** (docs/a56-gpu.md): the A56 kernel `xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa` (pinned in `1a850d4`: the GL key `oneios-gpu-amd-gl`, hosted 0108 and 0109) and the A56 plug-ins `lib/guest/OneiOSRadeonMetal.bundle` and `OneiOSRadeonGL.bundle` for `iPhone10,3 20F66` (`runtime.json` `metal_a56`, CDHashes `9cb087ba…`, `ea3b6fcb…`, `eaefd30e…`; Mesa radeonsi, the AIR Metal layer after Jesvi-iOS, iOSPlus10's NegroniGL; credited in `lib/guest/NOTICE`); Update the kernel on an A56 with an iOS 16.5 image places them as `kernel.kc.gpuaddon` (app 0.5.90, fork `oneios` `99a7b0e`, versionCode 219). The release notes name `d1cd8fc`; `runtime.json` names `85cb1d6` because the main checkout moved to it while the runtime lane ran (`85cb1d6` changes only docs/HANDOFF-2026-11-25.md: the same code). Runtime `oneios-runtime-0.1.26-arm64.tar.zst`, 30,584,828 bytes, SHA-256 `0e748eb619ecc67483d862ca37e7375e5a9e2659e8544c7ac636a26098fac398`; APK SHA-256 `164d0d0972acb9d8a238af6acd6adffef93b23ff297fcf870a779e7cc87a1c24`. Checked after it: the three assets downloaded back against their `.sha256` and GitHub's digests, all 44 files of `runtime.json` against their SHA-256, `runtime.json`'s kernel (`5966e71ce2aa`, `ce002f1c…` matches `kernel/xnu.macho`), `lib/guest/` (NativeAdrenoMetal, camera, the two A56 bundles) and the A56 sources in `lib/guest/NOTICE`. Not booted on a phone yet |
| [`v0.1.27`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.27) | 2026-11-25 | `a3e1231` | Published from the build laptop by `scripts/release/release.sh 0.1.27 --metal-amd-dir out/metal-amd` (exit 0 on the first run; runtime, apk and tests lanes ok; the A56 plug-ins reused, `userland/metal-amd` unchanged since v0.1.26), with the Metal plug-in in the runtime. The port of orumanayurpanjayat-ux/OneiOS's 2026-11-24 work (CREDITS.md): **the display helper asks for the native mode and opens its refresh ranges in every takeover** (`3f9ab12`; One UI's "Motion smoothness: Standard" left a 1440x3120 panel at 60 Hz), **the Adreno shader fixes 0101 and 0102 behind `oneios-m2v-shader-fix=1`, off by default** (`166a22c`; the Metal plug-in's CDHashes now `5ab3bff8…`, `e7ab2068…`), and a fork's CI takes the pinned kernel from akshaynexus/OneiOS (`a3e1231`). Same kernel as v0.1.26 (`5966e71ce2aa`), same A56 bundles, same app 0.5.90. Runtime `oneios-runtime-0.1.27-arm64.tar.zst`, 30,585,571 bytes, SHA-256 `2ea3cd5d069fca566262a4df9447e566fa0409cfbaa5bc5017b404c3e9dacbfb`. Checked after it: the three assets against their `.sha256` and GitHub's digests, all 44 files of `runtime.json`, `runtime.json`'s commit (`a3e1231`) and kernel (`ce002f1c…` matches `kernel/xnu.macho`), `lib/guest/` (NativeAdrenoMetal, camera, the two A56 bundles), the display fix's line in `lib/oneios-display.dex` and the switch in the Metal plug-in. Not booted on a phone yet |
| [`v0.1.28`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.28) | 2026-11-25 | `64be7c4` | Published from the build laptop by `scripts/release/release.sh 0.1.28 --metal-amd-dir out/metal-amd` (exit 0 on the first run; runtime, apk and tests lanes ok). **The first runtime with two iOS builds** ([ios-27.2.1.md](ios-27.2.1.md)): `runtime.json` `"kernels"` has `xnu-12377.121.6-ios-27.0.1-24A446-5966e71ce2aa` (`kernel/xnu.macho`, `ce002f1c…`) and `xnu-12377.121.6-ios-27.2.1-24B156-23df94f24c01` (`kernel/24B156/xnu.macho`, `3439037c…`, pinned in `64be7c4`), and the Metal plug-in for both targets (`lib/guest/` for 24A446, `lib/guest/24B156/` for 24B156; the camera plug-in in both). `make-image` picks the kernel, pairing files and plug-in of the image's build; a request naming no profile gets 27.0.1. **Its app is still 0.5.90 (fork `99a7b0e`)**: main's `app` pin was not moved to the fork's `1311a47` by the 27.2.1 merge, so this release's app does not offer 27.2.1 yet (v0.1.29 does). Same A56 bundles as v0.1.26. Runtime `oneios-runtime-0.1.28-arm64.tar.zst`, 46,574,016 bytes, SHA-256 `0e6f6fe1b2fc54c99cd98ef64a7a67bcdca1fd310990f8aa64237708533e31b4`. Checked after it: the assets against their `.sha256` and GitHub's digests, all 53 files of `runtime.json`, both kernels' SHA-256, `lib/guest/` and `lib/guest/24B156/`. Not booted on a phone yet |
| [`v0.1.29`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.29) | 2026-11-25 | `236bed3` | Published from the build laptop by `scripts/release/release.sh 0.1.29 --skip-tests --metal-amd-dir out/metal-amd` (exit 0; **the tests lane skipped on the owner's word**: the run before it, without `--skip-tests`, stopped on `audio_helper`'s 1 underrun at a load of 24, which `3d26f15`'s canary now counts as the host's). **Every new fix of 2026-11-25, merged on the owner's word without a phone boot and with the merged tree's tests skipped, on by default** ([switches.md](switches.md); each one's `=0` or old value turns it off): audio `oneios-audio-rt=1` and the volume curve `oneios-audio-curve=1` (UniXNU-sheng); video `oneios-codec-irq=1` (the codec's interrupt, Droid-VM 96e8c1f) and the media worker woken by its data (`cbcd04a`); the S24's `display-present=ahb` (write-only panel buffers, YumikoHayamato cdb297bbf), `oneios-keep-room=8`, `oneios-dl-full=1` (zizhan 42629e5), `sheng-vsync-min=60`, `astc=1` (the A56 keeps 0), `oneios-snapshot-astc=0` (ios-garnet), `oneios-compile-s=120`, `oneios-camera-notify=1` (Jesvi-iOS), the Turnip submit split (Droid-VM fb9fb47) and the camera reflection fix (NativeMetal 3c46b5e); `oneios-m2v-shader-fix=1` (0101/0102); `sensors=auto` (the sensor hub over QRTR, ios-redfin; the old path by itself when it does not answer) with the SPU motion devices (UniXNU-droidvm) and light sensor (`oneios-motion`, `oneios-als-spu` added by xnuhost). **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-ec527eee8e69` (`kernel/xnu.macho` `f7ed2b9a…`) and `xnu-12377.121.6-ios-27.2.1-24B156-1ff040fc5c9b` (`kernel/24B156/xnu.macho` `e5129d1e…`), pinned in `236bed3`. **App** `OneOS-oneios-0.5.93-debug.apk`, versionName 0.5.93, versionCode 222 (fork `oneios` `1311a47`): Make iOS image offers iOS 27.0.1 (tested) first and iOS 27.2.1 (new: not booted) second, `assets/kb-24B156/`, the A56 GPU placement; SHA-256 `a348711cd2c78a44f71de5a3d147e44815618730c206c09e4dc9a5d5c8716f16`. Runtime `oneios-runtime-0.1.29-arm64.tar.zst`, 46,749,368 bytes, SHA-256 `c55bdd02d791f2d5…`, commit `236bed3`, not dirty. Checked after it: the three assets against their `.sha256` and GitHub's digests, all 54 files of `runtime.json`, both kernels against the builds (`f7ed2b9a…`, `e5129d1e…`), `lib/guest/` (24A446's Metal and camera, the A56 bundles) and `lib/guest/24B156/`, the new switch words in `bin/xnuhost`, the shader fix and the Turnip patch in the plug-in, the APK's `kb-24B156` and root script. **Not booted on a phone** |
| [`v0.1.30`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.30) | 2026-11-25 | `9a62113` | Published from the build laptop by `scripts/release/release.sh 0.1.30 --skip-tests --metal-amd-dir out/metal-amd` (exit 0; tests lane skipped on the owner's word). **The fix of v0.1.29's boot panic**: v0.1.29 stopped at kernel start on the S24 Ultra (2026-11-25 05:05, iOS 27.2.1) with "OSMetaClass: Kext com.apple.driver.AppleSPU class AppleSPUHIDDevice is a duplicate; kext __kernel__ already has a class by that name": xnuhost added `oneios-motion=7` when the sensor hub answered, the kernel then registered `AppleSPUHIDDevice`, and `com.apple.driver.AppleSPU` (in both collections) loaded after it with its own class of that name. xnuhost no longer gives the guest a motion device or `oneios-motion` (`MOTION_TO_GUEST`, `9a62113`); the front light sensor from the hub is kept. Same kernels as v0.1.29 (`ec527eee8e69`, `1ff040fc5c9b`), same app 0.5.93. Runtime `oneios-runtime-0.1.30-arm64.tar.zst`, 46,737,528 bytes, SHA-256 `24d21fb735a78a206b529ff4c9ec9844aaf17359892422c74f6c0bd55c26db69`, commit `9a62113`, not dirty. Checked after it: the assets against their `.sha256` and GitHub's digests, all 54 files of `runtime.json`, both kernels, the hotfix's line in `bin/xnuhost`. Not booted on a phone yet |
| [`v0.1.31`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.31) | 2026-11-25 | `c5bdeea` | Published from the build laptop by `scripts/release/release.sh 0.1.31 --skip-tests --metal-amd-dir out/metal-amd` (exit 0; tests lane skipped on the owner's word). **The display after a guest restart in place**: the display helper connects again when xnuhost closes its socket without a stop (up to 8 times), instead of leaving. On v0.1.30's first boot of a new 27.2.1 image (S24 Ultra, 2026-11-25 05:22) the kernel started the Data store over for the new seed, the guest restarted 7 s in, the helper left after 0 frames, xnuhost found `display: no helper connected within 10 s`, and iOS booted and drew at up to 56 frames a second with nothing on the panel (the app stayed on "iOS is up: handing the screen to it"; out/session-logs/2026-11-25-v0130, pulled through the Mac). Same kernels as v0.1.29 and v0.1.30, same app 0.5.93. Runtime `oneios-runtime-0.1.31-arm64.tar.zst`, SHA-256 `4fe0fb484e1c965dfb72d3515524117edfc087216bde546ffee241c6795ef59f`, commit `c5bdeea`, not dirty. Checked after it: the assets against their `.sha256` and GitHub's digests, all 54 files of `runtime.json`, both kernels, the reconnect's line in `lib/oneios-display.dex`. Not booted on a phone yet |
| [`v0.1.32`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.32) | 2026-11-25 | `7f65cf0` | Published from the build laptop by `scripts/release/release.sh 0.1.32 --skip-tests` (exit 0, **170 s**; tests lane skipped on the owner's word): the first release with the plug-in build cache (`3ae5bfb`): the Metal plug-in of 27.0.1 and of 27.2.1, the capture plug-in and the A56's taken from `out/release-cache` (seeded from v0.1.31's builds, whose inputs are the same), none built. **Motion sensors without v0.1.29's panic** (fix/motion-spu-clash, merged as `ccd0c1e` on the owner's word without a phone boot): `com.apple.driver.AppleSPU` and the four kexts that link it out of both collections (the phone's `prelink roots`), the HID archive's guard, xnuhost's motion device only when `kernel.kc` has no AppleSPU entry. **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-abc62d7cd36e` (`37792182…`) and `xnu-12377.121.6-ios-27.2.1-24B156-e90fb6a59da6` (`a10fe0a4…`), pinned in `9655364`; with them v0.1.31's display reconnect. Same app 0.5.93. Runtime `oneios-runtime-0.1.32-arm64.tar.zst`, SHA-256 `3187f8876d6a296cb7a20a3bbfa4482eaf5f88206c3d98dc17f3ca4e81cad752`, commit `7f65cf0`, not dirty. Checked after it: the assets against their `.sha256` and GitHub's digests, all 54 files of `runtime.json`, both kernels against the builds, the motion check in `bin/xnuhost`, the AppleSPU rule in `bin/oneios-tool`, the reconnect in `lib/oneios-display.dex`, `lib/guest/` and `lib/guest/24B156/`. **Not booted** |
| [`v0.1.33`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.33) | 2026-11-25 | `d7ebe29` | Published from the build laptop by `scripts/release/release.sh 0.1.33 --skip-tests` (exit 0, 264 s; tests lane skipped on the owner's word; every plug-in from `out/release-cache`). **The app's One UI redesign and the Switches screen**: app `OneOS-oneios-0.5.94-debug.apk`, versionName 0.5.94, versionCode 223 (fork `oneios` `8545023`): one state card ("On this phone"), one checklist of the steps (Get the runtime, Make iOS image, Update the kernel, Activate, Switch, Return, Logs) with real progress and the reason of a failure in one line, one primary button; Switches (the runtime's catalog, toggles and pickers, badges, Reset) and Edit file (`oneios-tool conf`, errors at their lines, Save anyway, Restore previous); the root script's `conf`; `./gradlew test` 772 tests, 0 failures; SHA-256 `d4292e16a8e0f39640a77ef389ec4248e3567e9b308698980157c8bf43b24bf3`. **The runtime's switch catalog** `lib/switches.json` (50 switches, `aa8cfa4`) and `oneios-tool switches`/`conf`. Same kernels as v0.1.32 (`abc62d7cd36e`, `e90fb6a59da6`). Runtime `oneios-runtime-0.1.33-arm64.tar.zst`, SHA-256 `e7f72ef9b62eddd0ab60378e136fae6641bc339066f2ab7391cdf95679c6444e`, commit `d7ebe29`, not dirty. Checked after it: the assets against their `.sha256` and GitHub's digests, all 55 files of `runtime.json`, both kernels, `lib/switches.json` read by the phone's `oneios-tool switches --runtime`, the conf commands in `bin/oneios-tool`, the APK's root script and the new screens' strings. **Not run on a phone** |
| [`v0.1.34`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.34) | 2026-11-25 | `7c42000` | Published from the build laptop by `scripts/release/release.sh 0.1.34` (exit 0; runtime, apk and tests lanes ok; plug-ins from `out/release-cache`). **The app's Update the kernel fix and the three-step page**: app `OneOS-oneios-0.5.95-debug.apk`, versionName 0.5.95, versionCode 224 (fork `oneios` `e264c75`), signer `8b3be966…`, SHA-256 `d2e972dfbb297b8a4d4952eec209e0a8834d1b6a08ad1797e481ae9af731e1d6`: Activate no longer loses the built kernel (it was cleared when tapped, before root's `finish kernel`, so a refusal or an activation that never started sent the page back to Update the kernel: the phone's report of 2026-11-25); the steps are Get the runtime, Make iOS image and Update the kernel (Activate its last part); Switch to iOS 27, Back to One UI and Session logs are the button and rows, no steps; the runtime and the kernel update by themselves while iOS 27's page is open (`OneiosAuto`: a newer release's runtime, then Update the kernel and its activation, the release looked at every 6 h). Same runtime code and kernels as v0.1.33 (`abc62d7cd36e`, `e90fb6a59da6`); runtime `oneios-runtime-0.1.34-arm64.tar.zst`, 46,816,088 bytes, SHA-256 `c0a008dffc86e6efa72639b79964e0d54f6c9e625b5f0d720ba45363fd4d6876`; `oneios-tool-0.1.34-android-arm64`, 18,841,608 bytes, `58bd97df…`. Checked after it: every asset downloaded against its `.sha256`, the tag at `7c42000`, the APK's dex holding `OneiosAuto` and `kernelActivated`. **Not run on a phone** |
| [`v0.1.37`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.37) | 2026-11-27 | `e16ce64` | Published from the build laptop by `scripts/release/release.sh 0.1.37 --skip-tests` (exit 0 on the first run; runtime and apk lanes ok, the tests lane left out as asked). **The Metal plug-in is the 624bab3 one again** (`metal-default-24A446`, CDHashes `28bdbc98…`, `f813548d…`): v0.1.36 shipped the metal2vulkan-rt add-on (`--metal-rt`), whose refusal of a blend into `BGR10_XR` made backboardd abort at every boot (issue #81; userland/metal/rt/README.md). xnuhost's `display=drm` back end waits for each page flip's event instead of giving flips up at the first EBUSY (the black panel; docs/booter.md 2.8). Same kernels as v0.1.36 (`abc62d7cd36e`, `e90fb6a59da6`), same app 0.5.97 (fork `2324b00`). Runtime `oneios-runtime-0.1.37-arm64.tar.zst`, 46,827,576 bytes, SHA-256 `5bdccabf1407c7796a1ad17bf9f6bad0995b703c2f1056a3510bd17dc7bd44f5`. Not booted on a phone yet |
| [`v0.1.38`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.38) | 2026-11-27 | `686ac41` | Published from the build laptop by `scripts/release/release.sh 0.1.38 --metal-rt --skip-tests` (exit 0 on the first run; runtime and apk lanes ok, the tests lane left out as asked). **The Metal plug-in on metal2vulkan-rt again**, with the bridge's fix of issue #81: Apple's extended-range and padded forms held in formats rt blends (`abi::stored`; `BGR10_XR` in `RG11B10Float`, ...; userland/metal/rt/README.md "Issue #81"). Plug-in CDHashes `["b3ed2152314e44f6cead2bc0da0e78e0b632e25c","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]`. Since v0.1.37 also the `display=drm` flip fix. Same kernels and app (0.5.97, fork `2324b00`). Runtime `oneios-runtime-0.1.38-arm64.tar.zst`, 42,661,116 bytes, SHA-256 `f79c4ae1a05c59c6d39bee3c838c87eeb3706f6366c0382bba8d94e7f96a90ba`. Not booted on a phone yet: the proof is backboardd with no `Metal failed to build render pipeline` and SpringBoard (9 of 9) |
| [`v0.1.39`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.39) | 2026-11-27 | `6aca948` | Published from the build laptop by `scripts/release/release.sh 0.1.39 --metal-rt --skip-tests` (exit 0 on the first run; runtime and apk lanes ok, the tests lane left out as asked). **metal2vulkan-rt plug-in + 2026-11-27 fork-survey backports** (`434d41e0`, `3ba33117`, `1700e0ef`, `6aca9481`; S24 Ultra defaults unchanged): deferred-map ACK lost-wakeup fix (`XS_HOST_OPS_ACK`), empty flush skip and redundant timer disarm skip (`YMGPwcca`); speaker mixer-track fallback on dead MMAP streams, `IWifi/default` chip start/restore, `ISupplicant.getInterfaceVersion`, opt-in `wifi=cell`, selector-safe `oneios-net.sh`, treble thermal `case_from` and opt-in `thermal-cap=0`, `corner-radius` / `artwork-subtype` and Galaxy S25 host defaults (`NoNameBuilder`); runtime `kernel/gpuaddon` + `.cdhashes` boot-addon fallback and `sheng-vsync-fixed=1` (`orumanayurpanjayat-ux`); KernelSU `--ro-bind` direct `mount(2)` and Galaxy S26 base profiles/host-table rows (`burugou05-wq`). Plug-in CDHashes `["140df5cf262c96285d41db7a0ae3e69833c56c98","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24A446, capture `59c042c5…`; A56 `["d44c32e9…","d82faed2…","eaefd30e…"]`). Same pinned kernels as v0.1.38 (`abc62d7cd36e`, `e90fb6a59da6`; note `3ba33117` HID `LockKeyDelay=0` is in git and takes effect on the next kernel build) and app 0.5.97 (versionCode 226, fork `2324b00`, SHA-256 `16ecdf9b6596b38303707c5a164e6b36acc1bd728ce3de1463a6c70f77652a2d`). Runtime `oneios-runtime-0.1.39-arm64.tar.zst`, 42,695,621 bytes (58 members, 53 switches), SHA-256 `9d488f865404988784dedf4a6c95d705d3ac080d670312cf6914fb57a476a0d7`; `oneios-tool-0.1.39-android-arm64`, 18,856,456 bytes, SHA-256 `a0b7c89d83ccd39f0df318ec68c160eb7c757e3fc446c51c7f9ef963c05338e1`. Booted on SM-S928B (2026-11-27 22:08, `session-mode=takeover`): reached 9 of 9 on metal2vulkan-rt and speaker mixer-track fallback worked, but `display=drm` in `xnuhost.conf` was dropped by `config.rs` (`display: no helper connected within 10 s`, black panel) |
| [`v0.1.40`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.40) | 2026-11-27 | `53942cc` | Published from the build laptop by `scripts/release/release.sh 0.1.40 --metal-rt --skip-tests` (exit 0; runtime and apk lanes ok, tests lane skipped as asked; host tests `cargo test -p xnuhost --lib` 141 passed, `fmt`, `clippy` clean before tagging). **xnuhost `display=drm` config merge + KMS hz + GPU `display_off` wake fix** (`53942cc8`): `config::Config::finish_with` now merges `display=` (and `display-present=`, and `touch-exclusive=0` in takeover) from `image/xnuhost.conf` / `overlay/userland/xnuhost.conf` so `display=drm` in takeover actually runs the KMS back end instead of waiting 10 s for the skipped `oneios-display` helper; `display::init` passes the KMS mode's refresh rate (`vrefresh`, else `clock / (htotal * vtotal)`) instead of 0; `Policy::display_off` syncs `told` and marks `last_bg_min_ns`, and `frame_start` cancels KGSL `PWR_MIN` on both cold and non-cold wake frames. Same metal2vulkan-rt plug-ins (`["140df5cf262c96285d41db7a0ae3e69833c56c98","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]`, capture `59c042c5…`; A56 `["d44c32e9…","d82faed2…","eaefd30e…"]`), pinned kernels (`abc62d7cd36e`, `e90fb6a59da6`), and app 0.5.97 (versionCode 226, fork `2324b00`, SHA-256 `16ecdf9b6596b38303707c5a164e6b36acc1bd728ce3de1463a6c70f77652a2d`). Runtime `oneios-runtime-0.1.40-arm64.tar.zst`, 42,695,546 bytes (58 members), SHA-256 `bacb82b6aa7c106c2511e3ba35290529dd917c82044f6a875744c4003c6a4a0b`; `oneios-tool-0.1.40-android-arm64`, 18,856,456 bytes, SHA-256 `ecfc36240130221bca1667791ec06b4ad1d8d24f01d7431c570ec75b16d1d27a`. Booted on SM-S928B (2026-11-27 22:39, `session-mode=takeover`, `display=drm`, the 27.2.1 24B156 image): 9 of 9 and the KMS path at 1440x3120@120, but 23-34 frames a second (`display: 10 s: KMS N frames`, N 230-340), host CPU 720-757% of 800 with all clusters at their top clocks, the SoC at 95 C (`thermal: heavy` at +63 s, `trapping` by the case at +223 s), no S Pen (no `pen:` line) and no hardware video decoder (`ONEIOS CODEC: 0 virtio-media device(s)`): the image's `xnuhost.conf` had neither `pen=auto` nor `encoder=auto`, and transitions showed a garbage band in the middle of the screen (fixed in v0.1.41) |
| [`v0.1.41`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.41) | 2026-11-28 | `321445c` | Published from the build laptop by `scripts/release/release.sh 0.1.41 --metal-rt --skip-tests` (exit 0; runtime and apk lanes ok, the tests lane left out as asked; before the tag `cargo test -p xnuhost --lib` 144 passed, `clippy -D warnings` and `fmt` clean, rt unit tests 188 passed). **Fixes of the v0.1.40 takeover boot (2026-11-27 22:39)**: the S24 Ultra host row gives `pen=auto` and `encoder=auto` (`7c70ef93`: the rebuilt 27.2.1 image had neither, so no S Pen and software video decode); metal2vulkan-rt `oneios-dont-care` defaults to 0 (`3c485cb0`: rt splits render passes and reloads what a DONT_CARE store left unwritten, the mid-screen garbage band); `display=drm` triple-buffered mailbox with one copy on its own thread, never a vblank wait on the GPU lane (`321445c2`: 23-34 fps on the 120 Hz panel). Plug-in CDHashes `["0fb51702629b63c370cb61d84d472ac78c3ae725","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]`. Same kernels and app 0.5.97 (versionCode 226, fork `2324b00`, SHA-256 `4172569eaedd49c3791bc0160b590dfcef67335c07509d9a9734a22c344237df`). Runtime `oneios-runtime-0.1.41-arm64.tar.zst`, 42,696,415 bytes, SHA-256 `a55cd50c70006bc4c2d29155e826b20f052162e90f0bf09bdcb96be9e9cdc7e2`; `oneios-tool-0.1.41-android-arm64`, 18,856,456 bytes, SHA-256 `0f15895e9eff35e3e1c84f618296dec4d985fa16a17fbda45a4ccd9217b9d3c1`. Booted on SM-S928B (2026-11-28 01:07, takeover, 24B156): the S Pen found and published (`pen: /dev/input/event10 "sec_e-pen"`, backboardd opened the pen's event service), the decoder up (`ONEIOS CODEC: 1 virtio-media device(s), 1 up`), the display with 3 buffers; then a kernel panic 2 s after the first frame, before SpringBoard: a data abort in `IODataQueue::sendDataAvailableNotification` from the VideoToolbox paravirtualization's `sendToGuest`, our patches 0102/0103 reading past a shared queue's 24-byte header (kernel patch 0110, `51464afb`; needs a new kernel) |
| [`v0.1.42`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.42) | 2026-11-28 | `b8a34f4` | Published from the build laptop by `scripts/release/release.sh 0.1.42 --metal-rt --skip-tests` (exit 0 on the first run; runtime and apk lanes ok, tests lane skipped as asked). **Pinned 0110 kernels + issue #86 runtime Metal boot-addon + OneOS app 0.5.98**: **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-f2fbc658e167` and `xnu-12377.121.6-ios-27.2.1-24B156-83a26f888c4f` (`fb5bc597`, with patch 0110 `51464afb` fixing the `IODataQueue::sendDataAvailableNotification` data abort when `encoder=auto` is active); **Issue #86 fix** (`380f42e2`): the runtime now ships `kernel/gpuaddon` (24A446) and `kernel/24B156/gpuaddon` with their `.cdhashes`, and xnuhost passes the runtime's matching boot-addon Metal plug-in when an older image has no `kernel.kc.gpuaddon`, so a runtime update replaces an older image's seeded plug-in without rebuilding the image. Plug-in CDHashes `["2fe721cc1b79b88c3f582905381ff0bfd596e6d2","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24A446, capture `59c042c5…`; A56 `["d44c32e9…","d82faed2…","eaefd30e…"]`). **App** `OneOS-oneios-0.5.98-debug.apk` (versionName 0.5.98, versionCode 227, fork `oneios` `d71fb35`, 86,634,777 bytes, SHA-256 `66990ac246c297b201dbd2adac508ecf2151acfeac9efe670326bdc5996a58c6`, shared debug key `8b3be966…`; `./gradlew test assembleFullDebug` 0 failures): hourly automatic update checks for runtime, kernel, and OneiOS-signed APK; live pairing/download/prelink progress and elapsed timer during Update the kernel; non-blocking read-only iOS status checks with live streamed preflight steps; one-tap Share logs zip (including best-effort iOS last-boot unified log) and Copy GitHub issue text. Runtime `oneios-runtime-0.1.42-arm64.tar.zst`, 61,601,890 bytes (62 members), SHA-256 `035c278175ab1dd15c62719ec3fd9276f9a290661dd94f2a5beb2079404ddf3d`; `oneios-tool-0.1.42-android-arm64`, 18,856,456 bytes, SHA-256 `aaaacd7cf44009dca0fb13ab259fba4e2b49ee0abd592690ba3bea99cbaf53b5`. Booted on SM-S928B (2026-11-28 02:26, takeover, 24B156, OneOS 0.5.98 / 227): OneOS 0.5.98 staged runtime 0.1.42 cleanly without crashing, and the boot addon loaded (`gpuaddon: /data/runtime/kernel/24B156/gpuaddon: 9517872 bytes, 2 CDHashes trusted`, `oneios-gpu-addon: boot addon: 5 files, 5 written`), making this the first boot where the 24B156 image ran `metal2vulkan-rt`; `backboardd` then aborted three times on `spec=Pb3a8BsovXmw_TaltA3Xhf_Isrc` (`downsample_blur_vert_lph` + `alpha_threshold_lph` blending into `RGB10A8_2P_XR10`, `'b3a8'`, omitted from `abi::stored`), causing `launchd` shutdown at +66.8 s (fixed in v0.1.43) |
| [`v0.1.43`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.43) | 2026-11-28 | `146c080` | Published from the build laptop by `scripts/release/release.sh 0.1.43 --metal-rt --skip-tests` (exit 0 on the first run; runtime and apk lanes ok, tests lane skipped as asked). **Fix of v0.1.42's `backboardd` Metal pipeline abort (`146c0809`)**: `userland/metal/rt/bridge` `abi::stored` now maps `RGB10A8_2P_XR10` (`'b3a8'`) and `RGB10A8_2P_XR10_sRGB` to `RGBA16Float`, and `R16Bfloat`/`RG16Bfloat`/`RGBA16Bfloat` to `R16Float`/`RG16Float`/`RGBA16Float`; `nmb_device_linear_bytes_per_row` reads `pixel_format_info` of the stored format; `nmb_texture_new_on_surface` allows single-plane views (such as NV12 video planes) over 2-plane IOSurfaces. Host-verified on Turnip a750 noop shim: `abi::tests` passed, `m2v-rt-check --pair` 40/40 attachments made for `downsample_blur_vert_lph` + `alpha_threshold_lph` (0 `needs NotImplemented at metadata` refusals across all 301 Metal formats). Rebuilt Metal plug-ins and boot addons (`kernel/gpuaddon`, `kernel/24B156/gpuaddon`), CDHashes `["ca9c258019b603aeb7819c45ea74a1a2417926ba","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24A446, capture `59c042c5…`; A56 `["d44c32e9…","d82faed2…","eaefd30e…"]`). Same pinned 0110 kernels (`f2fbc658e167`, `83a26f888c4f`) and app `OneOS-oneios-0.5.98-debug.apk` (versionName 0.5.98, versionCode 227, fork `d71fb35`, SHA-256 `66990ac246c297b201dbd2adac508ecf2151acfeac9efe670326bdc5996a58c6`). Runtime `oneios-runtime-0.1.43-arm64.tar.zst`, 61,604,165 bytes (62 members), SHA-256 `04e7003101c8c00a6c833541937733e519df615dcf5dcb2d3d18bc4755fa64b5`; `oneios-tool-0.1.43-android-arm64`, 18,856,456 bytes, SHA-256 `92133e997e9ddbf05d06474987af02a95a663af6b992bb2b03f5a2a475aaa05d`. **Not booted on a phone yet** |
| [`v0.1.44`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.44) | 2026-11-28 | `dffbf62` | Published from the build laptop by `TMPDIR=/tmp scripts/release/release.sh 0.1.44 --metal-rt` (exit 0; all three lanes — `runtime`, `apk`, and `tests` — passed; first run failed `tests` only on inherited `TMPDIR` > 108 bytes in `oneios-display` `xhd::tests::test_protocol`). **metal2vulkan-rt GPU stability/glitch fixes + `oneios-encoder` takeover hang fixes (`dffbf625`)**: `userland/metal/rt/bridge` returns 16-byte linear texture alignment (fixes v0.1.43 black screen, phone-verified), excludes depth/stencil `RENDER_TARGET`-only textures from `reached()` (phone-verified), rounds `no_copy` host-memory imports out to 4096-byte page boundaries (phone-verified), clamps `Cubic` samplers to `Linear` (fixes `iconservicesagent` crash loop), and answers `0` for `supportsYCBCRFormats*` and `supportsFloat16BCubicFiltering` (fixes `backboardd` `YCBCR84202P` refusals); rt patch `0009` polls `vkWaitSemaphores` every 100 ms while GPU work is in flight so Turnip surfaces `VK_ERROR_DEVICE_LOST` after KGSL resets instead of hanging iOS forever; rt patch `0010` ports OneiOS's Adreno large-constant blob patches (`0101`/`0102`); `RtSwitches.inc` defaults 8-bit BGRA displays to `TU_DEBUG=sysmem,nocb` to avoid Turnip GMEM tile corruption; `runtime/bridges/camera/spawn.rs` clears xnuhost's blocked `SIGRTMIN..=SIGRTMIN+3` mask before exec; `runtime/bridges/encoder` isolates `warm_up()` from main `OPEN_STEP`. Host-verified: `metal2vulkan-runtime` 188/188, `metal2vulkan` blob 15/15, `adreno-metal-bridge-rt` 2/2, `abi_smoke` 0 failed, `m2v-rt-check --selftest` 0 bad, `runtime` 195/195 + `clippy` + `fmt`, `OneiosScriptTest` green. Rebuilt Metal plug-ins and boot addons (`kernel/gpuaddon`, `kernel/24B156/gpuaddon`), CDHashes `["8498f8446e7cc4922e9e9a4313e8412640d49423","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24A446) and `["b0bff0e7d1b31346e3547e76926edd9448317c69","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24B156; capture `59c042c5…`; A56 `["d44c32e9…","d82faed2…","eaefd30e…"]`). Same pinned 0110 kernels (`f2fbc658e167`, `83a26f888c4f`). **App** `OneOS-oneios-0.5.99-debug.apk` (versionName 0.5.99, versionCode 228, fork `oneios` `f4d2bb7`, 86,634,757 bytes, SHA-256 `02bdbd9d5371a2c716da04d2a38e7f447ebeb03d97ffe11655ce6ed1ae0a144a`): keeps `mediametrics` running by default in `session-mode=takeover` (`TAKEOVER_DEFAULT`) so `oneios-encoder`'s `AMediaCodec` does not block in `libmediametrics`. Runtime `oneios-runtime-0.1.44-arm64.tar.zst`, 61,595,704 bytes (62 members), SHA-256 `d6008bb64f771b5e466d3f51c4a0f23530ca4816fee5b270801597babae0ba5f`; `oneios-tool-0.1.44-android-arm64`, 18,856,456 bytes, SHA-256 `841f9bbd48dab00262f9943193dcbe0caf119759762374cb56f6b584ba5bacba`. **Not booted on a phone yet** |
| [`v0.1.45`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.45) | 2026-11-28 | `2326a71` | Published from the build laptop by `scripts/release/release.sh 0.1.45 --metal-rt --skip-tests` (exit 0; runtime and apk lanes ok, the tests lane left out as asked; before the tag `cargo test -p xnuhost -p oneios-switches --lib` 146 and 3 passed, `onebridges` 121, `fmt` clean, `userland/metal/rt/build.sh check` ok). **The rt plug-in answers `supportsExtendedXR10Formats` false to every process** (`365dd137`: the poster extensions drew XR IOSurfaces in Apple's bytes that backboardd read through rt's substitute formats, the S24 Ultra's glitches in transitions); **no `sheng-vsync-fixed=1` by default** (`ae83a180`: the 60..120 Hz range, 120 Hz for touch and transitions, 60 for light animations); and the work merged since v0.1.44: the fork backports (the virtio-gpu fast lane's watermark only on a retry and raw same-layout scanout copies, YMGPwcca `8be9ec18`; audio xrun coalescing), the 24 MHz guest timebase, takeover binder stubs, YCbCr two-plane textures (rt 0011), encoder barriers, issue #87's A56 gpuaddon order. Plug-in CDHashes `["023eb31ec155a19d08c58fc6c7c21c8490b8eee0","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]`. Kernels as v0.1.42 (0110: `f2fbc658e167`, `83a26f888c4f`). App OneOS 0.5.100 (versionCode 229, fork `d145ce4`, SHA-256 `ec60628408650abfa37753f7913a735ae3eacf499d3b21c262fe9ed14790a425`). Runtime `oneios-runtime-0.1.45-arm64.tar.zst`, 61,631,400 bytes, SHA-256 `9c42b04506b81cc5fe54e3547e407b8749f7b9904662ce700596bd9f512d1c0c`; `oneios-tool-0.1.45-android-arm64`, 18,882,120 bytes, SHA-256 `61016ca5d92f3b59fdc4ed0d3c7b9f8fbba0dd23abcbd3a2b27427bfaaaa619a`. Not booted on a phone yet: the proof is no garbage in page transitions, scrolling at 120 Hz, and lower `thermal: 30 s` host CPU and SoC figures than v0.1.40's |
| [`v0.1.46`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.46) | 2026-11-28 | `b639604` | Built on the build laptop by `TMPDIR=/tmp scripts/release/release.sh 0.1.46 --metal-rt --skip-tests` (runtime and apk lanes ok; tests lane skipped as asked; the publish step hit a transient `api.github.com` error and was completed with `gh release create`/`edit` + SHA-256 verification on the built files). **Latest `metal2vulkan` `89fb42079` (+494 upstream commits) + real Apple XR10 extended-range surfaces (`806ee1cb`, `b6396044`)**: bumps `metal2vulkan-rt` from `6462199fa` to `development` `89fb4207967f7a354d3ae96b9d5f09d3ba852ad4` with patches `0001..0012` rebased and `userland/metal/rt/build.sh` stamping `.oneios-rt-id` so stale worktrees refresh automatically; patch `0012-xr-extended-range-textures.patch` decodes/encodes Apple `BGR10_XR`, `BGRA10_XR`, `RGB10A8_2P_XR10` and `_sRGB` twins on the GPU into `RGBA16Float` images and restores `supportsExtendedXR10Formats=1` (replaces v0.1.45's `false` stopgap). Host-tested before tagging: `metal2vulkan-runtime` 214/214, `abi_smoke` on `/usr/lib/libvulkan_intel.so` 0 failed (incl. YCbCr, encoder barriers, `BGR10_XR` decode/encode, `BGRA10_XR` `replaceRegion`/`getBytes`), `m2v-rt-check --selftest` 0 bad, `adreno-metal-bridge-rt` 2/2. Plug-in CDHashes `["ba8c88f9c1d36eca57472d57b1873834afeb967b","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24A446) and `["a58d6363298fef3728131d20502d37fe1fdcc25f","cf06a22926f084b20f8d1e1d821124c2ad8cfa27"]` (24B156; capture `59c042c5…`; A56 `["b96d2e68…","c45684b1…","eaefd30e…"]`). Same pinned 0110 kernels (`f2fbc658e167`, `83a26f888c4f`) and OneOS app 0.5.100 (versionCode 229, fork `d145ce4`, fixes issue #86 kernel update loop, SHA-256 `ec60628408650abfa37753f7913a735ae3eacf499d3b21c262fe9ed14790a425`). Runtime `oneios-runtime-0.1.46-arm64.tar.zst`, 62,057,540 bytes (62 members), SHA-256 `1ba565e63a6478f0d4fb0319d6bba97e041f5f69a1a8f59f12cceb48de829c5`; `oneios-tool-0.1.46-android-arm64`, 18,882,120 bytes, SHA-256 `ced98d4c125e63ce1972b530e585f0286b54ef40fc0c340838c4ecd8afd14d7d`. **Booted on SM-S928B (2026-11-28, `session-mode=takeover`, `display=drm`, iOS 27.2.1 `24B156`, pinned 0110 `kernel.kc` `0daa7ea98c78`, OneOS 0.5.100 `versionCode 229`):** runtime `24B156` Metal boot addon (`9655440` bytes, 2 CDHashes trusted, `a58d6363…`) loaded cleanly into `backboardd` and `SpringBoard` (`error 0`, 0 crashes, 0 panics, 0 `xnuhost E` lines); `display: KMS 1440x3120@120 (3 buffers)`, `refresh range 60..120 Hz`, `KMS 385 frames by page flip` in 10 s (`0 copies waited`, `0 flips later than 34 ms`, 6/6 gestures with frames); takeover encoder binder stubs (`package_native=stubbed`, `ISehCodecSolution=stubbed`, HEVC Main10/P010 warm-up 311 ms, `ONEIOS CODEC` H264/HEVC/VP90/AV01); S Pen attached to `backboardd`; audio speaker latency 12 ms; haptics `Actuator: I/O started`; `thermal: 30 s` host CPU 726% of 800, SoC 95.7 C, case 42.6 C |
| [`v0.1.47`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.47) | 2026-11-28 | `e05bb49` | Published from the build laptop by `TMPDIR=/tmp scripts/release/release.sh 0.1.47 --metal-rt --skip-tests` (exit 0; runtime and apk lanes ok, tests lane skipped as asked). **4-track mega update (Display/LTPO VRR, Metal/Icons/Clock, Camera/Watchdogs/Jetsam, AirDrop/AWDL)** (`83c9f5e7`, `d0311682`, `9c872361`, `19713f13`, `adab3033`, `e05bb490`): restored `sheng-vsync-fixed=1` default above 60 Hz, Samsung LTPO VRR/LFD integration, DRM flip tagging and `DrmQueue` generation ordering; `metal2vulkan-rt` patches `0011..0016` (YCbCr/XR10 view fixes, default `TU_DEBUG=nocb`, dynamic `StorageTextureFormat` compute variants, 1D render targets, `undef`/`poison` phi port, SpringBoard pre-existing animation `DisplayLinks.inc`, missing camera/device selectors, Turnip build-id shader priming); Camera `IOSurfaceIsInUse()` pool protection & fast scaler packed into `kernel/gpuaddon` & `kernel/24B156/gpuaddon` alongside Metal; portable C11 AWDL core + guest `awdl0` + Wonder 1.5 bridge + BLE dup-bypass. **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-4110074d690d` and `xnu-12377.121.6-ios-27.2.1-24B156-f7207e93c9cf` (on-device prelink `5f1f63f8…`, 0 failures, `stubs: 666 good, 0 bad`). Same app `OneOS-oneios-0.5.100-debug.apk` (versionCode 229, fork `d145ce4`). Runtime `oneios-runtime-0.1.47-arm64.tar.zst`, 62,311,733 bytes, SHA-256 `99893215046cf56b549d95d01e1016526352c670848b6e0dc132879dc8e3a133`; `oneios-tool-0.1.47-android-arm64`, 18,915,880 bytes, SHA-256 `30e7bfe513c532a2b4fe30375db44246d4d076a17cdfbb1b5c9a218d0564f349`. **Booted on SM-S928B (2026-11-28, `session-mode=takeover`, `display=drm`, 24B156, `kernel.kc` `5f1f63f8…`):** reached Lock Screen; Metal+Camera boot addon (`9694472` bytes, 3 CDHashes trusted) mounted both `stage 5 status 0`, `TU_DEBUG=nocb dont_care=0`, `SpringBoard pre-existing animation link at the panel's rate`, `panel VRR: 120 Hz (hardware LTPO LFD active)`, `refresh range 120..120 Hz (fixed)`, `ONEIOS AWDL: available via Wonder (channels mask 0x7)`, 0 `no device answer`, 0 `StorageTextureFormat`, 0 `TextureType`, 0 `CollectionsPoster` watchdogs, 0 `encode-fail`. **Regression caught live:** `complete_on_post=0` hit a missing `&& !inFlight` guard in `DroidVMVirtioGpuDisplay.cpp`'s `IOLockSleep`, deadlocking `IOMFB::swap_wait_gated` for 5 s per frame (`retired -> flush 8589 ms`, freezing touch and power key); `wifip2pd` also rejected XPC on `kern.hv_vmm_present=1` and hit a sandbox denial on `IO80211Interface` (all three fixed in v0.1.48) |
| [`v0.1.48`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.48) | 2026-11-28 | `98977e9` | Published from the build laptop by `TMPDIR=/tmp scripts/release/release.sh 0.1.48 --metal-rt --skip-tests` (exit 0; runtime and apk lanes ok, tests lane skipped as asked; Metal/Camera/A56 plug-ins from `out/release-cache`). **Fixes all 3 live v0.1.47 boot findings (`98977e93`)**: adds `&& !inFlight` to `DroidVMVirtioGpuDisplay.cpp`'s `IOLockSleep` in `staged/display.rs` (eliminates 5 s `IOMFB::swap_wait_gated` deadlock with `complete_on_post=0`); adds `wifip2pd` to `owner-hide-vmm` when Wi-Fi is up (`bridges.rs`, stops `wifip2pd` rejecting AirDrop XPC as a VM); grants `NativeSandboxGrantProcess = "wifid,wifip2pd"` on `IO80211Interface` (`OneiOSWifi.cpp`). **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-5b102454e54b` and `xnu-12377.121.6-ios-27.2.1-24B156-d98e1d96a4a9` (on-device prelink `87e39f07…`, 0 failures, `stubs: 666 good, 0 bad`). Same app `OneOS-oneios-0.5.100-debug.apk` (versionCode 229, fork `d145ce4`). Runtime `oneios-runtime-0.1.48-arm64.tar.zst`, 62,296,335 bytes, SHA-256 `1d206f32367ecf8b259a16c97637a49bda61d93e272c99490cead1c0443b9430`; `oneios-tool-0.1.48-android-arm64`, 18,915,912 bytes, SHA-256 `22da80270af563a665c5283f4e9c9d270443b7c56a6d350fec5405e16e2ceb2a`. **Booted on SM-S928B (2026-11-28, `session-mode=takeover`, `display=drm`, 24B156, `kernel.kc` `87e39f07…`, OneOS 0.5.100):** 0 panics, 0 `xnuhost E` lines, 0 `IOMFB::swap_wait_gated` timeouts; `complete_on_post=0 (wait for host copy)`, `refresh range 120..120 Hz (fixed)`, `panel VRR: 120 Hz (hardware LTPO LFD active)`; `KMS 291 frames by page flip` in 10 s (`0 copies waited`, `0 flips later than 50 ms`), `retired -> the guest's flush` **3.1 ms p50** (down from 100.7 ms in v0.1.46 and 8589 ms in v0.1.47), `the helper's answer` **2.6 ms p50**, `touch -> next flush` **12.6 ms p50** (53 touches); Metal+Camera boot addon (`9694472` bytes, 3 CDHashes trusted) mounted `stage 5 status 0`; `ONEIOS AWDL: available via Wonder (channels mask 0x7)`, `wifip2pd` saw `kern.hv_vmm_present -> 0` via `owner-hide-vmm` and succeeded on `sets 566 -> 0` |
| [`v0.1.49`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.49) | 2026-11-28 | `fe85b69` | Published from the build laptop (`fe85b695`: `0018-render-word-bound-buffers.patch`, the Wonder monitor interface named `wonder0`, 64 B `DisplayPipeStrideRequirements`/`DisplayPipePlaneBaseAlignment` in `OneiOSDisplay.cpp`). **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-5b102454e54b` (`5c5f3748…`) and `xnu-12377.121.6-ios-27.2.1-24B156-d98e1d96a4a9` (same build id as v0.1.48, new `xnu.macho` `37590de2…`). Same app `OneOS-oneios-0.5.100-debug.apk` (versionCode 229). Runtime `oneios-runtime-0.1.49-arm64.tar.zst`, 62,329,137 bytes, SHA-256 `362540f86fd63a072a2d83856d3569dbace76ee97222e1902dc4be4dbfef7e91`; `oneios-tool-0.1.49-android-arm64`, 18,926,280 bytes. **Booted on SM-S928B (2026-11-29, `R5CX315X6FT`, `session-mode=takeover`, `display=drm`, 24B156, OneOS 0.5.100), by the steps of [phone-staging-flow.md](phone-staging-flow.md):** on-phone prelink in 7 s (`stubs: 666 good, 0 bad`, audit 0 failures), `kernel.kc` `ccf43c95…`, `kernel.kc.hashes` `d7fcff70…`; `finish kernel` again left `manifest.json`'s `kernel.kc.hashes` entry old (`image-check` refused, `status` said `ready 1`), synced with `phone manifest DIR --stage` (fault open in the fork's `manifest_rekernel`). Boot: kernel +4.1 s, backboardd +42.8 s, first frame +62.4 s, SpringBoard +65.1 s, `guest ready` +77.5 s; 0 panics, 0 `xnuhost E` lines, 0 jetsam kills, one `chronod` exception (`type=0xa`); no Android panic, `dmesg` clean. `awdl: Wonder wiphy 0 (wonder) available` and `ONEIOS AWDL: awdl0 created (MTU 1420)`, then `AWDL: awdl0: set 293 not handled`. `DisplayPipeStrideRequirements` and `DisplayPipePlaneBaseAlignment` published on the display service (0 `not found`); `BufferOffsetAlignment`, `StorageTextureNumericType` and `PrimeShaders` 0 in `xnuhost.log`'s guest lines. Metal+Camera addon from the runtime (`9704200` bytes, 3 CDHashes) `stage 5 status 0`; `refresh range 120..120 Hz (fixed)`, `panel VRR: 120 Hz`, `complete_on_post=0`; `KMS 41 frames by page flip, 0 copies waited, 0 flips later than 50 ms`. `oneios-gpu-text` `GM` rows for backboardd (`p 4/430M u 710M`) and cameracaptured; no `RP` row and no `tuc` line yet. Frame windows after the Lock Screen: `retired -> the guest's flush` 4.2/5.2/12.6 ms p50 (one start-up window 8589.9 ms p50, 20955.9 ms max), `touch -> next flush` 117.4, 16.8 and 25.2 ms p50 (12, 3 and 15 touches; one 2446.5 ms max), 20-23 frames/s while used. Host blobs grew 1 → 401 (1772 MiB) in 2.5 min, later windows near level (made +40/unref'd +42, +78/+61), refused 0; iOS's free RAM 2844 → 1906 MiB. **Not checked:** `phone pull-log` beside the session found no entry of this boot (the store's newest checkpoint is of 2026-11-25), so the `ioslog` counts wait for a pull after the return. Logs: `out/session-logs/2026-11-29/` (git-ignored) |


| [`v0.1.56`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.56) | 2026-12-03 | `fa5851b1` | Published from the build laptop by `scripts/release/release.sh 0.1.56 --skip-tests --metal-rt` (exit 0; the runtime and apk lanes ok, the tests lane skipped as asked; the auto-changelog's `PREV_TAG` fix in `fa5851b1` — the notes' "last tag" is the newest `v*` tag on origin, not the fork tags `v1.0.0`/`v0.1.65` that `git fetch <fork>` pulls in, which made the first publish attempt's 197 KB body over GitHub's limit). **S24 Ultra batch-11/12 fixes** (the changelog in the release notes marks each item phone-booted vs host-tested): 120 Hz dual-SSPP/atomic KMS (`ff463128`, `1b794740`, `6ff8d7e8`), the 3-tier One UI GPU/CPU clock ladder (drm2kgsl 0015), Turnip 64 B descriptor alignment, 0 RP splits and the `WAIT_FOR_IDLE` revert (`805cfe7e`), rt patches 0030–0032, AWDL/AirDrop NAT+TSF and Wonder 1.6 MCC, the dyld `__DATA_CONST` unnest fix, Camera `err=-12783` fix, Safari low-latency decode and the AirPlay streaming encoder, and the return path's quiesce (`f850c2e1`). Two unrunnable `180aad25` pieces (the A750 SYSMEM mesa pair and the unbuilt `parse_full` idle-cap) were reverted with a TODO to re-land (docs/TODO.md) — the runtime keeps the 40-patch mesa set of Batch 9. Kernels the same as v0.1.55 (`f0de0d88fa28`, `7a5d4b40cdfd`). Metal plug-in metal2vulkan-rt, CDHashes `["648c3e2bee57b7ab544e15e86ae475de246e0b9f","f1b03b3319af4495b412ab4675ca1ecd0994ba83"]`, capture `809e72c1…`; A56 plug-ins `["04ee8c70…","2935e98f…","bb98aca8…"]`. Runtime `oneios-runtime-0.1.56-arm64.tar.zst`, 63,300,303 bytes (66 members), SHA-256 `8e446e0cdd467aac7f82f2b85fbdbc816ab6037f31a58a57f4663941474cd906`; `oneios-tool-0.1.56-android-arm64`, 19,942,232 bytes. App `OneOS-oneios-0.5.104-debug.apk` (versionName 0.5.104, versionCode 233, fork `oneios` head [`078f582`](https://github.com/akshaynexus/OneOS/commit/078f582fe000e0bcfe0b72c5406ddea3d68a0248), SHA-256 `226186d5316acb4700420f5a0d890e5fad1c8c06dbfc377f8c7abe16d3d7c418`). **Not booted on a phone as a release yet** (parts phone-booted in the S24 Ultra batches, the newest host-tested only) |
| [`v0.1.62`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.62) | 2026-12-07 | `54394e91` | Published from the build laptop by `scripts/release/release.sh 0.1.62` (exit 0; all three lanes — `runtime`, `apk`, and `tests` — passed; first attempt failed `tests` only on a Clippy `octal_escapes` lint in `onecamera` tests, fixed in `54394e91`). **S25 Ultra (SM8750 / Android 17) fixes, 4-layer flashlight/Control Center hang fix, new hosted kernels with PRs #135–#137, and paired OneOS 0.5.143 APK**: `drm2kgsl` 0015 `ENODEV` disable for Adreno 830 `L3_PWR_CONSTRAINT` storm (#121), Android 17 `OneiOSDisplay.java` `DisplayControl` fallback (#119/#121), `oneios-fault-around=8` for `galaxy-s25-ultra` only (S24 Ultra untouched), 4-layer camera/flashlight stuck-ON & `lifecycle_lock` deadlock fix (`drivers/camera`, `userland/camera` capture plug-in `1656a254…`, `oneios-camera` physical sub-cameras + sysfs failsafe, `oneios_return.sh` torch sweep), Android 17 audio/BT/Wonder 1.6+ AWDL backports (`emiliauh/OneiOS`), opt-in `0129` container fix (`oneios-container-fix=0`), PRs #135–#137 + `01d2e69d` (Apple ID/activation/location shims, production-fuse DT, AKS selectors, `0127` Data VFS protection), and runtime-bundled `lib/kb/` + `scripts/oneios_{switch,return}.sh`. **Kernels** `xnu-12377.121.6-ios-27.0.1-24A446-c8f4f683cafd` and `xnu-12377.121.6-ios-27.2.1-24B156-21578d7331e6` (`639739d1`, 213 patches, 0 source corecrypto symbols, `666/666` stubs good, 0 prelink audit failures). Runtime `oneios-runtime-0.1.62-arm64.tar.zst`, 64,480,649 bytes (91 members, `metal2vulkan-rt` + A56 GPU plug-ins), SHA-256 `664d6551c9edf67f9259747c241cb97abc29afa58c68240a368dc30e32e92697`; `oneios-tool-0.1.62-android-arm64`, 22,038,376 bytes, SHA-256 `32e649418c773cb3d57a0a8cceb7f01a9ce20a65e8937e4052c7b6a95cb03521`. App `OneOS-oneios-0.5.143-debug.apk` (versionName 0.5.143, versionCode 272, fork `oneios` [`56b15873`](https://github.com/akshaynexus/OneOS/commit/56b15873bf58d317677e292f4db76f86069ecbd2), merged upstream OneOS `0.5.62`, signer `8b3be966…`), 86,397,899 bytes, SHA-256 `9dc7d72d004bd7e9c7f78ba76abf7edec5df59d6793dcc8d05f4067c2424d6bb`. **Host-tested and prelink-audited only (not yet phone-booted)** |
| [`v0.1.63`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.63) | 2026-12-07 | `0f1341a9` | Published from the build laptop by `scripts/release/release.sh 0.1.63` (exit 0 on the first run; all three lanes — `runtime`, `apk`, and `tests` — passed; plug-ins reused from `out/release-cache`). **Galaxy S26 defaults + automatic Treble haptics default for unsupported phones (`0f1341a9`)**: `galaxy-s26` (`m1q` / SM8850) defaults `width=1179`, `height=2556`, `scale=3`, `hz=120`, `artwork-subtype=2556`, `corner-radius=39`, `session-mode=takeover`, `display-ack=send`, `cpu-pin=1`, `brightness-hold-off=1`, `memory-class=auto`, `ram-session-reserve=2048M`, `task-trim-idle=20`, `hw-backend-haptics=treble`, `wifi-cell-if-no-wifi=1`, `cell-iradio=1` (with those 6 keys newly wired into `xnuhost`'s device-default layer); verified native `sec_vibrator_inputff` rows (`galaxy-s24-ultra`, `galaxy-s25-ultra`, `galaxy-s25`, `galaxy-s26-ultra`) stay unchanged on evdev while unverified rows (`galaxy-s26-exynos`, `galaxy-s25-plus`, `galaxy-s23`) and all unknown Android phones (`facts.props == true`, `host-device != none`) default haptics to `hw-backend-haptics=treble` + `hw-backend-fallback=1` in both `xnuhost` and `bridgectl` unless `hw-backend` / `hw-backend-haptics` is set explicitly. Same pinned `v0.1.62` hosted kernels (`c8f4f683cafd`, `21578d7331e6`) and app `OneOS-oneios-0.5.143-debug.apk` (versionCode 272, fork [`56b15873`](https://github.com/akshaynexus/OneOS/commit/56b15873bf58d317677e292f4db76f86069ecbd2), SHA-256 `9dc7d72d004bd7e9c7f78ba76abf7edec5df59d6793dcc8d05f4067c2424d6bb`). Runtime `oneios-runtime-0.1.63-arm64.tar.zst`, 64,507,129 bytes, SHA-256 `c31fd06b86b54ce1800ad5d5fe1c8837d55c3749eebb0d7c55261c735b6c69c6`; `oneios-tool-0.1.63-android-arm64`, 22,043,080 bytes, SHA-256 `2fe5b11688ca28dcec1381ba6c0cf9880fad43d49540cdccacb2b5fe6b5d101f`. **Host-tested only (not yet phone-booted)** |
| [`v0.1.64`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.64) | 2026-12-07 | `f4103ee8` | Published from the build laptop by `scripts/release/release.sh 0.1.64 --skip-tests` (exit 0; `runtime` and `apk` lanes passed; plug-ins reused from `out/release-cache`; targeted unit tests and invariants run before commit). **Fix `Setup.app` `"Unable to Activate"` regression (#109) + default all supported iOS 27 devices to latest iOS 27.2.1 (`24B156`)** ([`f4103ee8`](https://github.com/akshaynexus/OneiOS/commit/f4103ee886115049ae1b433bfb5a06190af6a25d), fork [`f1c0f7e7`](https://github.com/akshaynexus/OneOS/commit/f1c0f7e7529663bb9776e6c61b98b13832922f67)): reverted `identity-production-fuses` default back to `0` (`false`, opt-in) in `xnuhost`, `xnuloader`, and `oneios-switches` so `mobileactivationd` natively hactivates without requiring `liboneios-activation.dylib` in the release `gpuaddon` (no kernel rebuild needed); updated OneOS `OneiosImageChoice`, `devices.rs`/`devices.json` (and non-S24U device notes), and `oneios-serve` `stage_profile()` to recommend and default to iOS `27.2.1` (`24B156`) across all supported iOS 27 devices (Galaxy A56 stays on iOS `16.5` `20F66`). Same pinned `v0.1.62` hosted kernels (`c8f4f683cafd`, `21578d7331e6`). Runtime `oneios-runtime-0.1.64-arm64.tar.zst`, 64,499,690 bytes, SHA-256 `5505718abc7c3364e599723a1e5069261d7b9c2c089c71ba651508390e58fcca`; `oneios-tool-0.1.64-android-arm64`, 22,043,816 bytes, SHA-256 `2e0e0428077036320e31299b0ed93428982319deefce96ee6397246fa46d8775`; app `OneOS-oneios-0.5.144-debug.apk` (versionName 0.5.144, versionCode 273, fork [`f1c0f7e7`](https://github.com/akshaynexus/OneOS/commit/f1c0f7e7529663bb9776e6c61b98b13832922f67), signer `8b3be966…`), 86,397,843 bytes, SHA-256 `80f2f93a41c10026937914a4ae741c4875c14f3607d570397885aa4a8cf08beb`. **Host-tested only (not yet phone-booted)** |
| [`v0.1.65`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.65) | 2026-12-08 | `791aab2e` | Published from the build laptop by `scripts/release/release.sh 0.1.65 --runtime-only` (`runtime` and `tests` lanes passed; the script's last tag check stopped on a stale local `v0.1.65` tag (`f2d6bf5f`) after publishing; the assets' digests and the remote tag at `791aab2e` were checked by hand). **S25 Ultra heat ([#121](https://github.com/akshaynexus/OneiOS/issues/121), [PR #142](https://github.com/akshaynexus/OneiOS/pull/142))**: the `galaxy-s25-ultra` row's `width=880 height=1912 scale=2 hz=60` (DriftCore647), `gpu-level=deadline`, `ONEIOS_THERMAL_SKIN=39,42,44,46,47`, `thermal-cap-uclamp-max=320` ([`b8ba067e`](https://github.com/akshaynexus/OneiOS/commit/b8ba067e7a34337906ff7f0273c4047ca157e7cf)); new `clocks-top=hardware\|oneui` (the S25 Ultra: `oneui`, the switch keeps One UI's CPU caps) and `BKNoWatchdogs` in mobile's `.GlobalPreferences` against the poster scene-create kill loop ([`c1f26051`](https://github.com/akshaynexus/OneiOS/commit/c1f26051204537c2531049367ea3022fdefed0fb)). S24 Ultra defaults unchanged; same kernels as `v0.1.62`. No APK (OneOS `0.5.144` from `v0.1.64` stays current). Runtime `oneios-runtime-0.1.65-arm64.tar.zst`, 64,486,374 bytes, SHA-256 `c07e64ac4f5f71c76a17f5058c3476d3f809fbf0bc34159fb053751a98bb4f8e`; `oneios-tool-0.1.65-android-arm64`, 22,044,200 bytes, SHA-256 `5d7084fe347ac9a73c97380a8fd92a42a4c65361dd097d90f3b944a9c6b134f8`. **Host-tested only (not yet phone-booted)** |
| [`v0.1.66`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.66) | 2026-12-08 | `4d28a913` | Published from the build laptop by `scripts/release/release.sh 0.1.66 --runtime-only` (exit 0; `runtime` and `tests` lanes passed). **New kernels** (both lines of `kernel/release-kernel.txt`, built from main `4a395318`: `24A446` [`ecf0102bbee5`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.0.1-24A446-ecf0102bbee5), `24B156` [`7822f14e94f2`](https://github.com/akshaynexus/OneiOS/releases/tag/kernel-xnu-12377.121.6-ios-27.2.1-24B156-7822f14e94f2); audits 0 failures, stubs 666 good / 0 bad) with hosted **`0130`, a 4096-byte boot-args line** (4x Apple's 1024; xnuhost finds `_oneios_boot_line_length` in the collection and keeps the 1024-byte layout for an older kernel), and on the **S25 Ultra `com.apple.biomed` and `com.apple.modelcatalogd` off** ([PR #144](https://github.com/akshaynexus/OneiOS/pull/144), [`e3978fb6`](https://github.com/akshaynexus/OneiOS/commit/e3978fb6c72774ae84921ba7ff4887f473a0eaa8), pin [`4d28a913`](https://github.com/akshaynexus/OneiOS/commit/4d28a91373a43d3ff96e3711978658f40a6ed356)). The S24 Ultra row is unchanged; its line stays under 1024 bytes. No APK (OneOS `0.5.144` stays current); the phone's Update the kernel is needed for the new kernel. Runtime `oneios-runtime-0.1.66-arm64.tar.zst`, 64,480,954 bytes, SHA-256 `80672d477d1768557eb0b3a4b7f448664f92cf2a263c569d075fa0a8edd95444`; `oneios-tool-0.1.66-android-arm64`, 22,044,200 bytes, SHA-256 `aa58b12660357e44fb02b1352af456877e2f5cdfc77d1f369b47a14dd44ba5d0` (GitHub digests checked). **Host-tested / prelink-audited only (not phone-booted)** |
| [`v0.1.67`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.67) | 2026-12-08 | `64a58970` | Published from the build laptop by `scripts/release/release.sh 0.1.67 --runtime-only` (exit 0; `runtime` and `tests` lanes passed; plug-ins reused from `out/release-cache`). **S25 Ultra `@3x` status-bar scaling fix, Display resolution/Hz Switches UI pickers, One UI flashlight fix, and hosted-mode switch fix**: replaced `galaxy-s25-ultra`'s `880x1912 @2x` mismatch (which paired `@2x` scale against `@3x` subtype `2868`) with `1179x2556 @3x`, `artwork-subtype=2556`, `corner-radius=19`, `hz=60` and added `display-resolution=auto\|balanced\|native` and `display-hz=auto\|60\|120` directly in **OneOS → Switches → Display** ([`64a58970`](https://github.com/akshaynexus/OneiOS/commit/64a589702e2b0e4a3666f922395794de8f1df274), [#121](https://github.com/akshaynexus/OneiOS/issues/121), [#119](https://github.com/akshaynexus/OneiOS/issues/119)); preserved One UI's flash LED brightness across return so One UI flashlight keeps working (`oneios_switch.sh`, `oneios_return.sh`, `backend_hal.rs`) and passed `--set session-mode=hosted` from `oneios_switch.sh` when the takeover toggle is off so hosted-mode switches no longer fail with `exit 2` ([PR #145](https://github.com/akshaynexus/OneiOS/pull/145), [`334e4625`](https://github.com/akshaynexus/OneiOS/commit/334e46253b8b5cc7942ac1e34f2dd2b2ca16031c), [#134](https://github.com/akshaynexus/OneiOS/issues/134)). S24 Ultra defaults unchanged; same `v0.1.66` hosted `0130` kernels (`ecf0102bbee5`, `7822f14e94f2`) and OneOS `0.5.144` APK (renders the new Switches UI entries dynamically). Runtime `oneios-runtime-0.1.67-arm64.tar.zst`, 64,497,028 bytes (91 members), SHA-256 `fd552cc90318a16feb35b57a6a6a59363721cdde6e4b855d7188825ae42d207e`; `oneios-tool-0.1.67-android-arm64`, 22,044,776 bytes, SHA-256 `d34547d054a3bd3580e6914a10561ed7e4fd27f2b8aa74245461dc2b7d4dd081`. **Host-tested only (not yet phone-booted)** |
| [`v0.1.80`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.80) | 2026-12-11 | `3261e4fb` | Published from the build laptop by `scripts/release/release.sh 0.1.80 --skip-tests` (exit 0; `runtime`, `apk`, and `kit` lanes passed). **USB/ADB switch + return fix** ([PR #240](https://github.com/akshaynexus/OneiOS/pull/240), [`3261e4fb`](https://github.com/akshaynexus/OneiOS/commit/3261e4fb)): USB gadget repairs on by default (with `$STAGE/usb-repair.off` / `ONEIOS_USB_REPAIR=0` opt-out); unplugged switch -> plug-into-PC-later binds UDC (incl. USB-C PD `ac/online`), falls through to `none` -> config re-arm; return `usb_rearm` runs plugged and unplugged with `UsbService` wait, saved-config fallback, clean `adbd` cycle + UDC bind, honoring debugging-off (50/50 `usb.sh` checks, PR CI 7/7 green). Same `v0.1.79` kernels (`24B156-529782de4370` / `24A446-0fe44627f0ba`) and OneOS `0.5.163` APK (vc 292). Runtime `oneios-runtime-0.1.80-arm64.tar.zst`, 65,126,375 bytes, SHA-256 `df7b5c22d48c466a315fb4af6b815b86c765e32aa91f56a539b064d08af2cf0e`; `oneios-tool-0.1.80-android-arm64`, 23,076,064 bytes, SHA-256 `c7bf49e52016872e76ae8841d19eaee5dc5e70693bce80e9b34f697f0d0fa22c`; companion [`sapd-kit-0.1.80`](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.80), 1,313,352 bytes, SHA-256 `24568718a19789aa1938bc52f128b7b998c506473e48c0b818ad5012f8446c48`. **Host-tested only (not yet phone-booted)** |
| [`v0.1.81`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.81) | 2026-12-12 | `5740ac3f` | Published from the build laptop by `scripts/release/release.sh 0.1.81 --skip-tests` (exit 0 on the second run; `runtime`, `apk` and `kit` lanes passed). The first run failed only in its apk lane, on the new tracker-key check itself (`grep -q` + SIGPIPE under pipefail, fixed in [`5740ac3f`](https://github.com/akshaynexus/OneiOS/commit/5740ac3f21ad388db349af6a29041d20e2e0a472)); nothing was published. **Reports and telemetry reach the iOSOnAnd tracker**: every APK up to v0.1.80 was built without the tracker key and offered only Copy & open GitHub (0 reports on the tracker); this APK carries the `report:write` key (checked in the release APK's dex), and the release script refuses a keyless APK on the owner's release machines ([`0c141b04`](https://github.com/akshaynexus/OneiOS/commit/0c141b04), [`3e0e4ec5`](https://github.com/akshaynexus/OneiOS/commit/3e0e4ec5)). **App** OneOS 0.5.164 (versionCode 293, fork [`e250e336`](https://github.com/akshaynexus/OneOS/commit/e250e336)): opt-in session performance telemetry (off by default; FPS, temperatures, battery drain and fault counts of each finished session from `oneios-tool serve report-attest`, to `POST /api/telemetry`, no text or logs), Send performance telemetry now, and a note when a build has no tracker key. Tracker side deployed the same day (iOSOnAnd `31672b6`: `/api/telemetry`, `/api/telemetry/stats`, the /reports dashboard). **Runtime** since v0.1.80: DRM motion bypass counts changed tiles ([PR #242](https://github.com/akshaynexus/OneiOS/pull/242)), the iOS 16.5 image reuses OneOS's cached 24A446 kernel ([PR #249](https://github.com/akshaynexus/OneiOS/pull/249)), maintainer build-host docs ([PR #250](https://github.com/akshaynexus/OneiOS/pull/250)). Same kernels as v0.1.80 (`24B156-529782de4370`, `24A446-0fe44627f0ba`). Runtime `oneios-runtime-0.1.81-arm64.tar.zst`, 65,125,714 bytes, SHA-256 `f8b896ffe39eb95f097f3586edb9b6ec0f26bfbd5b34fcb96603c5d0df5b1cec`; `oneios-tool-0.1.81-android-arm64`, 23,076,256 bytes, `b3526b9b…`. APK `OneOS-oneios-0.5.164-debug.apk`, 87,236,055 bytes, `25e580ee…`, the shared debug key. SAPD kit [`sapd-kit-0.1.81`](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.81) (pre-release), 1,313,340 bytes, `086a3c2a…`. Checked after publishing: the runtime and APK downloaded from the release against their `.sha256`, the tracker key in the downloaded APK, both tags at `5740ac3f`, v0.1.81 is `releases/latest`. Host-tested and built only: not staged or booted on a phone |
| [`v0.1.79`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.79) | 2026-12-11 | `a742c1e9` | Published from the build laptop by `scripts/release/release.sh 0.1.79 --skip-tests` (exit 0; `runtime`, `apk`, and `kit` lanes passed). **Parallel DRM tile hashing + active-motion bypass, `24B156` `gpsd` crash-loop suppression on S24/S25 Ultra, and FairPlay relay Protobox fix** ([PR #241](https://github.com/akshaynexus/OneiOS/pull/241), [`1e0831cc`](https://github.com/akshaynexus/OneiOS/commit/1e0831cc)): `blob_tile_hashes()` fanned across 4 persistent copy-pool threads with bit-for-bit identical output plus adaptive bypass (next 24 frames go straight to parallel copy when `>= 50%` of pixels change at `< 40 ms` cadence); reversible `com.apple.gpsd` suppression extended to matched `SM-S928*`/`SM-S938*` on `24B156`; relay served through Protobox-allowed `FairPlayIOKitUserClient`. **Rebuilt kernels** `24B156` (`529782de4370`) and `24A446` (`0fe44627f0ba`) ([`a742c1e9`](https://github.com/akshaynexus/OneiOS/commit/a742c1e9)). Same OneOS `0.5.163` APK (vc 292). Runtime `oneios-runtime-0.1.79-arm64.tar.zst`, 65,125,482 bytes, SHA-256 `702c6496aeece3dc3cdf48f5d97a1d9e9e41726927432fcdf4c89b13968fa897`; `oneios-tool-0.1.79-android-arm64`, 23,076,064 bytes, SHA-256 `590e148ad4fabaea01a28efdb14cd0daf665e264d7cc789ce2059326d578ef41`; companion [`sapd-kit-0.1.79`](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.79), 1,313,375 bytes, SHA-256 `8930fea3344fb71f3be0f94662f084f79d9ae8723645ee5bd86e5d47dfc11ed2`. **Host-tested and prelink-audited only (not yet phone-booted)** |
| [`v0.1.68`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.68) | 2026-12-08 | `1507a7f9` | Published from the build laptop by `scripts/release/release.sh 0.1.68 --runtime-only` (exit 0; `runtime` and `tests` lanes passed; plug-ins reused from `out/release-cache`). **Galaxy S26 (SM-S942U1 / `m1q` SM8850) 120 Hz thermal & daemon defaults + `boot-args-add` 4096-byte cap fix** ([`1507a7f9`](https://github.com/akshaynexus/OneiOS/commit/1507a7f9367fb837c9aa274ac22307eb1d6de169)): updated `galaxy-s26` to `gpu-level=deadline`, `gpu-anim-hold-ms=400`, `cpu-ui-hold-ms=100`, `thermal-cap-uclamp-max=320`, `thermal-cap-dwell-ms=60000`, `oneios-fault-around=8`, and 19 vetted `oneios-disable-jobs-add` daemon labels while keeping `clocks-top=hardware` (settings verified by SM-S942U1 `v0.1.66` telemetry dropping 120 Hz battery temp 51.0 °C → 43.5 °C at 2.3–5.1 ms GPU frame times, 0 dropped frames); raised `boot-args-add` max length from 512 → 4096 bytes across `xnuhost`, `oneios-switches`, and `oneios-conf` to match hosted `0130`. Also includes repo-wide Rust formatting + `rustfmt.toml` ([`82b38923`](https://github.com/akshaynexus/OneiOS/commit/82b38923144e7b9431e5668cab3472ba135f1a7c)) and CI `XnuPrelink` fix + parallelization ([`3a7a7e90`](https://github.com/akshaynexus/OneiOS/commit/3a7a7e90aa7d08c14deb60831704d2e5ebf74065)). S24 Ultra, S25 Ultra, and all other device defaults unchanged; same `v0.1.66` hosted `0130` kernels (`ecf0102bbee5`, `7822f14e94f2`) and OneOS `0.5.144` APK. Runtime `oneios-runtime-0.1.68-arm64.tar.zst`, 64,491,713 bytes (91 members), SHA-256 `b7e1cae302c2e68ba5eb1a00fa7f03f811caea3ff2ecf637958a9ca319eeb867`; `oneios-tool-0.1.68-android-arm64`, 22,044,776 bytes, SHA-256 `6bb264882b37ec358d76ec7107afeb92e94aa48b61bd23183ea39a96eb6bd0fc`. **Host-tested here (S26 settings phone-verified by community reporter on SM-S942U1 `v0.1.66`; this tarball not yet phone-booted)** |
| [`v0.1.78`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.78) | 2026-12-11 | `22a7ea98` | Published from the build laptop by `scripts/release/release.sh 0.1.78 --skip-tests` (exit 0; `runtime`, `apk`, and `kit` lanes passed). **S24 Ultra usage-based GPU/CPU ramping + `oneios-fault-around=8` + 300 Mbps host & guest Wi-Fi + FairPlay/CoreFP `/data/app/~~` split-APK fix + Camera/Display/GPU/Metal RT fixes**: restores S24 Ultra `gpu-level=hold`, `gpu-anim-hold-ms=1200`, `cpu-ui-hold-ms=250` while keeping DRM acceleration, adds `oneios-fault-around=8`, softens case thermal cap to `640`/`30000 ms`, adds host `virtio_net::RxBatch` IRQ coalescing + 64-frame multi-batch AF_PACKET RX draining with `EINVAL` FISA retry, and ships rebuilt 256-entry NAPI Wi-Fi hosted kernels `24B156` (`02f0226a4a73`) and `24A446` (`f325dc2711b8`) ([PR #239](https://github.com/akshaynexus/OneiOS/pull/239), [`4f005c5d`](https://github.com/akshaynexus/OneiOS/commit/4f005c5d)); includes GPU worker wake ([PR #235](https://github.com/akshaynexus/OneiOS/pull/235)), Display KMS scanout ownership ([PR #236](https://github.com/akshaynexus/OneiOS/pull/236)), Camera rejected preview recovery ([PR #237](https://github.com/akshaynexus/OneiOS/pull/237)), Metal RT idle pipeline cache checkpoint ([PR #238](https://github.com/akshaynexus/OneiOS/pull/238)), and OneOS `0.5.163` (vc 292, fork [`8ba71360`](https://github.com/akshaynexus/OneOS/commit/8ba71360)) fixing FairPlay `corefp-place` on Android 11+ `/data/app/~~` paths, Play Store split APKs, and `system`-owned APKs (plus `v0.1.77`'s `finish kernel` `kernel/xnu.macho` fix). Runtime `oneios-runtime-0.1.78-arm64.tar.zst`, 65,108,134 bytes, SHA-256 `dfd45239ebfa2ad1b4d2a255a97f2b587d3036a5075190ca453d967525c43133`; `oneios-tool-0.1.78-android-arm64`, 23,076,064 bytes, SHA-256 `2aff80ea00de848880fc31f613ea51027851598cddf5d2bb951fd5dca1a04566`; APK `OneOS-oneios-0.5.163-debug.apk`, 87,209,171 bytes, SHA-256 `2108db33a33b0e43f5b2b0e446d1058fb0d2a5a28143ccc575f77bd36002c78a`; companion [`sapd-kit-0.1.78`](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.78), 1,313,380 bytes, SHA-256 `e945b75403aa81caf264738345efb86afea0af770ce23f3cd3d45f6d3c11cc88`. **Host-tested and prelink-audited only (not yet phone-booted)** |
| [`v0.1.92`](https://github.com/akshaynexus/OneiOS/releases/tag/v0.1.92) | 2026-12-15 | [`07760262`](https://github.com/akshaynexus/OneiOS/commit/07760262) | `scripts/release/release.sh 0.1.92 --skip-tests` published the runtime, Android tool, OneOS 0.5.183 (312) and [SAPD kit](https://github.com/akshaynexus/OneiOS/releases/tag/sapd-kit-0.1.92). Upload digests verified. SM-S928B reached Home on 24B156 and returned to One UI enforcing. [Measurements and limitations](gpu.md#s24-ultra-release-check-on-15-december-2026). |


Every release **through v0.1.49** above holds the runtime package only (the old `release.yml`); the fork's APK was
published on the fork's own prereleases `oneios-<version>`. The first tag after the one workflow above is the first
release with the APK beside the runtime; from v0.1.14 `scripts/release/release.sh` publishes both, and v0.1.50–v0.1.55
and v0.1.56 (the row above) are released that way, their changelogs in the release notes.

Checked after the workflow ran: the asset's SHA-256 against its `.sha256`, `runtime.json` first, regular files only.

## Cutting a release

```sh
git pull --rebase origin main
runtime/package/elf-check-test.sh && runtime/package/test.sh && kernel/tests/host.sh   # the tests CI runs
runtime/host-tests.sh                                  # the runtime's other host tests (Apple's container on a Mac)
oneios-tool build package 0.1.0                               # optional: look at out/release/*.runtime.json
git tag -a v0.1.0 -m "OneiOS runtime 0.1.0" && git push origin v0.1.0
# or, without a tag of your own: Actions, "build and release", Run workflow on main, with the version and what to build
gh workflow run release.yml --ref main -f version=0.1.0 -f build=both      # "runtime only", "apk only"
```

The workflow does the rest: the runtime from this commit, the APK from the head of the fork's branch `oneios`
(not from the commit recorded for `app/`). Check the release page for the four files (two with "runtime only" or
"apk only") and the commits in the notes, then tell the oneos agent the tag (`docs/agents.md`). To redo a broken
release: delete the release and the tag, fix, tag again; never replace an asset under the same version once the
fork may have downloaded it (the workflow refuses to: an asset with other bytes under the same name stops it).

### Releasing from a build machine

`oneios-tool release` builds the same files on this machine and publishes them, without waiting for the
runners. The runtime, APK, SAPD kit and tests run concurrently. Each lane logs to
`out/release-local/VERSION/logs/` and streams progress (bars on a terminal, plain text otherwise). The lanes
reuse the host CLI you invoked. The runtime package still builds the separate Android version of the tool.
- **runtime**: the Metal plug-in and the capture plug-in built from HEAD (`userland/metal/build.sh` with
  `METAL_OUT=out/release-local/VERSION/guest`, its work in `out/metal`; `userland/camera/build.sh`), then
  `oneios-tool build package` with them (`METAL_DIR`, `CAMERA_DIR`, `REQUIRE_METAL=1`) and the kernel pinned in
  `kernel/release-kernel.txt` (downloaded and checked as CI does, cached in `out/release-local/kernel/`), then CI's
  package checks (drm2kgsl, `elf-check.sh`, the members, `check-phone-tool.sh`) and the bundle in runtime.json
  (its target and CDHashes are in `runtime.json`);
- **apk**: `app/` as it is checked out, signed with the debug key below, then `check-apk.sh`, plus a check that
  the APK's signer is that key and that it carries the tracker key ("The tracker key" below). The content scan
  checks every entry across the available CPUs. Set `JOBS` to limit the scan and Gradle workers.
- **kit**: builds and verifies the SAPD kit.
- **tests**: `check-tracked-files.sh`, `check-invariants.sh`, `bash -n`, shellcheck when it is installed, and the host tests.

When all enabled lanes pass, it checks every `.sha256` and writes the changelog since the last `v` tag. See the top
of this file. It then creates the release as a
draft with every asset and verifies the remote checksums before making it public at HEAD. The SAPD kit has
a separate draft and tag. If publishing fails after draft creation, inspect the drafts before retrying. The tag's CI run sees the release
already exists (plan job), so it builds and tests again and uploads nothing.

```sh
git pull --ff-only --tags origin main
git submodule update --init --recursive
cargo build --release --locked --manifest-path tools/oneios-tool/Cargo.toml -p oneios-tool
tools/oneios-tool/target/release/oneios-tool release VERSION --skip-tests --build-only
# To publish after the separate host tests pass, omit --build-only.
# Add --gunyah-guest-kit if the optional Gunyah guest kernel seed is needed.
```

The CLI exports `ANDROID_HOME` as the SDK it found, `~/Android/Sdk` included. Gradle reads the SDK from that
variable or from `local.properties` only. A run under tmux started from ssh had neither, and v0.1.21's first run
failed in the guest's build with "SDK location not found". It also puts `~/.cargo/bin` first in `PATH` when rustup
is there: the Metal bridge's build runs `cargo +1.98.0`, which only rustup's proxy takes, and under tmux from ssh
`/usr/bin/cargo` came first (v0.1.24's first run: "error: no such command: `+1.98.0`" in the runtime lane).

Options:
- `--runtime-only` and `--apk-only` are CI's "runtime only" and "apk only"; an APK-only release is not marked
  latest.
- `--skip-tests` skips the host tests lane and Gradle unit tests. Package contents and APK signing checks still run.
- By default the runtime lane builds the hosted Metal plug-in on `UniXNU/NativeMetal` (`NativeAdrenoMetalV2`,
  `NativeAdrenoMetal.runtime = nativemetal`, zero `metal2vulkan`/Turnip linkage; see
  `userland/metal/nativemetal/README.md`). `--metal-rt` explicitly selects the `metal2vulkan-rt` + Turnip fallback,
  and `--metal-legacy` builds the legacy `624bab3` fallback instead. Releases with `--metal-rt` or `--metal-legacy`
  say so in their notes. `runtime.json` names the Metal runtime of every release.
- `--metal-dir DIR` packs a Metal plug-in built before (`userland/metal/build.sh`'s output folder; `DIR/camera/` with
  `H9ISP.mediacapture` packs the capture plug-in too) instead of building one; `--metal-more-dir DIR` (with `--metal-dir`,
  repeatable) adds another iOS build's (`lib/guest/<build>/`); without `--metal-dir` the runtime lane builds every target
  of `METAL_TARGETS` (iPhone18,2 24B156, then 24A446) itself; `--no-metal` makes a local-only runtime without
  them (requires `--build-only`). The Metal build needs the
  iOS cross toolchain and the guest's stubs ([building.md](building.md) section 9: `scripts/setup/ios-toolchain.sh`
  says "ok"); on the build laptop it took 7 minutes on 2026-11-24 with `out/metal` from an earlier build. A runtime
  that CI builds (`release.yml`) takes its hosted guest files and GPU sidecars from the maintainer-built,
  checksum-pinned source release. It preserves their build records and notices and records the seed tag and commit
  in release notes. CI builds native Reims separately. After building hosted guest changes on the build machine, point
  `.github/release-guest-pin.txt` to that release's tag, runtime archive SHA-256, and manifest commit in that order.
  Until then, do not list source-only hosted guest changes as shipped in the Actions build.
- The Galaxy A56's GPU plug-ins (since 2026-11-25; [a56-gpu.md](a56-gpu.md) 6) go beside the Adreno one: built from HEAD
  in the runtime lane (`userland/metal-amd/build.sh all` and `air/build.sh plugin` with `METAL_AMD_OUT=OUT/guest-a56`: Mesa
  radeonsi, the Metal and the OpenGL ES layers; about 10 minutes and 1.5 GB the first time; it needs `out/ios16-tbd`,
  `external/mesa-droidvm` and `external/Jesvi-iOS`), or `--metal-amd-dir DIR` packs ones built before (userland/metal-amd's
  output folder, `out/metal-amd`: `OneiOSRadeonMetal.bundle`, `gl/OneiOSRadeonGL.bundle`, `libdrm-2.4.133/`), or
  `--no-metal-amd` leaves them out (an A56 then stays on 2D). The lane checks `runtime.json`'s `metal_a56` and the notes
  name its target and CDHashes. Not run as a whole release yet: the package with them is tested by
  `runtime/package/test.sh` (part 6, made-up signed Mach-Os), and `--metal-amd-dir out/metal-amd` is the tested path.

The CLI refuses:
- uncommitted changes to tracked files, in OneiOS or in `app/`;
- publishing a HEAD that is not on `origin/main`; `--build-only` can test a clean, committed PR branch;
- an `app/` commit that is not on the fork's `origin/oneios`;
- a tag or release that already exists;
- publishing a legacy `624bab3` Metal plug-in (via `--metal-legacy` or a `--metal-dir` whose `NativeAdrenoMetal.runtime`
  is `624bab3`) unless `ONEIOS_ALLOW_LEGACY_METAL=1` is explicitly set (prevents silent downgrades from
  `metal2vulkan-rt`, as happened in v0.1.37);
- stale `app/app-android/app/src/full/assets/kb/` or `kb-24B156/` prelink pairing files relative to `kernel/prelink/`
  (`.github/scripts/check-invariants.sh` M-2, added 2026-12-07 after issue #134; refresh with `oneios-tool app kb 24A446`
  / `oneios-tool app kb 24B156`).

Notes on the build:
- Unlike CI, the APK is built from the commit checked out in `app/`, not from the head of `oneios`. `git -C app
  pull` first if you want the branch head. The APK lane records the exact OneOS commit in its log.
- Run in the foreground for live bars and Ctrl+C. Gradle stays in `--no-daemon` mode. Use
  `--progress text` or `--progress json` for captured output.
- Tested on the Linux PC (20 cores) on 2026-11-22 with `scripts/release/release.sh 0.1.14 --build-only` at `e1b55be`,
  `app/` at `5ffc71c`. All three lanes passed in 240 s, with Gradle's and cargo's caches warm. The files: the runtime
  package (12,938,612 bytes, 26 members, kernel in), `oneios-tool-0.1.14-android-arm64`, and
  `OneOS-oneios-0.5.49-debug.apk` (no `.py`, signer `8b3be966…`, the key below). The publish was tried with v0.1.14 (below, "Released").

### The tracker key

The OneOS app files OneiOS reports (`POST /api/reports`) and the opt-in session performance telemetry
(`POST /api/telemetry`) on the iOSOnAnd tracker with an API key of scope `report:write`, built into the APK as
`BuildConfig.ONEIOS_TRACKER_KEY` (the fork's `app/build.gradle.kts`: `-Poneios.trackerKey`, `ONEIOS_TRACKER_KEY`, or
`~/.oneios-tracker-key`). An APK without it only offers "Copy & open GitHub": every APK up to v0.1.80 was built that
way, and the tracker had no report at all on 2026-12-12.

**Report verification.** Check that a blank problem description keeps the draft open,
that a report needs no optional notes or logs, and that two earlier logs can be selected
without the latest session. Reports label installed versions separately from versions
in the selected logs. The Android model tests exercise these cases without submitting a report.

- **Build machine:** the key in `~/.oneios-tracker-key` (one line, `chmod 600`). `oneios-tool release`
  passes it to Gradle and checks that the key's string is in the APK's dex. The key is optional: any other
  machine (a fork, a contributor) builds an APK without it, with a warning. Only on the owner's release machines
  (hostname `rogstrixlaptop` or `Akshays-MacBook-Air`) does it refuse to build the APK without one, unless
  `ONEIOS_ALLOW_NO_TRACKER_KEY=1`.
- **CI:** the secret `ONEIOS_TRACKER_KEY` of akshaynexus/OneiOS; without it the run warns and the APK cannot send.
- **Make one:** in the iOSOnAnd checkout, `TRACKER_URL=https://hackios.appaiproxy.com node cli.mjs keys-create --name
  "OneOS app" --scopes report:write` (or the profile's API keys page). The key ships inside a public APK, so it can only
  file reports and telemetry; the tracker's proof-of-work challenge and per-device, per-IP and per-key quotas bound
  what it can do. Revoke and replace it there if it is abused.

### The debug key

Every OneOS APK in a release is signed with one debug key, `secrets/oneios-debug.keystore`. It was made on the Linux
build machine on 2026-11-22 and copied to the Mac's checkout (the build host now) on 2026-11-23, certificate checked
with `keytool -list -v`. CI: until fork `2ef79b6` (2026-11-23) the fork's runs did not sign with it (0.5.51 and 0.5.52
had keys of their own), the fork's `docs/oneios.md` "CI".
- **The key:** PKCS12, RSA 2048, valid for 10,000 days; alias `androiddebugkey`, store and key password `android`,
  as Android's own debug keys. Certificate SHA-256
  `8b3be966893342e8ca63cbb9b2097e038cfb30c7bccb1296c2baa25654217599`.
- **Where it lives:**
  - `secrets/` is git-ignored, so the key is never committed.
  - The same bytes, base64, are the secret `ONEIOS_DEBUG_KEYSTORE_B64` of akshaynexus/OneiOS and akshaynexus/OneOS.
  - CI writes the secret to `~/.android/debug.keystore`. `oneios-tool release` passes the file to Gradle
    (`-Pandroid.injected.signing.*`). Since fork `bc837b4` every debug build in this checkout (`./gradlew assembleFullDebug`,
    `oneios-tool app build`, `cycle`) signs with it too: the fork's `app/build.gradle.kts` takes the file when it is there.
- **What it gives:** an APK from CI and one from the build machine install over each other.
- **The first APK signed with it** has to replace one signed with an older key by uninstalling it. That applies to
  v0.1.13's 0.5.47 and every earlier release, each signed with a run's own key.
- **Keep a copy:** GitHub does not give a secret back. If `secrets/oneios-debug.keystore` is lost, the next key
  means one more uninstall. To set the secret again from the file (for example after making a new key):

```sh
for r in akshaynexus/OneiOS akshaynexus/OneOS; do base64 -w0 secrets/oneios-debug.keystore | gh secret set ONEIOS_DEBUG_KEYSTORE_B64 -R "$r"; done
```
