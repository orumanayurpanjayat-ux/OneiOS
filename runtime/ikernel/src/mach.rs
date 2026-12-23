// SPDX-License-Identifier: GPL-3.0-or-later

//! kernel/mach.cpp (G3): the Mach traps (`trap::mach`) and namespace idroid::mach.
//!
//! Mach traps. P1: one process; port names are handed out but messages are not routed
//! yet (P2 brings the shared port space and real IPC).

use core::ffi::c_int;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::gen::*;
use crate::mig::Kobj;
use crate::trap::{mach_name, Ctx};
use crate::{commpage, ipc, proc, vm};

const KERN_SUCCESS: u64 = 0;
const KERN_INVALID_ARGUMENT: u64 = 4;
const KERN_FAILURE: u64 = 5;
const KERN_ABORTED: u64 = 14;
const KERN_NOT_SUPPORTED: u64 = 46;

fn wait_until(
    deadline: u64,
    mut ticks: impl FnMut() -> u64,
    mut block: impl FnMut(&libc::timespec) -> Result<(), c_int>,
) -> u64 {
    // Linux relative sleeps and the ARM guest counter can advance at
    // slightly different rates. Recheck after each successful block.
    loop {
        let now = ticks();
        if now >= deadline {
            return KERN_SUCCESS;
        }
        let ts = commpage::tick_time(deadline - now, true);
        if let Err(error) = block(&ts) {
            return if error == libc::EINTR { KERN_ABORTED } else { KERN_FAILURE };
        }
    }
}

/// namespace idroid::mach: thread ports and reply ports are allocated by the IPC layer.
pub fn new_port_name() -> u32 {
    ipc::port_allocate(1)
}

fn put<T: Copy>(addr: u64, v: T) {
    // SAFETY: a guest address the trap's caller handed in, as the C++ memcpy writes it.
    unsafe { core::ptr::write_unaligned(addr as *mut T, v) }
}
fn get<T: Copy>(addr: u64) -> T {
    // SAFETY: a guest address the trap's caller handed in, as the C++ memcpy reads it.
    unsafe { core::ptr::read_unaligned(addr as *const T) }
}

fn host_prot(p: u64) -> c_int {
    (p & 7) as c_int
}

fn vm_allocate(addr_ptr: u64, size: u64, flags: u64, mask: u64, prot: c_int) -> u64 {
    let mut addr: u64 = get(addr_ptr);
    let kr = vm::map_anon(&mut addr, size, mask, flags as u32, prot);
    if kr == 0 {
        put::<u64>(addr_ptr, addr);
    }
    kr as u64
}

fn iokit_user_client_trap(a: &[u64]) -> u64 {
    crate::iokit::user_client_trap(a)
}

