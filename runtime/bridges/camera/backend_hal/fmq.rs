// SPDX-License-Identifier: MIT
//! Consumer for Camera3's nonblocking MQDescriptor<byte, SynchronizedReadWrite>.
//! Layout follows hardware/interfaces/common/fmq/aidl and libfmq MessageQueueBase.
//! The provider owns the producer cursor. We never initialize or rewind either cursor.
use super::Parcel;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_MAPPING: usize = 16 << 20;
const MAX_RESULT: usize = 2 << 20;

struct Mapping {
    base: *mut u8,
    len: usize,
}

// SAFETY: the mapped address is process-wide. The queue has a single
// consumer, accessed only through &mut self, and both cursors are atomic.
unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: exactly the contiguous mapping created in map(), owned here.
        unsafe { libc::munmap(self.base.cast(), self.len) };
    }
}

impl Mapping {
    fn map(file: &File, len: usize, writable: bool) -> Option<Self> {
        let stat = file.metadata().ok()?;
        let size = stat.len();
        #[cfg(target_os = "android")]
        let size = if size == 0 && stat.mode() & libc::S_IFMT == libc::S_IFCHR {
            // Legacy ashmem uses ASHMEM_GET_SIZE, _IO(0x77, 4).
            // SAFETY: valid descriptor, no pointer argument.
            u64::try_from(unsafe { libc::ioctl(file.as_raw_fd(), 0x7704) }).ok()?
        } else {
            size
        };
        if len == 0 || len > MAX_MAPPING || len as u64 > size {
            return None;
        }
        let prot = libc::PROT_READ | if writable { libc::PROT_WRITE } else { 0 };
        // SAFETY: map a bounded prefix of the provider's shared memory. File
        // descriptors may close after mmap. The provider keeps its size fixed.
        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, libc::MAP_SHARED, file.as_raw_fd(), 0) };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        let mapping = Self { base: ptr.cast(), len };
        (!ptr.is_null()).then_some(mapping)
    }
}

#[derive(Clone, Copy)]
struct Grant {
    fd: usize,
    offset: usize,
    extent: usize,
}

fn begin(p: &mut impl Parcel, limit: i32) -> Option<i32> {
    if p.read_i32()? != 1 {
        return None;
    }
    let start = p.position();
    let size = p.read_i32()?;
    let end = start.checked_add(size)?;
    (start >= 0 && (4..=4096).contains(&size) && size % 4 == 0 && end <= limit).then_some(end)
}

fn finish(p: &mut impl Parcel, end: i32) -> Option<()> {
    (p.position() <= end && p.set_position(end)).then_some(())
}

pub(super) struct ResultQueue {
    maps: Vec<Mapping>,
    read_ptr: Grant,
    write_ptr: Grant,
    ring: Grant,
}

