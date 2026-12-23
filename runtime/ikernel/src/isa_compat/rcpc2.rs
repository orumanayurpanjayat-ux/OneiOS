// SPDX-License-Identifier: GPL-3.0-or-later
//! Unscaled acquire loads and release stores from iDroid 146cedc8.

use core::sync::atomic::{AtomicBool, Ordering};

use crate::sys::{mcontext_t, HWCAP_ILRCPC};
use crate::vm;

static SOFTWARE: AtomicBool = AtomicBool::new(false);

pub(super) fn init(hwcap: u64) -> bool {
    let missing = hwcap & HWCAP_ILRCPC == 0;
    SOFTWARE.store(missing, Ordering::Relaxed);
    missing
}

pub(super) fn emulate(m: &mut mcontext_t, insn: u32) -> bool {
    SOFTWARE.load(Ordering::Relaxed) && execute(m, insn)
}

fn execute(m: &mut mcontext_t, insn: u32) -> bool {
    if insn & 0x3f20_0c00 != 0x1900_0000 {
        return false;
    }
    let size = 1u32 << (insn >> 30);
    let op = (insn >> 22) & 3;
    // A sign-extending load needs a destination wider than its operand.
    if (op == 2 && size == 8) || (op == 3 && size >= 4) {
        return false;
    }
    let rn = ((insn >> 5) & 31) as usize;
    let rt = (insn & 31) as usize;
    if rn == 31 && m.sp & 15 != 0 {
        return false;
    }
    let base = if rn == 31 { m.sp } else { m.regs[rn] };
    // Sign-extend imm9 (bits 20:12). The displacement counts bytes.
    let offset = ((insn << 11) as i32) >> 23;
    let addr = base.wrapping_add_signed(i64::from(offset));
    if !vm::range_in_guest(addr, u64::from(size)) {
        return false;
    }
    if op == 0 {
        let value = if rt == 31 { 0 } else { m.regs[rt] };
        if !access::store(addr, value, size) {
            return false;
        }
    } else {
        // A load to the zero register must still perform the access and may fault.
        let Some(mut value) = access::load(addr, size) else { return false };
        if op >= 2 {
            let shift = 64 - size * 8;
            value = (((value << shift) as i64) >> shift) as u64;
            if op == 3 {
                value &= u64::from(u32::MAX);
            }
        }
        if rt != 31 {
            m.regs[rt] = value;
        }
    }
    m.pc += 4;
    true
}

#[cfg(all(target_arch = "aarch64", target_os = "android"))]
mod access {
    extern "C" {
        fn idroid_guest_load_acq(addr: *const u8, out: *mut u64, size: u32) -> i32;
        fn idroid_guest_store_rel(addr: *mut u8, value: u64, size: u32) -> i32;
    }

    pub(super) fn load(addr: u64, size: u32) -> Option<u64> {
        let mut value = 0;
        // SAFETY: execute checked the guest range. The leaf in entry.S recovers
        // mapping faults, and value is writable for the duration of this call.
        let result = unsafe { idroid_guest_load_acq(addr as *const u8, &mut value, size) };
        (result == 0).then_some(value)
    }

    pub(super) fn store(addr: u64, value: u64, size: u32) -> bool {
        // SAFETY: same range and fault recovery as load, with no host pointer.
        unsafe { idroid_guest_store_rel(addr as *mut u8, value, size) == 0 }
    }
}

// Host unit tests use the kernel's checked copies in place of Android's entry.S.
#[cfg(not(all(target_arch = "aarch64", target_os = "android")))]
mod access {
    use core::sync::atomic::{fence, Ordering};

    use crate::sys::{errno, set_errno};

    pub(super) fn load(addr: u64, size: u32) -> Option<u64> {
        let mut value = 0u64;
        let ok = super::super::read_guest(addr, (&raw mut value).cast(), size as usize);
        fence(Ordering::Acquire);
        ok.then_some(value)
    }

