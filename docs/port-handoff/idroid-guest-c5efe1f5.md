# iDroid guest compatibility at c5efe1f5

The [guest builder](../../tools/oneios-tool/crates/oneios-tool/src/build_ikernel_guest.rs)
now accepts [iDroid c5efe1f5](https://github.com/tiann/iDroid/tree/c5efe1f58703263a01c37bf9b2a7309d6f10f957).
The previous builder stopped at the `speaker WriteMix` and `StreamState fields`
source checks. Upstream also moved the clipboard app's entry point and plist.

## What changes

* **Camera.** [Multi-port capture](https://github.com/tiann/iDroid/pull/722) uses a
  third device for ultrawide. [OneiOS](../../runtime/ikernel/src/bsd.rs) opens
  front and back streams and selects rear lenses over the back stream. Keep
  that transport, V54 synchronized groups and per-lens controls. Use the new
  [maximum exposure duration](https://github.com/tiann/iDroid/pull/1950) in
  the stream format. The host receives the same control packets as before.
* **Audio.** [iPad downmixing](https://github.com/tiann/iDroid/pull/1551) moved
  the speaker descriptor check. Apply OneiOS's record writer at the stereo
  write and preserve the [clock lifecycle](boot42-audio-clock.md). The
  [optional microphone](https://github.com/tiann/iDroid/pull/609) requires
  two host endpoints that the Rust port does not provide.
* **Clipboard and installer.** After [the share sheet change](https://github.com/tiann/iDroid/pull/1295),
  the [OneiOS foreground app](../../userland/ikernel-clipboard/Clip.m)
  calls upstream `startClipboard` in the existing `dev.idroid.clip` bundle.
  The installer cache stamp now includes `network_check.h`.
* **Tests.** The builder links the frameworks required by the new
  [motion](https://github.com/tiann/iDroid/pull/2104),
  [poster](https://github.com/tiann/iDroid/pull/1626) and
  [PVRTC](https://github.com/tiann/iDroid/pull/1502) tests and signs the
  [location test](https://github.com/tiann/iDroid/pull/888) with and without
  its reader entitlement. These test builds alone establish no device support.

## Host verification

```sh
cargo test --locked --offline --manifest-path tools/oneios-tool/Cargo.toml -p oneios-tool --bin oneios-tool build_ikernel_guest
cargo build --locked --offline --manifest-path tools/oneios-tool/Cargo.toml -p oneios-tool
T=tools/oneios-tool/target/debug/oneios-tool
"$T" build ikernel guest --out out/idroid-guest-c5efe1f5
```

All 13 builder tests passed. The initial Linux build skipped four shader
tests. The [follow-up xtool build](idroid-next.md) includes all four. Signature verification passed for
the audio, camera, DNS, clipboard and installer outputs. Those five also
built against `--src` at [3bf37771](https://github.com/tiann/iDroid/tree/3bf37771725bf09e4e95c1e4a2e5e5575ac6e889).

## Phone verification

The [SM-S928B boot](idroid-c5efe1f5.md#phone-verification) used the new audio
and camera binaries on 24B156. The log reported `camera: the helper has 5 cameras`
and `ikernel: audio: first PCM, 960 frames, passthrough=true`. AAudio opened at
48 kHz stereo. At 20 seconds the speaker reported one underrun and zero overflows.
The log shows camera enumeration only. Frames from each lens, still capture,
audio stop and restart, and the optional clipboard app still need testing.
