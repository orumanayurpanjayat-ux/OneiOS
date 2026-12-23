// SPDX-License-Identifier: GPL-3.0-or-later
// Ported from kernel/isa_compat.cpp and kernel/isa_compat.h in iDroid commit 2340844.

//! ARM64 instructions the guest uses that the host lacks or traps
//! (FJCVTZS, PACGA, address PAuth, LDAPR, LDAPUR/STLUR, DIT, SB, scalar FRINTTS and timer counters)
//! handled in the SIGILL frame.

use core::ffi::c_void;
use core::mem::size_of;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::pacga;
use crate::sys::*;
use crate::vm;

mod rcpc2;

static g_jscvt: AtomicBool = AtomicBool::new(false);
static g_address_pac: AtomicBool = AtomicBool::new(false);
static g_generic_pac: AtomicBool = AtomicBool::new(false);
static g_rcpc: AtomicBool = AtomicBool::new(false);
static g_dit: AtomicBool = AtomicBool::new(false);
static g_sb: AtomicBool = AtomicBool::new(false);
static g_frintts: AtomicBool = AtomicBool::new(false);
static g_sha3: AtomicBool = AtomicBool::new(false);
static g_generic_key: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

fn fp_context(m: &mut mcontext_t) -> *mut fpsimd_context {
    let base = m.__reserved.as_mut_ptr();
    let len = m.__reserved.len();
    let mut off = 0usize;
    while len - off >= size_of::<_aarch64_ctx>() {
        // SAFETY: off + 8 <= len, inside __reserved.
        let header = unsafe { base.add(off).cast::<_aarch64_ctx>().read_unaligned() };
        if (header.size as usize) < size_of::<_aarch64_ctx>()
            || (header.size & 15) != 0
            || header.size as usize > len - off
        {
            break;
        }
        if header.magic == FPSIMD_MAGIC && header.size as usize == size_of::<fpsimd_context>() {
            // SAFETY: the record is inside __reserved; __reserved is 16-aligned and records are multiples of 16.
            return unsafe { base.add(off).cast::<fpsimd_context>() };
        }
        off += header.size as usize;
    }
    core::ptr::null_mut()
}

/// Scalar FRINT{32,64}{Z,X}. Operate on the saved bits so the handler
/// cannot change the host rounding mode or raise an FP exception itself.
fn frint_result(bits: u64, double: bool, wide: bool, mode: u32, flush: bool) -> (u64, u32) {
    let (frac, bias, sign_bit) = if double { (52, 1023, 1u64 << 63) } else { (23, 127, 1u64 << 31) };
    let sign = bits & sign_bit;
    let mag = bits & (sign_bit - 1);
    if mag == 0 {
        return (sign, 0);
    }
    let exp = (mag >> frac) as i32 - bias;
    if flush && exp == -bias {
        return (sign, 1 << 7); // input denormal
    }
    let rounded = if exp < frac {
        // Below 1.0, compare the entire encoding to 0.5. Above it the
        // exponent gives the bit of the significand worth one unit.
        let (floor, unit, part, half) = if exp < 0 {
            (0, (bias as u64) << frac, mag, ((bias - 1) as u64) << frac)
        } else {
            let step = 1u64 << (frac - exp);
            (mag & !(step - 1), step, mag & (step - 1), step >> 1)
        };
        let up = match mode {
            0 => part > half || (part == half && floor & unit != 0), // ties to even
            1 => part != 0 && sign == 0,
            2 => part != 0 && sign != 0,
            _ => false,
        };
        floor + if up { unit } else { 0 }
    } else {
        mag
    };
    let limit = ((bias + if wide { 63 } else { 31 }) as u64) << frac;
    if rounded > limit || (rounded == limit && sign == 0) {
        (sign_bit | limit, 1) // invalid, including infinities and NaNs
    } else {
        (sign | rounded, u32::from(rounded != mag) << 4)
    }
}

