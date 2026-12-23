# CI compile caches

The Linux host-test and runtime jobs restore Cargo artifacts after selecting the
Rust toolchain. The cache includes workspace crates, the machine-smoke Android
targets, and the native iKernel and GPU host build targets. Only trusted pushes
to main save these caches.

Cargo still checks its inputs and rebuilds stale crates. The test and package
commands continue to run on a cache hit. A first run is cold; compare the
Cargo step durations and cache restore time against the next applicable run.

## Linux Reims/Metal and Turnip

The `ikernel-android` job restores distinct Reims/Metal and Turnip build caches. Each key
tracks the corresponding patch series, source pins, build recipe, compiler
environment and absolute build paths. Changes to one overlay series do not
evict the other cache. The builder still checks the patched source, invokes
Cargo and Meson/Ninja, and stages the Android iKernel binaries, host Reims
library and compiler, Turnip, Vulkan shim, hooks and notices. This job runs in
parallel with macOS Reims. Packaging downloads the Android outputs from the
same run, verifies the checkout and SHA-256 manifest, and stages them using
`IKERNEL_DIR` alongside the separately verified signed guest outputs. The
finished package still runs its full content, Android ELF and checksum checks.
Compare plan-to-runtime elapsed time, including artifact transfers and queue.

Before restoring these build outputs, the runner keeps its installed CMake,
Ninja and other system tools when they meet the minimum versions. Only missing
tools are downloaded from Ubuntu. An exact cache keyed by runner image, Ubuntu
source configuration, installer revision and UTC week stores the authenticated
package downloads; only pushes to main write it. A missing or unusable cache
falls back to the signed Ubuntu sources. The build cache still fingerprints
the effective build tools after setup.

Neither cache stores the packaged runtime or the signed iOS guest. A cache
miss is a normal source build, not a reason to skip a check.

## Hosted XNU stage

Hosted XNU builds in parallel with Android iKernel and the Android phone CLI.
Final packaging consumes their artifacts from this run after checking each
commit and digest. It still stages the pinned kernel and guest inputs and
verifies the resulting archive. Only compiler outputs are cached across runs.

## Parallel package tests

The existing package suite starts as soon as the same-run Linux CLI is ready,
alongside macOS Reims. It never reads the Mac build artifacts. Its cache is
separate from production packaging because the test suite builds a synthetic
version. The existing `runtime` check passes only if both the package suite
and the verified runtime package job pass. The release still requires that
same check.

## Packaging Cargo targets

Both Linux package lanes explicitly restore the host and Android
`tools/oneios-tool/target` and the runtime's separate dynamic and static Android
targets. These caches retain Cargo's outputs and fingerprints, including the
binaries, instead of relying on the workspace cache's profile cleanup.
The base key covers the runner image, toolchain, workspace path, NDK and
reference pins; the exact key also covers checked-in build inputs. A source
change can restore from the compatible prefix and let Cargo rebuild stale
inputs. Fixture builds and production builds have separate keys, and only
successful trusted pushes to main save them. The production build still stamps
the phone tool with the current release inputs and verifies the freshly staged
package. No release archive, guest asset or test result is restored.

When comparing warm performance, check both the restored key and the host
oneios-tool and Android package build durations. A restore alone does not prove
that Cargo reused every crate; link steps and changed version inputs can still
require work.

The two Linux package jobs compile their host-only `oneios-tool` without
link-time optimization in the host build step. The host override does not persist
to the production package step: shipped Android runtime and phone CLI builds
still use their normal release profiles. Cargo checks the changed host profile when
restoring compatible older cache entries. Compare the host compile and the
whole job elapsed time; release package contents and verification are unchanged.

The fixture suite also disables LTO when building its throwaway `0.0.0-test`
Android binaries. It still compiles, stages and validates real ARM64 binaries,
exercises the same refusal checks, and requires two complete builds to produce
byte-for-byte identical archives with normal release compression. Later
synthetic variants use faster compression; both stage-reuse paths must still
produce the same canonical tar stream. The faster encoder is refused for any
version other than the synthetic v0.0.0-test.
The existing production package job still builds and checks the normal
LTO-enabled release artifacts on every applicable run.

## Shared Linux CLI

The Linux producer builds its host CLI without downloading the Android NDK or
adding Rust cross targets. The Android build runners still select the
pinned NDK and their own Rust targets. They use the same-run Linux CLI after
checkout and SHA-256 verification rather than compiling their own copies. The
final assembly job uses the NDK tools for ELF verification without Rust setup.

## macOS Reims host compiler

The Reims workflow uses an optimized macOS-only `oneios-tool` to orchestrate
the iPhoneOS build. It disables link-time optimization and debug line tables
for that host command only and caches it in a separate namespace. The host
executable is not distributed. The separate guest build, signing,
architecture checks and artifact hashes are unchanged. Compare the timed
host build and the complete Reims job on GitHub; a cache hit is not a
substitute for either measurement.

### Verified guest reuse for maintainer PRs

A repository-owner PR from this repository targeting `main` can restore an
already-verified main guest cache on Linux when all guest producer inputs
match. The comparison uses Git's synthetic PR merge commit and the existing
guest fingerprint, ignoring only the standalone package command source and the CLI README.
A missing or corrupt cache fails the runtime gate rather than silently
falling back to the Mac runner on this lane. Forks and release runs do not use
this lane, and guest input changes keep the fresh producer. This reuses the
signed files, not the SDK, and does not replace a fresh Linux iOS build.
After merge, main can compare its previous commit the same way, verify the
existing cache on Linux, and seed the new exact key for later runs.

## Exact CLI reuse and APK test balance

The CI Linux and Android CLI producers can restore the executable and a digest
only on an exact input/toolchain hit. They verify the cache, then issue new
same-run artifacts with the current commit record. The Android lane still runs
the usual strip and ABI check, and its key includes the requested version,
pinned NDK and compile epoch. Release and manual versioned builds still compile;
only main CI seeds the exact caches. A miss uses the regular Cargo build.
The non-distributed Linux orchestrator uses optimization level 1. The delivered
Android executable still uses the unchanged release profile.

The Linux APK script matrix applies a tracked test-only split from OneOS #30
to the checked-out OneOS sources so the Samsung cases can run independently.
The same job also applies a test-only watchdog limit to five fake tools,
without changing Android’s real check deadlines or timeout coverage.
The release APK and its pin do not use the patch. If the split is already in
OneOS, or the upstream tests have changed and the patch no longer applies, the
sharder discovers and verifies every test from the unchanged checkout. Remove
the overlay when the split is in the tracked app branch.
