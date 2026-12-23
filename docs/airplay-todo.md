# AirPlay on the Galaxy S24 Ultra

Tested on 2026-12-16 with native iKernel, iOS 27.3 (24C69) and a TV on the same Wi-Fi network.
Use [Ice On My Baby (Remix) in YouTube Music](https://music.youtube.com/watch?v=I79qrognK-I)
and the [official video in Safari](https://www.youtube.com/watch?v=4BijeKQ1MxA) to repeat the checks.

| Feature | Observed on the phone and TV | Remaining check |
| --- | --- | --- |
| Discovery and connection | The TV appeared in Control Center and accepted a connection. | Reconnect after stopping each route. |
| YouTube Music | The owner heard the track. The receiver position advanced to 174.69 of 199.53 seconds after a delayed start on an earlier build. | On the latest build, start cold, seek, change tracks and switch back to the speaker without a long pause or daemon restart. |
| Screen Mirroring | The first picture froze. Reference tracking restored motion. After keyframe recovery the owner reported a clear but very slow picture. | Retest adaptive bitrate on the TV. The final build booted and ran Safari, but no mirror session measured its effect. |
| Direct Safari video | Selecting the TV before opening the video produced audio only. In the last run WebKit reported a video-capable route and the owner reported playback. | Confirm moving video with synchronized sound for a full track, starting both before and after route selection. Check reconnection separately. |

## Next phone run

1. Start Screen Mirroring from Control Center. Open and close Control Center, scroll a
   non-sensitive page, rotate and play fullscreen video. Compare phone and TV motion.
   Record freezes, block trails and delay after input. Stop and reconnect.
2. Stop mirroring. In Safari, start the official video, unmute and select the TV from
   the media picker. Confirm the TV itself shows moving video. Seek, pause, resume
   and disconnect. Repeat with the TV selected before opening the video.
3. Start the music track and check playback beyond the previous 100-second watchdog.
   Change tracks and return audio to the phone. Compare service start times across
   the switch. Keep the existing thermal and return safeguards in place.

## Evidence

- [VideoToolbox delivery](port-handoff/airplay-codec.md) covers the H.264 reference
  chain, recovery and bitrate control. Compare `EncDrops`, `SinkODrops` and `Bytes`
  during the same motion. The previous session needed 448 restores for 805 pictures.
- [Media daemon snapshots](port-handoff/media-waits.md) distinguish network backlog
  from blocked playback or clock services. The [clock checks](port-handoff/boot42-clock.md#native-24c69-clock-daemon)
  exercise local clock clients. External gPTP synchronization remains unverified.
- Keep [native logs](port-handoff/native-pull-log.md) private. A route flag, a local
  decode count or an empty socket queue alone cannot verify TV playback.

Host checks passed for iKernel (456), the encoder (61) and the phone library (259).
The final stopped-root clock test passed. During the final Safari run the phone
reported a 49.9 °C case temperature. Testing stopped and One UI returned in place.