fn mach_msg2(c: &mut Ctx, a: &[u64]) -> u64 {
    let options = a[1];
    let mut m = ipc::MsgArgs::default();
    let mut aux_rcv: u64 = 0;
    if options & 0x100000000 != 0 {
        // MACH64_MSG_VECTOR: a[0] -> mach_msg_vector_t[] {data, rcv_addr, send_size, rcv_size};
        // [0] is the message, [1] auxiliary data (none is ever produced here).
        let nsend = (a[2] >> 32) as u32;
        let nrcv = a[6] as u32;
        let n = if nsend > nrcv { nsend } else { nrcv };
        let v0: [u64; 3] = get(a[0]);
        m.buf = v0[0];
        m.send_size = v0[2] as u32;
        m.rcv_size = (v0[2] >> 32) as u32;
        if n > 1 {
            let v1: [u64; 3] = get(a[0] + 24);
            aux_rcv = if v1[1] != 0 { v1[1] } else { v1[0] };
            if ((v1[2] >> 32) as u32) < 8 {
                aux_rcv = 0;
            }
        }
        if v0[1] != 0 {
            // A separate receive address: send from data, receive there.
            m.options = options & !2u64;
            m.bits = a[2] as u32;
            m.remote = a[3] as u32;
            m.local = (a[3] >> 32) as u32;
            m.voucher = a[4] as u32;
            m.id = (a[4] >> 32) as u32;
            m.timeout_ms = a[7];
            if options & 1 != 0 {
                let r = ipc::mach_msg(c, &m);
                if r != 0 {
                    return r;
                }
            }
            m.options = options & !1u64;
            m.buf = v0[1];
            m.rcv_name = (a[5] >> 32) as u32;
            m.aux = aux_rcv;
            return if options & 2 != 0 { ipc::mach_msg(c, &m) } else { 0 };
        }
    } else {
        m.buf = a[0];
        m.send_size = (a[2] >> 32) as u32;
        m.rcv_size = a[6] as u32;
    }
    m.options = options;
    m.bits = a[2] as u32;
    m.remote = a[3] as u32;
    m.local = (a[3] >> 32) as u32;
    m.voucher = a[4] as u32;
    m.id = (a[4] >> 32) as u32;
    m.rcv_name = (a[5] >> 32) as u32;
    m.timeout_ms = a[7];
    m.aux = aux_rcv;
    ipc::mach_msg(c, &m)
}

static next_activity_id: AtomicU64 = AtomicU64::new(1);

