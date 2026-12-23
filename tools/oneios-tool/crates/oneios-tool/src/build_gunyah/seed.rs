//! Build and verify the source-only native kernels and their assembly inputs: kernel-seed/<iOS build>/, one folder per
//! iOS build the guest runs, and kernel-seed/manifest.json, which names them.

use super::{adt, ios_build, policies, sha256_file, Ctx, IosBuild, Result};
use oneios_common::job;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const REQUIRED: &[&str] = &[
    "xnu.macho",
    "xnu.macho.build.json",
    "base.adt",
    "kb/profile.toml",
    "kb/pairs.json",
    "kb/reviewed.json",
    "kb/stubs.json",
    "kb/match/fixtures/fileset-24A446-symbols.json",
];

fn json_file(path: &Path) -> Result<Value> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
}

fn permitted(name: &str) -> bool {
    REQUIRED.contains(&name)
        || matches!(name, "kb/lead.json" | "kb/user.json")
        || name
            .strip_prefix("kb/match/fixtures/fileset-")
            .and_then(|n| n.strip_suffix("-symbols.json"))
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()))
}

fn record(dir: &Path, ios: &IosBuild) -> Result<()> {
    let doc = json_file(&dir.join("xnu.macho.build.json"))?;
    if doc["profile"] != ios.os_profile
        || doc["defconfig"] != "oneios_defconfig"
        || doc["config"]["XNU_HOSTED"] == "y"
        || doc["releasable"] != true
        || doc["prelinked"] != false
        || doc["kernelcache_kexts_added"] != false
        || !doc["apple_binary_inputs"].as_array().is_some_and(Vec::is_empty)
        || !doc["restricted_sources"].as_array().is_some_and(Vec::is_empty)
        || doc["sha256"].as_str() != Some(sha256_file(&dir.join("xnu.macho"))?.as_str())
    {
        return Err(format!("Gunyah seed kernel must be a recorded, distributable native {} XNU build", ios.id));
    }
    let kernel = fs::read(dir.join("xnu.macho")).map_err(|e| format!("Gunyah seed kernel: {e}"))?;
    if !kernel.starts_with(&[0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]) {
        return Err("Gunyah seed kernel is not an ARM64 Mach-O".into());
    }
    policies::bind_kernel(&kernel, &policies::template_anchor())?;
    Ok(())
}

/// The seeds of a kit: each iOS build its index names, with that build's folder. The newest iOS is first.
pub(crate) fn seeds(kit: &Path) -> Result<Vec<(&'static IosBuild, PathBuf)>> {
    let index = json_file(&kit.join("manifest.json"))?;
    let named = index["builds"].as_array().filter(|_| index["format"] == 2).ok_or("unsupported Gunyah kernel seeds")?;
    let found: Vec<_> = super::BUILDS
        .iter()
        .filter(|b| named.iter().any(|n| n.as_str() == Some(b.id)))
        .map(|b| (b, kit.join(b.id)))
        .collect();
    if found.is_empty() || found.len() != named.len() {
        return Err("unsupported Gunyah kernel seeds".into());
    }
    Ok(found)
}

/// Every seed of a kit, for the release packager: the files, relative to the kit.
pub(crate) fn verify_kit(kit: &Path) -> Result<Vec<String>> {
    let mut files = vec!["manifest.json".to_owned()];
    for (ios, dir) in seeds(kit)? {
        files.extend(verify(&dir, ios)?.into_iter().map(|name| format!("{}/{name}", ios.id)));
    }
    Ok(files)
}

/// Release packager and phone use the same allowlist and verification.
pub(crate) fn verify(dir: &Path, ios: &IosBuild) -> Result<Vec<String>> {
    let manifest = json_file(&dir.join("manifest.json"))?;
    if manifest["format"] != 1 || manifest["build"] != ios.id {
        return Err("unsupported Gunyah kernel seed manifest".into());
    }
    let files = manifest["files"].as_object().ok_or("Gunyah seed manifest has no files")?;
    for name in REQUIRED {
        if !files.contains_key(*name) {
            return Err(format!("Gunyah seed manifest lacks {name}"));
        }
    }
    for (name, digest) in files {
        if !permitted(name) {
            return Err(format!("Gunyah seed cannot carry {name}"));
        }
        let path = dir.join(name);
        let meta = path.symlink_metadata().map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() || meta.len() == 0 || digest.as_str() != Some(sha256_file(&path)?.as_str()) {
            return Err(format!("invalid Gunyah seed file {}", path.display()));
        }
    }
    record(dir, ios)?;
    Ok(files.keys().cloned().chain(["manifest.json".into()]).collect())
}

/// The pairing list for a native kernel: it has no OneiOSHostedDisk (xnuhost's disk driver), whose method stood in for
/// two leaves that return kIOReturnUnsupported. OSObject::Dispatch has the same body (Cris's 0003, for 24A446).
fn native_pairs(text: &str) -> String {
    text.replace("\"__ZN16OneiOSHostedDisk12doEjectMediaEv\"", "\"__ZN8OSObject8DispatchE5IORPC\"")
}

pub(super) fn build(ctx: &Ctx) -> Result<()> {
    for ios in &ctx.seeds {
        build_one(ctx, ios)?;
    }
    // The index names the seeds of this run only: the packager wants a GPU boot add-on for each.
    let output = ctx.out.join("kernel-seed");
    let there: Vec<_> = ctx.seeds.iter().map(|b| b.id).collect();
    let doc = json!({"format": 2, "builds": there});
    fs::write(output.join("manifest.json"), format!("{doc:#}\n")).map_err(|e| e.to_string())?;
    verify_kit(&output)?;
    println!("Gunyah kernel seeds: {} ({})", output.display(), there.join(", "));
    Ok(())
}

