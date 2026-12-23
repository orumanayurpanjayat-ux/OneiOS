# Native rear camera streams and photo quality

## SM-S928B, iOS 27.3 (24C69), 2026-12-16

The seventh run kept the BW source on Back while changing Android cameras.
Stock Camera saved all five images in a single session. The following are
the physical routes configured by the HAL and EXIF read from the resulting
JPEGs. The 4× and 8× buttons include digital zoom. The native still limit
is 4096×3072. Resizing the smaller inputs to the common rear output adds
no detail.

| Camera control | HAL ID | HAL still | Saved JPEG | Focal length and aperture |
| --- | --- | --- | --- | --- |
| 0.5× | 2 | 4000×3000 | 4080×3060 | 2.2 mm f/2.2 |
| 4× | 6 on 0 | 4000×3000 | 4080×3060 | 7.9 mm f/2.4 |
| 8× | 7 on 0 | 4080×3060 | 4080×3060 | 18.6 mm f/3.4 |
| 1× | 0 | 4080×3060 | 4080×3060 | 6.3 mm f/1.7 |
| Front, expanded | 1 | 4000×3000 | 4000×3000 | 3.3 mm f/2.2 |

The 1× log in `wide7.log` shows `af_state=4 ae_state=3 ae_comp=4`
after a tap and vertical swipe. The front and 3× logs show single-shot
AF triggers. HAL preview was 1920×1080 at a requested 30 fps. The camera
faced a static scene in low light. Optical resolution, moving targets,
near/far accuracy, RAW and Samsung high-megapixel modes remain unverified.
The recorded apertures are lens properties, with no variable iris control.
After capture, `back7.log` shows `One UI restored in place (Enforcing)`.

The eighth run repeated all five captures with sensor feedback. The dial
reached a requested 1.004× crop on ID 6 and 1.0× on ID 7. These are the
lens-relative requests near 3× and 5×. The 5× result reported 1.00×.
The wide and expanded front JPEGs stored +0.5 and −0.9 EV respectively,
matching `ae_comp=5` and `ae_comp=-9` on the HAL's 0.1 EV scale. Previously
the wide JPEG had an invalid 345 EV tag from the raw Q8 gain. Front
long-press and a subsequent tap sent `AeLock(true)` and `AeLock(false)`.
The 3× produced `af_state=4`. The 5× and front also returned
`af_state=5` (scan ended without focus) on the dim scene. A successful
shutter is not evidence of sharp focus.

The ninth run sent the same `AfRegion` and `AeRegion` on a rear tap at
38%, 35%. The bounds were (1781, 4951) to (3656, 7451) in the 10000-unit
control space. The wide JPEG used the dedicated 4080×3060 output and
the HAL reported `af_state=4 ae_state=3 ae_comp=4`. That photo's EXIF
contained +1/3 EV, so the stored value can differ from the +0.4 EV HAL
setting. `boot9final.log` shows each physical route opening, metering
rectangles on every route and five dedicated stills in sequence. The
JPEG dimensions and optics matched the table. The front long-press
locked AE and ended with `af_state=5` again.

The tenth run saved all five routes again. Frame 323 on wide returned
HIGH_QUALITY for all six supported processing controls. The expanded
front returned five, leaving aberration off as advertised. Its scan
failed twice, with a single retry at frame 334 and `FailedLock` at 349.
On the first ultrawide shot, frame 57 reached the deadline without
an AF or AE stamp. A later shot at frame 692 had both stamps and a
focus lock. The helper previously left early results in the unread
metadata queue until the provider switched to inline results.

With One UI active, both `oneios-tool phone camera-modes` and
`oneios-tool phone camera-modes --backend ndk` showed a single aperture
per selected route. Neither exposed a larger JPEG or YUV sensor mode.
The 1920×1080 maximum-pixel-mode rows on IDs 5 and 7 do not increase
still resolution. Runs through 11 delivered NV12 to iOS, without RAW or P010.