    pub(super) fn store(addr: u64, value: u64, size: u32) -> bool {
        let saved = errno();
        fence(Ordering::Release);
        let ok = crate::trap::copy_out(addr, (&raw const value).cast(), size as usize);
        set_errno(saved);
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::execute;
    use crate::{isa_compat, sys::*, vm};

    fn run(uc: &mut ucontext_t, insn: u32) -> bool {
        let pc = (&raw const insn) as u64;
        uc.uc_mcontext.pc = pc;
        // SAFETY: The local word remains readable while the signal frame is decoded.
        let handled = unsafe { isa_compat::emulate(uc) };
        assert_eq!(uc.uc_mcontext.pc, pc + if handled { 4 } else { 0 });
        handled
    }

    #[test]
    fn dispatches_the_original_rcpc2_faults() {
        let base = vm::test_guest_page();
        // SAFETY: This test owns the entire mapped guest page and the frame is plain data.
        let mut uc: ucontext_t = unsafe { core::mem::zeroed() };
        let words = base as *mut [u64; 6];
        let mut data = [u64::MAX; 6];
        data[2] = 0xfedc_ba98_7654_3210;
        // SAFETY: Six words fit inside the page allocated above.
        unsafe { words.write(data) };
        uc.uc_mcontext.regs[0] = base;
        uc.uc_mcontext.regs[19] = base + 4;
        assert!(!super::init(HWCAP_LRCPC | HWCAP_ILRCPC));
        assert!(!run(&mut uc, 0xd901_c27f));
        assert!(!run(&mut uc, 0xd941_0008));
        // SAFETY: The same live mapping remains readable.
        assert_eq!(unsafe { words.read() }, data);
        assert_eq!(uc.uc_mcontext.regs[8], 0);
        assert!(super::init(HWCAP_LRCPC));
        assert!(run(&mut uc, 0xd901_c27f)); // stlur xzr, [x19, #28]
        data[4] = 0;
        // SAFETY: The same live mapping remains readable.
        assert_eq!(unsafe { words.read() }, data);
        assert!(run(&mut uc, 0xd941_0008)); // ldapur x8, [x0, #16]
        assert_eq!(uc.uc_mcontext.regs[8], data[2]);
        assert!(!super::init(HWCAP_ILRCPC));
    }

    fn op(size_bits: u32, opc: u32, offset: i32, rn: u32, rt: u32) -> u32 {
        (size_bits << 30) | 0x1900_0000 | (opc << 22) | ((offset as u32 & 0x1ff) << 12) | (rn << 5) | rt
    }

    fn reject(m: &mut mcontext_t, insn: u32) {
        let before = (m.regs, m.pc, m.sp, m.pstate);
        assert!(!execute(m, insn), "{insn:08x}");
        assert_eq!((m.regs, m.pc, m.sp, m.pstate), before);
    }

    #[test]
    fn all_load_and_store_widths_handle_signed_offsets_and_extensions() {
        let base = vm::test_guest_page();
        // SAFETY: All fields are integers, and this test owns the mapped page.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        m.regs[2] = base + 512;
        m.regs[3] = 0x8877_6655_8433_8281;
        for (width, offset, unsigned, signed) in [
            (0, -256, 0x81, Some(0xffff_ffff_ffff_ff81)),
            (1, 255, 0x8281, Some(0xffff_ffff_ffff_8281)),
            (2, -3, 0x8433_8281, Some(0xffff_ffff_8433_8281)),
            (3, 5, m.regs[3], None),
        ] {
            let addr = (m.regs[2] as i64 + i64::from(offset)) as *mut u8;
            // SAFETY: The ten-byte window stays within the owned mapping.
            unsafe { addr.sub(1).write_bytes(0x55, 10) };
            assert!(execute(&mut m, op(width, 0, offset, 2, 3)));
            let mut bytes = [0x55; 10];
            let size = 1 << width;
            bytes[1..=size].copy_from_slice(&unsigned.to_le_bytes()[..size]);
            // SAFETY: Same mapped bytes as above, with byte alignment.
            assert_eq!(unsafe { addr.sub(1).cast::<[u8; 10]>().read() }, bytes);
            m.regs[4] = u64::MAX;
            assert!(execute(&mut m, op(width, 1, offset, 2, 4)));
            assert_eq!(m.regs[4], unsigned);
            if let Some(value) = signed {
                assert!(execute(&mut m, op(width, 2, offset, 2, 4)));
                assert_eq!(m.regs[4], value);
                if width < 2 {
                    assert!(execute(&mut m, op(width, 3, offset, 2, 4)));
                    assert_eq!(m.regs[4], value & 0xffff_ffff);
                }
            }
        }
        assert_eq!(m.pc, 13 * 4);
        assert_eq!(m.regs[2], base + 512);
        m.regs[3] = 0x7f;
        assert!(execute(&mut m, op(0, 0, 0, 2, 3)));
        assert!(execute(&mut m, op(0, 2, 0, 2, 2)));
        assert_eq!(m.regs[2], 0x7f, "Rn and Rt may name the same register");
    }

    #[test]
    fn checks_stack_alignment_and_distinguishes_sp_from_zero() {
        // SAFETY: The signal frame contains plain integers.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        let sp = vm::test_guest_page() + 256;
        m.sp = sp;
        m.regs[0] = u64::MAX;
        assert!(execute(&mut m, op(3, 0, -16, 31, 0)));
        let before = m.regs;
        assert!(execute(&mut m, op(3, 1, -16, 31, 31)));
        assert_eq!((m.regs, m.sp), (before, sp));
        assert!(execute(&mut m, op(3, 1, -16, 31, 1)));
        assert_eq!(m.regs[1], u64::MAX);
        m.sp += 8;
        reject(&mut m, op(3, 1, -8, 31, 1));
        reject(&mut m, op(0, 0, 0, 31, 31));
    }

    #[test]
    fn reserved_slots_neighbors_and_out_of_guest_accesses_are_unhandled() {
        // SAFETY: The signal frame contains plain integers.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        m.regs[0] = vm::test_guest_page();
        for insn in [0x99c0_0000, 0xd980_0000, 0xd9c0_0000, 0xd920_0000, 0xd900_0400, 0xd900_0800, 0xd100_0000] {
            reject(&mut m, insn);
        }
        for (base, offset) in [(0, -1), (u64::MAX, 1), (vm::kGuestLo, -1), (vm::kGuestHi - 8, 1)] {
            m.regs[0] = base;
            reject(&mut m, op(3, 1, offset, 0, 1));
            reject(&mut m, op(3, 0, offset, 0, 1));
        }
    }

    #[test]
    fn cross_page_access_and_failed_operands_preserve_the_frame() {
        // The Android binary exercises the actual entry.S leaves. Run its process-wide
        // signal registration in a child, already using host TLS and the host stack.
        #[cfg(all(target_arch = "aarch64", target_os = "android"))]
        {
            const CHILD: &str = "IKERNEL_TEST_RCPC2_FAULT";
            if std::env::var_os(CHILD).is_none() {
                let out = std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
                    .env(CHILD, "1")
                    .output()
                    .unwrap();
                let stdout = String::from_utf8_lossy(&out.stdout);
                assert!(out.status.success() && stdout.contains("1 passed"), "{out:?}");
                return;
            }
            // SAFETY: sigaction is initialized for the three-argument host dispatcher.
            unsafe {
                let mut sa: libc::sigaction = core::mem::zeroed();
                sa.sa_flags = libc::SA_SIGINFO;
                sa.sa_sigaction = crate::signals::idroid_signal_dispatch as *const () as usize;
                libc::sigemptyset(&mut sa.sa_mask);
                for sig in [libc::SIGSEGV, libc::SIGBUS] {
                    assert_eq!(libc::sigaction(sig, &sa, core::ptr::null_mut()), 0);
                }
            }
        }
        let page = vm::kPage;
        let len = 4 * page;
        // SAFETY: The low address is a hint. No existing mappings are replaced.
        let base = unsafe {
            libc::mmap(
                0x15_5000_0000u64 as *mut libc::c_void,
                len as usize,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        } as u64;
        assert!(vm::range_in_guest(base, len));
        let ro = base + 2 * page;
        let none = base + 3 * page;
        // SAFETY: The two guest pages belong to this mapping, and the frame is plain data.
        let mut m: mcontext_t = unsafe {
            assert_eq!(libc::mprotect(ro as *mut _, page as usize, libc::PROT_READ), 0);
            assert_eq!(libc::mprotect(none as *mut _, page as usize, libc::PROT_NONE), 0);
            core::mem::zeroed()
        };
        m.regs[0] = base + page;
        m.regs[1] = 0xa1b2_c3d4_e5f6_0718;
        assert!(execute(&mut m, op(3, 0, -3, 0, 1)));
        assert!(execute(&mut m, op(3, 1, -3, 0, 2)));
        assert_eq!(m.regs[1], m.regs[2]);
        m.regs[0] = ro;
        reject(&mut m, op(3, 0, 0, 0, 1));
        reject(&mut m, op(3, 0, -2, 0, 1));
        assert!(execute(&mut m, op(3, 1, 0, 0, 2)));
        assert_eq!(m.regs[2], 0);
        m.regs[0] = none;
        reject(&mut m, op(3, 1, -2, 0, 1));
        reject(&mut m, op(3, 1, 0, 0, 31));
        reject(&mut m, op(3, 0, 0, 0, 1));
        // SAFETY: The mapping belongs to this test, and no references to it remain.
        assert_eq!(unsafe { libc::munmap(base as *mut _, len as usize) }, 0);
    }
}
