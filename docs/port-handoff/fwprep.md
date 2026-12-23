# Firmware preparation port

## Image read boundaries

[iDroid #3717](https://github.com/tiann/iDroid/commit/980edf9b) and
[#3718](https://github.com/tiann/iDroid/commit/49169967) reject negative offsets in
the Go sparse bundle and sparse image readers. Rust fwprep takes unsigned offsets
and reads IPSW members and APFS directly. It checks the translated end of each
section, local header, directory entry and data descriptor against the archive.
Extraction rejects an extent crossing the image boundary before streaming the
first byte of that extent. An empty transfer buffer returns an error immediately.

Linux `cargo test --locked -p oneios-fwprep` passed 185 tests with one private
fixture skipped. Coverage includes wrapped offsets, a backing reader larger than
its archive, exact-end reads and a file ending one byte beyond the image. No boot.

## Mac Shortcuts

With the [profile vault check](../../runtime/ikernel/PORTING.md#mac-profile-vaults)
in place, [iDroid #3992](https://github.com/tiann/iDroid/commit/eb82bd14) restores
the Mac Control Center action listeners. The `mac-4` launchd pruning policy
retains `com.apple.siriactionsd` and `com.apple.linkd` on demand. Run
`out/ikernel/host/fwprep job -root DIR` with the guest stopped. From `mac-3`,
the refresh restores missing entries from the retained `launchd.plist.orig`
and `LaunchAgents.orig`. It preserves installed definitions and explicit
disables. If the original launchd cache is missing, restore the matching
backup before refreshing. The pruning stamp is independent of the registry
stamp. Linux firmware tests passed 182 with one private test skipped. No boot.

## Mac desktop preferences

For a new darwin user, [Finder starts at home](https://github.com/tiann/iDroid/commit/e83dd30f)
so a pruned Spotlight service cannot leave Recents spinning. The second
[Dock tile opens Safari](https://github.com/tiann/iDroid/commit/67cf53fa)
from the App Cryptex. Existing Dock and Finder files win. On a stopped Mac root,
Data and job preparation also [keep a wallpaper tap from hiding windows](https://github.com/tiann/iDroid/commit/3c4d2ff8)
unless the user has made a choice. The WindowManager update skips links and
broken plists and preserves format, mode, guest ownership and unrelated keys.

From `tools/oneios-tool`, `cargo test --locked -p oneios-fwprep` passed 181
tests with one private fixture skipped. Host only, no guest boot.

## Mac volume identifiers

[The Mac UUID format](https://github.com/tiann/iDroid/commit/d554c754)
retains the complete 32-bit device-name hash in a 36-character identifier.
The former first field was four characters too long. Registry refresh
migrates the exact generated values in mac-2 and mac-3 APFS volume nodes,
retaining local UUIDs and unrelated properties. The mac-4 stamp prevents
repeated rewrites. [The Rust kernel](../../runtime/ikernel/PORTING.md#registry-backed-boot-uuid)
returns that System identifier to Mac APFS clients. This does not change any phone identity.

From `tools/oneios-tool`, `cargo test --locked -p oneios-fwprep -- macos:: registry::`
passed 25 checks including an in-place migration without a retained DeviceTree.
Host only, not booted.

## GB locale on the iPhone 14 profile

[The legacy profile change](https://github.com/tiann/iDroid/commit/e59c2cf3)
applies to the exact iPhone14,7 MPUX3 stock region and regulatory code
`CH/A` and `A2649`. A GB locale switches those fields to `B/A` and
`A2882`. Firmware preparation records ownership before invalidating
MobileGestalt and atomically replacing the registry. Reapplying after a
registry rebuild rechecks the pair. Only a change it owns is undone on
leaving GB. A pre-existing UK identity, a custom model, a partial locale
update and the OneiOS V54 profile keep their device settings.

From `tools/oneios-tool`, `cargo test --locked -p oneios-fwprep -- locale:: identity:: registry::`
passed 28 tests, including interruption and retry. Host only, not booted.

## Retired boot directories

[The boot cleanup](https://github.com/tiann/iDroid/commit/674774ac)
removes the contents of `private/var/dirs_cleaner` and
`private/var/mobile/dirs_cleaner` on the stopped root. Each contains
trees already replaced at guest boot. The guest service that normally
reclaims them may never run here. The two directories themselves and
the live temporary trees stay in place. The Rust path checks each
directory component and unlinks child links without traversing them.
A cleanup error does not block boot or recovery.

The offline Data and job paths cover iOS and macOS. Local V54 preparation
also reclaims old entries when the existing default root is valid and
the session check is clear, including when the payload is current.
A check-only run skips cleanup. Host tests covered fresh and repeated
cleanup, linked parents, links in old trees, preservation of live files
and both Data paths. From `tools/oneios-tool`,
`cargo test --locked -p oneios-fwprep -p oneios-phone` passed 464 checks
with five ignored. Host only, not booted.

## Screen service repair

The v31 iPhone launchd refresh restores absent
[mirroring](https://github.com/tiann/iDroid/commit/2ec513e1) and
[recording](https://github.com/tiann/iDroid/commit/2b1227b2) jobs from
`System/Library/xpc/launchd.plist.orig`. The stock `airplayd` discovery
broker, `avconferenced` video conference service and `replayd` listeners
start on demand. Existing jobs, an explicit disable and unrelated
customizations survive. The watch and Mac policies are independent.

From `tools/oneios-tool`, `cargo test --locked -p oneios-fwprep -- launchd::tests`
passed 35 checks. Set `ONEIOS_TEST_LAUNCHD` to a private stock plist
and use the filter `-- stock_iphone_has_mirroring --ignored` to check
two offline refreshes. This passed with the 24B156 cache, including
the pairing and pass-library listeners. The local 24C69 SystemOS image
contains the shared cache but no stock launchd plist. No phone boot.
After updating the stopped root, confirm that Control Center lists
nearby receivers and that starting a recording launches ReplayKit.

## ReplayKit recording on updated roots

[ReplayKit's AVC default](https://github.com/tiann/iDroid/commit/2b1227b2)
applies when `recordingHEVC` is absent. Rust `fwprep data`, `fwprep job`,
the V54 runtime installer and the verified private copy in a firmware
migration seed the same feature flag. The watch and macOS job paths skip it.
The installer changes the domain atomically and retains its encoding,
Unix mode and Darwin metadata. A broken or redirected domain is left alone.
A manual `phone ikernel sync-v54` uses an on-device hash, reads privately and
checks the original hash again before replacing a file. A new file cannot
overwrite a choice created during sync.

Host only, not booted. In `tools/oneios-tool`, `cargo test --offline --locked
-p oneios-fwprep -p oneios-phone --lib` passed 175 firmware and 287 phone
library tests with four ignored. These include the job refresh, binary
and XML merges, stale snapshots, link handling and metadata preservation.
After staging a matching guest and graphics bundle, verify an SDR recording
plays in Photos, has populated luma and chroma and a decodable AVC key frame.
Check that ReplayKit no longer stops at the first sample with `-11834`.

## December 21 cache and registry checks

Rust now checks [v5 slide chains](https://github.com/tiann/iDroid/commit/e3042914)
against the source mapping and bounds the page table by its declared length.
It rejects [truncated final property padding](https://github.com/tiann/iDroid/commit/ed5890e1)
in a DeviceTree, including placeholder properties.

After a successful [registry refresh](https://github.com/tiann/iDroid/commit/0800a4db),
`fwprep registry -root DIR` removes stale MobileGestalt files from the mobile account
and SystemGroup containers. It skips linked directories, linked files and non-files.
The local stamps are phone 9, tablet 3, watch 3.3 and Mac mac-4. On mobile
platforms the previous generation keeps a valid customised registry byte for byte.
Only its cache and stamp change. On Mac the refresh also migrates generated volume
identifiers while retaining custom values.
Older versions regenerate from a retained or supplied DeviceTree or migrate a legacy
registry. A corrupt registry cannot pass on its stamp alone.

Host only, not booted. In `tools/oneios-tool`, `cargo test --locked -p oneios-fwprep`
passed 172 tests, including a jump into a neighbouring mapping, short padding, a
corrupt registry with a current stamp, camera service preservation and linked caches.

## A. AEA and small modules

Slice A is complete.
The macOS watermark uses the image crate with JPEG support.
Done:
- `flags.rs` (`FlagSet`), `plistx.rs` (binary/XML plist helpers), `util.rs` (`Error`, `Result`, `TICK_INTERVAL`, file/atomic helpers), `readat.rs` (`ReadAt`, `Section`, `ReadAtStream`).
- `localfd.rs` (`receive_firmware_fd`: SCM_RIGHTS single-fd handoff over private Unix socket, rejecting invalid messages and closing extra descriptors).
- `localipsw.rs` (`open_local_ipsw`, `parse_local_ipsw`, `IpswMember`, `LocalIpsw::section`, `LocalIpsw::tree`, ZIP64 and CRC verification).
- `aea/` (`Metadata`, `read_metadata`, `info`, `fetch_fcs_key`, `FcsDial`, `DEFAULT_DIAL`, `decrypt`/`decrypt_file`, `Reader`, `Compression`; LZFSE/LZVN/LZBITMAP/LZMA/ZLIB codecs, SHA-256/Murmur64 checksums, multi-threaded cluster decrypt + padding verification, concurrent LRU single-flight `ReadAt` reader).
- `identity.rs` (`IDENTITY_FILE`, `PHONE_MODEL`, `panel_for_model`, `write_identity` using `registry::DtNode::prop`).
- `lib.rs` (`USAGE`, `dispatch`, `run`, `main_args` matching `main.go` subcommand dispatch and exit codes 0/1/2).

Checks: `cd tools/oneios-tool && cargo test -p oneios-fwprep --offline` passes (58/58 tests, 0 warnings); `rustfmt --edition 2021 --check` passes on all slice A files. Not booted on phone (host-tested only).

## B. Cache and registry

The ordered OSSerializeBinary values, DeviceTree and registry node types, and shared service helpers are available to the macOS port. The remaining registry, migration, and cache logic is in progress. The workspace check reached fwprep but was blocked by unfinished data, launchd, and macOS modules.

## C. macOS

## D. Launchd, image, install, data, and camera