impl ResultQueue {
    pub(super) fn from_parcel(p: &mut impl Parcel) -> Option<Self> {
        let end = begin(p, i32::MAX)?;
        let count = p.read_i32()?;
        if !matches!(count, 3 | 4) {
            return None;
        }
        let mut grants: Vec<Grant> = Vec::new();
        let mut lengths = [0; 2]; // optional separate data fd
        for i in 0..count {
            let grant_end = begin(p, end)?;
            let fd = usize::try_from(p.read_i32()?).ok()?;
            let offset = usize::try_from(p.read_i32()?).ok()?;
            let extent = usize::try_from(p.read_i64()?).ok()?;
            finish(p, grant_end)?;
            let last = offset.checked_add(extent)?;
            if last > MAX_MAPPING
                || extent == 0
                || match i {
                    0 | 1 => offset % 8 != 0 || extent != 8,
                    3 => offset % 4 != 0 || extent != 4,
                    _ => false,
                }
            {
                return None;
            }
            if grants.iter().any(|g| g.fd == fd && g.offset < last && offset < g.offset + g.extent) {
                return None;
            }
            let len = lengths.get_mut(fd)?;
            *len = (*len).max(last);
            grants.push(Grant { fd, offset, extent });
        }
        let handle_end = begin(p, end)?;
        let num_fds = usize::try_from(p.read_i32()?).ok()?;
        if !(1..=2).contains(&num_fds) || lengths[..num_fds].contains(&0) || lengths[num_fds..].iter().any(|&n| n != 0)
        {
            return None;
        }
        let mut files = Vec::new();
        for _ in 0..num_fds {
            let fd = p.read_fd()?;
            if fd < 0 {
                return None;
            }
            // SAFETY: Parcel::read_fd transfers ownership of each descriptor.
            files.push(unsafe { File::from_raw_fd(fd) });
        }
        if p.read_i32()? != 0 {
            // NativeHandle.ints
            return None;
        }
        finish(p, handle_end)?;
        if p.read_i32()? != 1 || p.read_i32()? != 1 {
            // byte quantum, synchronized reader/writer
            return None;
        }
        finish(p, end)?;
        if files.len() == 2 {
            let a = files[0].metadata().ok()?;
            let b = files[1].metadata().ok()?;
            if (a.dev(), a.ino()) == (b.dev(), b.ino()) {
                return None;
            }
        }
        let mut maps = Vec::new();
        for (index, file) in files.iter().enumerate() {
            maps.push(Mapping::map(file, lengths[index], index == grants[0].fd)?);
        }
        Some(Self { maps, read_ptr: grants[0], write_ptr: grants[1], ring: grants[2] })
    }

    fn cursor(&self, grant: Grant) -> &AtomicU64 {
        // SAFETY: from_parcel validated alignment, 8-byte extent, distinct
        // ranges and bounds. Both libfmq cursors are atomic uint64_t values.
        unsafe { &*self.maps[grant.fd].base.add(grant.offset).cast::<AtomicU64>() }
    }

