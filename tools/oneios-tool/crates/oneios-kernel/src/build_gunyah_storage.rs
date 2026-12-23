// SPDX-License-Identifier: Apache-2.0
//! `oneios-tool kernel gen gunyah-storage` (was build-droidvm-storage-linux.py of Cris's OneOS `ios` branch,
//! crisazas/OneOS 732c97e, Apache-2.0).
//!
//! The disks of the native-VM (Gunyah) kernel: build/droidvm-source-storage/libDroidVMSourceStorage.a.
//!
//!   IOBlockStorageDevice.cpp     IOStorageFamily's public class, registered late below the original class
//!                                (the hosted kernel's `gen storage` does the same with another class name)
//!   NativeVirtioBlock.cpp        Droid-VM-UniXNU's verified virtio-mmio block disk with UniXNU-droidvm's patches
//!   GunyahDataBlock.cpp          the data disk on the Gunyah shared region (kernel/native-vm/gunyah/storage)
//!   DroidVMSourceStorage.cpp     UniXNU-droidvm's start function, with the Gunyah data disk in place of the RAM disk
//!   DroidVMSourceRootPolicies.cpp, verified_root.c, xnu_crypto.c   the verified root of the three iOS disks
//!   RootAnchor.c                 the owner's public key: `oneios-tool build gunyah policies` writes it
//!
//! Run by UniXNU's driver in the native-VM build tree (kernel/build-native-vm.sh with the Gunyah overlay, whose
//! 0006 patch adds the command to board.toml's archives). ONEIOS_GUNYAH_ANCHOR names RootAnchor.c; without it,
//! out/gunyah/verified-root/RootAnchor.c of the repository.

use crate::gen::{self, fail, Ctx};
use anyhow::Result;
use std::path::{Path, PathBuf};

const LATE: [&str; 3] = ["IOBlockStorageDevice.cpp", "NativeVirtioBlock.cpp", "GunyahDataBlock.cpp"];
const MACRO: &str = "OSDefineMetaClassAndAbstractStructors(IOBlockStorageDevice,IOService)";
const REGISTRATION: &str = r#"
extern "C" const OSMetaClass *native_source_storage_parent(void);
OSDefineMetaClassWithInit(IOBlockStorageDevice, IOService, )
IOBlockStorageDevice::MetaClass::MetaClass()
    : OSMetaClass("UniXNUBlockStorageDevice", native_source_storage_parent(), sizeof(IOBlockStorageDevice)) {}
OSDefineAbstractStructors(IOBlockStorageDevice, IOService)
OSDefineOperatorMethods(IOBlockStorageDevice)
"#;
/// NativeVirtioBlock.cpp's kernel map protection, in the form this XNU exports.
const VIRTIO_EDITS: [(&str, &str); 2] = [
    ("#include <vm/vm_map.h>\n", "#include <vm/vm_map.h>\n#include <vm/vm_kern_xnu.h>\n#include <mach/mach_vm.h>\n"),
    (
        "vm_map_protect(kernel_map, verifiedStorage, verifiedStorage + verifiedStorageBytes,\n      VM_PROT_READ, TRUE)",
        "mach_vm_protect(kernel_map, verifiedStorage, verifiedStorageBytes,\n      TRUE, VM_PROT_READ)",
    ),
];
/// DroidVMSourceStorage.cpp starts the Gunyah data disk where it started the RAM disk.
const SOURCE_STORAGE_EDITS: [(&str, &str); 3] = [
    (
        "extern \"C\" void source_storage_ram_init(void) __asm__(\"__GLOBAL__sub_I_NativeRamBlock.cpp\");",
        "extern \"C\" void source_storage_gunyah_data_init(void) __asm__(\"__GLOBAL__sub_I_GunyahDataBlock.cpp\");",
    ),
    (
        "    \"    'IOClass'         = NativeRamBlock;\"\n    \"    'IOMatchCategory' = NativeRamBlock;\"\n    \"    'IOProviderClass' = IOResources;\"\n    \"    'IOResourceMatch' = IOBSD;\"\n    \"    'IOProbeScore'    = 1000:32;\"",
        "    \"    'IOClass'         = GunyahDataBlock;\"\n    \"    'IOProviderClass' = IOPlatformDevice;\"\n    \"    'IOProbeScore'    = 500:32;\"",
    ),
    ("    source_storage_ram_init();", "    source_storage_gunyah_data_init();"),
];
const FLAGS: [&str; 4] = [
    "-DNATIVE_VERIFIED_BLOCK=1",
    "-DNATIVE_VERIFIED_BLOCK_MULTI_POLICY=1",
    "-DNATIVE_VERIFIED_POLICY_HANDOFF=1",
    // Stock clang's extra diagnostics on Apple's and Droid-VM's C++ stay warnings (the hosted base does the same).
    "-Wno-error",
];