Run 11 consumed the result queue from frame zero on every route. For a
quick ultrawide shot, the log changed from no readings at frame 57 to
`Ready frame 28 from 12 af=4@Some(22) ae=2@Some(22)`. Wide locked
focus and exposure at frame 34. Both teles reached the 850 ms deadline
while still scanning. The front retry ended without a lock. All six JPEGs
saved. One UI returned in place with SELinux enforcing. A subsequent
change allows up to 1700 ms when exposure has settled and the lens is
moving or an active single-shot scan is in progress.

The RAW transport host runs passed 93 camera bridge tests, 28 native link
tests, 128 firmware preparation tests, 14 guest builder tests, 5 V54 sync
tests and one phone camera-modes test. The Android arm64 runtime and signed
camera provider were built locally. Only the SM-S928B was phone-tested.

### Apple RAW development on the phone

On 2026-12-16, run 13 on the SM-S928B (24C69) recorded the following
sequence in the local log `out/camera16/status13.log`. All three stills
used format 2, the calibrated Bayer lane. Each returned
`ikernel: camera: RAW16 guest render ok (Apple CIRAWFilter)`.

| HAL camera | Sensor dimensions | Still sequence | Still and render log lines |
| --- | --- | --- | --- |
| Ultrawide 2 | 4000×3000 | 1 | 1091 and 1110 |
| Ultrawide 2 | 4000×3000 | 2 | 1189 and 1199 |
| Wide 0 | 4080×3060 | 3 | 1873 and 1885 |

The 3× physical camera 6 configured RAW16 at 4000×3000 on line 979.
This run did not establish RAW development on either telephoto or front,
or verify a Photos save after RAW development. The acknowledgements
report completion of the Apple render before the ISP delivers the photo.
The [camera checklist](../camera-todo.md) tracks those remaining checks.

### Earlier runs

In the local `out/camera16/` run, the baseline had 240 failed graph builds
with error -16401. The single-stream preview initializer cleared the missing
secondary frame requirement. A common Fig sensor format let all rear ports
resolve the wide mode. Restoring missing output configurations cleared the
420f buffer pool exception. The fourth run then opened three competing rear
connections. The fifth used one socket, with the following results.

* `boot5b.log` contains `role 1 streaming 1920x1080 NV12` and `still 4080x3060`.
  In `rear5/ioslog.txt`, Back Camera's PrimaryScaler received 300 frames in
  10 seconds. The two standby nodes reported zero. Camera's viewfinder stayed
  closed and a rear shutter tap produced no new file.
* `boot5c.log` shows `switching active role 1 -> 3`, `opening cam 2`,
  `role 3 started` and the first frame. The HAL reported a 4000×3000 still
  output. That confirms transport only.
* `boot5d.log` shows `role 2 streaming 1920x1080 NV12`. The front viewfinder
  displayed the camera feed. The default 1.585× framing saved a 2522×1892
  JPEG. The expand control returned the HAL to 1.0× and saved a 4000×3000
  JPEG. Both used the 4000×3000 HAL still lane. This verified the file
  dimensions in low light. It did not establish focus accuracy or image
  quality against the stock Samsung camera.

The sixth run limited the active rear source list to Back. Camera displayed
the rear preview, sent an autofocus region and trigger on a tap and saved
a 4080×3060 wide JPEG with 6.3 mm f/1.7 EXIF. Selecting 0.5× opened ID 2.
The exposure slider sent `AeBiasMilliEv(1274)` and the HAL returned
`ae_comp=13`. The next shutter stalled. In `post6/ioslog.txt`,
`BWFigVideoCaptureDevice` reported `Switch-over in progress (primary:1`
after the selector chose BackSuperWide. A single transport never delivers
the secondary frame that would complete this switch.

Keep screenshots, photos, original firmware and decoded logs private.

## Boot 47 evidence

On the S24 Ultra, the camera provider enumerated the following routes. The maximum
is the largest YUV output within the current 4096×3072 still lane. An open can negotiate
less if the HAL rejects that size alongside preview. The stock Camera attempts in
`before-camera.log` reached only role 2 on the helper. The 4000×3000 acknowledgement
is the expected maximum for that front sensor.

