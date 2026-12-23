//! Write the EFI disk on Android and build hosts without external FAT tools.

use super::Result;
use std::fs::{File, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

const DISK_BYTES: u64 = 320 << 20;

pub(super) fn write(temp: &Path, files: &[(PathBuf, &str, bool)]) -> Result<()> {
    let result = write_inner(temp, files);
    result.map_err(|e| format!("{}: {e}", temp.display()))
}

fn write_inner(temp: &Path, files: &[(PathBuf, &str, bool)]) -> std::io::Result<()> {
    let mut output = OpenOptions::new().read(true).write(true).create_new(true).open(temp)?;
    output.set_len(DISK_BYTES)?;
    fatfs::format_volume(
        &mut output,
        fatfs::FormatVolumeOptions::new().fat_type(fatfs::FatType::Fat32).volume_label(*b"UNIXNU     "),
    )?;
    {
        use std::io::Seek;
        output.rewind()?;
    }
    let volume = fatfs::FileSystem::new(output, fatfs::FsOptions::new())?;
    {
        let root = volume.root_dir();
        let efi = root.create_dir("EFI")?;
        efi.create_dir("BOOT")?;
        efi.create_dir("UniXNU")?.create_dir("Payloads")?;
        for (path, target, required) in files {
            let source = match File::open(path) {
                Err(e) if !required && e.kind() == std::io::ErrorKind::NotFound => continue,
                result => result?,
            };
            let target = target.strip_prefix("::/").ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "expected an absolute EFI disk path")
            })?;
            let mut dest = BufWriter::with_capacity(128 << 10, root.create_file(target)?);
            std::io::copy(&mut BufReader::with_capacity(128 << 10, source), &mut dest)?;
            dest.flush()?;
        }
    }
    volume.unmount()?;
    File::open(temp)?.sync_all()
}