pub fn main() -> Result<()> {
    let ctx = Ctx::new("build-gunyah-storage", "run through kernel/build-native-vm.sh")?;
    let droidvm = ctx.repo.join("external/UniXNU-droidvm");
    let unixnu = ctx.repo.join("external/Droid-VM-UniXNU");
    let package = droidvm.join("package");
    let storage = ctx.tree.join("refer/IOStorageFamily");
    let headers = ctx.tree.join("build/storage-abi/include");
    let anchor_source = anchor(&ctx);
    let data_disk = ctx.repo.join("kernel/native-vm/gunyah/storage/GunyahDataBlock.cpp");
    let needed = [
        storage.join("IOBlockStorageDevice.cpp"),
        headers.join("IOKit/storage/IOBlockStorageDevice.h"),
        unixnu.join("drivers/VirtioMmioBlock/NativeVirtioBlock.cpp"),
        package.join("DroidVMSourceStorage.cpp"),
        package.join("DroidVMSourceRootPolicies.cpp"),
        data_disk.clone(),
        ctx.records.join("iokit/DEVELOPMENT/IOPlatformExpert.cpo.json"),
        ctx.records.join("osfmk/DEVELOPMENT/startup.o.json"),
    ];
    gen::need_files(&needed, |p| format!("build-gunyah-storage: {} missing", p.display()))?;
    if !anchor_source.is_file() {
        fail!(
            "build-gunyah-storage: {} missing (oneios-tool build gunyah policies writes it)",
            anchor_source.display()
        );
    }

    let out = ctx.tree.join("build/droidvm-source-storage");
    gen::mkdirs(&out)?;
    let anchor = out.join("RootAnchor.c");
    gen::write_text(&anchor, &gen::read_text(&anchor_source)?)?;

    let base = out.join("IOBlockStorageDevice.cpp");
    let original = gen::read_text(&storage.join("IOBlockStorageDevice.cpp"))?;
    gen::write_text(&base, &replace_each(original, &[(MACRO, REGISTRATION)], "IOBlockStorageDevice.cpp")?)?;

    let virtio = out.join("NativeVirtioBlock.cpp");
    let text = gen::read_text(&unixnu.join("drivers/VirtioMmioBlock/NativeVirtioBlock.cpp"))?;
    gen::write_text(&virtio, &replace_each(text, &VIRTIO_EDITS, "NativeVirtioBlock.cpp")?)?;
    for patch in patches(&droidvm.join("ipados27/patches/VirtioMmioBlock"))? {
        let result = gen::capture(
            &[
                "patch".into(),
                "--silent".into(),
                "--forward".into(),
                "--no-backup-if-mismatch".into(),
                gen::s(&virtio),
                "-i".into(),
                gen::s(&patch),
            ],
            None,
            None,
        )?;
        if result.code != 0 {
            fail!("build-gunyah-storage: {} failed:\n{}{}", gen::name(&patch), result.stdout, result.stderr);
        }
    }

    let data = out.join("GunyahDataBlock.cpp");
    gen::write_text(&data, &gen::read_text(&data_disk)?)?;

    let source_storage = out.join("DroidVMSourceStorage.cpp");
    let text = gen::read_text(&package.join("DroidVMSourceStorage.cpp"))?;
    gen::write_text(&source_storage, &replace_each(text, &SOURCE_STORAGE_EDITS, "DroidVMSourceStorage.cpp")?)?;

    let includes = [
        headers,
        unixnu.join("kits/VerifiedRoot/include"),
        unixnu.join("drivers/VirtioMmioBlock"),
        ctx.tree.join(".cache/xnu-work/osfmk"),
    ];
    let mut extra: Vec<String> = includes.iter().flat_map(|dir| ["-I".to_string(), gen::s(dir)]).collect();
    extra.extend(FLAGS.map(String::from));

    let (cpp, c) = (ctx.record("iokit")?, ctx.record("mach")?);
    let objcopy = gen::which("llvm-objcopy", "/opt/homebrew/opt/llvm/bin/llvm-objcopy");
    let compile = gen::Compile { ctx: &ctx, shown: 4000 };
    let mut objects = Vec::new();
    let sources = [
        base,
        virtio,
        data,
        source_storage,
        package.join("DroidVMSourceRootPolicies.cpp"),
        unixnu.join("kits/VerifiedRoot/src/verified_root.c"),
        unixnu.join("kits/VerifiedRoot/adapters/xnu_crypto.c"),
        anchor,
    ];
    for source in &sources {
        let record = if source.extension().and_then(|e| e.to_str()) == Some("c") { &c } else { &cpp };
        let mut object = compile.object(record, source, &out.join(format!("{}.o", gen::stem(source))), &extra)?;
        let name = gen::name(source);
        if LATE.contains(&name.as_str()) {
            let late = object.with_extension("late.o");
            gen::late_object(
                &objcopy,
                &object,
                &late,
                &["__DATA,__mod_init_func"],
                &format!("__GLOBAL__sub_I_{name}"),
            )?;
            object = late;
        }
        objects.push(object);
    }
    let archive = out.join("libDroidVMSourceStorage.a");
    gen::archive(&archive, &objects)?;
    println!("build-gunyah-storage: {} ({} objects)", archive.display(), objects.len());
    Ok(())
}

