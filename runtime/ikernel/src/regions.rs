//! Recently established private anonymous RW mappings. LocalGuard serializes
//! updates with memory-entry tracking. Mmap/OOL notes and vm_allocate notes
//! use separate 64-entry ring buffers so vm_allocate churn never evicts
//! OOL/mmap notes. A miss always falls back to host VMAs.
use crate::global::Global;
use crate::memobj::LocalGuard;

const COUNT: usize = 64;
#[derive(Clone, Copy, Default)]
struct Note {
    lo: u64,
    hi: u64,
}

static MMAP_NOTES: Global<[Note; COUNT]> = Global::new([Note { lo: 0, hi: 0 }; COUNT]);
static MMAP_NEXT: Global<usize> = Global::new(0);
static ALLOC_NOTES: Global<[Note; COUNT]> = Global::new([Note { lo: 0, hi: 0 }; COUNT]);
static ALLOC_NEXT: Global<usize> = Global::new(0);

fn mmap_notes(_guard: &mut LocalGuard) -> &mut [Note; COUNT] {
    // SAFETY: the borrow cannot outlive the process-wide local map lock.
    unsafe { &mut *MMAP_NOTES.get() }
}

fn alloc_notes(_guard: &mut LocalGuard) -> &mut [Note; COUNT] {
    // SAFETY: the borrow cannot outlive the process-wide local map lock.
    unsafe { &mut *ALLOC_NOTES.get() }
}

pub(crate) fn forget(guard: &mut LocalGuard, lo: u64, hi: u64) {
    for n in mmap_notes(guard) {
        if n.lo < hi && lo < n.hi {
            *n = Note::default();
        }
    }
    for n in alloc_notes(guard) {
        if n.lo < hi && lo < n.hi {
            *n = Note::default();
        }
    }
}

pub(crate) fn add(lo: u64, len: u64, mmap: bool) {
    let mut g = LocalGuard::new();
    let hi = lo.saturating_add(len);
    if hi <= lo {
        return;
    }
    forget(&mut g, lo, hi);
    if mmap {
        // SAFETY: same lock as MMAP_NOTES.
        let cursor = unsafe { &mut *MMAP_NEXT.get() };
        mmap_notes(&mut g)[*cursor] = Note { lo, hi };
        *cursor = (*cursor + 1) % COUNT;
    } else {
        // SAFETY: same lock as ALLOC_NOTES.
        let cursor = unsafe { &mut *ALLOC_NEXT.get() };
        alloc_notes(&mut g)[*cursor] = Note { lo, hi };
        *cursor = (*cursor + 1) % COUNT;
    }
}

pub(crate) fn find(addr: u64, len: u64, mmap: bool) -> Option<(u64, u64)> {
    let end = addr.checked_add(len)?;
    let mut g = LocalGuard::new();
    let notes = if mmap { mmap_notes(&mut g) } else { alloc_notes(&mut g) };
    let n = notes.iter().copied().find(|n| n.lo <= addr && end <= n.hi && n.lo < n.hi)?;
    (!g.overlaps(n.lo, n.hi)).then_some((n.lo, n.hi))
}

/// Clips a host VMA `[lo, hi)` around any noted mmap/OOL block so a walk across
/// adjacent merged VMAs never reports a noted block twice (iDroid #1130).
pub(crate) fn clip(at: u64, lo: &mut u64, hi: &mut u64) {
    let mut g = LocalGuard::new();
    for n in mmap_notes(&mut g).iter().copied() {
        if n.lo >= n.hi || n.hi <= *lo || n.lo >= *hi {
            continue;
        }
        if n.hi <= at {
            *lo = (*lo).max(n.hi);
        } else if n.lo > at {
            *hi = (*hi).min(n.lo);
        }
    }
}

#[test]
fn only_unchanged_ranges_of_the_right_origin_hit() {
    let a = 0x7000_0000_0000_0000;
    add(a, 16384, false);
    assert_eq!(find(a + 4096, 12288, false), Some((a, a + 16384)));
    assert_eq!(find(a + 1, 16384, false), None);
    assert_eq!(find(a, 1, true), None);
    add(a, 16384, true);
    assert_eq!(find(a, 1, false), None);
    assert_eq!(find(a, 1, true), Some((a, a + 16384)));
    forget(&mut LocalGuard::new(), a + 4096, a + 8192);
    assert_eq!(find(a, 1, true), None);
}

#[test]
fn vm_allocate_churn_does_not_evict_ool_or_mmap_notes() {
    let ool = 0x7100_0000_0000_0000;
    add(ool, 16384, true);
    // Churn more than COUNT vm_allocate notes at non-overlapping addresses.
    for i in 0..(COUNT as u64 + 16) {
        add(0x7200_0000_0000_0000 + i * 32768, 16384, false);
    }
    assert_eq!(find(ool, 1, true), Some((ool, ool + 16384)));
    // Clipping around a noted OOL block splits merged host VMAs cleanly.
    let (mut lo, mut hi) = (ool - 16384, ool + 32768);
    clip(ool - 16384, &mut lo, &mut hi);
    assert_eq!((lo, hi), (ool - 16384, ool));
    let (mut lo2, mut hi2) = (ool - 16384, ool + 32768);
    clip(ool + 16384, &mut lo2, &mut hi2);
    assert_eq!((lo2, hi2), (ool + 16384, ool + 32768));
    forget(&mut LocalGuard::new(), ool, ool + 16384);
}