fn frintts(m: &mut mcontext_t, insn: u32) -> bool {
    // SAFETY: fp_context found a complete aligned record, or returned null.
    let Some(fp) = (unsafe { fp_context(m).as_mut() }) else { return false };
    if fp.fpcr & 3 != 0 {
        return false;
    }
    let mode = if insn & (1 << 15) == 0 { 3 } else { (fp.fpcr >> 22) & 3 };
    let (result, exception) = frint_result(
        fp.vregs[((insn >> 5) & 31) as usize] as u64,
        insn & (1 << 22) != 0,
        insn & (1 << 16) != 0,
        mode,
        fp.fpcr & (1 << 24) != 0,
    );
    if fp.fpcr & (exception << 8) != 0 {
        return false;
    }
    fp.fpsr |= exception;
    fp.vregs[(insn & 31) as usize] = result as u128;
    m.pc += 4;
    true
}

/// A CPU without DIT cannot promise data-independent timing. Report it
/// clear, including after a write. Never advertise it in the commpage.
fn armv8_compat(m: &mut mcontext_t, insn: u32, dit: bool, sb: bool, frint: bool) -> bool {
    let op = insn & 0xffffffe0;
    if dit && (matches!(op, 0xd53b42a0 | 0xd51b42a0) || matches!(insn, 0xd503405f | 0xd503415f)) {
        if op == 0xd53b42a0 && insn & 31 != 31 {
            m.regs[(insn & 31) as usize] = 0;
        }
    } else if sb && insn == 0xd50330ff {
        // SAFETY: both instructions are available at EL0 on baseline
        // AArch64. Complete earlier accesses before signal return.
        #[cfg(target_arch = "aarch64")]
        unsafe {
            core::arch::asm!("dsb sy", "isb", options(nostack, preserves_flags))
        };
    } else {
        return frint && (insn & 0xffbe7c00) == 0x1e284000 && frintts(m, insn);
    }
    m.pc += 4;
    true
}

/// FJCVTZS truncates toward zero modulo 2^32. The Z flag records whether the signed conversion was exact, with negative
/// zero treated as inexact.
fn jscvt(m: &mut mcontext_t, insn: u32) -> bool {
    let fp = fp_context(m);
    if fp.is_null() {
        return false;
    }
    // SAFETY: fp_context found the record inside m.
    let fp = unsafe { &mut *fp };
    if fp.fpcr & 3 != 0 {
        return false; // Alternate FP modes (AH/FIZ).
    }
    let bits = fp.vregs[((insn >> 5) & 31) as usize] as u64;
    let (result, exception, exact) = jscvt_result(bits, fp.fpcr);
    if fp.fpcr & (exception << 8) != 0 {
        return false; // Trapping FP exceptions.
    }
    fp.fpsr |= exception;
    if (insn & 31) != 31 {
        m.regs[(insn & 31) as usize] = result as u64;
    }
    m.pstate = (m.pstate & !0xf0000000u64) | if exact { 1u64 << 30 } else { 0 };
    m.pc += 4;
    true
}

fn jscvt_result(bits: u64, fpcr: u32) -> (u32, u32, bool) {
    let exponent = ((bits >> 52) & 0x7ff) as u32;
    let fraction = bits & ((1u64 << 52) - 1);
    let negative = (bits >> 63) != 0;
    const kInvalid: u32 = 1;
    const kInexact: u32 = 1 << 4;
    const kInputDenormal: u32 = 1 << 7;
    let mut result: u32 = 0;
    let mut exception: u32 = 0;
    let mut exact = bits == 0;

    if exponent == 0x7ff {
        exception = kInvalid;
    } else if exponent < 1023 {
        if exponent != 0 || fraction != 0 {
            exception = if exponent == 0 && (fpcr & (1u32 << 24)) != 0 { kInputDenormal } else { kInexact };
        }
    } else {
        let shift = exponent - 1023;
        let significand = (1u64 << 52) | fraction;
        let mut magnitude: u64 = 0;
        let mut integral = true;
        if shift < 52 {
            let right = 52 - shift;
            magnitude = significand >> right;
            integral = (significand & ((1u64 << right) - 1)) == 0;
        } else if shift < 84 {
            magnitude = significand << (shift - 52);
        }
        result = (if negative { 0u64.wrapping_sub(magnitude) } else { magnitude }) as u32;
        let in_range = shift <= 31 && magnitude <= if negative { 0x80000000u64 } else { 0x7fffffffu64 };
        exception = if !in_range {
            kInvalid
        } else if !integral {
            kInexact
        } else {
            0
        };
        exact = exception == 0;
    }
    (result, exception, exact)
}