/// RootAnchor.c: ONEIOS_GUNYAH_ANCHOR, else the repository's out/gunyah/verified-root (the main checkout's when the
/// build runs in the native-VM worktree, whose own out/ is empty).
fn anchor(ctx: &Ctx) -> PathBuf {
    if let Some(path) = gen::env("ONEIOS_GUNYAH_ANCHOR") {
        return gen::pypath(&path);
    }
    ctx.repo.join("out/gunyah/verified-root/RootAnchor.c")
}

fn patches(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut found: Vec<PathBuf> = match std::fs::read_dir(dir) {
        Ok(entries) => entries
            .filter_map(std::result::Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("patch"))
            .collect(),
        Err(_) => Vec::new(),
    };
    found.sort();
    Ok(found)
}

fn replace_each(text: String, pairs: &[(&str, &str)], file: &str) -> Result<String> {
    gen::replace_once(text, pairs, |anchor| {
        format!("build-gunyah-storage: unexpected {file}: {:?} is not there exactly once", gen::first(anchor, 60))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ram_disk_becomes_the_gunyah_data_disk() {
        let text = format!(
            "{}\n{}\nint x;\n{}\n",
            SOURCE_STORAGE_EDITS[0].0, SOURCE_STORAGE_EDITS[1].0, SOURCE_STORAGE_EDITS[2].0
        );
        let edited = replace_each(text, &SOURCE_STORAGE_EDITS, "DroidVMSourceStorage.cpp").unwrap();
        assert!(edited.contains("GunyahDataBlock;"));
        assert!(edited.contains("source_storage_gunyah_data_init();"));
        assert!(!edited.contains("NativeRamBlock"));
        assert!(replace_each(edited, &SOURCE_STORAGE_EDITS, "DroidVMSourceStorage.cpp").is_err());
    }
}