    pub(super) fn read(&mut self, size: usize) -> Option<Vec<u8>> {
        let capacity = self.ring.extent;
        if size == 0 || size > capacity || size > MAX_RESULT {
            return None;
        }
        let reader = self.cursor(self.read_ptr);
        let start = reader.load(Ordering::Relaxed);
        let end = self.cursor(self.write_ptr).load(Ordering::Acquire);
        let available = end.checked_sub(start)?;
        if available > capacity as u64 || available < size as u64 {
            return None;
        }
        let offset = (start % capacity as u64) as usize;
        let first = size.min(capacity - offset);
        let mut bytes = vec![0; size];
        // SAFETY: only the published interval is copied. A synchronized
        // producer cannot recycle it until the consumer releases the cursor.
        // Both spans lie in the validated data grant and fit in bytes.
        unsafe {
            let data = self.maps[self.ring.fd].base.add(self.ring.offset);
            std::ptr::copy_nonoverlapping(data.add(offset), bytes.as_mut_ptr(), first);
            std::ptr::copy_nonoverlapping(data, bytes.as_mut_ptr().add(first), size - first);
        }
        reader.store(start + size as u64, Ordering::Release);
        Some(bytes)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::super::{put_begin, put_end, put_handle, tests::Fake, NativeHandle};
    use super::*;
    use std::os::fd::IntoRawFd;
    use std::os::unix::fs::FileExt;

    fn shared(len: u64) -> File {
        // SAFETY: a static nul-terminated name and valid memfd flags.
        let fd = unsafe { libc::memfd_create(c"camera-result-fmq".as_ptr(), libc::MFD_CLOEXEC) };
        assert!(fd >= 0);
        // SAFETY: the new descriptor is uniquely owned.
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(len).unwrap();
        file
    }

    fn descriptor(grants: &[(i32, i32, i64)], fds: Vec<i32>, quantum: i32, flags: i32) -> Fake {
        let mut p = Fake::default();
        let outer = put_begin(&mut p);
        p.write_i32(grants.len() as i32);
        for &(fd, offset, extent) in grants {
            let inner = put_begin(&mut p);
            p.write_i32(fd);
            p.write_i32(offset);
            p.write_i64(extent);
            put_end(&mut p, inner);
        }
        put_handle(&mut p, Some(&NativeHandle { fds, ints: vec![] }));
        p.write_i32(quantum);
        p.write_i32(flags);
        put_end(&mut p, outer);
        p
    }

    const GRANTS: [(i32, i32, i64); 3] = [(0, 0, 8), (0, 8, 8), (0, 16, 8)];

    #[test]
    fn queue_wraps_and_only_commits_complete_reads() {
        let f = shared(24);
        f.write_all_at(&6u64.to_ne_bytes(), 0).unwrap();
        f.write_all_at(&13u64.to_ne_bytes(), 8).unwrap();
        f.write_all_at(b"cdefg-ab", 16).unwrap();
        let mut p = descriptor(&GRANTS, vec![f.try_clone().unwrap().into_raw_fd()], 1, 1);
        let mut q = ResultQueue::from_parcel(p.rewind()).unwrap();
        assert_eq!(p.at, p.data.len());
        assert_eq!(q.read(0), None);
        assert_eq!(q.read(8), None);
        assert_eq!(q.read(usize::MAX), None);
        assert_eq!(q.read(5).unwrap(), b"abcde");
        assert_eq!(q.read(2).unwrap(), b"fg");
        assert_eq!(q.read(1), None);
        let mut bytes = [0; 8];
        f.read_exact_at(&mut bytes, 0).unwrap();
        assert_eq!(u64::from_ne_bytes(bytes), 13);
        for invalid in [12u64, 22] {
            f.write_all_at(&invalid.to_ne_bytes(), 8).unwrap();
            assert_eq!(q.read(1), None);
            assert_eq!(q.cursor(q.read_ptr).load(Ordering::Acquire), 13);
        }
    }

    #[test]
    fn queue_supports_separate_payload_fd_and_optional_event_word() {
        let cursors = shared(20);
        let data = shared(2400);
        cursors.write_all_at(&2392u64.to_ne_bytes(), 8).unwrap();
        data.write_all_at(&[0x55; 2392], 8).unwrap();
        let mut p = descriptor(
            &[(0, 0, 8), (0, 8, 8), (1, 8, 2392), (0, 16, 4)],
            vec![cursors.into_raw_fd(), data.into_raw_fd()],
            1,
            1,
        );
        let mut q = ResultQueue::from_parcel(p.rewind()).unwrap();
        assert_eq!(q.read(2392).unwrap(), vec![0x55; 2392]);
    }

    #[test]
    fn rejects_incompatible_or_malformed_descriptors_before_reading() {
        for (index, bad) in [
            (0, (0, 1, 8)),
            (1, (0, 0, 8)),
            (1, (0, 8, 4)),
            (2, (2, 16, 8)),
            (2, (0, 16, i64::MAX)),
            (2, (0, 12, 8)),
            (2, (0, -1, 8)),
        ] {
            let mut grants = GRANTS;
            grants[index] = bad;
            let mut p = descriptor(&grants, vec![-1], 1, 1);
            assert!(ResultQueue::from_parcel(p.rewind()).is_none());
            assert!(p.at < p.data.len() - 16);
        }
        for (len, quantum, flags) in [(23, 1, 1), (24, 2, 1), (24, 1, 2)] {
            let mut p = descriptor(&GRANTS, vec![shared(len).into_raw_fd()], quantum, flags);
            assert!(ResultQueue::from_parcel(p.rewind()).is_none());
        }
        let mut p = descriptor(&GRANTS, vec![-1], 1, 1);
        p.data[4..8].copy_from_slice(&i32::MAX.to_le_bytes());
        assert!(ResultQueue::from_parcel(p.rewind()).is_none());
    }
}
