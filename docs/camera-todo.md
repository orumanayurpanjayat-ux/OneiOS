# Camera checklist

**Working for still photos** on the Galaxy S24 Ultra (SM-S928B), native iOS 27.3
24C69, tested 2026-12-16. Stock Camera saved JPEGs from all five routes in
one session. A later build passed the original Bayer samples to Apple's
`CIRAWFilter` on wide and ultrawide. The two runs prove different stages.
See [phone evidence and EXIF](port-handoff/rear-hal.md).

| Lens | HAL sensor input | Aperture | JPEG saved before RAW | Apple RAW render | Photos save after RAW |
| --- | --- | --- | --- | --- | --- |
| Ultrawide | 4000×3000 | f/2.2 | Yes | Twice | Unverified |
| Wide | 4080×3060 | f/1.7 | Yes | Once | Unverified |
| 3× telephoto | 4000×3000 | f/2.4 | Yes | Stream configured only | Unverified |
| 5× telephoto | 4080×3060 | f/3.4 | Yes | Unverified | Unverified |
| Front, expanded | 4000×3000 | f/2.2 | Yes | Unverified | Unverified |

Each lens reports a fixed aperture. Use the front expand control for full
width. The 4× and 8× buttons add digital zoom to the 3× and 5× lenses.
The shared rear output can be larger than the input without adding detail.

## Next phone session

- [ ] **Check each photo end to end.** Follow the [staging instructions](building.md#updating-native-v54-camera-support).
  Match the physical ID, RAW16 still and `RAW16 guest render ok (Apple CIRAWFilter)`
  in the same shot. Then verify one new file in Photos, its orientation,
  dimensions, EXIF, color and detail. Record any [fallback](booter.md#native-camera-stream-changes)
  separately. An acknowledgement occurs before delivery to Photos.
- [ ] **Measure focus accuracy.** Use well-lit near text and a distant textured
  object. Alternate taps and inspect the saved details at full size. Test
  continuous picture and video focus, single-shot, near-range and manual
  focus where supported. A dim wall produced failed locks and scans that
  reached the deadline. A successful save alone cannot establish sharpness.
- [ ] **Check metering and framing.** Move the exposure slider in both
  directions, lock and release AE/AF, then switch lenses. Compare the
  requested bias, HAL compensation and EXIF. Check a zoom change immediately
  after shutter release for an unintended crop.
- [ ] **Check repeated shots and video.** Count shutter requests, renders
  and saved files during rapid taps. Measure preview pauses, recording
  resolution and cadence, focus tracking, audio sync and thermal pressure.
  Confirm the return to One UI with SELinux enforcing.

## Engineering follow-up

- [ ] Move RAW development off the preview reader and bound the number of
  in-flight photos. Prevent a later frame from overwriting an unread still.
- [ ] Store zoom with the submitted capture, distinguish failed focus from a
  successful lock in guest feedback and handle worker creation failures
  without publishing a partial frame or terminating the helper.
- [ ] With One UI active, compare `oneios-tool phone camera-modes` and
  `oneios-tool phone camera-modes --backend ndk`. Neither exposed a 50 MP
  or 200 MP still mode on this phone. Require a real capture at the claimed
  dimensions before advertising a higher sensor resolution.
- [ ] Repeat on other supported phones with different telephoto ratios,
  missing lenses and fixed-focus front cameras. Host tests cover the eight
  combinations of ultrawide and two telephotos. Other models still need
  physical validation, including the YUV fallback on hardware without RAW.

The [iOS provider](userland.md#native-sensor-still-processing) uses an
in-memory DNG for development. Preview uses NV12. Apple ProRAW file export,
Deep Fusion and RAW video are outside the verified feature set. Keep test
photos, phone identifiers and session logs private.
