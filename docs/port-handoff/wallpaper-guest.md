# Wallpaper gallery and guest IOSurface lifetime

The 0.1.92 S24 Ultra session log in report 13 for [issue #326](https://github.com/akshaynexus/OneiOS/issues/326)
shows six heap purges and 127 guest jetsam kills over roughly nine seconds. Available memory
fell to 530752 KiB. Two MercuryPosterExtension clients (guest PIDs 206 and 208)
already had GPU completions 71 ms apart before the first kill. Jetsam killed
PID 206. RunningBoard later requested termination of PIDs 207 and 208. The
GPU host ended with signal 9. The log does not identify the sender or measure
the share of memory held by abandoned surfaces.

## Guest fix

The existing once-per-second host memory sample now drives guest
`EVFILT_MEMORYSTATUS` notifications. A subscriber can release caches below
16% available memory (warning) and below 10% (critical). Recovery crosses
13% and 19% respectively. Only transitions wake process watchers. A missing
`MemAvailable` sample no longer counts as zero available memory. The existing
12% extension and 6% daemon shedding thresholds are unchanged.

The host test `pressure_edges_and_report_326_burst` replays the eight batch
readings in report 13, including the low of 530752 KiB, against 11350576 KiB
total. They produce one critical edge. The test also simulates an earlier
warning and recovery. The report does not show whether clients would have
had enough time to reclaim memory.

## Lock-screen reclaim under pressure

The S23 Ultra reports [#469](https://github.com/akshaynexus/OneiOS/issues/469)
and [#470](https://github.com/akshaynexus/OneiOS/issues/470) share a single
24C69 capture. It shows 35 extension kills, including WeatherPoster,
WeatherFace, WeatherWidget and WeatherAppIntents. MercuryPosterExtension
submitted work at 9173.257, was killed at 9173.960 shortly after wake and
submitted work under a new host PID at 9176.944. Its replacement was
killed at 9194.650. The capture contains no per-process priority values.

iKernel previously acknowledged RunningBoard's priority changes and picked
victims in process-table order. It now uses the latest requested or
assertion-driven band within each existing tier. An idle widget goes
before a foreground poster. Ties keep slot order. A promotion or change
of eligibility before signal delivery causes that candidate to be skipped.
An active extension is still eligible when there is no cheaper choice.
The 12% and 6% thresholds, eight and sixteen kill budgets, 20-second path
cooldown, WebKit policy and One UI return reserve are unchanged.

Host-tested only, not booted. `runtime/ikernel/test-host.sh proc::tests`
covers the guest ABI, permissions, promotion during a snapshot and an
eight-victim batch. Compare `ikernel: jetsam:` lines (now including the
band), poster GPU client PIDs and the first second of scanout after each
wake on a phone. No new image is needed.

Each IOSurface create, lookup or temporary hold increases a shared reference count. A
killed process loses its local mapping table before it can detach. IPC previously released
only Mach port references, so the backing allocation could survive every restart.

The shared table now records each task's mapping counts under the surface lock. Task
destruction drains those counts before recycling the task slot. Exec drains the old
address space's counts and fork pins inherited mappings for the child. Other clients
and Mach rights retain their own references. Final release runs after unlocking through
the existing GPU teardown and RAM reclamation path.

Reclaiming a surface can also open the GPU host's shared surface RAM in
launchd. A spawned child now releases its inherited cached descriptor before
file actions can close or reuse its number. The next mapping in the child
uses its own GPU connection. The parent retains its descriptor.

## Verification

On the test SM-S928B running 24B156 with 0.1.92, Settings showed Astronomy
and Weather while their bundles were in `private/var/staged_system_apps/.pruned`.
The first test moving the apps back to Applications still offered Get.
The guest log showed an AegirProxyApp placeholder, a failed LSApplicationRecord
lookup and a failed PosterInstaller request. This is why an existing root also
needs a LaunchServices rescan. The original gallery retained 58 GPU imports
(984.5 MiB). No guest kill storm was seen on this phone in that test.

After the rescan, the S24 Ultra LaunchServices stores listed both extensions
under `/Applications`. Selecting Astronomy produced 26 AegirPoster breakpoints
in the saved log. The first failure showed a texture rejection for BGR10XRSRGB
(555), then a rejected color attachment for `calliope_star_fsh`. The same log
had no jetsam kills. Report 13 had no such Astronomy pipeline failure, so these
are separate reproductions.

Run `cargo test --manifest-path runtime/ikernel/Cargo.toml --locked -- --test-threads=1`.
The host run passed 379 unit tests and six root checks with five ignored. The reaper
regression covers a killed client, surviving shared owners, task slot reuse and release
of the final allocation.

## S24 Ultra phone checks (24B156)

With the Aegir format translation in place, the editor opened, but the first
all-provider build logged 277 IOSurface mapping failures. After the spawn
descriptor fix, the same gallery and Astronomy test logged zero mapping
failures and zero Aegir breakpoints. Earth Detail was applied as a pair and
verified on the lock screen. Home swipes delivered 119–121 frames in
1.00–1.01 second windows. Some intervals exceeded 12.5 ms. The location
prompt was much slower, down to 22 frames in one second.

The failing test had left incomplete descriptor snapshot caches that
PosterBoard treated as fresh. During the initial recovery those image-less caches
were renamed with a `.incomplete-326` suffix while iOS was stopped. The
next boot produced 49 Composite.atx files for Gradient, Kaleidoscope, Pride,
Unity and Weather. No saved configuration was removed. Kaleidoscope and
Pride both displayed in the editor, although the featured Pride tile looked
black. GPU delivery records included AegirPoster, WeatherPoster,
KaleidoscopePos, PridePosterExte, Unity2025Poster and MercuryPosterEx.
Completions count command buffers and cannot establish animation rate.
The initial Weather run reached 45 °C case temperature. The reported GPU-host
SIGKILL and jetsam burst have not been reproduced on this phone.

The first screen-off Weather test showed approximately 30 WeatherPoster
completions per second even after `panel power aod (dimmed), refresh 1 Hz`.
With producer pacing, WeatherPoster delivered 7–8 completions per 1.0–1.1 s
window while dimmed and 30–31 per second after waking. The case sensor
reached 42 °C in the second test. Sessions differed in duration and
background load. These readings do not establish a sustained thermal limit.
The Weather editor rendered with Location Services off. Live weather data
was not checked. The Color editor rendered, and Pride's featured tile
displayed correctly on a later gallery visit.

An uninstall request killed the Emoji updater during descriptor reload,
followed by Cocoa error 4099. Moving its download metadata did not help
and was reversed. Moving its duplicate AppPlaceholders entry and refreshing
LaunchServices reduced PosterFoundation's available download count from seven to six.
The next boot produced 21 Emoji descriptors and 26 composites and logged
GPU work for EmojiPosterExte. The same migration was then applied to the
remaining six providers on the stopped phone and passed the root check.
After the full rescan, the saved Earth Detail pair appeared on the lock
screen. PosterFoundation reported `available=0 installed=8`. PosterBoard
still requested offloading, but iOS refused it with IXErrorDomain 22 before
terminating the Emoji updater. The boot log showed no wallpaper pipeline
rejection, surface mapping failure or jetsam burst. Individual designs,
photo-based wallpapers and sustained gallery frame pacing remain unverified.

On the SM-S928B with the pressure notifications installed, Settings opened
Add New Wallpaper with Earth Detail already set. Swiping through the iOS 27
designs produced GPU completions from two Mercury clients (10555 and 11299).
Available memory measured 5435368 KiB in the gallery and 3951808 KiB after
the previews. The sampled peak case and SoC temperatures were 42.6 and
95.8 degrees Celsius. The session was ended for cooling. No jetsam burst,
poster pipeline refusal or GPU host exit occurred. The phone stayed above
the notification thresholds, so cache release under pressure remains unverified.

The follow-up check found 20 parked version 0 snapshots with only
`Contents/Info.plist` and an empty `Resources` directory. All 62 live
version 0 snapshots had `Resources/Composite.atx`. The automatic guest
update repair was host-tested with that layout, a mixed cache, saved
configuration, unrelated provider and a previous backup. The initial
on-device recovery used manual renames, not the new installer.

### Cold graphics cache run

With both graphics caches parked, the S24 Ultra opened the same gallery
with Earth Detail set. The phone rebuilt 5469 KiB of Turnip data and
55927 KiB of Reims data by the dimmed gallery sample. Two Mercury clients
(18942 and 25552) submitted GPU work. Available memory fell from 5459 MiB
in the gallery to 3160 MiB after the iOS 27 style swipes. The case reached
43.3 degrees Celsius and the SoC reached 96.9 degrees. This run included
a cooling interval before the preview. No jetsam or GPU host termination
occurred. The phone returned to One UI with SELinux enforcing and the
original caches were restored (10092 KiB Turnip and 79659 KiB Reims).
This does not reproduce the memory level of report 13.

### Cold saved-pair previews

On the SM-S928B, `oneios-tool phone ikernel cold-mercury-cache` parked three
generated preview caches with Earth Detail selected. Opening Settings >
Wallpaper launched three Mercury clients (14663, 14672 and 14685) with GPU
completions within 109 ms. Available memory measured 5648 MiB before entry,
4262 MiB in the early sample and 4957 MiB in the later sample. The clients
closed without jetsam or GPU host failure. This reproduced the concurrent
rendering in the report, but the original memory collapse remains unexplained.
The case reached 45.1 degrees Celsius and the SoC reached 96.5 degrees.

Earth Detail rendered on the Lock Screen after wake. Settings still showed
gray loading indicators for both current previews after unlocking. The installed
Reims guest bundle and Vulkan libraries matched release 0.1.92. This test used
updated iKernel and GPU host binaries. One UI returned with SELinux enforcing,
and `oneios-tool phone ikernel cold-mercury-cache --restore` restored all three
original caches.

## Repeating the test

Build with `oneios-tool build ikernel rust` and install
with `oneios-tool phone ikernel update --ikernel out/ikernel/bin/ikernel` while iOS is
stopped. In Settings, open Wallpaper, add an Astronomy or Weather wallpaper, then
repeat gallery entry, preview and dismissal. Compare available memory, poster restarts,
jetsam kills and GPU host survival across repetitions. A successful preview alone does
not establish that the reported memory pressure has cleared.