fn build_one(ctx: &Ctx, ios: &IosBuild) -> Result<()> {
    if ios_build(ios.id) != Some(ios) {
        return Err(format!("no Gunyah kernel for {}", ios.id));
    }
    job::step(&format!("Gunyah native kernel seed for iOS {} ({})", ios.version, ios.id));
    let work = ctx.work("kernel-seed");
    fs::create_dir_all(&work).map_err(|e| format!("{}: {e}", work.display()))?;
    let anchor = work.join("RootAnchor.c");
    fs::write(&anchor, policies::anchor_c(&policies::template_anchor())).map_err(|e| e.to_string())?;
    let target = work.join("native");
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    crate::build_ikernel::logged(
        Command::new("bash")
            .arg(ctx.root.join("kernel/build-native-vm.sh"))
            .current_dir(&ctx.root)
            .env("KERNEL_OUT", &target)
            .env("KERNEL_DEFCONFIG", "oneios_defconfig")
            .env("ONEIOS_OS_PROFILE", ios.os_profile)
            .env("ONEIOS_TOOL", exe)
            .env("GUNYAH_OVERLAY", "1")
            .env("ONEIOS_GUNYAH_SEED", "1")
            .env("ONEIOS_GUNYAH_ANCHOR", &anchor)
            .env("JOBS", ctx.jobs.to_string()),
        &ctx.log(&format!("kernel-seed-{}", ios.id)),
        "native Gunyah kernel seed",
        |_| {},
    )?;

    let output = ctx.out.join("kernel-seed").join(ios.id);
    fs::create_dir_all(ctx.out.join("kernel-seed")).map_err(|e| e.to_string())?;
    let temp = job::temp(work.join(format!("seed.{}.partial", std::process::id())));
    fs::create_dir(temp.path()).map_err(|e| format!("{}: {e}", temp.path().display()))?;
    let mut names = vec!["xnu.macho".to_owned(), "xnu.macho.build.json".into(), "base.adt".into()];
    for name in &names[..2] {
        fs::copy(target.join("current").join(name), temp.path().join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    adt::template(ctx, &temp.path().join("base.adt"))?;
    for (name, source) in oneios_phone::kb::sources(&ctx.root, ios.id).map_err(|e| format!("{e:#}"))? {
        let name = format!("kb/{name}");
        if !permitted(&name) {
            continue;
        }
        let dest = temp.path().join(&name);
        fs::create_dir_all(dest.parent().ok_or("seed path has no parent")?).map_err(|e| e.to_string())?;
        let said = |e: std::io::Error| format!("{}: {e}", source.display());
        if name == "kb/pairs.json" {
            let text = fs::read_to_string(&source).map_err(said)?;
            fs::write(&dest, native_pairs(&text)).map_err(said)?;
        } else {
            fs::copy(&source, &dest).map_err(said)?;
        }
        names.push(name);
    }
    let mut files = Map::new();
    for name in names {
        files.insert(name.clone(), Value::String(sha256_file(&temp.path().join(&name))?));
    }
    let doc = json!({"format": 1, "build": ios.id, "files": files});
    fs::write(temp.path().join("manifest.json"), doc.to_string()).map_err(|e| e.to_string())?;
    verify(temp.path(), ios)?;
    if output.exists() {
        let previous = ctx.out.join(format!("kernel-seed.previous.{}.{}", ios.id, std::process::id()));
        fs::rename(&output, &previous).map_err(|e| format!("{}: {e}", output.display()))?;
        if let Err(e) = fs::rename(temp.path(), &output) {
            fs::rename(&previous, &output)
                .map_err(|restore| format!("publish seed: {e}; restore failed: {restore}"))?;
            return Err(format!("publish Gunyah seed: {e}"));
        }
    } else {
        fs::rename(temp.path(), &output).map_err(|e| format!("publish Gunyah seed: {e}"))?;
    }
    temp.keep();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_native_pairs_name_no_hosted_driver() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../..");
        for ios in &super::super::BUILDS {
            let path = root.join("kernel/prelink").join(format!("pairs-{}.json", ios.id));
            let text = native_pairs(&fs::read_to_string(path).unwrap());
            serde_json::from_str::<Value>(&text).unwrap();
            assert!(!text.contains("\"__ZN16OneiOSHosted"), "{}", ios.id);
        }
    }

    #[test]
    fn a_kit_lists_its_builds_newest_first_and_refuses_an_unknown_one() {
        let dir = std::env::temp_dir().join(format!("gunyah-kit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let index = |text: &str| {
            fs::write(dir.join("manifest.json"), text).unwrap();
            seeds(&dir).map(|s| s.iter().map(|(b, _)| b.id).collect::<Vec<_>>())
        };
        assert_eq!(index(r#"{"format":2,"builds":["24A446","24C69"]}"#).unwrap(), ["24C69", "24A446"]);
        assert!(index(r#"{"format":2,"builds":["24A446","99Z9"]}"#).is_err());
        assert!(index(r#"{"format":2,"builds":[]}"#).is_err());
        assert!(index(r#"{"format":1,"build":"24A446","files":{}}"#).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
