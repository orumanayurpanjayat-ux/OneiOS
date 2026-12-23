//! Release manifest validation, notes, and publication. No publishing starts before
//! every enabled lane succeeds and every local asset is checked.

use super::{Args, Lane, REPO};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

type Assets = BTreeMap<String, String>;

fn sha256(path: &Path) -> Result<String, String> {
    let metadata = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !metadata.is_file() || metadata.len() == 0 {
        return Err(format!("{}: expected a nonempty regular release file", path.display()));
    }
    oneios_common::sha256_file(path).map(|(_, digest)| digest).map_err(|e| format!("{e:#}"))
}

fn checked_pair(dir: &Path, name: &str, assets: &mut Assets) -> Result<(), String> {
    if name.is_empty() || name.contains(['/', '\\']) || name.chars().any(char::is_whitespace) {
        return Err(format!("invalid release asset name: {name:?}"));
    }
    let digest = sha256(&dir.join(name))?;
    let sum_name = format!("{name}.sha256");
    let sum_path = dir.join(&sum_name);
    let sum_digest = sha256(&sum_path)?;
    let sum = fs::read_to_string(&sum_path).map_err(|e| format!("{}: {e}", sum_path.display()))?;
    let checksum_line = sum.trim_end_matches(['\r', '\n']);
    let Some((expected, target)) = checksum_line.split_once("  ").or_else(|| checksum_line.split_once(" *")) else {
        return Err(format!("{sum_name}: malformed checksum"));
    };
    if expected != digest || target != name {
        return Err(format!("{sum_name}: checksum or filename mismatch"));
    }
    if assets.contains_key(name) || assets.contains_key(&sum_name) {
        return Err(format!("duplicate release asset: {name}"));
    }
    assets.insert(name.to_owned(), digest);
    assets.insert(sum_name, sum_digest);
    Ok(())
}

fn previous_tag(lane: &mut Lane) -> Result<Option<String>, String> {
    let tag = lane.ctx.tag.clone();
    let mut local = lane.exec("git", &["tag", "--list", "v[0-9]*", "--sort=-v:refname"]);
    let local = lane.capture(&mut local)?;
    let mut remote = lane.exec("git", &["ls-remote", "--tags", "--refs", "origin", "v[0-9]*"]);
    let remote = lane.capture(&mut remote)?;
    let remote: BTreeSet<_> =
        remote.lines().filter_map(|l| l.split_once('\t').and_then(|(_, r)| r.strip_prefix("refs/tags/"))).collect();
    Ok(local.lines().find(|&t| t != tag && remote.contains(t)).map(str::to_owned))
}

fn linked_changelog(previous: &str, tag: &str, sha: &str, commits: &str) -> Result<String, String> {
    let mut notes = format!(
        "## Changelog since {previous}\n\nFull diff: [{previous}...{tag}](https://github.com/{REPO}/compare/{previous}...{sha}).\n"
    );
    for line in commits.lines() {
        let fields: Vec<_> = line.split('\x1f').collect();
        let [subject, full, short] = fields.as_slice() else {
            return Err("git log returned an invalid changelog record".into());
        };
        let pr = subject
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once("(#"))
            .map(|(_, pr)| pr)
            .filter(|pr| !pr.is_empty() && pr.bytes().all(|b| b.is_ascii_digit()));
        let pr_link = pr.map(|n| format!(" ([#{n}](https://github.com/{REPO}/pull/{n}))")).unwrap_or_default();
        notes.push_str(&format!("- {subject} ([{short}](https://github.com/{REPO}/commit/{full})){pr_link}\n"));
    }
    Ok(notes)
}

fn write_notes(path: &Path, notes: &str) -> Result<(), String> {
    fs::write(path, notes).map_err(|e| format!("{}: {e}", path.display()))
}

fn verify_remote(lane: &mut Lane, tag: &str, assets: &Assets) -> Result<(), String> {
    let mut cmd = lane.exec("gh", &["release", "view", tag, "--repo", REPO, "--json", "assets"]);
    let raw = lane.capture(&mut cmd)?;
    check_remote_assets(tag, assets, &raw)
}

fn check_remote_assets(tag: &str, assets: &Assets, raw: &str) -> Result<(), String> {
    let value: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("release {tag}: invalid asset listing: {e}"))?;
    let remote = value["assets"].as_array().ok_or_else(|| format!("release {tag} has no asset list"))?;
    if remote.len() != assets.len() {
        return Err(format!("release {tag} has {} assets, expected {}", remote.len(), assets.len()));
    }
    let mut seen = BTreeSet::new();
    for asset in remote {
        let name = asset["name"].as_str().ok_or_else(|| format!("release {tag}: asset missing name"))?;
        let expected = assets.get(name).ok_or_else(|| format!("release {tag}: unexpected asset {name}"))?;
        if !seen.insert(name)
            || asset["digest"].as_str().and_then(|s| s.strip_prefix("sha256:")) != Some(expected.as_str())
        {
            return Err(format!("{name} on {tag} is not the file built here"));
        }
    }
    Ok(())
}