/// Software PACGA's key, for the stubs that read it themselves. It is kept across guest forks, so related processes
/// compute the same code.
/// Whether the processor has no PACGA.
pub fn lacks_pacga() -> bool {
    g_generic_pac.load(Ordering::Relaxed)
}

pub fn generic_key_address() -> u64 {
    (&raw const g_generic_key) as u64
}

/// PACGA Xd, Xn, Xm|SP in software.
fn generic_pac(m: &mut mcontext_t, rm: u32, rn: u32, rd: u32) {
    if rd != 31 {
        m.regs[rd as usize] = pacga::code(
            if rn == 31 { 0 } else { m.regs[rn as usize] },
            if rm == 31 { m.sp } else { m.regs[rm as usize] },
            [g_generic_key[0].load(Ordering::Relaxed), g_generic_key[1].load(Ordering::Relaxed)],
        );
    }
    m.pc += 4;
}

/// process_vm_readv of the calling process: reads guest memory without faulting in the signal handler. errno is kept.
fn read_guest(addr: u64, dst: *mut c_void, size: usize) -> bool {
    let local = libc::iovec { iov_base: dst, iov_len: size };
    let remote = libc::iovec { iov_base: addr as *mut c_void, iov_len: size };
    // A bad guest operand should fail without faulting in the host signal handler.
    let saved_errno = errno();
    // SAFETY: reads into dst, which holds size bytes; a bad remote address only fails the call.
    let bytes = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    set_errno(saved_errno);
    bytes == size as isize
}

/// The cache already contains unsigned addresses and ikernel disables guest address-authentication keys on hosts that
/// implement them. The shared cache's authenticated branches, PAC/AUT, XPACD and most LDRAA are rewritten to plain
/// forms when it is prepared, and XPACI and the stubs' BRAA where fwprep ran on a host without PAuth
/// (tools/fwprep/cache.go: rewriteCode); what reaches here is the LDRAA whose offset no LDR takes, corecrypto, and code
/// outside the cache (dyld, the programs).
fn address_pac(m: &mut mcontext_t, insn: u32) -> bool {
    let op = insn & 0xffffe000;
    let unary = insn & 0xffffffe0;
    if op == 0xdac10000 || (op == 0xdac12000 && ((insn >> 5) & 31) == 31) || unary == 0xdac143e0 || unary == 0xdac147e0
    {
        m.pc += 4; // PAC/AUT, their zero-modifier variants, and XPAC.
        return true;
    }

    let branch = insn & 0xffdff800;
    let reg_branch = branch == 0xd71f0800 || (branch == 0xd61f0800 && (insn & 31) == 31);
    let ret = insn == 0xd65f0bff || insn == 0xd65f0fff;
    if reg_branch || ret {
        let reg = if ret { 30 } else { (insn >> 5) & 31 };
        if reg == 31 {
            return false;
        }
        let target = m.regs[reg as usize];
        if (target & 3) != 0 || !vm::range_in_guest(target, 4) {
            return false;
        }
        if !ret && (insn & (1u32 << 21)) != 0 {
            m.regs[30] = m.pc + 4;
        }
        m.pc = target;
        return true;
    }

    if (insn & 0xff200400) != 0xf8200400 {
        return false; // LDRAA/LDRAB.
    }
    let rn = (insn >> 5) & 31;
    let rt = insn & 31;
    let write_back = (insn & (1u32 << 11)) != 0;
    if write_back && rn == rt && rn != 31 {
        return false;
    }
    if rn == 31 && (m.sp & 15) != 0 {
        return false;
    }
    let imm = ((insn >> 12) & 0x1ff) as i32 - ((insn >> 13) & 0x200) as i32;
    let addr = (if rn == 31 { m.sp } else { m.regs[rn as usize] }).wrapping_add((imm as i64 * 8) as u64);
    let mut value: u64 = 0;
    if !vm::range_in_guest(addr, size_of::<u64>() as u64) {
        return false;
    }
    if !read_guest(addr, (&mut value as *mut u64).cast(), size_of::<u64>()) {
        return false;
    }
    if rt != 31 {
        m.regs[rt as usize] = value;
    }
    if write_back {
        if rn == 31 {
            m.sp = addr;
        } else {
            m.regs[rn as usize] = addr;
        }
    }
    m.pc += 4;
    true
}