| Guest role | Android camera ID | Open through | 35 mm equivalent, rounded | Maximum still | Minimum focus distance, diopters |
| --- | --- | --- | --- | --- | --- |
| 1 wide | 0 | directly | 22 mm | 4080×3060 | 10 |
| 2 front | 1 | directly | 25 mm | 4000×3000 | 5 |
| 3 ultrawide | 2 | directly | 14 mm | 4000×3000 | 20 |
| 4 tele3 | 6 | parent 0 | 61 mm | 4000×3000 | 2.5 |
| 5 tele5 | 7 | parent 0 | 113 mm | 4080×3060 | 1.25 |

## Lens inventory

Use `bin/camctl --backend auto inventory` in the staged runtime directory while
iOS is stopped. This chooses Camera2 NDK with the Android framework running,
otherwise the provider HAL. On devices where Camera2 reports only the logical
group, `bin/camctl --backend hal inventory` requests AIDL characteristics directly.
This command skips the capture core, sensor service stand-in, provider callback
registration and camera open. During an iOS session read the matching rows from
the current helper's initial enumeration. The helper adds the `oneios-camera: `
log prefix. Never join rows from unrelated sessions or back ends.

The command emits one ASCII line per assigned role. Its first word is
`oneios-camera-v1`. Each remaining word is a `key=value` pair separated by
whitespace. Missing values are `-`. Exit status 1 indicates an error or no
assigned roles. On development hosts, only explicit `--backend test` returns
synthetic records.

| Field | Meaning |
| --- | --- |
| `role` | `wide` (1), `front` (2), `ultrawide` (3), `tele3` (4), `tele5` (5) |
| `id_hex`, `parent_hex` | Lowercase hex of the UTF-8 camera IDs. An absent parent means the camera is listed directly. |
| `facing`, `logical` | `front` or `back`, and 1 for a declared logical multi-camera, otherwise 0 |
| `orientation` | Sensor mount in clockwise degrees, including an explicitly reported 0 |
| `still_w`, `still_h` | Largest even YUV output within the shared still lane, before trying simultaneous preview |
| `min_focus_d` | Closest focus in diopters. A known fixed-focus lens reports 0. |
| `equiv35_mm` | First advertised focal length times 43.27 mm divided by the sensor diagonal |
| `pixel_um` | Physical width in micrometres divided by the full pixel-array width. Binned outputs may have a different effective pitch. |
| `focal_mm`, `aperture` | First advertised focal length in millimetres and smallest advertised positive f-number |

Host tests check framing, an escaped physical ID and parent, missing values,
fixed focus, zero-degree orientation, aperture selection, full-array versus
cropped pitch, the still-lane ceiling, and rejection of implicit test data.
The inventory-to-profile fixture exercises all eight subsets of ultrawide,
3× and 5× alongside wide and a fixed-focus front lens. It checks virtual
camera membership, telephoto identity, aperture and repeat updates.
Confirm the staged records against actual hardware before claiming a new device.

### Native firmware profile selection

`oneios_fwprep::camera_inventory::parse_inventory` consumes one complete
`camctl inventory` stdout stream. It requires usable wide and front rows. It
includes the ultrawide and a shared V54 telephoto port when present. With both
telephotos, the 3× supplies the port's base optics. A 5×-only phone supplies its
own measurements there. Sensor switching stays in the runtime. Duplicate IDs
or roles, contradictory parents and facing, partial records and unusable still
geometry reject the whole input. An unlisted logical parent is allowed because
the helper emits only assigned roles. No Android IDs enter the plist.

The parser copies the default-mode pixel pitch unchanged. A sensor whose
default array is already binned thus retains its effective pitch. Neither a
smaller output size nor the RAW Bayer grouping proves further YUV binning.
It uses the physical focal length in millimetres. A reported positive focus
range maps to the movable-lens profile and a rounded `1000 / diopters` mm
minimum. Zero identifies fixed focus and missing optics stay absent. Actual
AF modes and manual controls remain subject to the camera's request keys.