fn draft(lane: &mut Lane, tag: &str, title: &str, notes: &Path, assets: &Assets, flags: &[&str]) -> Result<(), String> {
    let ctx = &lane.ctx;
    let mut cmd =
        lane.exec("gh", &["release", "create", tag, "--repo", REPO, "--draft", "--target", &ctx.sha, "--title", title]);
    cmd.args(flags).arg("--notes-file").arg(notes).args(assets.keys().map(|name| ctx.files.join(name)));
    lane.run(&mut cmd)?;
    verify_remote(lane, tag, assets)
}

fn promote(lane: &mut Lane, tag: &str, assets: &Assets) -> Result<(), String> {
    let mut edit = lane.exec("gh", &["release", "edit", tag, "--repo", REPO, "--draft=false"]);
    lane.run(&mut edit)?;
    verify_remote(lane, tag, assets)?;
    let remote_ref = format!("refs/tags/{tag}");
    let refspec = format!("{remote_ref}:{remote_ref}");
    let mut fetch = lane.exec("git", &["fetch", "-q", "origin", &refspec]);
    lane.run(&mut fetch)?;
    let mut resolved = lane.exec("git", &["rev-parse", &format!("{remote_ref}^{{commit}}")]);
    if lane.capture(&mut resolved)?.trim() != lane.ctx.sha {
        return Err(format!("tag {tag} is not at {}", lane.ctx.sha));
    }
    let mut show = lane.exec(
        "gh",
        &[
            "release",
            "view",
            tag,
            "--repo",
            REPO,
            "--json",
            "url,assets",
            "--jq",
            r#".url, (.assets[] | "  \(.name) \(.size)")"#,
        ],
    );
    lane.run(&mut show)
}

