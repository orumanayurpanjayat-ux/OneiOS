//! Recently established private anonymous RW mappings. LocalGuard serializes
//! updates with memory-entry tracking. A miss always falls back to host VMAs.
use crate::global::Global;
use crate::memobj::LocalGuard;

const COUNT: usize = 64;
#[derive(Clone, Copy, Default)]
struct Note {
    lo: u64,
    hi: u64,
    mmap: bool,
}
static NOTES: Global<[Note; COUNT]> = Global::new([Note { lo: 0, hi: 0, mmap: false }; COUNT]);
static NEXT: Global<usize> = Global::new(0);
fn notes(_guard: &mut LocalGuard) -> &mut [Note; COUNT] {
    // SAFETY: the borrow cannot outlive the process-wide local map lock.
    unsafe { &mut *NOTES.get() }
}

pub(crate) fn forget(guard: &mut LocalGuard, lo: u64, hi: u64) {
    for n in notes(guard) {
        if n.lo < hi && lo < n.hi {
            *n = Note::default();
        }
    }
}
pub(crate) fn add(lo: u64, len: u64, mmap: bool) {
    let mut g = LocalGuard::new();
    let hi = lo + len;
    forget(&mut g, lo, hi);
    // SAFETY: same lock as NOTES.
    let cursor = unsafe { &mut *NEXT.get() };
    notes(&mut g)[*cursor] = Note { lo, hi, mmap };
    *cursor = (*cursor + 1) % COUNT;
}
pub(crate) fn find(addr: u64, len: u64, mmap: bool) -> Option<(u64, u64)> {
    let end = addr.checked_add(len)?;
    let mut g = LocalGuard::new();
    let n = notes(&mut g).iter().copied().find(|n| n.mmap == mmap && n.lo <= addr && end <= n.hi && n.lo < n.hi)?;
    (!g.overlaps(n.lo, n.hi)).then_some((n.lo, n.hi))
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
