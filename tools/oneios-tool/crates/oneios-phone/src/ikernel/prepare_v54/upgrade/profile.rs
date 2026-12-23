//! A trusted profile supplies the identity and hashes. The fetch receipt can
//! only name an existing profile under profiles/, never supply its own pins.

use super::{directory, optional, regular};
use anyhow::{ensure, Context, Result};
use oneios_common::json::Value;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(super) struct Member {
    pub name: String,
    pub size: u64,
    pub sha: String,
}

pub(super) struct Target {
    pub build: String,
    pub members: [Member; 3],
}

// Both the slot name and the local command contain this token.
pub(in crate::ikernel) fn build_arg(build: &str) -> Result<String, String> {
    if (4..=24).contains(&build.len())
        && build.as_bytes()[0].is_ascii_digit()
        && build.bytes().all(|b| b.is_ascii_alphanumeric())
        && build.bytes().any(|b| b.is_ascii_uppercase())
    {
        Ok(build.to_owned())
    } else {
        Err("expected an Apple build identifier".into())
    }
}

pub(super) fn from_inputs(firmware: &Path) -> Result<PathBuf> {
    let receipt = firmware.join("inputs.json");
    ensure!(regular(&receipt)? <= 1024 * 1024, "oversized fetch receipt");
    let record: serde_json::Value = serde_json::from_reader(fs::File::open(receipt)?)?;
    let name = record["profile"].as_str().context("missing profile name in inputs.json")?;
    ensure!(
        name.starts_with("ios-")
            && name.ends_with(".toml")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.,".contains(&b)),
        "invalid profile name"
    );
    let profile =
        Path::new("profiles").canonicalize().context("run in the OneiOS checkout or specify --profile")?.join(name);
    regular(&profile)?;
    Ok(profile)
}

pub(super) fn load(path: &Path) -> Result<Target> {
    ensure!(regular(path)? <= 1024 * 1024, "oversized IPSW profile");
    let p = oneios_image::load_profile(path.to_str().context("invalid profile path")?)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    let os = p.table("os");
    for (key, expected) in [("device", "iPhone18,2"), ("board", "v54ap"), ("platform", "t8150"), ("arch", "arm64e")] {
        ensure!(os.get(key).and_then(Value::as_str) == Some(expected), "unexpected V54 {key}");
    }
    ensure!(
        os.get("chip_id").and_then(Value::as_u64) == Some(0x8150)
            && os.get("board_id").and_then(Value::as_u64) == Some(0xe),
        "unexpected V54 hardware identity"
    );
    let build = build_arg(p.text("os", "build")).map_err(anyhow::Error::msg)?;
    let member = |role: &str| -> Result<Member> {
        let m = p.member_of(role).with_context(|| format!("missing {role}"))?;
        let path = m.get("path").and_then(Value::as_str).context("missing firmware path")?;
        let name = path.rsplit('/').next().unwrap();
        ensure!(
            name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && name.len() <= 200
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
            "invalid firmware name"
        );
        if role == "devicetree" {
            ensure!(name == super::super::TREE, "unexpected V54 device tree");
        } else {
            ensure!(name.ends_with(".dmg.aea"), "expected encrypted {role} image");
        }
        let sha = m
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .with_context(|| format!("missing SHA-256 pin for {role}"))?;
        let size = m
            .get("size")
            .and_then(Value::as_u64)
            .filter(|n| (1..=i64::MAX as u64).contains(n))
            .context("invalid firmware size")?;
        Ok(Member { name: name.into(), size, sha: sha.into() })
    };
    let members = [member("devicetree")?, member("os")?, member("systemos")?];
    ensure!(members[1].name != members[2].name, "repeated firmware file");
    Ok(Target { build, members })
}

pub(super) fn staged(stage: &Path, build: &str) -> Result<Option<Target>> {
    build_arg(build).map_err(anyhow::Error::msg)?;
    let slot = stage.join(format!(".v54-{build}"));
    let path = slot.join("firmware/profile.toml");
    if optional(&path)?.is_some() {
        let owner = if cfg!(target_os = "android") { 0 } else { stage.metadata()?.uid() };
        for d in [&slot, path.parent().unwrap()] {
            let meta = directory(d)?;
            ensure!(meta.mode() & 0o077 == 0 && meta.uid() == owner, "insecure V54 slot");
        }
        let target = load(&path)?;
        ensure!(target.build == build, "profile does not match the requested build");
        return Ok(Some(target));
    }
    // Existing roots prepared before upgrade slots carried their own profile.
    let profiles = stage.join("runtime/lib/profiles");
    if optional(&profiles)?.is_some() {
        directory(&profiles)?;
        for entry in fs::read_dir(profiles)? {
            let path = entry?.path();
            if path.extension().is_some_and(|s| s == "toml")
                && regular(&path)? <= 1024 * 1024
                && oneios_image::profile_os(path.to_str().context("profile path")?)
                    .is_some_and(|os| os.build == build && os.device == "iPhone18,2")
            {
                return load(&path).map(Some);
            }
        }
    }
    Ok(None)
}
