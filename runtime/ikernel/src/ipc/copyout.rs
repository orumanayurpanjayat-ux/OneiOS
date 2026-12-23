// SPDX-License-Identifier: GPL-3.0-or-later

//! State owned by one Mach receive, from dequeue until its final copyout.
//! Keep the common reply plus one descriptor on the stack. Larger transfers
//! grow only with the number of rights or mappings actually acquired.

use super::*;

#[derive(Default)]
struct Pending<T: Copy + Default> {
    first: [T; 2],
    n: usize,
    rest: Vec<T>,
}

impl<T: Copy + Default> Pending<T> {
    fn push(&mut self, value: T) {
        if let Some(slot) = self.first.get_mut(self.n) {
            *slot = value;
            self.n += 1;
        } else {
            self.rest.push(value);
        }
    }

    fn reverse(&self) -> impl Iterator<Item = T> + '_ {
        self.rest.iter().rev().chain(self.first[..self.n].iter().rev()).copied()
    }
}

#[derive(Clone, Copy, Default)]
struct Right {
    key: u64,
    name: u32,
    kind: u8,
}

#[derive(Default)]
pub(super) struct Rights(Pending<Right>);

impl Rights {
    /// Called with the IPC lock. A merged right adds exactly one reference,
    /// even when the receiver already had the same name.
    pub(super) fn insert(&mut self, id: u32, kind: u8) -> u32 {
        let name = insert(id, kind);
        if name != 0 && name != kDead && kind != R_NONE {
            self.0.push(Right { key: port_key(id), name, kind });
        }
        name
    }

    pub(super) fn undo(&self) {
        if self.0.n == 0 {
            return;
        }
        let _hold = IpcHold::new();
        // Undo the sends first. Losing a receive right turns pre-existing
        // local sends into dead names, obscuring any extra reference.
        for receives in [false, true] {
            for r in self.0.reverse().filter(|r| (r.kind == R_RECEIVE) == receives) {
                let id = port_for_key(r.key);
                let e = entry(r.name);
                if id == 0 || e.is_null() {
                    continue;
                }
                // SAFETY: the lock protects the name and port generation.
                // A concurrent close or reuse during copyout wins.
                unsafe {
                    if (*e).port != id || (*e).port_gen != (r.key >> 32) as u32 {
                        continue;
                    }
                    match r.kind {
                        R_SEND if (*e).send_urefs != 0 => (*e).send_urefs -= 1,
                        R_SEND_ONCE if (*e).sonce != 0 => (*e).sonce -= 1,
                        R_RECEIVE if (*e).recv => (*e).recv = false,
                        _ => continue,
                    }
                    if (*e).send_urefs == 0 && (*e).sonce == 0 && !(*e).recv && (*e).dead_urefs == 0 && !(*e).pset {
                        free_name(r.name);
                    }
                }
                if r.kind == R_RECEIVE {
                    detach_receiver(id);
                }
                release_right(id, r.kind);
            }
        }
    }
}

#[derive(Default)]
pub(super) struct Mappings(Pending<(u64, u64)>);

impl Mappings {
    /// A nonempty mapping belongs to this receive until the trailer and
    /// optional vector header have both made it to the guest.
    pub(super) fn map(&mut self, bytes: &[u8]) -> Result<u64, ()> {
        if bytes.is_empty() {
            return Ok(0);
        }
        let mut addr = 0;
        let len = bytes.len() as u64;
        if vm::map_anon(&mut addr, len, 0, 1, 3) != 0 {
            return Err(());
        }
        self.0.push((addr, len));
        write(addr as *mut u8, bytes)?;
        // Record OOL mapping in the mmap/OOL note pool so mach_vm_region hits in O(1)
        // without opening /proc/self/maps (iDroid #1130).
        crate::regions::add(addr, vm::round_up(len), true);
        Ok(addr)
    }

    pub(super) fn undo(&self) {
        for (addr, len) in self.0.reverse() {
            vm::deallocate(addr, len);
        }
    }
}

pub(super) fn write(out: *mut u8, bytes: &[u8]) -> Result<(), ()> {
    if bytes.is_empty() {
        return Ok(());
    }
    if cfg!(target_os = "android") && !vm::range_in_guest(out as u64, bytes.len() as u64) {
        return Err(());
    }
    if out.is_null() || (out as usize).checked_add(bytes.len()).is_none() {
        return Err(());
    }
    #[cfg(all(target_arch = "aarch64", target_os = "android"))]
    // SAFETY: bytes is live for the entire call. The assembly's recoverable
    // store range handles guest faults after the normal CoW retry path.
    let ok = unsafe { crate::signals::idroid_guest_write(out, bytes.as_ptr(), bytes.len()) == 0 };
    #[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
    let ok = {
        let src = libc::iovec { iov_base: bytes.as_ptr() as *mut c_void, iov_len: bytes.len() };
        let dst = libc::iovec { iov_base: out.cast(), iov_len: bytes.len() };
        // SAFETY: on host tests the OS checks both ranges including a
        // read-only or unmapped destination. A short write is a failure.
        unsafe { libc::process_vm_readv(libc::getpid(), &dst, 1, &src, 1, 0) == bytes.len() as isize }
    };
    ok.then_some(()).ok_or(())
}