/// LDAPR{B,H}: a load-acquire, done as LDAR's stronger one. The shared cache's are LDAR already where fwprep ran on a
/// host without RCpc (tools/fwprep/cache.go); this is for the rest (corecrypto, dyld, the programs).
fn ldapr(m: &mut mcontext_t, insn: u32) -> bool {
    let size = 1u32 << (insn >> 30);
    let rn = (insn >> 5) & 31;
    let rt = insn & 31;
    let addr = if rn == 31 { m.sp } else { m.regs[rn as usize] };
    // What the hardware would fault on faults here too: unaligned, or not readable (looked at without touching it, so
    // as not to fault in the signal handler).
    if (addr & (size as u64 - 1)) != 0 || !vm::range_in_guest(addr, size as u64) {
        return false;
    }
    let mut probe: u64 = 0;
    if !read_guest(addr, (&mut probe as *mut u64).cast(), size as usize) {
        return false;
    }
    use core::sync::atomic::{AtomicU16, AtomicU32, AtomicU8};
    // SAFETY: addr is aligned and readable guest memory (checked above).
    let value: u64 = unsafe {
        match size {
            1 => (*(addr as *const AtomicU8)).load(Ordering::Acquire) as u64,
            2 => (*(addr as *const AtomicU16)).load(Ordering::Acquire) as u64,
            4 => (*(addr as *const AtomicU32)).load(Ordering::Acquire) as u64,
            _ => (*(addr as *const AtomicU64)).load(Ordering::Acquire),
        }
    };
    if rt != 31 {
        m.regs[rt as usize] = value;
    }
    m.pc += 4;
    true
}

/// FEAT_SHA3 (EOR3, BCAX, RAX1, XAR): Apple Silicon arm64e binaries (such as macOS
/// Installer Progress and SecurityAgent) emit these without a runtime capability check.
fn sha3(m: &mut mcontext_t, insn: u32) -> bool {
    // SAFETY: fp_context returns a complete aligned fpsimd_context inside m, or null.
    let Some(fp) = (unsafe { fp_context(m).as_mut() }) else { return false };
    let rd = (insn & 31) as usize;
    let rn = ((insn >> 5) & 31) as usize;
    let rm = ((insn >> 16) & 31) as usize;
    if (insn & 0xffe0_8000) == 0xce00_0000 {
        // EOR3 Vd.16B, Vn.16B, Vm.16B, Va.16B
        let ra = ((insn >> 10) & 31) as usize;
        fp.vregs[rd] = fp.vregs[rn] ^ fp.vregs[rm] ^ fp.vregs[ra];
    } else if (insn & 0xffe0_8000) == 0xce20_0000 {
        // BCAX Vd.16B, Vn.16B, Vm.16B, Va.16B
        let ra = ((insn >> 10) & 31) as usize;
        fp.vregs[rd] = fp.vregs[rn] ^ (fp.vregs[rm] & !fp.vregs[ra]);
    } else if (insn & 0xffe0_fc00) == 0xce60_8c00 {
        // RAX1 Vd.2D, Vn.2D, Vm.2D
        let n_lo = fp.vregs[rn] as u64;
        let n_hi = (fp.vregs[rn] >> 64) as u64;
        let m_lo = fp.vregs[rm] as u64;
        let m_hi = (fp.vregs[rm] >> 64) as u64;
        let d_lo = n_lo ^ m_lo.rotate_left(1);
        let d_hi = n_hi ^ m_hi.rotate_left(1);
        fp.vregs[rd] = u128::from(d_lo) | (u128::from(d_hi) << 64);
    } else if (insn & 0xffe0_0000) == 0xce80_0000 {
        // XAR Vd.2D, Vn.2D, Vm.2D, #imm6
        let imm6 = (insn >> 10) & 63;
        let n_lo = fp.vregs[rn] as u64;
        let n_hi = (fp.vregs[rn] >> 64) as u64;
        let m_lo = fp.vregs[rm] as u64;
        let m_hi = (fp.vregs[rm] >> 64) as u64;
        let d_lo = (n_lo ^ m_lo).rotate_right(imm6);
        let d_hi = (n_hi ^ m_hi).rotate_right(imm6);
        fp.vregs[rd] = u128::from(d_lo) | (u128::from(d_hi) << 64);
    } else {
        return false;
    }
    m.pc += 4;
    true
}

