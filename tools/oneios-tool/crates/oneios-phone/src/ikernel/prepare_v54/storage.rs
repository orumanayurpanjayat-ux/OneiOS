//! Storage presented to a native iPhone on shared Android /data. Measure only the
//! stopped, default guest tree. A live query uses the launch snapshot and statvfs.
use super::{available_bytes, configured_root, guest, optional, regular, repair, StageLock, GIB};
use anyhow::{ensure, Context, Result};
use std::collections::HashSet;
use std::fs::{self, File};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

const RECORD: &str = "System/Library/Caches/idroid/oneios-storage";
const RESERVE: u64 = 2 * GIB;
// "v3 " followed by eight u64 decimal fields, including separators and newline.
const MAX_RECORD_BYTES: u64 = 3 + 8 * 21;

#[derive(Debug, Default, PartialEq, Eq)]
struct Allocations {
    system: u64,
    data: u64,
    update: u64,
    preboot: u64,
    hardware: u64,
    xarts: u64,
}

// Count physical blocks once per inode. Do not follow links, traverse other
// filesystems, read user file contents or put guest file names in output.
fn allocated(root: &Path) -> Result<Allocations> {
    #[derive(Clone, Copy)]
    enum Volume {
        System,
        Data,
        Update,
        Preboot,
        Hardware,
        Xarts,
    }
    let dev = root.symlink_metadata()?.dev();
    let mut seen = HashSet::new();
    let data_dir = root.join("private/var");
    let update_dir = data_dir.join("MobileSoftwareUpdate");
    let preboot_dir = root.join("private/preboot");
    let hardware_dir = data_dir.join("hardware");
    let xarts_dir = root.join("private/xarts");
    let mut dirs = vec![(root.to_owned(), Volume::System)];
    let mut sizes = Allocations::default();
    while let Some((dir, volume)) = dirs.pop() {
        let meta = dir.symlink_metadata()?;
        ensure!(meta.dev() == dev && meta.is_dir(), "iOS storage changed during measurement");
        if !seen.insert(meta.ino()) {
            continue;
        }
        let blocks = match volume {
            Volume::System => &mut sizes.system,
            Volume::Data => &mut sizes.data,
            Volume::Update => &mut sizes.update,
            Volume::Preboot => &mut sizes.preboot,
            Volume::Hardware => &mut sizes.hardware,
            Volume::Xarts => &mut sizes.xarts,
        };
        *blocks = blocks.checked_add(meta.blocks()).context("invalid iOS storage usage")?;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let m = entry.metadata()?;
            if m.dev() != dev {
                continue;
            }
            if m.is_dir() {
                let path = entry.path();
                let child = match volume {
                    Volume::System if path == data_dir => Volume::Data,
                    Volume::System if path == preboot_dir => Volume::Preboot,
                    Volume::System if path == xarts_dir => Volume::Xarts,
                    Volume::Data if path == update_dir => Volume::Update,
                    Volume::Data if path == hardware_dir => Volume::Hardware,
                    _ => volume,
                };
                dirs.push((path, child));
            } else if m.nlink() == 1 || seen.insert(m.ino()) {
                *blocks = blocks.checked_add(m.blocks()).context("invalid iOS storage usage")?;
            }
        }
    }
    for blocks in [
        &mut sizes.system,
        &mut sizes.data,
        &mut sizes.update,
        &mut sizes.preboot,
        &mut sizes.hardware,
        &mut sizes.xarts,
    ] {
        *blocks = blocks.checked_mul(512).context("invalid iOS storage usage")?;
    }
    Ok(sizes)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    used: u64,
    system: u64,
    update: u64,
    preboot: u64,
    hardware: u64,
    xarts: u64,
    host: u64,
    limit: u64,
}

impl Snapshot {
    // The CLI and OneOS report these as part of System. The guest scanner
    // asks for each volume separately, so the record keeps disjoint counts.
    fn system_bytes(self) -> Option<u64> {
        self.system.checked_add(self.preboot)?.checked_add(self.hardware)?.checked_add(self.xarts)
    }

