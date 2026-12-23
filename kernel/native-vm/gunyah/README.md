# Galaxy S25 Gunyah patches, by Cris

`seed/original-corecrypto.patch` is a OneiOS adaptation used only by the distributable seed build.
The native seed takes its provider from the collection that the phone prelinks. The seed packager
rejects kernels that link the internal-use source archive.

<https://github.com/crisazas>. The patches in `oneios/`, `armcpu/` and `unixnu-droidvm/` are copied verbatim from the
`ios` branch of [crisazas/OneOS](https://github.com/crisazas/OneOS/tree/ios) (commit `f7d1d9a7`, folders
`ios/patches/oneios`, `ios/patches/droid-vm-unixnu` and `ios/patches/unixnu-droidvm`). Cris contributed them under the
Apache License 2.0. The code that they change keeps its own license: this repository's MIT parts, UniXNU and
UniXNU-droidvm (APSL-2.0 / BSD-2-Clause-Patent) and Apple's open-source XNU (APSL-2.0).

Cris made them for OneiOS `c801314e` and booted iOS 27 in native EL1 on a Galaxy S25 (`SM-S931B`) with them. They
apply to this tree as it is. `kernel/build-native-vm.sh` applies them in an isolated worktree (`GUNYAH_OVERLAY=1`, the
default), so the hosted kernel never sees them. See [docs/gunyah.md](../../../docs/gunyah.md) section 5.

`storage/GunyahDataBlock.cpp` and `efi/unixnu.toml` are Cris's too, also unchanged. The build turns the storage
driver into the kernel's source with `oneios-tool kernel gen gunyah-storage`, and `oneios-tool build gunyah disk` puts
`unixnu.toml` on the boot disk. The rest of Cris's stack is the Gunyah runtime: `runtime/gunyah/`,
`runtime/scripts/oneios_gunyah.sh` and `oneios-tool build gunyah` (docs/gunyah.md section 9).

Do not edit the patch files here. Take a new copy from Cris's branch instead, so that they stay the same as the ones Cris published.
OneiOS's own are `oneios/0013-native-vm-launch-constraint-data.patch` and `oneios/oneos-gunyah-launch-constraint-data.patch`
(iOS 27.3's launch constraint data, [kernel/prelink/README.md](../../prelink/README.md)).
