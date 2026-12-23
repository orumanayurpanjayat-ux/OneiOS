# Native iKernel update to iDroid 60710777

The [reference range](https://github.com/tiann/iDroid/compare/ab9709aa20dbaf95ee869b212f636d0078855cc0...60710777dd401b5d7846961d7ba6aebc6b7b0851)
has 147 commits. The submodule `external/ikernel-oneios` and `IDROID_COMMIT` both move to `60710777` (2026-12-20). It
follows the [ab9709aa update](idroid-ab9709aa.md). Nothing in this update ran on a phone.

## Backported to Rust

Each item follows the upstream behavior and has a host test where one is practical. Changes that
alter how running programs behave have a name in [`ikernel-features`](../booter.md#idroid-features),
which turns them off. They are on by default on every phone, the Galaxy S24 Ultra included. The owner decided that for
this update; it takes the place of the rule in `CLAUDE.md` that an S24 Ultra default waits for an A/B boot. The battery
and thermal limits, the realtime bounds and the way back to One UI are unchanged.

### Siri and app launch

* `AF_MULTIPATH` streams over one TCP connection, which Siri uses [#3466](https://github.com/tiann/iDroid/commit/d4ca9a4).
* `execve` and `posix_spawn` with `SETEXEC` end the other threads of the old image first
  [#3634](https://github.com/tiann/iDroid/commit/39e1b08). The Rust port could not end a thread before, so Mach `thread_terminate` came with it.
  Upstream ends the process when a thread does not stop within 4 s; ours logs it and goes on, since such a thread
  ends before it runs guest code again.
* Port queue limits, `MACH_SEND_TIMEOUT` and send-possible notifications [#3310](https://github.com/tiann/iDroid/commit/062f82c). Switch: `port-limit`.
* A program's own handler gets its faults [#3662](https://github.com/tiann/iDroid/commit/f8a2699). Switch: `fault-handlers`. A stack that ran into its
  guard page gets no frame, where upstream would fault again in the kernel. Only apps get the JVM option.
* A process keeps the role RunningBoard gives it (`setpriority(PRIO_DARWIN_ROLE)`, `TASK_CATEGORY_POLICY`), and
  `task_policy_get` answers [#3191](https://github.com/tiann/iDroid/commit/af44278) and
  [#3659](https://github.com/tiann/iDroid/commit/c0887a2). Before, the call failed, and an app that asks whether it
  starts in front (Instagram) could stay black. #3191 is older than the previous pin and was missed then. iOS refuses
  to set `TASK_SUPPRESSION_POLICY`, so it reads as unset.
* `execve` and `posix_spawn` check the program before anything is replaced
  [#3373](https://github.com/tiann/iDroid/commit/758238b): a missing, unreadable or irregular file and a script whose
  interpreter is missing or a script itself now fail the call, where they ended the process. With it, scripts run at
  all (the older [#2207](https://github.com/tiann/iDroid/commit/2c58fbd)), and `posix_spawn` looks for a relative
  program in the directory its CHDIR actions lead to. The file is read in place; only a process that has taken a
  record lock reads it on a thread with its own file table, so upstream's helper process per spawn is not needed.
* [#3605](https://github.com/tiann/iDroid/commit/352a571), with the stubs of its earlier
  [#3393](https://github.com/tiann/iDroid/commit/31332a6), which were missing here: the shared cache's reads of the
  thread pointer no longer depend on x18 (`loader/tsd.rs`). `oneios-fwprep` writes an index of them beside the cache
  (`idroid-tsd-ADDRESS`); without one (a root installed before) libSystem and the Objective-C runtime are searched.
  Patched pages are private mappings of a memory file, so a fork copies few page tables, and `proc_info` still names
  the cache's file. Differences: pages up to 128 KiB apart share a mapping, not 384 KiB (on the first subcache of iOS
  27.3: 8.6 MB of copies instead of 16), and a group with no free range in a branch's reach is split instead of left
  out. Switch: `tsd-reads`.

### Refusals and limits

* Descriptor and flag checks: `getentropy` [#3515](https://github.com/tiann/iDroid/commit/466fa53), `munmap` of length 0 [#3516](https://github.com/tiann/iDroid/commit/8f95ea9), `fsync` [#3517](https://github.com/tiann/iDroid/commit/9c9d7f5),
  `flock` [#3518](https://github.com/tiann/iDroid/commit/9461b2b), `renameatx_np` [#3519](https://github.com/tiann/iDroid/commit/1f07b69), `fcntl` hints [#3520](https://github.com/tiann/iDroid/commit/900b84d), `ioctl` [#3521](https://github.com/tiann/iDroid/commit/cc24e5e), `faccessat` [#3522](https://github.com/tiann/iDroid/commit/8f4ef22),
  the other `*at` calls [#3523](https://github.com/tiann/iDroid/commit/8e051d4) and `unlink` of a directory [#3524](https://github.com/tiann/iDroid/commit/d88e53e).
* `setrlimit` checks the limits XNU checks [#462](https://github.com/tiann/iDroid/commit/d9559d5). Every call answered success before.
* A full port table or name space is an error for the caller, not the end of the process [#3249](https://github.com/tiann/iDroid/commit/257a7a5).
* Message descriptors are checked against the bytes sent, from one copy [#3248](https://github.com/tiann/iDroid/commit/72d455f).
* A memory entry keeps and enforces its own protection [#3325](https://github.com/tiann/iDroid/commit/bb13aac).
* A memory entry made of a part of another, or of memory an entry already shares, is a view that keeps its offset and
  length [#1292](https://github.com/tiann/iDroid/commit/88b4b97). Such a part was mapped from the start of the object
  before, and an entry over several mappings gave them all one protection. The view is in the port's own data, where
  upstream takes a second table entry. This change is older than the range; #2977 needs it.
* A copy of memory that can still change holds its own bytes, in this task and in another, and `mach_vm_remap` may
  overwrite its own source [#2977](https://github.com/tiann/iDroid/commit/b684292). A private mapping of the same file
  showed later writes before. Memory that gets a second address moves into a file that an entry can name, so
  WindowServer and launchservicesd keep one set of pages. Switch: `export-remap`. Pages never written stay holes in
  shared files and snapshots, from the older [#1637](https://github.com/tiann/iDroid/commit/7a047cd) and
  [#3181](https://github.com/tiann/iDroid/commit/78e1504).
* PACGA on phones whose cores disagree on it, or whose kernel gives each thread a key of its own
  [#3768](https://github.com/tiann/iDroid/commit/1974ab8), and stubs instead of a trap per PACGA
  [#3441](https://github.com/tiann/iDroid/commit/7165fcb). Upstream's `fwprep` asks the cores and rewrites the cache's
  files. Ours does both in iKernel when it maps the cache, so an installed image needs nothing. The stubs'
  instructions are compared with upstream's emitter and run in a test interpreter. Switch: `soft-pacga`.
* The last 16 KiB page of a private file mapping reads as zeroes past the end of the file
  [#3224](https://github.com/tiann/iDroid/commit/e462df8), where a phone with 4 KiB pages raised SIGBUS in it
  (`searchd` and its index files). `mach_vm_region` and `proc_info` still see one mapping. Its pieces are joined from
  the maps file, since our region queries never used `PROCMAP_QUERY`.

### Calls that were missing or answered nothing

* `waitid`, with `WNOWAIT` [#3636](https://github.com/tiann/iDroid/commit/4eb11cc), and real `getrusage` and `wait4` usage [#3330](https://github.com/tiann/iDroid/commit/c9902c2).
* `mkdir_extended`, `mkfifo_extended` and `umask_extended`; a clone keeps its mode [#3607](https://github.com/tiann/iDroid/commit/28cbe87).
* Supplementary groups [#3661](https://github.com/tiann/iDroid/commit/003837b) and `issetugid` [#3617](https://github.com/tiann/iDroid/commit/f25cab1). The `/Applications` ownership half of #3661 is for macOS.
* Extended `getattrlist` attributes [#3351](https://github.com/tiann/iDroid/commit/10fa63b).
* `proc_info` flavor 31, the file mapped at an address [#3412](https://github.com/tiann/iDroid/commit/33b4872).
* `sysctl` `KERN_PROC` lists the processes [#3329](https://github.com/tiann/iDroid/commit/94d04c0).
* `FSEVENTS_GET_CURRENT_ID` [#3010](https://github.com/tiann/iDroid/commit/79847e1) and `mach_port_peek` [#3616](https://github.com/tiann/iDroid/commit/0b5933a).
* Exception ports are kept, swapped and inherited [#3314](https://github.com/tiann/iDroid/commit/4678265). Exceptions still become signals.
* The initial stack's strings are in XNU's order [#3657](https://github.com/tiann/iDroid/commit/e663a26).
* `mach_vm_remap_new` with the protections the caller asks for
  [#3374](https://github.com/tiann/iDroid/commit/1f53050). Its allocator half, the search inside one range, is already
  in the Rust port.
* An event that `kevent` adds again or enables looks at its descriptor again, and keeps how it is delivered
  [#3847](https://github.com/tiann/iDroid/commit/f85644b). A socket that was already writable told its watcher
  nothing. With [#2717](https://github.com/tiann/iDroid/commit/11229c2), which was missing here.
* The compass's device motion: attitude to magnetic north, heading, accuracy and the field, on the two services
  `locationd` reads [#3721](https://github.com/tiann/iDroid/commit/28f0e57). Upstream takes it from Android's rotation
  vector. Ours fuses the hub's accelerometer, gyroscope and magnetometer with the calibration the hub keeps
  (`runtime/bridges/sensors/compass.rs`), and sends nothing while the hub has none. iKernel adds the services at load;
  upstream makes the registry again. With it, a sensor's rate reaches the panel link from any process, a service reads
  back the interval that was set, a child process forgets its parent's HID clients, and a GNSS bearing counts as a
  course from 1 m/s up. Switch: `compass-motion`.
* `semget`, `semctl` and `semop` [#3635](https://github.com/tiann/iDroid/commit/17b09ff), with whole batches, waits
  that a signal ends, and `SEM_UNDO` when a process exits or is killed. The sets live in iKernel's shared memory,
  not in the phone's kernel.

### Performance and races

* A process event wakes only the watchers it concerns [#3421](https://github.com/tiann/iDroid/commit/518a256). Every fork, exec and exit used to
  wake the process watcher of every guest process.
* `poll` and `select` keep up to 64 descriptors on the stack, and a bad select timeout is refused [#3303](https://github.com/tiann/iDroid/commit/fb97072).
* An IOKit method's reply is allocated once, not a field at a time [#3174](https://github.com/tiann/iDroid/commit/0318f3a). Upstream writes it
  straight into the MIG reply; ours keeps one buffer.
* A fixed range is claimed under one hold of the allocator's lock [#3450](https://github.com/tiann/iDroid/commit/6b2ccb1), and large untagged
  mappings go to the heap range last [#3326](https://github.com/tiann/iDroid/commit/ef97290).
* A shared memory file that nothing names or maps is taken back once 64 of them or 32 MiB have gathered, not only when
  1024 objects are in use, and the processes' maps are read without the table lock
  [#2960](https://github.com/tiann/iDroid/commit/00624fe). Growing a file for a mapping is serialised, and a mapping
  that cannot grow it is refused.
* A swap's present goes to the GPU's queue with its render's event, and runs behind the render there
  [#3422](https://github.com/tiann/iDroid/commit/ab9709a). iKernel and the GPU host waited for the render before they
  presented. Every phone queues the window's copy now; only the S24 Ultra did. Switch: `queued-present`. Where a swap
  has several events, all but the last are still waited for first.
* A thread's nice follows `thread_policy_set`, `PRIO_DARWIN_BG` and QoS overrides of work items, not only the QoS it
  sets on itself; a worker's next request starts from its own QoS again
  [#3177](https://github.com/tiann/iDroid/commit/c2b948e). Fitted into our program tiers: the compositor stays at
  `nice -8`, realtime is `-6` elsewhere, a poster extension stays behind the screen. Switch: `qos-policy`.
* SpringBoard's main thread runs on the faster clusters from a touch to the compositor's next frame, 80 ms at most
  [#3668](https://github.com/tiann/iDroid/commit/def9b77). Upstream keeps it off behind `--home-cores`, measured on
  one tablet. Ours is on, and the thread gets its first affinity back, so a cpuset that the thermal code narrows
  during a touch does not stay with it. Switch: `home-cores`.
* kevent's Mach watches stay with the port they were made for [#3113](https://github.com/tiann/iDroid/commit/52d3126).
  A name that iOS gives to a new port no longer wakes the old watch or hands it the new port's messages; adding the
  watch again takes the new port. A watch on a name without a receive right is refused with ENOENT, as in XNU, where
  ours kept a knote that could never fire.
* Frame hints over Android's `performance_hint` or directly over the vendor's `android.hardware.power.IPower/default`
  HAL (`onehal::power`) when `system_server` is stopped [#3081](https://github.com/tiann/iDroid/commit/f4af617),
  [#3623](https://github.com/tiann/iDroid/commit/48a73ff): off-frame-path worker thread, active vGPU worker ranking
  ahead of sleeping queues, guest frame-thread session (`gpulink::FRAME_THREAD = 17` for compositor swap/render and
  newest SpringBoard/app main threads), strict 32-thread cap, realtime escalation guard, `SIGHUP`/`SIGTERM` session
  teardown on return to One UI, and default-on in `xnuhost` with `ikernel-features=-frame-hint` rollback.
* PanVK acquire-fence polling in `DisplayOut`'s `--display RELAY` backend drops the display lock across the 500 ms
  monotonic-deadline `poll()` and blocks `replace_reader` until active polls finish
  [#3591](https://github.com/tiann/iDroid/commit/fb1db8d) (with `#730` linear `AImageReader` usage). `--scanout` DRM
  takeover forwards acquire fences directly to KMS without CPU polling.
* Night Shift and True Tone [#3380](https://github.com/tiann/iDroid/commit/3134c5b): `IOMobileFramebufferSetMatrix`
  (selector 55, 9x S31.32) streams deduplicated `IDCO`/`IDCX` colour matrices to `xnuhost`; `xnuhost` applies them via
  DRM CRTC `CTM` blobs on the zero-copy scanout path (with guaranteed reset-to-identity in `display::close()`) or
  parallel `Strips` IEC 61966-2-1 LUT conversion on CPU frames; ambient light (`0xff00/0x04`, `ALSSensorType=9`)
  subscribes on `IDSR(6)` and receives CIE 1931 XYZ (`Y` in lux, keeping verified 24B156 offsets at `+64`/`+72` and
  feeding `brightness::on_als_sample`). Zero mandatory `app/` changes for DRM takeover; optional vendor CCT relay or
  `OneiOSDisplay.java` `setColorTransform` (only for `display=helper` fallback) remain separate.
* Guest Wi-Fi switch hardening [#3550](https://github.com/tiann/iDroid/commit/c5dd7fe): strict `IOC_POWER` payload vs
  payload-less `req_val` validation (`EINVAL`/`EFAULT`), immediate guest-off state masking (`apply_guest_power`),
  scan cursor clearing, and `STATE_FRESH` cache bypass on `IOC_POWER` gets.
* `proc_info` descriptor counts (`pbi_nfiles`), `PROC_PIDLISTFDS`, and `PROC_INFO_CALL_PIDFDINFO` /
  `PROC_PIDFDSOCKETINFO` connected TCP endpoints [#3638](https://github.com/tiann/iDroid/commit/afb60f0).
* DNS and network hardening: `dnsproxyd` CNAME draining and IPv4 literal short-circuit, unreachable global IPv6
  fast-fail (`ENETUNREACH`), `net.idroid.dns4` sysctl (`0x1ffa`) with NECP wakeups, and `userland/ikernel-dns/lease.inc`
  host DNS4 forwarding and real `en0` system proxy mirroring [#2317](https://github.com/tiann/iDroid/commit/2efbaf1),
  [#3358](https://github.com/tiann/iDroid/commit/a4f6873).
* GPU parent `AppleARMIODevice` exposing 4-byte LE `vendor-id` and `device-id` parsed from `RgfxDeviceInfo`
  [#3658](https://github.com/tiann/iDroid/commit/64fb039).
* Diagnostics: refused IOSurface element size/offset logging [#3622](https://github.com/tiann/iDroid/commit/d3e4e6f) and
  guest `SIGILL` faulting opcode logging [#3624](https://github.com/tiann/iDroid/commit/b4b3ea2).
* Narrow MobileGestalt display-mode cache invalidation on phone panel shape/scale change
  [#3501](https://github.com/tiann/iDroid/commit/1782018) (`display-mode` beside `ikernel-root`, refusing symlinks;
  S24/S25/S26 Ultra `UltraIslandTweak.m` and SpringBoard managed prefs untouched).
* Home Screen Clock icon ticks once per second via `clock_icon_ticks.m` compiled into `reims-graphics.bundle`
  [#2808](https://github.com/tiann/iDroid/commit/e2aa236).
* `oneios-fwprep` sync: `healthd` on demand [#3549](https://github.com/tiann/iDroid/commit/2ab66ea), SpringBoard &
  global managed preference preservation with `O_NOFOLLOW`/xattr/mode atomic writes and ARKit ANE opt-out
  [#3627](https://github.com/tiann/iDroid/commit/4dd8a9a), [#3631](https://github.com/tiann/iDroid/commit/8b9bd92),
  True Tone ALS IORegistry service [#3380](https://github.com/tiann/iDroid/commit/3134c5b), VGA/1080p/4K camera preset
  geometry [#2842](https://github.com/tiann/iDroid/commit/218c9cd), [#3462](https://github.com/tiann/iDroid/commit/70363d5),
  Wi-Fi proxy sync with `/Sets/` prefix check and zero-filled `preferences.plist.corrupt` quarantine
  [#3358](https://github.com/tiann/iDroid/commit/a4f6873), [#2426](https://github.com/tiann/iDroid/commit/bda2553),
  [#3698](https://github.com/tiann/iDroid/commit/f537d5f), Automatic dark mode preservation
  [#3460](https://github.com/tiann/iDroid/commit/a9c26e4), App cryptex installation and launchd pruning/restoration
  [#3538](https://github.com/tiann/iDroid/commit/347c19b), [#3614](https://github.com/tiann/iDroid/commit/f1a2575), and
  macOS `biometrickitd` on demand [#3438](https://github.com/tiann/iDroid/commit/41dcf5f).

## Already in ours

* The sender of a `SIGKILL` is logged [#3535](https://github.com/tiann/iDroid/commit/8bf1cc5).
* The type of a datagram socket is cached [#3296](https://github.com/tiann/iDroid/commit/a59bfeb).
* A pen tablet taken for a mouse [#3874](https://github.com/tiann/iDroid/commit/c143fb7): no host input path of ours reads a mouse. The pen is
  found by `BTN_TOOL_PEN` and has its own record ('IDPN').
* iPhone Storage [#3705](https://github.com/tiann/iDroid/commit/225b97c): ours was there first and is kept. `kIORegistryIterateParents`, the
  one part to check, is in `iokit.rs`.
* An invalid parent on task creation [#3473](https://github.com/tiann/iDroid/commit/f5b8bdf): our callers always pass their own live task.
* `deviceaccessd` on demand [#3553](https://github.com/tiann/iDroid/commit/2a689aa): already in `oneios-fwprep/src/launchd.rs`.
* Liquid Glass Lock Screen clock [#3508](https://github.com/tiann/iDroid/commit/f598cb5): `oneios-fwprep/src/data.rs` never wrote `SBDisallowGlassTime`.
* Guest DNS bridge UDP bind retry [#2565](https://github.com/tiann/iDroid/commit/b611f72): already injected by `build_ikernel_guest.rs` (`start_udp` 10 s retry).

## Not applicable or superseded

* Camera hardware AVC encoder device [#2746](https://github.com/tiann/iDroid/commit/889bb6c): superseded by OneiOS's
  system-wide `AppleVideoToolboxParavirtualizationDriver` + `CodecServer` (`oneios-encoder` `AMediaCodec` for `avc1`
  and `hvc1` with multi-threaded `StripPool` copies).
* Dynamic Island in place of the cutout [#3501](https://github.com/tiann/iDroid/commit/1782018): OneiOS keeps its own
  `UltraIslandTweak.m` for S24/S25/S26 Ultra (only the MobileGestalt display-mode cache drop was ported).
* macOS-only: home ownership [#3320](https://github.com/tiann/iDroid/commit/43c2882), `macnet.go`
  [#3700](https://github.com/tiann/iDroid/commit/268ecca), and `sparse.go`
  [#3696](https://github.com/tiann/iDroid/commit/32b070b).
* Upstream Android app / location daemon only: [#3889](https://github.com/tiann/iDroid/commit/fcd40a5) (`app/jni/video.c`
  / `VideoDecoderLink.java`) and [#3899](https://github.com/tiann/iDroid/commit/d793f86) (`idroid-location.m`; OneiOS
  builds `userland/ikernel-gpsd`).

## GPU patches

The [patch inventory](gpu-patches.md#gpu-compatibility-at-the-december-19-idroid-update) has the
counts and trees. The upstream bases did not change. Six Metal2Vulkan overlays were rebased; the
Reims and Mesa overlays apply as they are. With the pin come, for Mali phones on PanVK, colour images without
AFBC [#3818](https://github.com/tiann/iDroid/commit/7f70cb6) (by `VK_EXT_image_compression_control`, or the old
`STORAGE` probe where the driver lacks it). No other driver takes that path.

## Guest sources

Three upstream guest files changed.

* Speaker [#3446](https://github.com/tiann/iDroid/commit/ff03ee2): upstream's iPhone speaker stream is now Float32. Our host plays 16-bit PCM only and
  drops anything else, so moving the pin alone would have silenced the speaker. The guest patch keeps the stream
  and its header 16-bit, as before.
* Camera [#3170](https://github.com/tiann/iDroid/commit/7b1d5dc): upstream reads a frame's time once, before its outputs. The OneiOS pump already did,
  so only the text our patch looks for moved.
* Compute selector test [#3842](https://github.com/tiann/iDroid/commit/9aed50d): upstream's `metaltri.m` now dispatches through it. The selector
  itself came with the Reims patches ([#3579](https://github.com/tiann/iDroid/pull/3579)).

## Verification

* `runtime/ikernel`: 553 unit tests passed (5 ignored) and 6 `check_root` tests passed; `cargo check --target aarch64-linux-android` passed.
* `runtime/ikernel-gpuhost`: 100 lib + 11 bin unit tests passed (1 ignored); `cargo check --target aarch64-linux-android` passed.
* `runtime` (`xnuhost`, `onehal`, `hal_binder`): `xnuhost` 727 passed (3 ignored), `onehal` 17 passed, `hal_binder` 86/86 checks passed; `cargo clippy -p xnuhost --all-targets -- -D warnings` and `cargo check --target aarch64-linux-android -p xnuhost -p onebridges` passed.
* `oneios-fwprep`: 165 passed, 0 failed.
* `oneios-tool` `build_ikernel`: 44 passed, 0 failed (including `test_lease.c` CoreFoundation DNS/proxy suite).
* `oneios-tool build ikernel gpu --gpu-parts sources,bundle`: clean 89-commit Reims replay (`#3903` + 25 overlays), clean 145-patch Metal2Vulkan replay (tree `7135d4ca`), signed `reims-graphics.bundle` including `clock_icon_ticks.o` (`#2808`).
* `oneios-tool build ikernel guest --guest-parts gpsd,tests`: all 162 guest and ABI test binaries built and ad-hoc signed cleanly (including `kqclear` with Darwin 27 `dup3` compat shim and `abi-kqrearm` from `#3897`).
* Metal2Vulkan runtime tests: 368 passed, 1 pre-existing upstream failure (`the_product_sources_take_one_path_for_every_device`, which also fails without our overlays), 2 ignored; `sampled_view_tests::swizzled_render_target...` now passes.
* `.github/scripts/check-invariants.sh`: `invariants: ok`.

## Needs a phone

* Boot, Home Screen (ticking Clock icon), app launch, Settings, lock and unlock.
* Speaker output, and camera preview, video and stills.
* `frame:`, `touch:`, and `thermal:` lines with `frame-hint`, `queued-present`, `qos-policy`, and `home-cores` on by default, plus return to One UI closing Power HAL hint sessions and resetting DRM CRTC `CTM`.
* Night Shift / True Tone (`display colour matrix active` / `neutral`), ambient light sensor, Wi-Fi switch off/on, Maps and Compass heading, an App Store game, a Chromium app, and Siri.