    fn load(root: &Path) -> Result<Option<Self>> {
        Ok(Self::read_record(root)?.map(|(snapshot, _)| snapshot))
    }

    fn read_record(root: &Path) -> Result<Option<(Self, bool)>> {
        let file = root.join(RECORD);
        if optional(&file)?.is_none() {
            return Ok(None);
        }
        ensure!(regular(&file)? <= MAX_RECORD_BYTES, "invalid iOS storage record");
        let text = fs::read_to_string(file)?;
        let mut fields = text.split_ascii_whitespace();
        let version = fields.next().context("empty iOS storage record")?;
        ensure!(matches!(version, "v1" | "v2" | "v3"), "unknown iOS storage record");
        let mut field =
            || fields.next().context("incomplete iOS storage record")?.parse::<u64>().context("invalid byte count");
        let data = Self {
            used: field()?,
            host: field()?,
            limit: field()?,
            system: if version != "v1" { field()? } else { 0 },
            update: if version != "v1" { field()? } else { 0 },
            preboot: if version == "v3" { field()? } else { 0 },
            hardware: if version == "v3" { field()? } else { 0 },
            xarts: if version == "v3" { field()? } else { 0 },
        };
        ensure!(
            fields.next().is_none()
                && data.limit % GIB == 0
                && data.system_bytes().and_then(|s| s.checked_add(data.update)).is_some_and(|n| n <= data.used),
            "invalid iOS storage record"
        );
        Ok(Some((data, version == "v3")))
    }

    fn save(self, root: &Path) -> Result<()> {
        let path = root.join(RECORD);
        let dir = path.parent().unwrap();
        ensure!(dir.canonicalize()? == dir, "refusing linked storage directory");
        let text = format!(
            "v3 {} {} {} {} {} {} {} {}\n",
            self.used, self.host, self.limit, self.system, self.update, self.preboot, self.hardware, self.xarts
        );
        oneios_fwprep::util::write_file_atomic(path, text.as_bytes()).map_err(|e| anyhow::anyhow!("{e}"))
    }

    fn max(self) -> u64 {
        self.used.saturating_add(self.host.saturating_sub(RESERVE))
    }

    fn capacity(self) -> u64 {
        if self.limit == 0 {
            self.max()
        } else {
            self.limit.clamp(self.used, self.max())
        }
    }

    fn resize(&mut self, gib: u64) -> Result<()> {
        let limit = gib.checked_mul(GIB).context("iOS capacity out of range")?;
        ensure!(limit == 0 || limit >= self.used, "iOS already uses {:.2} GiB. Nothing changed", units(self.used));
        ensure!(
            limit <= self.max(),
            "maximum iOS capacity is {:.2} GiB after the 2 GiB reserve. Nothing changed",
            units(self.max())
        );
        self.limit = limit;
        Ok(())
    }

    fn report(self, host: u64, live: bool, json: bool) -> Result<()> {
        let capacity = self.capacity();
        let system = self.system_bytes().context("invalid iOS storage usage")?;
        let available =
            host.saturating_sub(RESERVE).saturating_sub(self.max() - capacity).min(capacity - system - self.update);
        let used = capacity - available;
        let max = used.saturating_add(host.saturating_sub(RESERVE));
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "used_bytes":used, "system_bytes":system, "update_bytes":self.update,
                    "data_bytes":used - system - self.update,
                    "available_bytes":available, "capacity_bytes":capacity,
                    "max_bytes":max, "host_available_bytes":host, "reserve_bytes":RESERVE,
                    "limit_bytes":self.limit, "live":live
                })
            );
        } else {
            let limit = if self.limit == 0 { "automatic".into() } else { format!("{} GiB limit", self.limit / GIB) };
            let kind = if live { "live estimate" } else { "measured" };
            println!(
                "Native iOS ({kind}, {limit}): {:.2} GiB used, {:.2} GiB available, {:.2} GiB total",
                units(used),
                units(available),
                units(capacity)
            );
            println!(
                "Shared /data: {:.2} GiB free, 2 GiB reserved for One UI. Maximum iOS capacity {:.2} GiB",
                units(host),
                units(max)
            );
        }
        Ok(())
    }
}