pub(super) fn finish(lane: &mut Lane, args: &Args) -> Result<(), String> {
    lane.phase("Verifying assets");
    let version = lane.ctx.version.clone();
    let sha = lane.ctx.sha.clone();
    let tag = lane.ctx.tag.clone();
    let out = lane.ctx.out.clone();
    let files = lane.ctx.files.clone();
    let mut assets = Assets::new();
    if !args.apk_only {
        checked_pair(&files, &format!("oneios-runtime-{version}-arm64.tar.zst"), &mut assets)?;
        checked_pair(&files, &format!("oneios-tool-{version}-android-arm64"), &mut assets)?;
    }
    let apk = if args.runtime_only {
        None
    } else {
        let raw = fs::read_to_string(out.join("apk.txt")).map_err(|e| format!("apk.txt: {e}"))?;
        let lines: Vec<_> = raw.lines().collect();
        let [file, name, code] = lines.as_slice() else {
            return Err("apk.txt: expected filename, versionName and versionCode".into());
        };
        if *file != format!("OneOS-oneios-{name}-debug.apk") || code.parse::<u32>().map_or(true, |n| n <= 143) {
            return Err("apk.txt: invalid APK metadata".into());
        }
        checked_pair(&files, file, &mut assets)?;
        Some((name.to_string(), code.to_string()))
    };

    let kit_tag = format!("sapd-kit-{version}");
    let mut kit = Assets::new();
    if !args.no_kit {
        checked_pair(&files, &format!("{kit_tag}.tar.zst"), &mut kit)?;
    }

    lane.phase("Writing release notes");
    let changelog = if let Some(prev) = previous_tag(lane)? {
        let mut log = lane.exec("git", &["log", "--no-merges", "--format=%s%x1f%H%x1f%h", &format!("{prev}..{sha}")]);
        linked_changelog(&prev, &tag, &sha, &lane.capture(&mut log)?)?
    } else {
        String::new()
    };
    let mut notes = changelog.clone();
    if args.apk_only {
        notes.push_str("- **No runtime** in this release (built as \"apk only\"): it is not marked latest.\n");
    } else if args.no_metal {
        notes.push_str("- **No Metal plug-in** in this runtime (built with `--no-metal`).\n");
    } else if args.metal_legacy
        || fs::read_to_string(out.join("metal.txt"))
            .is_ok_and(|s| s.lines().nth(3).is_some_and(|kind| kind.starts_with("624bab3")))
    {
        notes.push_str("- **Legacy Metal runtime `624bab3`** in this runtime, not `UniXNU/NativeMetal`.\n");
    } else if args.metal_rt
        || fs::read_to_string(out.join("metal.txt"))
            .is_ok_and(|s| s.lines().nth(3).is_some_and(|kind| kind.starts_with("rt")))
    {
        notes.push_str("- **Fallback Metal runtime `metal2vulkan-rt`** in this runtime.\n");
    } else if fs::read_to_string(out.join("metal.txt"))
        .is_ok_and(|s| s.lines().nth(3).is_some_and(|kind| kind == "nativemetal"))
    {
        notes.push_str(
            "- **Hosted XNU (`xnuhost`) Metal runtime:** `UniXNU/NativeMetal` (`NativeAdrenoMetalV2`, direct `AIR -> NIR -> IR3` + Adreno PM4; `metal2vulkan-rt` disabled for `xnuhost`). Host-tested and `arm64e-apple-ios27.0` cross-built/verified across `24B156`, `24A446`, and `24C69`; not yet phone-booted (pass `--metal-rt` to build the fallback).\n",
        );
    }
    if args.runtime_only {
        notes.push_str("- **No APK** in this release (built as \"runtime only\").\n");
    }
    if args.no_kit {
        notes.push_str(&format!("- **No SAPD kit** for this version (built with `--no-kit`): the phone cannot fetch the SAPD kit of {version}.\n"));
    }
    if let Some((name, code)) = &apk {
        notes.push_str(&format!("\nOneOS APK: versionName **{name}**, versionCode **{code}**.\n"));
    }
    let notes_path = out.join("notes.md");
    write_notes(&notes_path, &notes)?;

    let kit_notes_path = out.join("kit-notes.md");
    if !kit.is_empty() {
        let summary = format!(
            "{changelog}\nOneiOS SAPD companion kit. No Apple files are included; this is separate from the runtime package.\n\n\
             **Host-tested only**: built and checked on the build host; not booted on a phone.\n\n\
             See the [main release notes](https://github.com/{REPO}/releases/tag/{tag}) for the categorized changelog.\n"
        );
        write_notes(&kit_notes_path, &summary)?;
    }

    if args.build_only {
        lane.phase("Built and checked (nothing published)");
        let summary = format!("files in {}; notes in {}", files.display(), notes_path.display());
        if lane.ctx.mode == super::Mode::Bars {
            crate::build_bars::shared().line("release", false, &summary);
        } else {
            println!("release: {summary}");
        }
        return Ok(());
    }

    let mut flags = Vec::new();
    if version.contains('-') {
        flags.push("--prerelease");
    }
    let mut title = if args.apk_only {
        flags.push("--latest=false");
        format!("OneiOS {version}")
    } else {
        format!("OneiOS runtime {version}")
    };
    if let Some((name, _)) = apk {
        title.push_str(&format!(", OneOS {name}"));
    }
    lane.phase("Uploading and checking release drafts");
    draft(lane, &tag, &title, &notes_path, &assets, &flags)?;
    if !kit.is_empty() {
        draft(lane, &kit_tag, &format!("OneiOS SAPD kit {version}"), &kit_notes_path, &kit, &["--prerelease"])?;
    }

    lane.phase("Publishing verified releases");
    promote(lane, &tag, &assets)?;
    if !kit.is_empty() {
        promote(lane, &kit_tag, &kit)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changelog_only_links_a_numeric_pr_suffix() {
        let notes = linked_changelog(
            "v0.1.96",
            "v0.1.97",
            "new",
            "Change (#407)\x1fabc\x1fab\nAnother (#not-a-pr)\x1fdef\x1fde",
        )
        .unwrap();
        assert!(notes.contains("/compare/v0.1.96...new"));
        assert!(notes.contains("/commit/abc"));
        assert!(notes.contains("/pull/407"));
        assert!(!notes.contains("/pull/not-a-pr"));
    }

    #[test]
    fn local_checks_require_the_paired_digest_and_filename() -> Result<(), std::io::Error> {
        let dir = std::env::temp_dir().join(format!("oneios-release-checks-{}", std::process::id()));
        fs::create_dir(&dir)?;
        fs::write(dir.join("archive"), b"release")?;
        let mut assets = Assets::new();
        assert!(checked_pair(&dir, "archive", &mut assets).is_err());
        let hash = sha256(&dir.join("archive")).unwrap();
        fs::write(dir.join("archive.sha256"), format!("{hash}  wrong-name\n"))?;
        assert!(checked_pair(&dir, "archive", &mut assets).is_err());
        fs::write(dir.join("archive.sha256"), format!("{hash}  archive\n"))?;
        assert!(checked_pair(&dir, "archive", &mut assets).is_ok());
        assert_eq!(assets.len(), 2);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn remote_checks_require_the_exact_asset_set_and_digests() {
        let assets = Assets::from([("archive".into(), "a".into()), ("archive.sha256".into(), "b".into())]);
        let ok = r#"{"assets":[{"name":"archive","digest":"sha256:a"},{"name":"archive.sha256","digest":"sha256:b"}]}"#;
        assert!(check_remote_assets("tag", &assets, ok).is_ok());
        let missing = r#"{"assets":[{"name":"archive","digest":"sha256:a"}]}"#;
        assert!(check_remote_assets("tag", &assets, missing).is_err());
        let duplicate = r#"{"assets":[{"name":"archive","digest":"sha256:a"},{"name":"archive","digest":"sha256:a"}]}"#;
        assert!(check_remote_assets("tag", &assets, duplicate).is_err());
        assert!(check_remote_assets("tag", &assets, &ok.replace("sha256:b", "sha256:c")).is_err());
    }
}
