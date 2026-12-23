# Native VideoToolbox streaming for AirPlay

## Evidence and scope

The S24 Ultra capture `out/session-logs/2026-12-14/boot36/after-return.log`
lines 796–797 shows HEVC 96×96 and the helper warm-up. Line 1235 shows
`kern.hv_vmm_present -> 0 (/usr/libexec/airplayd)`. The capture has no
mirror-sized encode session. It cannot establish which properties AirPlay
will request or why mirroring did not start.

[Batch 12](https://github.com/akshaynexus/OneiOS/commit/0cc96d48) added
streaming controls to the shared MediaCodec helper. Native iKernel already
had an OCDC v1 transport for them. It advertised only the hardware boolean,
acknowledged property sets without storing them, opened the helper at
`esta`, and requested sync only for tiles.

## Changes in [PR 275](https://github.com/akshaynexus/OneiOS/pull/275)

- **Configuration.** The guest implements the encoder property dictionary
  and readback from [hosted edit 13](https://github.com/akshaynexus/OneiOS/blob/778b3a5a/kernel/patches/oneios-hosted/codec/OneiOSCodecProps.h)
  and its [24B156 message handling](https://github.com/akshaynexus/OneiOS/blob/b7b7d65e/tools/oneios-tool/crates/oneios-kernel/src/staged/codec_props.rs).
  `esup` lists the controls. `eset` reads `,key` and `,val`, `emul` reads
  `,pro`, and `ecop` returns the stored value or hosted default.
  `esta` still sends `Epba`. The first frame opens the helper with the actual
  surface depth and the properties received by then. A refused open is
  remembered until the next start.
- **Rates.** Constant bitrate takes precedence over average bitrate.
  The tightest positive byte/time pair in `DataRateLimits` caps either.
  Expected fps rounds to at most 240. The smaller positive keyframe
  interval in frames or seconds wins, using 30 fps when unset. Disabling
  temporal compression requests all-intra. Only a changed positive
  bitrate goes to a running session, ordered before its next frame.
  Mode, fps and GOP apply at open. MediaCodec retains its own bounds,
  whole-second interval rounding and vendor fallback. Profile, entropy,
  speed, power and real-time properties are hints. Frame reordering
  reads false. HEIC tiles keep the all-intra still settings. Both Main10
  and the helper's 10-to-8-bit fallback take packed P010 input.
- **Sync and delivery.** The pinned Reims [wire names](https://github.com/steelbrain/reims-vgpu/blob/3c238910546502c46dae06ccaaacdd9289b8034b/crates/reims-vgpu-video/src/paravirt/names.rs)
  and [encoder](https://github.com/steelbrain/reims-vgpu/blob/3c238910546502c46dae06ccaaacdd9289b8034b/crates/reims-vgpu-video/src/paravirt/encoder.rs)
  identify `efrm`'s `,fpr` dictionary and `EncoderForceKeyframe` boolean.
  The first feed, an explicit request and recovery after delivery failure
  request sync. Output sync metadata still follows the coded packet.
  A refused format description returns its error with no sample.
  Encoder backend errors use `-12912`. An outstanding drain waits for EOS
  or reports failure. The helper protocol cannot confirm that a vendor
  honored a sync or bitrate request.
- **Scope.** No changes to discovery, VMM reporting, authentication,
  protected content, decoding, or the parallel surface conversion path.

## Validation on 2026-12-14

Host-tested only, **not booted**. In the shared worktree these commands
passed. The renderer path points to the enclosing checkout.

```sh
(cd runtime/ikernel && cargo test --locked)
(cd runtime/ikernel && cargo check --locked --target aarch64-linux-android)
export VIRGL="$(realpath ../../external/virglrenderer)"
(cd runtime && cargo test --locked -p xnuhost --lib ikernel_host::codec_link)
(cd runtime && cargo test --locked -p oneencoder)
(cd runtime && cargo check --locked --target aarch64-linux-android -p xnuhost -p oneencoder)
```

The 259 iKernel tests include the synthetic AVC stream, property parsing,
format refusal, recovery, failed drain and a P010 HEVC tile. All 11 host
link tests and 60 shared encoder tests passed. Library Clippy passed with
warnings. Including xnuhost tests in Clippy hits an unrelated redundant
comparison in `ikernel_host/touch.rs` at line 910.

## S24 Ultra on 24C69, 2026-12-16

In the failed session, iOS activated the receiver and reported 23,378 bytes
in the second one-second window. In the next two windows it dropped 24 of 24
and 25 of 25 encodes with zero bytes sent. The helper saw a sync request for
every picture, 324 at 498×1080 and 414 at 1920×886. A later GPU host exit
occurred after the freeze.

VideoToolbox can request completion after each frame. iKernel now lets pending
pictures finish in order without immediately ending the stream and forcing a
fresh keyframe. It waits up to 128 ms for normal output before draining within
the existing two-second deadline. Tiles and all-intra streams still drain
immediately. Session summaries use the reserved runtime log descriptor even
when a daemon redirects stderr.

### First retest

The session opened at 498×1080, 8 Mbit/s and 60 fps. The bridge delivered
3,108 pictures with three IDRs, three sync requests and no failed guest
acknowledgments. The receiver still froze. In the first 19 seconds,
`fvdp_statsReport` recorded 567 encodes and 565 encoder drops. Only the
first interval sent bytes. No sink or queue drops were reported.

### H.264 reference information

On 24C69 the outer encoder uses the legacy H.264 path. Its completion
handler compares the decoded-picture buffer with the previous snapshot
and can mark a frame dropped if the two match. Previously every sample
lacked the `DecodedPictureBuffer` attachment.

The [AVC parser](../../runtime/ikernel/src/codec/avc.rs) reads the parameter
sets and first slice header of each low-delay picture. It tracks short-
and long-term references, frame number wrap and reference marking. The
sample carries the current picture and its prior references with their
timestamps. No guest surface ID is invented for MediaCodec's private
buffers. An incomplete or unsupported sequence omits the attachment
until a valid IDR. The parser never decodes pixels.

The AVC sample also carries decode time equal to presentation time for
this no-reordering stream. Its format description persists until the
parameter sets change. The timing, reference tracking and wire dictionary
tests run with `cargo test --locked` in `runtime/ikernel`. The host run
passed 450 tests with five ignored. The Android arm64 build passed.

### Second retest and recovery

With the reference information, the S24 Ultra delivered 128 pictures
in the first connection before writes stalled. On reconnect, bytes kept
moving and the TV showed Control Center. The owner saw severe block
corruption. During motion, one interval had 50 encodes and 25 encoder
drops. A subsequent inter picture can depend on a picture the receiver
never got. An empty [TCP queue](media-waits.md#airplay-tcp-queues) alone
does not establish usable mirroring.

For AVC, a valid per-frame `SetDPB` dictionary requests recovery from
an older reference set. MediaCodec cannot reload those pictures. The
bridge requests an IDR, coalesces outstanding restore requests until
output and retries if the output is still predicted. A per-frame
`AverageBitRate` can also adjust the stream within session rate limits.

### Third retest and pacing

After recovery was added, the owner saw a clear image with severe lag.
The session closed with 805 delivered pictures, 450 IDRs, 448 restores
and zero failed submissions. The virtual display still reported encoder
drops during motion and separate sink overflows. Sending an IDR in
response to each discarded picture can itself exceed the frame budget.

The next build asks MediaCodec for CBR pacing on `airplayd` AVC streams
with an average bitrate. A session with at least three restore requests
in a window of 24 to 120 pictures lowers its target by a quarter, down to
one quarter of the guest rate or the encoder minimum. Each clean window
of 120 pictures regains one sixteenth of the guest rate. The controller
obeys lower guest limits immediately. It skips explicit constant bitrate,
all-intra, HEVC and other senders. The vendor can fall back to VBR.
The regression test is `mirror_rate_backs_off_on_repeated_restores_and_recovers_gradually`.
The build booted on the S24 Ultra and ran Safari. Its effect on mirroring
latency still needs a receiver test.

For rollback use the matching pre-test iKernel and encoder from
`phone ikernel backup`. Keep the active image and guest data intact.

### Receiver reports of missing slices

[iDroid's mirroring change](https://github.com/tiann/iDroid/commit/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1)
identifies a second kind of recovery request. When a receiver loses part
of a picture, `avconferenced` can send the first macroblock of each slice
it kept in `EncoderFirstMbInRecvSlices`. Even an empty list is a request.
OneiOS previously ignored the field. The older S24 Ultra recordings above
do not identify which options the sender supplied.

The [native VideoToolbox driver](../../runtime/ikernel/src/codec.rs)
now asks the existing MediaCodec session for a whole independent picture.
It coalesces requests while one is pending and asks again if the encoder
returns a predicted picture. HEVC can start again at a clean random-access
picture (CRA). AVC reference restoration still needs an IDR. The encoded
sample determines `DependsOnOthers` and `NotSync`, so a request alone cannot
turn a dependent picture into a sync sample. The sender can still update
the bitrate without reopening the encoder.

Host-tested only, phone not booted. Run
`runtime/ikernel/test-host.sh codec:: -- --test-threads=4`.
The regression failed before the fix. The new HEVC test submits six pictures
through the guest queue and a mock codec socket. It checks a live bitrate
change, an ignored request, a successful retry, another loss and a return
to normal inter frames. The host receives the correct luma and interleaved
chroma bytes from a padded video-range red surface. The separate AVC test
still exercises BGRA conversion, format changes and completion. These tests
do not establish that an AirPlay receiver plays the stream or that ReplayKit
saves a playable recording.

### Negotiated HEVC frames

[iDroid's receiver notes](https://github.com/tiann/iDroid/blob/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1/guest/airplay/README.md)
also describe a cause of black video. If the two ends negotiate features,
the receiver reads and removes the final byte as field flags. Omitting it
can cost the picture its last byte.

When the host offers HEVC, the native bridge advertises that encoder to
`/usr/libexec/avconferenced` under the identifier VideoProcessing requests.
This client can set `NegotiationDetails` on its HEVC session. An empty
string, `FLS` alone or a non-string clears the flags. A nonempty feature
list enables a zero flags byte, meaning no additional fields. Each submitted
frame keeps the setting it had at submission. Only the last NAL unit gains
the byte, and both its length and the sample size include it.

The same host test runs a common six-picture sequence through the AVConference
and ReplayKit client paths. It checks the advertised identifiers, property
updates, a two-slice picture, the end of negotiation and the original
ReplayKit bytes. HEIC tiles, AVC sessions and clients outside AVConference
retain their existing framing. Host-tested only, phone not booted.

### Screen rate and keyframes

The [iDroid screen sender](https://github.com/tiann/iDroid/blob/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1/guest/camera/encoder.m)
starts at 60 fps and 10 Mbit/s. A host regression reproduced both
properties reading back as zero on OneiOS. The helper then chose its own
30 fps rate and a periodic keyframe every two seconds.

AVConference HEVC now reads and opens at the screen rate until the sender
provides its own. Zero or invalid fps leaves the last usable rate in place.
The live bitrate still follows guest changes and the tighter data rate cap.
The [Android encoder](https://github.com/tiann/iDroid/blob/2ec513e1971d42efa8d1fbec820fa7d23a3f06e1/app/src/dev/idroid/panel/VideoEncoderLink.java)
requests CBR and no B frames. The native bridge uses the same requests.
For video-range NV12 and HD BGRA converted to NV12, it asks for BT.709 SDR,
zero encoder latency, real-time codec priority and a
[negative keyframe interval](https://developer.android.com/reference/android/media/MediaFormat#KEY_I_FRAME_INTERVAL).
This leaves refreshes to the sender. A positive guest interval is counted
in submitted frames, including a change made after the session opened.
Guest all-intra mode at open, P010, full-range input and SD BGRA keep
their previous interval and color handling.

If the vendor rejects CBR, the helper tries VBR with the same screen
settings before falling back to ordinary streaming. No second device,
codec process or per-frame format conversion was added. Host tests exercise
the guest defaults, a two-frame interval and its removal, the two OPEN
messages, and vendor retry parameters. The nine AVConference pictures
and six ReplayKit pictures use a mock codec. Phone not booted.

### HEVC format descriptions

The native encoder advertised 8-bit luma and chroma even when the coded
picture was Main 10. A host test using an x265 stream reproduced
`f8 f8` at offsets 17 and 18 in `hvcC` where the file used `fa fa`.
The old phone logs do not establish whether this affected a receiver.

The guest now reads the HEVC sequence parameter set from the encoder
when creating a format description. It preserves the coded chroma format,
both bit depths, temporal layer count and nesting flag. This also handles
a P010 session that the vendor actually encoded in 8 bits. AVC and HEVC
share a bounded header reader that skips emulation prevention bytes.
An incomplete header or a parameter set too large for its length field
fails the description instead of sending a malformed sample.

Run `runtime/ikernel/test-host.sh -- codec::`. The mock encoder uses the
parameter sets from 128×128 Main and 96×96 Main 10 test streams. The tests
compare the entire description in the guest replies with the corresponding
records from [FFmpeg](https://ffmpeg.org/doxygen/trunk/hevc_8c_source.html).
Two additional 192×108 streams exercised cropping. With the rebuilt
records in all four MP4s, FFmpeg decoded all 24 frames with the same pixel
hashes as the source streams. These synthetic videos test the format
description only. No vendor encoder or receiver was involved.

## Phone verification

Stage the rebuilt native runtime with matching `bin/ikernel`,
`bin/xnuhost` and `bin/oneios-encoder`. No guest image change is required.
Start Screen Mirroring to a real receiver with unprotected content, move
through several screens, stop, reconnect, and verify the return to One UI.
Collect the host and guest logs for the same session.

- Look for `codec: session N open: encode` at the negotiated dimensions
  and `requested ... bps=... fps=... gop=...`. Zero rates or `None`
  mean helper defaults. `gop=Some(4294967294)` identifies sender-timed
  HEVC mirroring. These are requests, not proof of vendor acceptance.
- Compare `closed: encode ... fed ..., coded ..., sync requests ..., bitrate changes ...`
  with `ikernel: codec: encode session N closed: delivered ..., IDR ..., failed ...`.
  Coded packets can include parameter sets. Delivered counts guest-acknowledged
  samples. IDR counts acknowledged H.264 type 5 or HEVC type 19/20 pictures.
  Expect sustained delivery, at least one IDR, and zero failures.
- Verify moving video and recovery on the receiver. A warm-up, an open
  session, or a sync request alone cannot prove playback.
- Separately record a moving screen with distinct red and blue regions.
  Stop recording, open the result in Photos and check color, duration,
  motion and audio. Repeat with microphone input enabled and disabled.