fn units(bytes: u64) -> f64 {
    bytes as f64 / GIB as f64
}

fn measure(root: &Path, saved: Option<Snapshot>) -> Result<Snapshot> {
    let sizes = allocated(root)?;
    let align = |n: u64| n.checked_next_multiple_of(4096).context("invalid allocation");
    let mut snapshot = Snapshot {
        used: 0,
        system: align(sizes.system)?,
        update: align(sizes.update)?,
        preboot: align(sizes.preboot)?,
        hardware: align(sizes.hardware)?,
        xarts: align(sizes.xarts)?,
        host: available_bytes(&File::open(root)?)?,
        limit: saved.map_or(0, |s| s.limit),
    };
    let data = align(sizes.data)?;
    snapshot.used = snapshot
        .system_bytes()
        .and_then(|n| n.checked_add(snapshot.update))
        .and_then(|n| n.checked_add(data))
        .context("invalid allocation")?;
    Ok(snapshot)
}

// The switch only calls prepare after a read-only check reports work. Measure
// once per session, even if neither the runtime nor the selected limit changed.
pub(super) fn stale(stage: &Path, root: &Path) -> Result<bool> {
    // Older snapshots combine the auxiliary volumes with System or Data.
    if !matches!(Snapshot::read_record(root)?, Some((_, true))) {
        return Ok(true);
    }
    let Some(previous) = optional(&stage.join("session/xnuhost.pid"))? else { return Ok(false) };
    Ok(previous.modified()? > root.join(RECORD).symlink_metadata()?.modified()?)
}

pub(super) fn prepare(root: &Path) -> Result<()> {
    let current = measure(root, Snapshot::load(root)?)?;
    current.save(root)?;
    println!("iKernel: storage {:.2} GiB used of {:.2} GiB", units(current.used), units(current.capacity()));
    Ok(())
}