The parser has host coverage for five roles, a smaller Samsung lens set,
fixed focus, absent values and malformed or duplicate rows. Run
`cargo test --locked -p oneios-fwprep camera_inventory::` in
`tools/oneios-tool/`. The parser does not choose a fallback device profile.

## Fixes

A host fixture exposed two fallback errors. After the primary denied access, a
subsequent telephoto start reused primary ID 3 instead of secondary ID 6 behind
parent 0. In another test a secondary listing only wide and front incorrectly
acknowledged a 5× open. The bridge now selects a matching role and facing before
negotiating the active camera's sizes, frame rate and orientation. A failed
alternate open does not take over later starts. When a requested lens is absent
from the alternate inventory, the original open error survives. This concerns
Camera2 versus provider fallback. The iOS bridge's explicit choice of an available
role on a phone with fewer lenses still reports the chosen role.

The native socket regression originally sent a 4000×3000 still limit on a live lens
change after the first lens acknowledged that size. With a lens advertising 4080×3060,
1920×1080 and 1440×1080, the same-aspect selection then chose 1440×1080. Every
`SelectRole` now requests the full lane, just as the first start does. The helper picks
the sensor size independently and reports the negotiated mode. The parallel packer
still honors the dimensions already sent to the iOS client.

An ordinary shutter request used the preview intent (1). The Android HAL now fetches
the provider's still template once for a configured photo stream and uses still intent
(2) on each shot, even without flash or bracketing. The helper preserves vendor defaults
and applies exposure, zoom and focus for the active lens. A missing or malformed photo
template falls back to preview defaults with photo intent. An explicit restore prevents
the next preview request from inheriting one-shot settings. The NDK path is unchanged.

## One private Camera capture

With a live native iPhone session, first open Camera, set Photo mode and select
the lens. Confirm the shutter location and a non-sensitive scene. For a single
authorized test shot, run the following from the repository root. Replace X and Y
with the shutter center in screen percentages across and down.

```sh
tools/oneios-tool/target/debug/oneios-tool phone camera-photo out/rear-wide --tap X Y
```

The command checks the current takeover and lit display, sends a single touch
and lift, and allows one 12-second Photos save window. It compares the names
in the numbered camera folders before and after the tap. It requires one new
HEIC or JPEG with a current timestamp and checks the live engine PID throughout.
An interrupted session, stale file, ambiguous result, link or malformed container
prevents saving. Choose a fresh base in an existing directory without links.
The command writes a new local `out/rear-wide.HEIC` or `out/rear-wide.JPG` with
mode `0600` and leaves the original in iOS Photos. The copy includes original
metadata, potentially including location. Keep it private. There is no retry.
If a copy fails, check Camera and Photos before considering another shot.

The host fixture delivered byte-identical JPEG and HEIC files and one tap each.
The tests cover older files, multiple additions, links, changed PID, output
collisions and container truncation. The 24C69 runs above verified JPEG
capture and detection of a missing save on the phone.

## Verification

Run these commands from `runtime/`.

```sh
cargo test --locked -p onecamera
cargo test --locked -p xnuhost --lib camera_link::
cargo clippy --locked -p onecamera --all-targets -- -D warnings
```

Host-tested and Android arm64 cross-built. For another phone, stage matching
`bin/xnuhost`, `bin/oneios-camera` and the guest ISP provider. For each lens compare
`hal: opening cam` and the physical ID with `role N started` and `role N streaming`.
Check for a logical retry separately. A logical zoom fallback cannot establish that
the requested telephoto sensor supplied the image. Verify the dimensions of the
dedicated `hal: still` and the saved photo, focus on near and far subjects, then check
preview recovery and color. The guest may encode a different size from the HAL output.
The host fixes do not explain a guest camera graph failure before the rear open.
