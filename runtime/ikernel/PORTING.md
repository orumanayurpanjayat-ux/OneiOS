# Porting kernel/ to Rust

`runtime/ikernel` started as a Rust port of iDroid's `kernel/` (tiann/iDroid `2340844`, GPL-3.0-or-later).
The [reference checkout](../../docs/references.md#native-runtime-reference-pin) is
`external/ikernel-oneios/kernel`. See the [backport review](../../docs/port-handoff/idroid-c5efe1f5.md)
for changes already integrated and remaining differences.

## Registry-backed boot UUID

[`kern.bootuuid`](https://github.com/tiann/iDroid/commit/6e739b2a) names the
Mac System volume. The registry caches its string while holding the loader lock.
A guest lacking this volume gets `ENOENT`. The per-boot `kern.bootsessionuuid`
remains independent. From `runtime/ikernel`, `cargo test --locked -- iokit::tests::bootuuid bsd_sysctl::tests`
covers both results, the terminating NUL and the output boundary.

## Mach port limits

[New receive rights](https://github.com/tiann/iDroid/commit/14f86cca) start at
five messages. CoreMedia can reserve ten more without exceeding the existing
1,024 maximum. Explicit limits and the `port-limit` switch still apply.
`cargo test --locked -- ipc::tests` covers the sixth send timing out, extending
the queue, and [the 16,383 port descriptor boundary](https://github.com/tiann/iDroid/commit/d426a125)
with inline and out-of-line names together.

## Mach object ownership

Under [port or name exhaustion](https://github.com/tiann/iDroid/commit/4b6fe7cf),
new semaphore, thread and timer ports return `MACH_PORT_NULL`. A failed thread
restoration keeps the owner's existing port alive. Handle-backed objects retain
their single release hook. The `ipc::tests::full_tables` test fills each table,
checks the owner chain and restores a previously unnamed thread.

## Kernel notification identity

[Kernel-generated IPC](https://github.com/tiann/iDroid/commit/f740fb17) carries
the XNU security token `{0, 1}` and a zero audit token. Task messages snapshot
their sender at send time. `ipc::tests::kernel_sends` checks both peek and
delivery, including a no-senders notification and the receive port's context.

## Wi-Fi scan generations

[First scan delivery](https://github.com/tiann/iDroid/commit/ea2d3cec) uses
xnuhost's per-subscriber `SCAN_DONE`, sent on real and reused completions.
`CURRENT_NETWORK` already has its own radio record. Each of up to eight active
Apple80211 readers pins one complete list until its own final `EIO`. A second
reader cannot replace a list in progress. Observing a radio power-off through
either a local request or another client's state clears the list and cursors.
A changed power-cycle counter at offset 100 in `GET_STATE` also invalidates
the scan view when the radio turned off and back on between state reads.
A Control Center disconnect keeps them. Pages from different generations
are discarded and retried once. `cargo test --locked -- wifi::tests` checks
interleaved cursors, an empty cache, a rollover during paging, and a second
rollover. From `runtime`, run `cargo test --locked -p xnuhost --lib -- net_uplink::`
for host scan completion and event socket fan-out.

## Thread policy test

`cargo test --locked a_policy_reaches_the_thread_its_port_names` initializes
its own task and protects the shared port table until the worker exits. It
can run alone or alongside the tests that exhaust the available port names.

## Fallible Mach receive

[Mach receive copyout](https://github.com/tiann/iDroid/commit/bfb3e0a5)
returns `MACH_RCV_INVALID_DATA` if a header, descriptor, body, trailer or
auxiliary vector cannot be delivered. Arm64 stores retry ordinary CoW and
remote mapping faults before returning an error. Rollback drops only rights
inserted for this delivery and frees its out-of-line mappings. An oversized
message stays queued with `MACH_RCV_LARGE`. The two most common rights fit on
the stack, with no per-descriptor syscall on Android.

`cargo test --locked -- ipc::tests::receive_ mach::tests::msg2` uses actual
protected pages, checks no writes on a timeout or send-only vector, and covers
merged send/receive rights, send-once notification and mapping retirement.
The Android arm64 binary linked. Its fault landing path still needs a device
run. OneiOS fwprep currently restores mode and owner metadata only, so the
upstream HFS FinderInfo cleanup has no equivalent attribute to remove.

## IOSurface attachment publication

[Bulk-only metadata](https://github.com/tiann/iDroid/commit/8624d14f) publishes
a dictionary size of eight bytes and seed three. A full selector 27 update
holds the local mapping and the same shared lock as selectors 9 to 11.
`iosurface::tests::bulk_attachments` verifies the exact empty dictionary,
missing and partial input, the next keyed seed and preservation of keyed data.

## Kqueue readiness

A regular kqueue's nonblocking eventfd now reflects [the first and last
ready knote](https://github.com/tiann/iDroid/commit/393d2876). `EV_CLEAR`
watches get one edge per drain and refill. Partial batches leave the queue
readable. Disabling or deleting the last ready entry clears it. Duplicated
descriptors share this state and keep the internal eventfd nonblocking.
`cargo test --locked -- kevent::tests bsd::tests` covers poll, select,
nested queues, close with waiters and the guest flag setters.

## Thread control and timing

[Self-suspend](https://github.com/tiann/iDroid/commit/5f3f8bc5) increments
the count and parks on return to the guest. [Signal zero](https://github.com/tiann/iDroid/commit/c94e63f3)
checks the kernel thread in the caller's task, including after pthread exit.
[Unsupported state requests](https://github.com/tiann/iDroid/commit/ed132c9c)
are reported once per flavor and count pair in a bounded table cleared on fork.

The existing wait path returns [`KERN_ABORTED`](https://github.com/tiann/iDroid/commit/9bfeddca)
on interruption and uses a wide timespec calculation even across the
[64-bit nanosecond boundary](https://github.com/tiann/iDroid/commit/8891c7c2).
`cargo test --locked -- signals::tests mach::tests commpage::clock_tests`
covers both edges, balanced suspension, resumption by another thread and
the signal-zero result after exit.

## Atomic pselect

[iDroid #3777](https://github.com/tiann/iDroid/commit/de68fdd8)
shares the pending signal check between `sigsuspend` and both masked `pselect` calls.
Block deliverable host signals before the check, use `ppoll` for the temporary mask and
restore the host mask on all exits. A queued or delivered signal reaches the guest
handler under the temporary guest mask and sigreturn restores the original mask.
The isolated host test exercises a blocked real SIGUSR1, queued guest signals, a
readable socket, zero descriptors, timeout and EFAULT. Android link checked, not booted.

## Guest pipe EOF at image replacement

[iDroid #3776](https://github.com/tiann/iDroid/commit/6235e64d)
tracks anonymous pipes marked by guest `pipe2`, `fcntl`, `FIOCLEX`, fd guards and `dup3`.
After spawn actions or a guest exec, only matching pipe inodes still marked CLOEXEC
close. Fileport rights live in the keeper's private descriptor table. The AIO queue
is released before a possibly lingering descriptor replacement while a slot lock
still protects submissions. A fork takes a consistent snapshot and rechecks pending
destinations in the child. Host tests check EOF before child exit, unmarked and
reused slots, FSEvents and both sides of a fork racing replacement. Android linked.
The pinned guest `abi-exec_pipe` and `openlock` still require a device run.

## Host VM statistics

[iDroid #3994](https://github.com/tiann/iDroid/commit/91e82e74)
implements the 12/14/15-word legacy and 24/38/40-word wide statistics replies.
Both count 16 KiB guest pages from one Linux meminfo snapshot. Missing occupancy
or an undersized caller returns KERN_FAILURE. Unsupported Darwin event counters
stay zero. This reporting does not change the RAM reserve or pressure policy.
Host tests cover the full Mach wire replies and a synthetic snapshot. The remap
test now creates its IPC task before checking flags, so filtered runs work too.
Android linked, no boot.

## Resident pages in VM regions

[iDroid #3887](https://github.com/tiann/iDroid/commit/9521395b)
returns five words for VM_REGION_TOP_INFO. Each guest page counts once if
any of its host pages is resident. Short and full region-recurse requests
receive a depth-zero leaf, with a 64 MiB scan bound on the full form.
Both operations stay within the calling guest task. There is no remote task-info
port implementation here. Host tests use real shared and private mappings with
guard pages, including two writes in the same 16 KiB page. Android linked,
no device run.

## Memory pressure after a restart

The 0.1.110 capture logged 35 jetsam kills, four of MercuryPosterExtension.
The last two were 20.69 seconds apart at levels 10 and 11.
[iDroid #3856](https://github.com/tiann/iDroid/commit/b4fb2650)
backs off repeated successful kills of one executable from 20 to 640 seconds.
A quiet path resets after two intervals. Severe pressure still uses 20 seconds.
When the One UI return reserve is at risk a fallback pass can use that same floor
after other candidates in the tier. The 12% and 6% thresholds, 8/16 process limits,
camera and protected-daemon exclusions, WebKit rules and reserve are unchanged.
Within each pass the [S23 Ultra priority rules](https://github.com/akshaynexus/OneiOS/commit/8bfd9dbc)
still select lower-priority tasks first. The process table is checked again
before delivery. A promoted task or a process running a different executable
is skipped without using the budget or recording a restart for its old path.

On macOS, [#3982](https://github.com/tiann/iDroid/commit/1410b2f9)
and [#4027](https://github.com/tiann/iDroid/commit/861e890d) keep attached
wallpapers and interactive panes until severe pressure or the last reserve pass.
Host tests cover doubling, saturation, emergency reuse, reset, bounded eviction
and extension selection. Android linked, no device comparison yet. Check repeated
`ikernel: jetsam:` paths and intervals, memory level and the return log together.

## Pseudoterminal ownership

[iDroid #3836](https://github.com/tiann/iDroid/commit/af98ebaa)
records TIOCPTYGRANT under the granting task's real user in the shared guest
process table. A stat of the far end reports that user and group tty (4), even
to another caller. A new master clears the recycled number. The host node and
mode are untouched. Host tested with a real devpts pair and changed guest user,
Android linked, no boot.

## Installer links and directory enumeration

[iDroid #4007](https://github.com/tiann/iDroid/commit/37b7b0a2)
uses the parent directory's recorded guest ownership where a symlink cannot
carry its own xattrs. The no-follow flag reaches both the name lookup and
the attribute operation. Clearing quarantine on a link returns ENOATTR,
including via its O_PATH descriptor. Real bad descriptors keep EBADF.
[iDroid #4100](https://github.com/tiann/iDroid/commit/3e42983f)
also lets mkbom enumerate directories opened with O_SYMLINK. Link fstat
and lstat agree on device and inode per
[#3215](https://github.com/tiann/iDroid/commit/d5a2e021).
Host tests verify a staged link, dangling link, target preservation, atomic
create/replace flags and real getdents. Android linked, no installer boot.

## Uncompressed package data

[iDroid #4101](https://github.com/tiann/iDroid/commit/40aed298)
returns ENOTSUP on path and descriptor attempts to set `com.apple.decmpfs`.
AppleFSCompression can then keep the original data fork. There is no transparent
decompressor in this guest filesystem. The host test checks that no attribute
was written and the BOM bytes are unchanged. Android linked, no device run.

## Finder copy permissions

[iDroid #3215](https://github.com/tiann/iDroid/commit/d5a2e021)
uses root and group admin (80) for the Mac Applications directory, root and
wheel for unmarked children and user 501 with staff (20) in the home directory.
An explicit root and wheel owner is preserved. Finder's metadata read rights
no longer request write access to a sealed volume. Mac access checks include
supplementary groups and apply a virtual mode to the opened inode before
truncating. Host tests grant and revoke group access on real files, preserving
the data on denial. Android linked, no Finder run.

## Sealed System timestamps

[iDroid #3798](https://github.com/tiann/iDroid/commit/fe8bd7f1)
uses whole seconds for a Mac sealed System file's times across stat, fstat,
getattrlist, process vnode queries and clone sources. The underlying image
keeps its actual subsecond values. Data files still expose nanoseconds.
An isolated host test checks both volumes, both vnode reply shapes and
a real clone into Data. Android linked, not booted.

## Mac casefold volumes

[iDroid #3633](https://github.com/tiann/iDroid/commit/e9e8c479)
uses FS_IOC_GETFLAGS on a directory, or the parent of a regular file, for
_PC_CASE_SENSITIVE and VOL_CAP_FMT_CASE_SENSITIVE. Unknown or unsupported
filesystems remain case-sensitive. The optional `--casefold-volume PATH`
records a distinct fsid for one existing casefold directory under
`/Users/darwin/`. The initial walk rejects links, ambiguous components and
folding or unknown parents. Renaming a mount or its ancestors is busy, and
cross-volume moves and links return EXDEV. No host flags change. Tests check
real path and fd APIs and a real directory walk with the flagged inode
injected. Android linked. No casefold-enabled host volume or Mac boot tested.

## Guest audit record submission

[iDroid #3807](https://github.com/tiann/iDroid/commit/c580108d) fixes macOS
`shutdown` stopping at `au_close` before contacting launchd. With no guest
audit trail configured, syscall 350 accepts a guest root record of up to
32,767 bytes. It checks the effective identity before the length, never reads
the payload and never contacts Android's audit or power services. The host
test covers the limit, oversized records and an assumed non-root identity.
Guest restart has not been tested on a phone.

## Process birth and guest arguments

[iDroid #3838](https://github.com/tiann/iDroid/commit/d6b1fdd0) fixes `ps` and
`pkill -f`. The Rust process slot takes a wall-clock timestamp at creation once.
Fork and spawn get a new timestamp. Exec preserves it. `kinfo_proc` and
`PROC_PIDTBSDINFO` return the same seconds and microseconds. Each exec publishes
its path, UUID and up to 1 KiB of complete initial arguments together. Fork copies
that image. `KERN_PROCARGS2` is read-only for root or a matching effective UID,
excludes exited processes and never returns environment variables. Linux tests
exercise the real sysctl copyout, 8-byte path padding, size-only and short reads,
exec replacement and identity checks. `abi-psinfo` is built, unbooted.

## Sealed linker scans and VM reset

[iDroid #3890](https://github.com/tiann/iDroid/commit/bdfd9def) limits work repeated
on exec. For sealed macOS dyld, the Rust loader indexes at most 16,384 candidate
instruction offsets in a segment. The file identity includes device, inode, size,
mtime, ctime, slice offset and length. Other segments, mutable files and larger
indexes keep the full scan. The guest always gets fresh writable mappings, checked
instructions and branches computed for the current slide. Ordinary exec also
clears allocator bits only through the highest range touched outside the permanent
commpage reservation. It rebuilds the bound from the retained read-only cache.
Host tests compare fresh and indexed mappings and changes in file identity. An
isolated VM test exercises both halves of the address space and the retained range.
No device speedup has been measured.

## Mac directory descriptors

[iDroid #3895](https://github.com/tiann/iDroid/commit/f60582e2) avoids walking a
sealed System directory again for `fchdir`, `__pthread_fchdir` and
`getattrlistbulk`. The descriptor must identify an in-root parent. Truncated
descriptor paths fail. Deleted and writable paths including `/usr/local`,
`/System/Volumes` and `/System/Library/Caches` stay on the component walker.
An immutable directory's inode is read once per bulk call that requests the
parent. A thread-local cwd keeps checking inode and device on relative lookups.
Linux tests cover both current-directory scopes, bulk results and rejection
outside the root. Android linked. Not booted.

## Optional direct Mac lookup

The second part of [iDroid #3895](https://github.com/tiann/iDroid/commit/f60582e2)
is `--direct-lookup` for standalone macOS guests. Use it only where host
syscall filters permit `openat2`. It validates an absolute path below
`/Applications`, `/Users`, `/Library` or `/private/var` on each use.
A lookup never follows links. Dot components, trailing slashes, failures and
descriptor or fork contention fall back to the guest walker. Directory changes
reuse the resulting stat where available. Host tests cover replacement by a
guest-absolute symlink, current directory checks and the fork and dup gates.
Android linked. The option stays off by default.

## Guest platform categories

[iDroid #3961](https://github.com/tiann/iDroid/commit/b52b9ca3) distinguishes
migrated system apps from third-party apps in both iOS bundle directory
spellings. A teamless app there must have a `com.apple.` signing identifier
to receive the guest platform bit. Status and validation category share this
decision and preserve entitlement flags. Non-platform ad hoc and IDROIDAPPS
builds report development. Category 4 is the fallback for other non-platform
binaries. These are guest ABI classifications, with no CMS verification or
effect on host permissions. Linux tests cover the path boundaries, identifiers,
teams and flags. Android linked. Not booted.

## Mac profile vaults

[iDroid #3992](https://github.com/tiann/iDroid/commit/eb82bd14) lets macOS
Shortcuts verify its sandbox. Even a root guest process that has entered a
profile receives `EPERM` for a directory-open or either listing call on a
storage class ending in `sandbox_profile`. Check the descriptor, including
one opened before sandbox entry. Quick Look's cache and other classes stay
available. Linux tests exercise real directory attributes, including a long
class, on both sides of sandbox entry. Pair this kernel with the
[Mac agent refresh](../../docs/port-handoff/fwprep.md#mac-shortcuts).

## Guest container identity and temporary exceptions

[iDroid #3996](https://github.com/tiann/iDroid/commit/6325c3eb) and
[#4021](https://github.com/tiann/iDroid/commit/d17ee410) apply to the Rust
Sandbox syscall path. The first matching targeted token may set the process's
own container. Subsequent offers extend access to their complete subject (up
to 1,023 bytes) until handle release or exec. Read-only and read-write
absolute-path exceptions in the executable's XML operate on path components,
survive fork, and cannot be revoked as handles. Even a root path exception
excludes the keychain and keybag directories.

This is guest file-query compatibility for `sandbox_check` in a container.
An unrelated process cannot query a private handle table. OneiOS still uses
guest mode checks and profile vaults for actual file access. It has no general
SBPL evaluator, and this code grants no host permissions. Host tests cover
the real issue, consume, query, release and exec transitions, truncation,
the XML byte budget and protection of credential stores. Android linked.
Mac widgets and file access on a device remain untested.

## ARMv8 signal-frame compatibility

[iDroid #3808](https://github.com/tiann/iDroid/commit/22bd755c) handles a
WebContent SIGILL at `frint32z d31, d0` on older ARM cores. The Rust SIGILL
path decodes the scalar FRINT32/64 Z and X forms only where Linux reports
no FRINTTS. It rounds the saved bits directly and preserves FPCR, exception
traps and sticky FPSR flags. CPUs without SB use a full barrier. CPUs without
DIT read it as clear and ignore writes. No software timing guarantee is
implied, and the commpage still reflects hardware capabilities.

The host suite checks both precisions and widths, all rounding modes, random
encodings, boundary cases and full signal frames. Android linked. An older
phone still needs a Safari run with no corresponding WebContent SIGILL.

## Mach matching notifications for hotplug services

The CarPlay digitizer in [iDroid #4217](https://github.com/tiann/iDroid/commit/b9405663)
needs live IOService iterators. A matching iterator now has its own tagged
wake port in Rust IPC. Message 53 carries the iterator right and 72-byte
header. A general-interest notification still carries its provider descriptor.
Registration copyout activates both kinds, and releasing the last right
withdraws unread callbacks. Registry object rights use both slot and generation.

Host tests check the kernel and guest header sizes, coalescing, right cleanup
and object replacement, alongside the existing modem and battery tests.
Android linked. No receiver or phone was used.

## External CarPlay digitizer

[iDroid #4217](https://github.com/tiann/iDroid/commit/b9405663) runs in
[IOHIDResource](src/iokit/car_touch.rs) behind the existing iPhone CarPlay
gate. Only `/usr/libexec/airplayd` can supply the 109-byte two-finger layout.
The pre-fork queue carries complete 12-byte snapshots with monotonic timestamps.
The consumer service's shared futex wakes backboardd for hotplug and input.
The reader owns the HID mapping, registry generation and contact state.
Ordinary phone touches never select this service.

Run `cargo test --locked -- iokit::car_touch::` from this directory for
the descriptor, fork, Mach notification, event queue and replacement tests.
See [CarPlay](../../docs/carplay.md#receiver-touch) for remaining receiver checks.

## Mac panel motion

The [iDroid pointer pacer](https://github.com/tiann/iDroid/commit/8487278c)
now runs in the Mac guest's panel reader. `IDPT` reports a five-button mask, an
absolute flag and two floats. `IDTP` and the Mac `IDTC` fallback feed the existing
trackpad. Only a button-free absolute hover can replace an older sample. Drags
and trackpad moves retain times and order in groups of up to eight. An idle
reader with queued motion waits for bytes or the refresh deadline. A transition,
another source or disconnect flushes the group. Button changes include HID button
children, and disconnect releases only that source. Untimed taps use nanoseconds
for the 300 ms drag threshold. The iPhone digitizer stays unpaced.

The Rust display path has no separate cursor image channel or WindowServer
cursor sample clock. Image comparisons and tick alignment need such a producer.
Linux passed 67 panel, pointer and IOKit tests including a socket disconnect
and multi-source ownership. Android arm64 linked. No guest boot.

## IPC checks

The POSIX named semaphore counter counts permits. After incrementing it, wake futex
waiters without another increment ([iDroid #478](https://github.com/tiann/iDroid/pull/478)).
Work-interval and audit-session handles own no permanent kernel reference. Their
ports retire with the last send right ([iDroid #1748](https://github.com/tiann/iDroid/pull/1748)).
The [signed IPC check](tests/ipccheck.c) exercises both paths in the installed Rust runtime
through `oneios-tool phone ikernel ipccheck` with the V54 root stopped.

The [backport suite](tests/backportcheck.c) checks the wait and signal rights
together, exercises an aligned VM mapping and task headroom, sends a loopback
UDP batch and cycles 6,000 queues after using an alias. The command
`oneios-tool phone ikernel backportcheck` also runs iDroid's `workgroup`,
`once`, `kqclear` and `exitquiet`. See [the second pass](../../docs/port-handoff/idroid-next.md)
for the exact upstream changes and the phone results.

## Native media I/O

For [AirPlay HEVC](../../docs/port-handoff/airplay-mirroring.md),
[the loader](src/loader/airplay.rs) applies iDroid's
[phone-11](https://github.com/tiann/iDroid/commit/2ec513e1) rate-control
selection only in the verified AVConference sender. The private cache
write forces remapping on the next exec. Cameras, ReplayKit and the
on-disk firmware retain their original code.

[Datagram controls and watermarks](../../docs/port-handoff/airplay-mirroring.md#video-datagrams)
follow XNU for Network.framework sends. Per-descriptor socket kinds avoid
extra host calls per packet. TCP keeps autotuning and UDP keeps its buffer floor.
[NECP delegation](src/bsd_net/delegation.rs) preserves policy bytes and
unread results across descriptor transfers. Cross-process offers occupy
one bounded slot in the session's existing shared arena.

The [file worker](src/bsd_aio.rs) implements the positional regular-file subset used by
MediaToolbox with `SIGEV_NONE`. A running operation owns its buffer until completion.
Close, descriptor replacement and exec drain outstanding work. Forked children start
with an empty queue. Mach receive notifications carry the registration generation
through the IPC watcher so stale callbacks cannot activate a recycled knote.
See [playback validation](../../docs/port-handoff/boot45-playback.md).

## GNSS at fork

OneiOS adapts [iDroid #4162](https://github.com/tiann/iDroid/pull/4162) to the
[guest GNSS transport](../../docs/port-handoff/idroid-gnss-fork.md). Guest fork
and spawn take the socket, descriptor and fix locks across the host fork. The
child keeps its inherited descriptors and starts with an empty fix and status cache.

## Conventions

- One Rust module per C++ file pair: `kernel/foo.cpp` + `kernel/foo.h` -> `src/foo.rs`. C++ namespaces
  (`idroid::foo`) are the module; names are kept (snake_case functions, `kConstant`, `g_global`), so the lints for
  case are off crate-wide.
- Log text is byte for byte the C++'s: `logf!`, `ilog!`, `fatal!` take the same printf format and C-typed arguments
  and format with the C library's snprintf (`src/log.rs`).
- C++ globals: an aggregate (`char buf[N]`, a struct) is `global::Global<T>` with the C++ rule for who writes it
  (start-up only, or under the lock that guards it); a scalar is an atomic with Relaxed loads and stores. A C++
  global with a dynamic initialiser that runs before main uses `.init_array`.
- The Linux arm64 ABI that the C++ takes from system headers (ucontext_t, sigcontext records, HWCAP bits, errno, and
  what the libc crate does not export on Android: `dup3`, the `_PRIVATE` futex ops, `FUTEX_WAITERS`,
  `FUTEX_TID_MASK`, `SCHED_OTHER`) is in `src/sys.rs`. Use `crate::sys::X` there, not `libc::X`.
- `unsafe` is fine where the C++ does raw memory, system calls or shared memory; each block says why it holds.
- A function is ported in full or is `todo_port!("file.cpp: name", args...)` and listed in its part's handoff note.
  No stubs that pretend to work.
- `src/entry.S` adapts `kernel/entry.S` with [RCpc2 guest memory helpers](../../docs/port-handoff/idroid-rcpc2.md).
  The build script assembles it with the NDK clang for Android arm64.
- `src/gen.rs` holds the trap and MIG name tables that build.rs generates from `gen/*.inc` (copies of
  `kernel/gen/*.inc`).
- `main()` (main.cpp) is built with `--features main` until every module it calls is ported.

## Build and test

```sh
cd runtime/ikernel
cargo fmt --all --check
cargo check --target aarch64-linux-android            # the groups' base
cargo check --target aarch64-linux-android --features main
cargo test                                            # host unit tests (x86_64)
cargo build --release --target aarch64-linux-android --features main   # the static ikernel binary
```

The linker is `runtime/ndk-cc` (the NDK's aarch64-linux-android30-clang), linked static (`.cargo/config.toml`).