pub fn init() {
    // SAFETY: getauxval has no precondition.
    let hwcap = unsafe { libc::getauxval(libc::AT_HWCAP) } as u64;
    g_jscvt.store(hwcap & HWCAP_JSCVT == 0, Ordering::Relaxed);
    g_address_pac.store(hwcap & HWCAP_PACA == 0, Ordering::Relaxed);
    g_generic_pac.store(hwcap & HWCAP_PACG == 0, Ordering::Relaxed);
    g_rcpc.store(hwcap & HWCAP_LRCPC == 0, Ordering::Relaxed);
    let rcpc2_ = rcpc2::init(hwcap);
    let sha3_ = hwcap & HWCAP_SHA3 == 0;
    g_sha3.store(sha3_, Ordering::Relaxed);
    // SAFETY: getauxval has no precondition.
    let hw2 = unsafe { libc::getauxval(libc::AT_HWCAP2) } as u64;
    let (dit, sb, frint) = (hwcap & HWCAP_DIT == 0, hwcap & HWCAP_SB == 0, hw2 & HWCAP2_FRINT == 0);
    g_dit.store(dit, Ordering::Relaxed);
    g_sb.store(sb, Ordering::Relaxed);
    g_frintts.store(frint, Ordering::Relaxed);
    let (jscvt_, address_pac_, generic_pac_, rcpc_) = flags();
    // (also where the processor has PACGA: the shared cache's may be ours all the same, see pacga.rs)
    let mut key = [0u64; 2];
    // SAFETY: fills key.
    let n = unsafe { libc::getrandom(key.as_mut_ptr().cast(), size_of::<[u64; 2]>(), 0) };
    if n != size_of::<[u64; 2]>() as isize {
        fatal!("cannot initialize software PACGA key");
    }
    g_generic_key[0].store(key[0], Ordering::Relaxed);
    g_generic_key[1].store(key[1], Ordering::Relaxed);
    if jscvt_ || address_pac_ || generic_pac_ || rcpc_ || rcpc2_ || sha3_ || dit || sb || frint {
        ilog!(
            kLoad,
            "software ARM64 instructions:%s%s%s%s%s%s%s%s%s",
            if jscvt_ { c" JSCVT" } else { c"" }.as_ptr(),
            if address_pac_ { c" address PAuth" } else { c"" }.as_ptr(),
            if generic_pac_ { c" PACGA" } else { c"" }.as_ptr(),
            if rcpc_ { c" RCpc" } else { c"" }.as_ptr(),
            if rcpc2_ { c" RCpc2" } else { c"" }.as_ptr(),
            if sha3_ { c" SHA3" } else { c"" }.as_ptr(),
            if dit { c" DIT" } else { c"" }.as_ptr(),
            if sb { c" SB" } else { c"" }.as_ptr(),
            if frint { c" FRINTTS" } else { c"" }.as_ptr()
        );
    }
}

fn flags() -> (bool, bool, bool, bool) {
    (
        g_jscvt.load(Ordering::Relaxed),
        g_address_pac.load(Ordering::Relaxed),
        g_generic_pac.load(Ordering::Relaxed),
        g_rcpc.load(Ordering::Relaxed),
    )
}

// The host lets a guest read these counters only where its kernel enables them at EL0 (CNTKCTL_EL1), and Android
// leaves the physical counter off: a guest that times its frames reads CNTPCT_EL0 and takes SIGILL. Both counters
// count the same ticks at the same rate, so the physical one answers with the virtual one's reading, and CNTFRQ_EL0
// with the host's rate.
#[cfg(target_arch = "aarch64")]
fn host_counter() -> u64 {
    let v: u64;
    // SAFETY: reads a register EL0 may read.
    unsafe { core::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack)) };
    v
}

#[cfg(target_arch = "aarch64")]
fn host_frequency() -> u64 {
    let f: u64;
    // SAFETY: as host_counter.
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f, options(nomem, nostack)) };
    f
}

