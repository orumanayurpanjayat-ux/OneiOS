//! Directory exchange is atomic for one pair only. Until the journal is
//! removed after verification, the old root and disk remain authoritative.
//! All callers hold the stage lock. Recovery itself can be interrupted.
use super::super::repair::exchange;
use super::{build_arg, directory, optional, regular, stopped};
use anyhow::{ensure, Context, Result};
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const JOURNAL: &str = ".v54-exchange";

fn identities(stage: &Path, slot: &Path) -> Result<[u64; 4]> {
    let dev = directory(stage)?.dev();
    let private = directory(slot)?;
    ensure!(private.mode() & 0o077 == 0 && private.dev() == dev, "expected a private V54 slot");
    let id = |dir: PathBuf| -> Result<u64> {
        let m = directory(&dir)?;
        ensure!(m.dev() == dev, "unexpected V54 volume mount");
        Ok(m.ino())
    };
    Ok([id(stage.join("ikernel-root"))?, id(slot.join("root"))?, id(stage.join("disks"))?, id(slot.join("disks"))?])
}

fn begin(stage: &Path, slot: &Path) -> Result<()> {
    let journal = stage.join(JOURNAL);
    ensure!(optional(&journal)?.is_none(), "interrupted V54 selection requires recovery");
    let build = slot.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_prefix(".v54-")).context("V54 slot")?;
    build_arg(build).map_err(anyhow::Error::msg)?;
    ensure!(slot.parent() == Some(stage), "unexpected V54 slot parent");
    let record = serde_json::to_vec(&(build, identities(stage, slot)?))?;
    let tmp = stage.join(format!("{JOURNAL}.tmp.{}", std::process::id()));
    let mut file = File::options().write(true).create_new(true).mode(0o600).open(&tmp)?;
    file.write_all(&record)?;
    file.sync_all()?;
    fs::rename(tmp, journal)?;
    let parent = File::open(stage)?;
    parent.sync_all()?;
    // cp has returned but the migrated Data files may still be in cache.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        // SAFETY: parent is a live descriptor for the stage's filesystem.
        if unsafe { libc::syncfs(parent.as_raw_fd()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("syncing native guest data before selection");
        }
    }
    Ok(())
}

fn finish(stage: &Path, slot: &Path) -> Result<()> {
    let parent = File::open(stage)?;
    File::open(slot)?.sync_all()?;
    parent.sync_all()?;
    fs::remove_file(stage.join(JOURNAL))?;
    parent.sync_all()?;
    Ok(())
}

/// --check reports that normal preparation is needed, without a single rename.
pub(in crate::ikernel::prepare_v54) fn pending(stage: &Path) -> Result<bool> {
    Ok(optional(&stage.join(JOURNAL))?.is_some())
}

pub(in crate::ikernel::prepare_v54) fn recover(stage: &Path, check: bool) -> Result<()> {
    if !pending(stage)? {
        return Ok(());
    }
    ensure!(!check, "interrupted V54 selection. Run prepare-v54 while iOS is stopped");
    stopped(stage)?;
    let journal = stage.join(JOURNAL);
    ensure!(regular(&journal)? <= 256, "oversized V54 selection journal");
    let m = journal.metadata()?;
    ensure!(m.uid() == stage.metadata()?.uid() && m.mode() & 0o077 == 0 && m.nlink() == 1, "unexpected V54 journal");
    let (build, old): (String, [u64; 4]) = serde_json::from_slice(&fs::read(&journal)?)?;
    build_arg(&build).map_err(anyhow::Error::msg)?;
    let slot = stage.join(format!(".v54-{build}"));
    let now = identities(stage, &slot)?;
    // Check both sides before moving either. Never infer identity from the
    // slot name: rollback can exchange two generations of the same slot.
    let reversed = |i: usize| -> Result<bool> {
        let a = [now[i], now[i + 1]];
        ensure!(a == [old[i], old[i + 1]] || a == [old[i + 1], old[i]], "V54 directories changed during selection");
        Ok(a[0] != old[i])
    };
    let (root, disks) = (reversed(0)?, reversed(2)?);
    if root {
        exchange(&stage.join("ikernel-root"), &slot.join("root"))?;
    }
    if disks {
        exchange(&stage.join("disks"), &slot.join("disks"))?;
    }
    ensure!(identities(stage, &slot)? == old, "could not restore the original V54 pair");
    finish(stage, &slot)
}

pub(super) fn exchange_pair(stage: &Path, slot: &Path, verify: impl FnOnce() -> Result<()>) -> Result<()> {
    begin(stage, slot)?;
    let select = || -> Result<()> {
        exchange(&stage.join("disks"), &slot.join("disks")).context("exchanging V54 disks")?;
        exchange(&stage.join("ikernel-root"), &slot.join("root")).context("exchanging V54 roots")?;
        verify()
    };
    if let Err(err) = select() {
        recover(stage, false).context("failed to undo V54 selection, keep both slots stopped")?;
        return Err(err).context("restored the previous V54 pair");
    }
    finish(stage, slot)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::ikernel::prepare_v54::{local_with_repair, tests::fixture};
    use std::os::unix::fs::DirBuilderExt;

    fn pairs(stage: &Path) -> PathBuf {
        let slot = stage.join(".v54-24C69");
        fs::DirBuilder::new().mode(0o700).create(&slot).unwrap();
        for path in [stage.join("ikernel-root"), stage.join("disks"), slot.join("root"), slot.join("disks")] {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("fixture.cache"), b"ready").unwrap();
        }
        slot
    }

    #[test]
    fn preflight_is_read_only_and_preparation_recovers_every_interruption_point() {
        for mask in 0..4 {
            let (stage, _guard) = fixture();
            let slot = pairs(&stage);
            let original = identities(&stage, &slot).unwrap();
            begin(&stage, &slot).unwrap();
            if mask & 1 != 0 {
                exchange(&stage.join("disks"), &slot.join("disks")).unwrap();
            }
            if mask & 2 != 0 {
                exchange(&stage.join("ikernel-root"), &slot.join("root")).unwrap();
            }
            let interrupted = identities(&stage, &slot).unwrap();
            local_with_repair(&stage, true, false).unwrap();
            assert!(recover(&stage, true).is_err());
            assert!(pending(&stage).unwrap());
            assert_eq!(identities(&stage, &slot).unwrap(), interrupted);
            local_with_repair(&stage, false, false).unwrap();
            assert_eq!(identities(&stage, &slot).unwrap(), original);
            assert!(!pending(&stage).unwrap());
            recover(&stage, false).unwrap();
            assert_eq!(identities(&stage, &slot).unwrap(), original);
        }
    }

    #[test]
    fn changed_identity_or_invalid_journal_blocks_both_pair_moves() {
        let (stage, _guard) = fixture();
        let slot = pairs(&stage);
        begin(&stage, &slot).unwrap();
        exchange(&stage.join("ikernel-root"), &slot.join("root")).unwrap();
        fs::rename(slot.join("disks"), slot.join("saved")).unwrap();
        fs::create_dir(slot.join("disks")).unwrap();
        let interrupted = identities(&stage, &slot).unwrap();
        assert!(local_with_repair(&stage, false, false).is_err());
        assert_eq!(identities(&stage, &slot).unwrap(), interrupted);
        fs::write(stage.join(JOURNAL), b"incomplete").unwrap();
        assert!(recover(&stage, false).is_err());
        assert_eq!(identities(&stage, &slot).unwrap(), interrupted);
        assert!(pending(&stage).unwrap());
    }
}