/// trap::mach: a Mach trap's kern_return_t. `a` is the trap's arguments (9 words).
pub fn mach(c: &mut Ctx, n: c_int, a: &[u64]) -> u64 {
    match n {
        M_task_self_trap => ipc::kTaskName as u64,
        M_host_self_trap => ipc::kHostName as u64,
        M_thread_self_trap => {
            let th = c.th;
            if th.is_null() {
                return 0;
            }
            // SAFETY: c.th is the calling thread's host block for the whole call.
            let th = unsafe { &*th };
            // XNU's thread_self_trap copies out a new send right on every call; callers balance
            // it with mach_port_deallocate(mach_task_self(), port).
            let old = th.thread_port();
            let port = old.copy_send();
            if port != old {
                th.set_thread_port(port);
            }
            port.name as u64
        }
        M_mach_reply_port => ipc::port_allocate(1) as u64,
        M_thread_get_special_reply_port => {
            // XNU binds a new port each call (the old one stays the caller's to destroy):
            // libdispatch asks again after destroying it when a sync wait fails.
            let n = ipc::port_allocate(1);
            if !c.th.is_null() {
                // SAFETY: c.th is the calling thread's host block.
                unsafe { (*c.th).reply_port = n };
            }
            n as u64
        }
        M__kernelrpc_mach_port_allocate_trap => {
            match ipc::try_port_allocate(a[1] as u32) {
                Ok(n) => put::<u32>(a[2], n),
                Err(kr) => return kr as u64,
            }
            KERN_SUCCESS
        }
        M__kernelrpc_mach_port_construct_trap => {
            // (task, options*, context, name*)
            match ipc::port_construct(a[1], a[2]) {
                Ok(n) => put::<u32>(a[3], n),
                Err(kr) => return kr as u64,
            }
            KERN_SUCCESS
        }
        M__kernelrpc_mach_port_destruct_trap => {
            // (task, name, srdelta, guard)
            ipc::port_destruct(a[1] as u32, a[2] as i32, a[3]) as u64
        }
        M__kernelrpc_mach_port_deallocate_trap => ipc::port_deallocate(a[1] as u32) as u64,
        M__kernelrpc_mach_port_mod_refs_trap => {
            // (task, name, right, delta)
            ipc::port_mod_refs(a[1] as u32, a[2] as u32, a[3] as i32) as u64
        }
        M__kernelrpc_mach_port_insert_right_trap => {
            // (task, name, poly, disposition)
            ipc::port_insert_right(a[1] as u32, a[2] as u32, a[3] as u32) as u64
        }
        M__kernelrpc_mach_port_move_member_trap => ipc::port_move_member(a[1] as u32, a[2] as u32) as u64,
        M__kernelrpc_mach_port_insert_member_trap => ipc::port_insert_member(a[1] as u32, a[2] as u32) as u64,
        M__kernelrpc_mach_port_extract_member_trap => ipc::port_extract_member(a[1] as u32, a[2] as u32) as u64,
        M__kernelrpc_mach_port_guard_trap => {
            // (task, name, guard, strict): the guard is the context
            ipc::port_set_context(a[1] as u32, a[2]) as u64
        }
        M__kernelrpc_mach_port_unguard_trap => {
            // (task, name, guard)
            ipc::port_set_context(a[1] as u32, 0) as u64
        }
        M__kernelrpc_mach_port_request_notification_trap => {
            // (task, name, msgid, sync, notify, notifyPoly, previous*)
            let mut prev: u32 = 0;
            let kr = ipc::port_request_notification(
                a[1] as u32,
                a[2] as i32,
                a[3] as u32,
                a[4] as u32,
                a[5] as u32,
                &mut prev,
            ) as u64;
            if a[6] != 0 {
                put::<u32>(a[6], prev);
            }
            kr
        }
        M__kernelrpc_mach_port_type_trap => {
            let mut t: u32 = 0;
            let kr = ipc::port_type(a[1] as u32, &mut t) as u64;
            if kr == 0 {
                put::<u32>(a[2], t);
            }
            kr
        }
        M__kernelrpc_mach_port_get_attributes_trap => {
            // (task, name, flavor, info, count*)
            ipc::port_get_attributes(a[1] as u32, a[2] as i32, a[3], a[4]) as u64
        }
        M_mk_timer_create_trap => ipc::mk_timer_create() as u64,
        M_mk_timer_destroy_trap => ipc::mk_timer_destroy(a[0] as u32) as u64,
        M_mk_timer_arm_trap => ipc::mk_timer_arm(a[0] as u32, a[1]) as u64,
        M_mk_timer_arm_leeway_trap => {
            // (name, flags, deadline, leeway)
            ipc::mk_timer_arm(a[0] as u32, a[2]) as u64
        }
        M_mk_timer_cancel_trap => {
            let mut t: u64 = 0;
            let kr = ipc::mk_timer_cancel(a[0] as u32, &mut t) as u64;
            if a[1] != 0 {
                put::<u64>(a[1], t);
            }
            kr
        }

        M__kernelrpc_mach_vm_allocate_trap => vm_allocate(a[1], a[2], a[3], 0, libc::PROT_READ | libc::PROT_WRITE),
        M__kernelrpc_mach_vm_map_trap => {
            // (target, address*, size, mask, flags, cur_protection)
            vm_allocate(a[1], a[2], a[4], a[3], host_prot(a[5]))
        }
        M__kernelrpc_mach_vm_deallocate_trap => vm::deallocate(a[1], a[2]) as u64,
        M__kernelrpc_mach_vm_protect_trap => {
            if a[3] != 0 {
                return KERN_SUCCESS; // set_maximum: no maximum protections kept
            }
            vm::protect(a[1], a[2], host_prot(a[4])) as u64
        }
        M__kernelrpc_mach_vm_purgable_control_trap => {
            if a[3] != 0 {
                put::<i32>(a[3], 0);
            }
            KERN_SUCCESS
        }

        M_mach_msg2_trap => mach_msg2(c, a),
        M_mach_msg_trap | M_mach_msg_overwrite_trap => {
            // mach_msg(msg, option, send_size, rcv_size, rcv_name, timeout, notify)
            // A receive-only call never reads its destination as a header.
            let header = if a[1] & 1 != 0 { get::<[u32; 6]>(a[0]) } else { [0; 6] };
            let m = ipc::MsgArgs {
                options: a[1] as u32 as u64,
                bits: header[0],
                send_size: a[2] as u32,
                remote: header[2],
                local: header[3],
                voucher: header[4],
                id: header[5],
                buf: a[0],
                rcv_size: a[3] as u32,
                rcv_name: a[4] as u32,
                timeout_ms: a[5] as u32 as u64,
                aux: 0,
            };
            ipc::mach_msg(c, &m)
        }

        M_mach_timebase_info_trap => {
            let tb: [u32; 2] = [commpage::kTimebaseNumer as u32, commpage::kTimebaseDenom as u32];
            put::<[u32; 2]>(a[0], tb);
            KERN_SUCCESS
        }
        M_mach_wait_until_trap => wait_until(a[0], commpage::absolute_time, |ts| {
            // SAFETY: the interval is live for the call and we don't request the remainder.
            if unsafe { libc::nanosleep(ts, core::ptr::null_mut()) } == 0 {
                Ok(())
            } else {
                Err(crate::sys::errno())
            }
        }),
        M_semaphore_signal_trap => ipc::semaphore_signal(a[0] as u32, false),
        M_semaphore_signal_all_trap => ipc::semaphore_signal(a[0] as u32, true),
        M_semaphore_wait_trap => ipc::semaphore_wait(a[0] as u32, -1),
        M_semaphore_wait_signal_trap => ipc::semaphore_wait_signal(a[0] as u32, a[1] as u32, -1),
        M_semaphore_timedwait_trap | M_semaphore_timedwait_signal_trap => {
            let signal = n == M_semaphore_timedwait_signal_trap;
            let time = if signal { 2 } else { 1 };
            let ns = a[time + 1] as u32;
            if ns >= 1_000_000_000 {
                return 18; // KERN_INVALID_VALUE takes precedence over either port error.
            }
            let timeout = i64::from(a[time] as u32) * 1_000_000_000 + i64::from(ns);
            if signal {
                ipc::semaphore_wait_signal(a[0] as u32, a[1] as u32, timeout)
            } else {
                ipc::semaphore_wait(a[0] as u32, timeout)
            }
        }
        M_swtch_pri | M_swtch | M_thread_switch => {
            // SAFETY: sched_yield has no precondition.
            unsafe { libc::sched_yield() };
            KERN_SUCCESS
        }
        M_pid_for_task => {
            // (task, int* pid)
            let mut t: u64 = 0;
            if a[0] as u32 == ipc::kTaskName {
                put::<i32>(a[1], proc::self_pid());
                return KERN_SUCCESS;
            }
            if ipc::kobject_of(a[0] as u32, Some(&mut t)) != Kobj::kTask {
                return KERN_FAILURE;
            }
            let pid = ipc::pid_of_task(t as c_int);
            if pid < 0 {
                return KERN_FAILURE;
            }
            put::<i32>(a[1], pid);
            KERN_SUCCESS
        }
        M_task_for_pid | M_task_name_for_pid => {
            // (target_tport, pid, mach_port_name_t* t): launchd watches its jobs through these
            let pid = a[1] as i32;
            let t = proc::task_of_pid(pid);
            let name = if t >= 0 { ipc::task_port_name(t, -1) } else { 0 };
            put::<u32>(a[2], name);
            if name != 0 {
                KERN_SUCCESS
            } else {
                KERN_FAILURE
            }
        }
        M_mach_generate_activity_id => {
            put::<u64>(a[2], next_activity_id.fetch_add(if a[1] != 0 { a[1] } else { 1 }, Ordering::SeqCst));
            KERN_SUCCESS
        }
        M_host_create_mach_voucher_trap => host_create_mach_voucher(a),
        M_task_dyld_process_info_notify_get_trap => {
            if a[1] != 0 {
                put::<u32>(a[1], 0);
            }
            KERN_SUCCESS
        }
        M_macx_triggers => KERN_SUCCESS,
        M_iokit_user_client_trap => iokit_user_client_trap(a),
        _ => {
            ilog!(kMissing, "mach %s (%d)", mach_name(n).as_ptr(), n);
            KERN_NOT_SUPPORTED
        }
    }
}

