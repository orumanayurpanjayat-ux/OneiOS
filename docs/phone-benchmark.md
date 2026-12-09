# Native-display benchmarks

Build `oneios-tool`. Use an explicitly selected S24 Ultra, the same native 1440 × 3120 at 120 Hz, brightness, ambient temperature, network, charging state, page and app content for each build. Start close to the same case temperature. Do not change thermal protections.

```sh
oneios-tool phone --serial SERIAL benchmark run out/bench-lock lock-wake --boot
oneios-tool phone --serial SERIAL benchmark run out/bench-idle idle --boot
oneios-tool phone --serial SERIAL benchmark run out/bench-safari safari X Y
oneios-tool phone --serial SERIAL benchmark run out/bench-apps apps X1 Y1 X2 Y2
oneios-tool phone --serial SERIAL benchmark run out/bench-audio audio PLAY_X PLAY_Y
oneios-tool phone benchmark report xnuhost.log
oneios-tool phone benchmark report xnuhost.log scroll 120.0 180.0 apps 190.0 250.0
```

`--boot` starts a verified staged guest for idle or lock/wake, only at 38°C case or cooler, and requests and verifies One UI restoration on exit. Runs stop above 40°C. Other phases require a running guest and a known portrait initial screen: Safari and apps start on Home, and Safari must have the test page preloaded. Audio starts on the prepared Safari page. Coordinates are screen percentages. Use the actual built command; no shell wrappers.

The report uses confirmed KMS flips and reported window durations. It excludes partial windows. Its p99 is the worst included window, not pooled. Static, locked and mixed runs are not sustained-motion FPS. Proving no skipped refreshes requires per-frame active-workload timestamps. Native 120 Hz is not proof of 120 FPS.

Keep raw run artifacts private. Never upload raw device logs without redaction.

## Safari background audio

Use the phone speaker, disconnect AirPlay and Bluetooth, and use the same page and account as on stock iOS. Test owned/unprotected AAC or the included `scripts/phone/safari-audio-control.html` fixture before YouTube Music. The fixture uses a standard media element, makes no network requests and logs play/pause and visibility locally. For YouTube Music use an account and playback mode that support background playback on stock iOS.

Test foreground, Home and Lock separately. Compare timestamps, audibility, WebKit playback state, media assertions and host PCM totals; host frames alone do not prove the audio was audible. Compare case, SoC and battery readings separately. A stopped run or missing measurement is not a pass.