// Host unit tests (x86_64) only.
#[cfg(not(target_arch = "aarch64"))]
fn host_counter() -> u64 {
    0
}

#[cfg(not(target_arch = "aarch64"))]
fn host_frequency() -> u64 {
    0
}

/// # Safety
/// `uc` is the ucontext_t of a SIGILL on a guest instruction at uc_mcontext.pc.
pub unsafe fn emulate(uc: *mut ucontext_t) -> bool {
    // SAFETY: the caller's.
    let m = unsafe { &mut (*uc).uc_mcontext };
    // SAFETY: the faulting instruction is mapped (it was fetched).
    let insn = unsafe { (m.pc as *const u32).read_unaligned() };
    // Before the feature flags: a host that has all of JSCVT, PAuth and RCpc still traps these.
    let op = insn & 0xffffffe0;
    if op == 0xd53be000 || // mrs xN, CNTFRQ_EL0
        op == 0xd53be020 || // mrs xN, CNTPCT_EL0
        op == 0xd53be040
    {
        // mrs xN, CNTVCT_EL0
        let rt = insn & 31;
        if rt != 31 {
            m.regs[rt as usize] = if op == 0xd53be000 { host_frequency() } else { host_counter() };
        }
        m.pc += 4;
        return true;
    }
    // A PACGA of the shared cache that is ours to answer and has no stub within reach.
    if pacga::is_udf(insn) && (vm::kSharedRegionBase..vm::kNestingStart).contains(&m.pc) {
        generic_pac(m, (insn >> 10) & 31, (insn >> 5) & 31, insn & 31);
        return true;
    }
    // CPUs with the original RCpc instructions can still lack the unscaled forms.
    if rcpc2::emulate(m, insn) {
        return true;
    }
    if armv8_compat(
        m,
        insn,
        g_dit.load(Ordering::Relaxed),
        g_sb.load(Ordering::Relaxed),
        g_frintts.load(Ordering::Relaxed),
    ) {
        return true;
    }
    let (jscvt_, address_pac_, generic_pac_, rcpc_) = flags();
    if jscvt_ && (insn & 0xfffffc00) == 0x1e7e0000 {
        return jscvt(m, insn);
    }
    if g_sha3.load(Ordering::Relaxed) && (insn & 0xff00_0000) == 0xce00_0000 {
        return sha3(m, insn);
    }
    if generic_pac_ && pacga::is_pacga(insn) {
        generic_pac(m, (insn >> 16) & 31, (insn >> 5) & 31, insn & 31);
        return true;
    }
    if rcpc_ && (insn & 0x3ffffc00) == 0x38bfc000 {
        return ldapr(m, insn);
    }
    address_pac_ && address_pac(m, insn)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_missing_extensions_are_handled() {
        // SAFETY: the saved context is plain integers.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        m.regs[19] = u64::MAX;
        m.sp = 0x1000;
        for op in [0xd51b42b3, 0xd503405f, 0xd503415f, 0xd53b42bf, 0xd50330ff, 0xd53b42b3] {
            let pc = m.pc;
            assert!(!armv8_compat(&mut m, op, false, false, true));
            assert_eq!(m.pc, pc);
            assert!(armv8_compat(&mut m, op, true, true, false));
            assert_eq!(m.pc, pc + 4);
            assert_eq!(m.sp, 0x1000);
            assert_eq!(m.regs[19], if op == 0xd53b42b3 { 0 } else { u64::MAX });
        }
        assert!(!armv8_compat(&mut m, 0xd503425f, true, true, true));
        assert!(!armv8_compat(&mut m, 0x1e68401f, true, true, true)); // no FP context
    }

    #[test]
    fn scalar_rounding_matches_reference_at_limits_and_across_exponents() {
        let mut seed = 277;
        let verify = |raw, double: bool| {
            let value = if double { f64::from_bits(raw) } else { f32::from_bits(raw as u32) as f64 };
            for wide in [false, true] {
                let limit = if wide { 2f64.powi(63) } else { 2f64.powi(31) };
                for (mode, result) in
                    [value.round_ties_even(), value.ceil(), value.floor(), value.trunc()].into_iter().enumerate()
                {
                    let (r, flags) = if (-limit..limit).contains(&result) {
                        (result, u32::from(result != value) << 4)
                    } else {
                        (-limit, 1)
                    };
                    let want = if double { r.to_bits() } else { (r as f32).to_bits() as u64 };
                    assert_eq!(
                        frint_result(raw, double, wide, mode as u32, false),
                        (want, flags),
                        "{value} {wide} {mode}"
                    );
                }
            }
        };
        for v in [
            0f64,
            -0.,
            0.5,
            -0.5,
            1.5,
            -1.5,
            2.5,
            3.5,
            2147483647.5,
            -2147483648.5,
            2f64.powi(63),
            -2f64.powi(63),
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ] {
            verify(v.to_bits(), true);
            verify((v as f32).to_bits() as u64, false);
        }
        for _ in 0..10000 {
            seed = 6364136223846793005u64.wrapping_mul(seed).wrapping_add(1);
            verify(seed, true);
            verify(seed, false);
        }
        assert_eq!(frint_result(1, true, true, 1, true), (0, 1 << 7));
        assert_eq!(frint_result(0x80000001, false, false, 2, true), (0x80000000, 1 << 7));
    }

    #[test]
    fn javascriptcore_scalar_forms_use_the_saved_fp_frame_and_respect_traps() {
        // SAFETY: m is all integer fields and __reserved starts on a 16-byte
        // boundary with room for an entire FPSIMD record.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        let fp = m.__reserved.as_mut_ptr().cast::<fpsimd_context>();
        unsafe {
            (*fp).head = _aarch64_ctx { magic: FPSIMD_MAGIC, size: size_of::<fpsimd_context>() as u32 };
            (*fp).fpcr = 1 << 22;
            (*fp).fpsr = 2;
            (*fp).vregs[0] = 1.75f64.to_bits() as u128;
            (*fp).vregs[31] = u128::MAX;
        }
        assert!(!armv8_compat(&mut m, 0x1e68401f, true, true, false));
        assert!(armv8_compat(&mut m, 0x1e68401f, false, false, true)); // frint32z d31,d0
                                                                       // SAFETY: refresh the pointer to the same record after mutable access to m.
        let fp = unsafe { &mut *fp_context(&mut m) };
        assert_eq!(fp.vregs[31], 1f64.to_bits() as u128);
        assert_eq!(fp.fpsr, 18);
        fp.vregs[1] = ((u64::MAX as u128) << 32) | 1.5f32.to_bits() as u128;
        assert!(armv8_compat(&mut m, 0x1e29c021, false, false, true)); // frint64x s1,s1
                                                                       // SAFETY: same record.
        let fp = unsafe { &mut *fp_context(&mut m) };
        assert_eq!(fp.vregs[1], 2f32.to_bits() as u128);
        fp.vregs[0] = f64::NAN.to_bits() as u128;
        fp.fpcr = 1 << 8;
        assert!(!armv8_compat(&mut m, 0x1e68401f, false, false, true));
        assert_eq!(m.pc, 8);
        // SAFETY: same record, untouched by the invalid operation trap.
        let fp = unsafe { &mut *fp_context(&mut m) };
        assert_eq!((fp.fpsr, fp.vregs[31]), (18, 1f64.to_bits() as u128));
        fp.fpcr = 1;
        assert!(!armv8_compat(&mut m, 0x1e68401f, false, false, true));
    }

    #[test]
    fn jscvt_preserves_exactness_and_wraps_to_32_bits() {
        assert_eq!(jscvt_result(0.0f64.to_bits(), 0), (0, 0, true));
        assert_eq!(jscvt_result((-0.0f64).to_bits(), 0), (0, 0, false));
        assert_eq!(jscvt_result((-1.5f64).to_bits(), 0), (u32::MAX, 1 << 4, false));
        assert_eq!(jscvt_result((-2_147_483_648.0f64).to_bits(), 0), (0x80000000, 0, true));
        assert_eq!(jscvt_result(4_294_967_297.0f64.to_bits(), 0), (1, 1, false));
    }

    #[test]
    fn jscvt_reports_fp_exceptions() {
        assert_eq!(jscvt_result(f64::NAN.to_bits(), 0), (0, 1, false));
        assert_eq!(jscvt_result(1, 0), (0, 1 << 4, false));
        assert_eq!(jscvt_result(1, 1 << 24), (0, 1 << 7, false));
    }

    #[test]
    fn software_pacga_takes_its_operands_from_the_frame() {
        // SAFETY: plain integers.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        (m.regs[1], m.sp, m.pc) = (0x1234, 0x7000, 0x1000);
        generic_pac(&mut m, 31, 1, 2);
        assert_eq!(m.regs[2], pacga::code(0x1234, 0x7000, [0, 0]), "Xm 31 is the stack pointer");
        generic_pac(&mut m, 1, 31, 3);
        assert_eq!(m.regs[3], pacga::code(0, 0x1234, [0, 0]), "Xn 31 is zero");
        let before = m.regs;
        generic_pac(&mut m, 1, 1, 31);
        assert_eq!((m.regs, m.pc), (before, 0x100c));
    }

    #[test]
    fn sha3_emulates_eor3_bcax_rax1_and_xar() {
        // SAFETY: m is plain integer fields with 16-byte aligned __reserved holding fpsimd_context.
        let mut m: mcontext_t = unsafe { core::mem::zeroed() };
        let fp = m.__reserved.as_mut_ptr().cast::<fpsimd_context>();
        let vn: u128 = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210;
        let vm: u128 = 0xf0e1_d2c3_b4a5_9687_1122_3344_5566_7788;
        let va: u128 = 0x0f0f_0f0f_f0f0_f0f0_aaaa_5555_cccc_3333;
        unsafe {
            (*fp).head = _aarch64_ctx { magic: FPSIMD_MAGIC, size: size_of::<fpsimd_context>() as u32 };
            (*fp).vregs[1] = vn;
            (*fp).vregs[2] = vm;
            (*fp).vregs[3] = va;
        }
        // EOR3 v0.16b, v1.16b, v2.16b, v3.16b -> 0xce00_0000 | (rm=2 << 16) | (ra=3 << 10) | (rn=1 << 5) | rd=0
        let eor3 = 0xce00_0000 | (2 << 16) | (3 << 10) | (1 << 5);
        assert!(sha3(&mut m, eor3));
        assert_eq!(m.pc, 4);
        assert_eq!(unsafe { (*fp_context(&mut m)).vregs[0] }, vn ^ vm ^ va);

        // BCAX v4.16b, v1.16b, v2.16b, v3.16b
        let bcax = 0xce20_0000 | (2 << 16) | (3 << 10) | (1 << 5) | 4;
        assert!(sha3(&mut m, bcax));
        assert_eq!(m.pc, 8);
        assert_eq!(unsafe { (*fp_context(&mut m)).vregs[4] }, vn ^ (vm & !va));

        // RAX1 v5.2d, v1.2d, v2.2d
        let rax1 = 0xce60_8c00 | (2 << 16) | (1 << 5) | 5;
        assert!(sha3(&mut m, rax1));
        assert_eq!(m.pc, 12);
        let want_rax_lo = (vn as u64) ^ (vm as u64).rotate_left(1);
        let want_rax_hi = ((vn >> 64) as u64) ^ ((vm >> 64) as u64).rotate_left(1);
        assert_eq!(
            unsafe { (*fp_context(&mut m)).vregs[5] },
            u128::from(want_rax_lo) | (u128::from(want_rax_hi) << 64)
        );

        // XAR v6.2d, v1.2d, v2.2d, #13
        let xar = 0xce80_0000 | (2 << 16) | (13 << 10) | (1 << 5) | 6;
        assert!(sha3(&mut m, xar));
        assert_eq!(m.pc, 16);
        let want_xar_lo = ((vn as u64) ^ (vm as u64)).rotate_right(13);
        let want_xar_hi = (((vn >> 64) as u64) ^ ((vm >> 64) as u64)).rotate_right(13);
        assert_eq!(
            unsafe { (*fp_context(&mut m)).vregs[6] },
            u128::from(want_xar_lo) | (u128::from(want_xar_hi) << 64)
        );

        // Unallocated encoding under 0xce.. is rejected.
        assert!(!sha3(&mut m, 0xce40_0000));
        assert_eq!(m.pc, 16);
    }
}