pub(in crate::ikernel) fn local(stage: &Path, change: Option<u64>, json: bool) -> Result<()> {
    let stage = stage.canonicalize()?;
    let fd = File::open(&stage)?;
    fd.try_lock().context("another iKernel preparation is running")?;
    let _lock = StageLock(fd);
    let (root, _) = configured_root(&stage)?;
    ensure!(
        root == stage.join("ikernel-root")
            && root.is_dir()
            && root.canonicalize()? == root
            && guest::v54(&stage, &root)?,
        "prepare a verified native V54 root before configuring storage"
    );
    let saved = Snapshot::load(&root)?;
    if repair::live(&stage)? {
        ensure!(change.is_none(), "return to One UI before changing iOS capacity");
        let data = saved.context("prepare the updated runtime before checking live storage")?;
        data.report(available_bytes(&File::open(root)?)?, true, json)
    } else {
        let mut data = measure(&root, saved)?;
        if let Some(gib) = change {
            data.resize(gib)?;
            ensure!(!repair::live(&stage)?, "iOS started during the measurement. Nothing changed");
            data.save(&root)?;
        }
        data.report(data.host, false, json)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::fixture;
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn check_requests_a_new_snapshot_after_a_session_without_writing() {
        let (stage, _guard) = fixture();
        let root = stage.join("guest");
        let record = root.join(RECORD);
        fs::create_dir_all(record.parent().unwrap()).unwrap();
        assert!(stale(&stage, &root).unwrap());
        assert!(!record.exists());
        prepare(&root).unwrap();
        assert!(!stale(&stage, &root).unwrap());
        fs::create_dir(stage.join("session")).unwrap();
        fs::write(stage.join("session/xnuhost.pid"), b"1").unwrap();
        File::open(record).unwrap().set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
        assert!(stale(&stage, &root).unwrap());
    }

    #[test]
    fn guest_tree_counts_sparse_files_and_links_once_and_ignores_host_files() {
        let (stage, _guard) = fixture();
        let root = stage.join("guest");
        fs::create_dir(&root).unwrap();
        let large = root.join("large");
        fs::write(&large, [7; 16384]).unwrap();
        File::options().write(true).open(&large).unwrap().set_len(GIB).unwrap();
        fs::hard_link(&large, root.join("alias")).unwrap();
        symlink(&stage, root.join("parent")).unwrap();
        let expected: u64 = [&root, &large, &root.join("parent")]
            .into_iter()
            .map(|path| path.symlink_metadata().unwrap().blocks() * 512)
            .sum();
        assert_eq!(allocated(&root).unwrap(), Allocations { system: expected, ..Default::default() });
        fs::write(stage.join("android-only"), [3; 65536]).unwrap();
        assert_eq!(allocated(&root).unwrap(), Allocations { system: expected, ..Default::default() });
        let var = root.join("private/var");
        fs::create_dir_all(&var).unwrap();
        let user = var.join("user");
        fs::write(&user, [1; 65536]).unwrap();
        let updates = var.join("MobileSoftwareUpdate");
        fs::create_dir(&updates).unwrap();
        let asset = updates.join("asset");
        fs::write(&asset, [4; 32768]).unwrap();
        let Allocations { system, data, update, .. } = allocated(&root).unwrap();
        assert_eq!(update, (updates.metadata().unwrap().blocks() + asset.metadata().unwrap().blocks()) * 512);
        assert_eq!(data, (var.metadata().unwrap().blocks() + user.metadata().unwrap().blocks()) * 512);
        assert_eq!(system, expected + root.join("private").metadata().unwrap().blocks() * 512);
    }

    #[test]
    fn separate_auxiliary_volumes_count_each_block_once() {
        let (stage, _guard) = fixture();
        let root = stage.join("guest");
        let blocks = |p: &Path| p.symlink_metadata().unwrap().blocks() * 512;
        let add_file = |dir: &str, len| {
            let path = root.join(dir);
            fs::create_dir_all(&path).unwrap();
            let file = path.join("file");
            fs::write(&file, vec![1; len]).unwrap();
            blocks(&path) + blocks(&file)
        };
        add_file("private/var", 4096);
        let preboot = add_file("private/preboot", 8192);
        let hardware = add_file("private/var/hardware", 16384);
        let xarts = add_file("private/xarts", 32768);
        let update = add_file("private/var/MobileSoftwareUpdate", 65536);
        let system = blocks(&root) + blocks(&root.join("private"));
        // Re-read the parent directory size after adding the other entries.
        let data = blocks(&root.join("private/var")) + blocks(&root.join("private/var/file"));
        let sizes = allocated(&root).unwrap();
        assert_eq!(sizes, Allocations { system, data, update, preboot, hardware, xarts });
        let snapshot = measure(&root, None).unwrap();
        let align = |value: u64| value.next_multiple_of(4096);
        let system = align(system) + align(preboot) + align(hardware) + align(xarts);
        assert_eq!(snapshot.system_bytes(), Some(system));
        assert_eq!(snapshot.used, system + align(data) + align(update));
        fs::hard_link(root.join("private/preboot/file"), root.join("private/xarts/alias")).unwrap();
        let shared = allocated(&root).unwrap();
        let overhead = blocks(&root.join("private/preboot")) + blocks(&root.join("private/xarts"));
        assert_eq!(
            shared.preboot + shared.xarts,
            overhead + blocks(&root.join("private/preboot/file")) + blocks(&root.join("private/xarts/file"))
        );
    }

    #[test]
    fn older_records_request_remeasurement_before_next_boot_and_preserve_limit() {
        let (stage, _guard) = fixture();
        let root = stage.join("guest");
        let file = root.join(RECORD);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::create_dir_all(root.join("private/var/hardware")).unwrap();
        fs::write(root.join("private/var/hardware/test"), [1; 4096]).unwrap();
        for previous in ["v1 8192 4096 8589934592\n", "v2 8192 4096 8589934592 4096 0\n"] {
            fs::write(&file, previous).unwrap();
            assert!(stale(&stage, &root).unwrap());
            assert_eq!(fs::read_to_string(&file).unwrap(), previous);
            prepare(&root).unwrap();
            assert!(!stale(&stage, &root).unwrap());
            let saved = Snapshot::load(&root).unwrap().unwrap();
            assert_eq!(saved.limit, 8 * GIB);
            assert!(saved.hardware >= 4096);
            assert_eq!(saved.xarts, 0);
            assert_eq!(saved.preboot, 0);
        }
    }

    #[test]
    fn v3_volume_order_and_bounds() {
        let (root, _guard) = fixture();
        let file = root.join(RECORD);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let snapshot = Snapshot {
            used: 86016,
            host: 65536,
            limit: 0,
            system: 4096,
            update: 8192,
            preboot: 12288,
            hardware: 16384,
            xarts: 20480,
        };
        snapshot.save(&root).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "v3 86016 65536 0 4096 8192 12288 16384 20480\n");
        assert_eq!(Snapshot::load(&root).unwrap(), Some(snapshot));
        for invalid in [
            "v3 4096 0 0 0 0 0 0",
            "v3 4096 0 0 0 0 0 0 0 0",
            "v3 4096 0 0 0 4096 0 0 4096",
            "v3 4096 0 0 18446744073709551615 0 0 1 0",
        ] {
            fs::write(&file, invalid).unwrap();
            assert!(Snapshot::load(&root).is_err());
        }
        fs::write(&file, " ".repeat(MAX_RECORD_BYTES as usize + 1)).unwrap();
        assert!(Snapshot::load(&root).is_err());
    }

    #[test]
    fn capacity_can_shrink_grow_or_return_to_auto_without_overcommitting() {
        let mut data =
            Snapshot { used: 18 * GIB + 4096, system: 15 * GIB, update: 4096, host: 22 * GIB, ..Default::default() };
        assert_eq!(data.capacity(), data.used + 20 * GIB);
        for size in [33, 22, 38] {
            data.resize(size).unwrap();
            assert_eq!(data.capacity(), size * GIB);
        }
        for size in [18, 39, u64::MAX] {
            assert!(data.resize(size).is_err());
            assert_eq!(data.limit, 38 * GIB);
        }
        data.host = 3 * GIB;
        assert_eq!(data.capacity(), data.used + GIB);
        data.resize(0).unwrap();
        assert_eq!(data.limit, 0);
        data.host = GIB;
        assert_eq!(data.capacity(), data.used);
    }

    #[test]
    fn measurement_preserves_saved_capacity_and_never_follows_a_linked_record() {
        let (root, _guard) = fixture();
        let file = root.join(RECORD);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        assert_eq!(Snapshot::load(&root).unwrap(), None);
        let data =
            Snapshot { used: GIB, system: GIB / 2, update: 4096, host: 12 * GIB, limit: 8 * GIB, ..Default::default() };
        fs::write(&file, format!("v1 {} {} {}\n", data.used, data.host, data.limit)).unwrap();
        assert_eq!(Snapshot::load(&root).unwrap(), Some(Snapshot { system: 0, update: 0, ..data }));
        data.save(&root).unwrap();
        assert_eq!(Snapshot::load(&root).unwrap(), Some(data));
        prepare(&root).unwrap();
        assert_eq!(Snapshot::load(&root).unwrap().unwrap().limit, 8 * GIB);
        fs::write(&file, "v1 1 2 3 trailing").unwrap();
        assert!(Snapshot::load(&root).is_err());
        fs::remove_file(&file).unwrap();
        symlink(root.join("runtime/bin/ikernel"), &file).unwrap();
        assert!(prepare(&root).is_err());
    }
}