/// The M_host_create_mach_voucher_trap case of mach() (a function here only to keep the match readable).
fn host_create_mach_voucher(a: &[u64]) -> u64 {
    // host_create_mach_voucher(host, recipes, size, voucher*). Of a voucher's attributes
    // this kernel keeps one, the bank attribute's persona: how a thread acts as another
    // persona (libdispatch asks the adopted voucher for it). A voucher without a bank
    // attribute is the null voucher, which every client takes for "nothing to carry".
    // Vouchers do not travel in messages here (msgh_voucher_port is not carried).
    // Recipes: {u32 key, command, previous_voucher, content_size; content}.
    const kKeyAll: u32 = !0u32;
    const kKeyBank: u32 = 3;
    const kCopy: u32 = 1;
    const kRemove: u32 = 2;
    const kSendPreprocess: u32 = 5;
    const kRedeem: u32 = 10;
    const kBankCreate: u32 = 610;
    const kModifyPersona: u32 = 611;
    let mut persona: u32 = 0;
    let mut have = false;
    if a[2] > 5120 {
        return KERN_INVALID_ARGUMENT;
    }
    let mut off: u64 = 0;
    while off + 16 <= a[2] {
        let r: [u32; 4] = get(a[1] + off);
        if r[3] as u64 > a[2] - off - 16 {
            return KERN_INVALID_ARGUMENT;
        }
        let bank = r[0] == kKeyBank;
        if (r[0] == kKeyAll && r[1] == kCopy) || (bank && (r[1] == kCopy || r[1] == kRedeem)) {
            let mut data: u64 = 0;
            if r[2] != 0 && ipc::kobject_of(r[2], Some(&mut data)) == Kobj::kVoucher {
                persona = data as u32;
                have = true;
            } else if bank && r[1] == kRedeem {
                return 0x14; // KERN_INVALID_CAPABILITY: nothing to redeem
            }
        } else if bank && r[1] == kBankCreate {
            // The calling task's own bank attribute: its persona (mach_voucher_persona_self;
            // libdispatch's task voucher).
            persona = proc::persona_of_pid(proc::self_pid());
            have = true;
        } else if bank && r[1] == kSendPreprocess {
            // (made ready to travel in a message: the same attribute)
        } else if bank && r[1] == kModifyPersona && r[3] >= 4 {
            // struct persona_modify_info { persona_id; unique_pid }. (XNU asks for the
            // persona-management entitlement; entitlements are not enforced here.)
            persona = get::<u32>(a[1] + off + 16);
            have = true;
        } else if (bank || r[0] == kKeyAll) && r[1] == kRemove {
            have = false;
        } else if bank {
            ilog!(
                kMissing,
                "voucher recipe: bank command %u (previous %#x, %u bytes) not understood",
                r[1],
                r[2],
                r[3]
            );
        }
        off += 16 + r[3] as u64;
    }
    put::<u32>(a[3], if have { ipc::kobject_port(Kobj::kVoucher, persona as u64) } else { 0 });
    KERN_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msg2_vector_only_writes_aux_after_a_successful_receive() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        ipc::init(1);
        crate::proc::init_first(1);
        let mut c = Ctx { uc: std::ptr::null_mut(), th: std::ptr::null_mut() };
        let port = ipc::port_allocate(1);
        let mut recv = [0u8; 64];
        let send = [0u8; 24];
        let mut aux = [0xa5u8; 16];
        let vec = [send.as_ptr() as u64, recv.as_mut_ptr() as u64, 64 << 32 | 24, 0, aux.as_mut_ptr() as u64, 16 << 32];
        let mut args =
            [vec.as_ptr() as u64, 0x100000000 | 2 | 0x100, 2 << 32 | 20, port as u64, 0, (port as u64) << 32, 2, 0];
        assert_eq!(mach_msg2(&mut c, &args), ipc::MACH_RCV_TIMED_OUT as u64);
        assert_eq!(aux, [0xa5; 16]);
        args[1] = 0x100000000 | 1;
        assert_eq!(mach_msg2(&mut c, &args), 0);
        assert_eq!(aux, [0xa5; 16]);
        args[1] = 0x100000000 | 2 | 0x100;
        assert_eq!(mach_msg2(&mut c, &args), 0);
        assert_eq!(&aux[..8], &[0; 8]);
        assert_eq!(&aux[8..], &[0xa5; 8]);
        assert_eq!(ipc::kernel_send(port, 20, &[0; 24], 0), 0);
        assert_eq!(mach(&mut c, M_mach_msg_trap, &[1, 2, 0, 64, port as u64, 0, 0]), ipc::MACH_RCV_INVALID_DATA as u64);
    }

    #[test]
    fn semaphore_handoff_validates_both_rights_and_timespec_before_mutating_counts() {
        let _guard = crate::shm::TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::shm::init();
        ipc::init(1);
        let sem = ipc::semaphore_create(0);
        let other = ipc::semaphore_create(0);
        let mut c = Ctx { th: std::ptr::null_mut(), uc: std::ptr::null_mut() };
        let mut call = |n, w: u32, s: u32, ns: u32| mach(&mut c, n, &[w.into(), s.into(), 0, ns.into()]);
        let timed = M_semaphore_timedwait_signal_trap;
        assert_eq!(call(M_semaphore_wait_signal_trap, ipc::kTaskName, other, 0), 20);
        assert_eq!(ipc::semaphore_wait(other, 0), 49);
        assert_eq!(call(timed, sem, ipc::kTaskName, 0), 20);
        assert_eq!(call(timed, ipc::kTaskName, 0, 0), 15);
        assert_eq!(call(timed, sem, other, 0), 49);
        assert_eq!(ipc::semaphore_wait(other, 0), 0);
        assert_eq!(call(timed, sem, sem, 0), 49);
        assert_eq!(ipc::semaphore_wait(sem, 0), 0);
        assert_eq!(call(M_semaphore_wait_signal_trap, sem, sem, 0), 0);
        assert_eq!(ipc::semaphore_signal(sem, false), 0);
        assert_eq!(call(timed, sem, other, 1_000_000_000), 18);
        assert_eq!(call(timed, ipc::kTaskName, 0, u32::MAX), 18);
        assert_eq!(mach(&mut c, M_semaphore_timedwait_trap, &[sem.into(), 0, 1_000_000_000]), 18);
        assert_eq!(ipc::semaphore_wait(sem, 0), 0);
        assert_eq!(ipc::semaphore_wait(other, 0), 49);
    }

    #[test]
    fn mach_deadline_uses_remaining_counter_ticks_after_an_early_host_wake() {
        let mut reads = [100, 109, 110].into_iter();
        let mut intervals = Vec::new();
        let result = wait_until(
            110,
            || reads.next().unwrap(),
            |t| {
                intervals.push((t.tv_sec, t.tv_nsec));
                Ok(())
            },
        );
        assert_eq!(result, KERN_SUCCESS);
        assert_eq!(intervals, [(0, 417), (0, 42)]);
        assert_eq!(reads.next(), None);
    }

    #[test]
    fn mach_deadline_preserves_interrupts_and_skips_elapsed_deadlines() {
        for (error, result) in [(libc::EINTR, KERN_ABORTED), (libc::EINVAL, KERN_FAILURE)] {
            let mut reads = [100].into_iter();
            assert_eq!(wait_until(110, || reads.next().unwrap(), |_| Err(error)), result);
        }
        assert_eq!(wait_until(100, || 100, |_| panic!("no wait due")), KERN_SUCCESS);
        assert_eq!(wait_until(100, || 101, |_| panic!("no wait due")), KERN_SUCCESS);
    }
}
