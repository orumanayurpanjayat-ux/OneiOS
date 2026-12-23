// SPDX-License-Identifier: GPL-3.0-or-later

//! NECP_CLIENT_ACTION_CLAIM and COPY_PARAMETERS (iDroid #4136).
//! The process-local lock guards descriptors and socket aliases. A descriptor's
//! mapping and the offer table can also be used after fork. Always lock the
//! mapping(s) in address order, then the offers, never the reverse.

use super::*;
use crate::proc;

pub(super) const PARAMETERS_MAX: usize = 2048;
pub(super) const OFFER_BYTES: usize = 72 * 1024;

#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Parameters {
    recipient: u64,
    len: u16,
    offered: bool,
    bytes: [u8; PARAMETERS_MAX],
}

impl Parameters {
    fn read(bytes: &[u8]) -> Self {
        let mut result = Self { recipient: 0, len: bytes.len() as u16, offered: false, bytes: [0; PARAMETERS_MAX] };
        result.bytes[..bytes.len()].copy_from_slice(bytes);
        let mut rest = result.data();
        let mut recipient = 0;
        while let Some(header) = rest.get(..5) {
            let len = u32::from_ne_bytes(header[1..5].try_into().unwrap()) as usize;
            let Some((value, next)) = rest[5..].split_at_checked(len) else { break };
            if header[0] == 210 && len >= 8 {
                // NECP_CLIENT_PARAMETER_DELEGATED_UPID, the same unique ID
                // returned by PROC_PIDUNIQIDENTIFIERINFO in bsd_proc.
                recipient = u64::from_ne_bytes(value[..8].try_into().unwrap());
            }
            rest = next;
        }
        result.recipient = recipient;
        result
    }

    fn data(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }
}

#[repr(C)]
struct Offer {
    creator: i32,
    claimed: bool,
    id: [u8; 16],
    params: Parameters,
}

#[repr(C)]
struct Offers {
    lock: shm::Lock,
    entries: [Offer; 32],
}
const _: () = assert!(size_of::<Offers>() <= OFFER_BYTES);

fn offers<T>(f: impl FnOnce(&mut [Offer]) -> T) -> T {
    let table = proc::shared_slot(c"necp-offers", OFFER_BYTES).cast::<Offers>();
    // SAFETY: init_first reserves the zeroed slot before any fork, and its
    // shared lock protects all accesses to entries, including after fork.
    unsafe {
        let _hold = shm::Hold::new(&(*table).lock);
        f(&mut (*table).entries)
    }
}

fn publish(id: [u8; 16], params: &mut Parameters) -> Result<(), c_int> {
    if params.recipient == 0 || params.recipient == proc::self_pid() as u64 {
        return Ok(());
    }
    if proc::cred_copy().euid != 0 {
        // SAFETY: the current executable is fixed until this process execs.
        let exe = cbuf(unsafe { &*crate::g_exe_path.get() });
        if !crate::trap::entitlement(exe, c"com.apple.private.network.socket-delegate", &mut [0; 8]) {
            return Err(d::EPERM_);
        }
    }
    offers(|slots| {
        // Only scan the process table when the fixed offer table fills.
        let index = slots
            .iter()
            .position(|o| o.creator == 0)
            .or_else(|| slots.iter().position(|o| proc::task_of_pid(o.creator) < 0))
            .ok_or(d::ENOMEM_)?;
        let slot = &mut slots[index];
        *slot = Offer { creator: proc::self_pid(), claimed: false, id, params: *params };
        params.offered = true;
        Ok(())
    })
}

fn client(id: [u8; 16], params: &Parameters) -> NecpClient {
    let (scope, socket_wifi) = necp_policy(params.data());
    // SAFETY: the host pid owns local socket associations, independently of the guest unique ID.
    NecpClient { id, read: false, scope, socket_wifi, pid: unsafe { getpid() } }
}

impl NecpInner {
    // Parameter bytes are separate from the compact client list. Readiness
    // and route changes only scan the latter; mmap faults in actual clients.
    fn push(&mut self, c: NecpClient, params: Parameters) {
        let i = self.nclients.load(Ordering::SeqCst);
        self.client[i] = c;
        self.parameters[i] = params;
        self.noffered += usize::from(params.offered);
        self.nclients.store(i + 1, Ordering::SeqCst);
    }

    pub(super) fn add_client(&mut self, id: [u8; 16], bytes: &[u8]) -> Result<(), c_int> {
        if self.clients().len() == self.client.len() {
            return Err(d::ENOMEM_);
        }
        let mut params = Parameters::read(bytes);
        publish(id, &mut params)?;
        self.push(client(id, &params), params);
        Ok(())
    }

    pub(super) fn parameters_for(&mut self, id: [u8; 16]) -> Option<&[u8]> {
        let id = self.find_mut(id)?.id;
        let index = self.clients().iter().position(|c| c.id == id)?;
        Some(self.parameters[index].data())
    }

    // Remove a client together with every registration. A local transfer
    // moves caller-owned socket aliases with their flows.
    fn take_client(
        &mut self,
        index: usize,
        sockets: &mut Vec<NecpSocketAlias>,
        mut to: Option<(&mut NecpInner, &mut Vec<NecpSocketAlias>)>,
    ) {
        let id = self.client[index].id;
        let mut kept = 0;
        for i in 0..self.nflows {
            let flow = self.flow[i];
            if flow.client != id {
                self.flow[kept] = flow;
                kept += 1;
                continue;
            }
            if let Some((target, aliases)) = &mut to {
                target.flow[target.nflows] = flow;
                target.nflows += 1;
                target.flow_updates |= flow.updated;
                if flow.cookie != 0 {
                    let mut j = 0;
                    while j < sockets.len() {
                        if sockets[j].cookie == flow.cookie {
                            aliases.push(sockets.swap_remove(j));
                        } else {
                            j += 1;
                        }
                    }
                }
            } else if flow.cookie != 0 {
                sockets.retain(|a| a.cookie != flow.cookie);
            }
        }
        self.nflows = kept;
        self.flow_updates = self.flow[..kept].iter().any(|f| f.updated);
        self.noffered -= usize::from(self.parameters[index].offered);
        let last = self.clients().len() - 1;
        self.client[index] = self.client[last];
        self.parameters[index] = self.parameters[last];
        self.nclients.store(last, Ordering::SeqCst);
    }

    pub(super) fn remove_client(&mut self, id: [u8; 16], sockets: &mut Vec<NecpSocketAlias>) -> Result<(), c_int> {
        let i = self.clients().iter().position(|c| c.id == id).ok_or(d::ENOENT_)?;
        if self.parameters[i].offered {
            offers(|slots| {
                if let Some(slot) = slots.iter_mut().find(|o| o.creator != 0 && o.id == id) {
                    slot.creator = 0;
                }
            });
        }
        self.take_client(i, sockets, None);
        Ok(())
    }

    pub(super) fn withdraw_all(&self) {
        if self.noffered == 0 {
            return;
        }
        offers(|slots| {
            let me = proc::self_pid();
            for slot in slots {
                if slot.creator == me && self.clients().iter().any(|c| c.id == slot.id) {
                    slot.creator = 0;
                }
            }
        });
    }

    pub(super) fn withdraw_claimed(&mut self, desc: &mut NecpDescriptor) {
        if self.noffered == 0 {
            return;
        }
        let removed = offers(|slots| {
            let mut removed = false;
            for slot in slots {
                if slot.creator == 0 || !slot.claimed {
                    continue;
                }
                if let Some(i) = self.clients().iter().position(|c| c.id == slot.id) {
                    slot.creator = 0;
                    self.take_client(i, &mut desc.sockets, None);
                    removed = true;
                }
            }
            removed
        });
        if let Some(fd) = desc.fds.first().filter(|_| removed) {
            self.sync(fd.number);
        }
    }
}

// Caller holds G_NECP_LOCK. An inherited descriptor already gives access to
// its own shared state. A different process normally needs the shared offer.
pub(super) unsafe fn claim(fd: c_int, id: [u8; 16]) -> Result<(), c_int> {
    // SAFETY: descriptor pointers and their mappings are live for this entire call.
    unsafe {
        let me = proc::self_pid() as u64;
        let all = necp_list();
        let index = all.iter().position(|d| d.fds.iter().any(|f| f.number == fd)).ok_or(d::EBADF_)?;
        let (before, rest) = all.split_at_mut(index);
        let (dest, after) = rest.split_first_mut().unwrap();
        let target = dest.state.0;
        {
            let _hold = shm::Hold::new(&(*target).lock);
            let state = &mut (*target).inner;
            state.withdraw_claimed(dest);
            if let Some(i) = state.clients().iter().position(|c| c.id == id) {
                return accept_local(state, i, me);
            }
        }
        for source in before.iter_mut().chain(after) {
            let from = source.state.0;
            let _first = shm::Hold::new(&(*from.min(target)).lock);
            let _second = shm::Hold::new(&(*from.max(target)).lock);
            let old = &mut (*from).inner;
            let new = &mut (*target).inner;
            old.withdraw_claimed(source);
            let Some(i) = old.clients().iter().position(|c| c.id == id) else { continue };
            let count = old.flow[..old.nflows].iter().filter(|f| f.client == id).count();
            if new.clients().len() == new.client.len() || count > new.flow.len() - new.nflows {
                return Err(d::ENOMEM_);
            }
            accept_local(old, i, me)?;
            new.push(old.client[i], old.parameters[i]);
            old.take_client(i, &mut source.sockets, Some((new, &mut dest.sockets)));
            if let Some(f) = source.fds.first() {
                old.sync(f.number);
            }
            new.sync(fd);
            return Ok(());
        }
        let _hold = shm::Hold::new(&(*target).lock);
        let state = &mut (*target).inner;
        if state.clients().len() == state.client.len() {
            return Err(d::ENOMEM_);
        }
        let params = offers(|slots| {
            let slot = slots
                .iter_mut()
                .find(|o| {
                    o.creator != 0
                        && !o.claimed
                        && o.id == id
                        && o.params.recipient == me
                        && proc::task_of_pid(o.creator) >= 0
                })
                .ok_or(d::ENOENT_)?;
            slot.claimed = true;
            Ok::<_, c_int>(slot.params)
        })?;
        state.push(client(id, &params), params);
        state.sync(fd);
        Ok(())
    }
}

fn accept_local(state: &mut NecpInner, i: usize, me: u64) -> Result<(), c_int> {
    if state.parameters[i].recipient != me {
        return Err(d::ENOENT_);
    }
    if state.parameters[i].offered {
        offers(|slots| {
            let slot = slots
                .iter_mut()
                .find(|o| {
                    o.creator != 0 && !o.claimed && o.id == state.client[i].id && proc::task_of_pid(o.creator) >= 0
                })
                .ok_or(d::ENOENT_)?;
            slot.creator = 0;
            Ok::<_, c_int>(())
        })?;
        state.parameters[i].offered = false;
        state.noffered -= 1;
    }
    // SAFETY: the local task now owns the client in its socket checks.
    state.client[i].pid = unsafe { getpid() };
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsd_net::tests::with_guest_page;

    fn parameters(recipient: u64) -> Vec<u8> {
        let mut bytes = vec![9, 4, 0, 0, 0, b'e', b'n', b'0', 0, 210, 8, 0, 0, 0];
        bytes.extend_from_slice(&recipient.to_ne_bytes());
        bytes
    }

    fn open() -> c_int {
        let fd = necp_open();
        assert_eq!(fd.err, 0);
        fd.v0 as c_int
    }

    fn finish(fd: c_int) {
        net_fd_closed(fd);
        // SAFETY: test owns this local descriptor.
        assert_eq!(unsafe { close(fd) }, 0);
    }

    fn readable(fd: c_int) -> bool {
        let mut pfd = pollfd { fd, events: POLLIN, revents: 0 };
        // SAFETY: a single readiness snapshot of an open descriptor.
        unsafe { poll(&mut pfd, 1, 0) == 1 && pfd.revents & POLLIN != 0 }
    }

    #[test]
    fn recipient_requires_a_complete_id_and_tlv() {
        let mut valid = parameters(123);
        assert_eq!(Parameters::read(&valid).recipient, 123);
        assert_eq!(Parameters::read(&valid[..valid.len() - 1]).recipient, 0);
        valid[10] = 4;
        assert_eq!(Parameters::read(&valid).recipient, 0);
        valid[10..14].fill(255);
        assert_eq!(Parameters::read(&valid).recipient, 0);
    }

    #[test]
    fn local_claim_preserves_flow_aliases_readiness_and_original_parameters() {
        use std::os::fd::AsRawFd;
        if !proc::tests::isolated_guest_root(
            "bsd_net::delegation::tests::local_claim_preserves_flow_aliases_readiness_and_original_parameters",
        ) {
            return;
        }
        shm::init();
        proc::init_first(99);
        let a = open();
        let b = open();
        // SAFETY: ids, input, output and flow structures have nonoverlapping storage in a guest mapping.
        with_guest_page(|page| unsafe {
            let id = page as u64;
            let input = page.add(128);
            let buf = page.add(4096) as u64;
            let call = |fd: c_int, action, client, addr, len| necp_action(&[fd as u64, action, client, 16, addr, len]);
            let p = parameters(99);
            ptr::copy_nonoverlapping(p.as_ptr(), input, p.len());
            assert_eq!(call(a, 1, id, input as u64, 2049), Sys::fail(d::EINVAL_));
            assert_eq!(call(a, 1, id, input as u64, 0), Sys::fail(d::EINVAL_));
            assert_eq!(call(a, 1, 0, input as u64, 2048), Sys::fail(d::EINVAL_));
            assert_eq!(call(a, 1, id, input as u64, 2048), Sys::ok(0));
            assert_eq!(call(a, 3, id, buf, 2047), Sys::fail(d::EINVAL_));
            assert_eq!(call(a, 3, id, buf, 2048), Sys::ok(2048));
            assert_eq!(call(a, 2, id, 0, 0), Sys::ok(0));
            assert_eq!(call(a, 2, id, 0, 0), Sys::fail(d::ENOENT_));
            assert_eq!(call(a, 1, id, input as u64, 9), Sys::ok(0));
            assert_eq!(call(b, 19, id, 0, 0), Sys::fail(d::ENOENT_));
            assert_eq!(call(a, 2, id, 0, 0), Sys::ok(0));
            assert_eq!(call(a, 1, id, input as u64, p.len() as u64), Sys::ok(0));
            ptr::write_bytes(input, 0xff, p.len());
            assert!(readable(a));
            assert_eq!(call(a, 3, id, buf, p.len() as u64), Sys::ok(p.len() as u64));
            assert_eq!(core::slice::from_raw_parts(buf as *const u8, p.len()), p);
            assert!(readable(a));
            assert_eq!(call(b, 19, 0, 0, 0), Sys::fail(d::EINVAL_));
            assert_eq!(necp_action(&[b as u64, 19, id, 8, 0, 0]), Sys::fail(d::EINVAL_));
            assert_eq!(call(b, 3, id, buf, 512), Sys::fail(d::ENOENT_));
            assert!(call(a, 4, id, buf, 512).v0 > 0);
            assert!(!readable(a));
            assert_eq!(call(a, 17, id, buf, 36), Sys::ok(0));
            let flow = buf + 16;
            let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let fd = udp.as_raw_fd();
            assert_eq!(
                socket_option(fd, &[fd as u64, 0xffff, DARWIN_SO_NECP_CLIENTUUID as u64, flow, 16], false),
                Sys::ok(0)
            );
            assert_eq!(call(b, 19, id, 0, 0), Sys::ok(0));
            assert_eq!(call(b, 19, id, 0, 0), Sys::ok(0));
            assert_eq!(call(a, 3, id, buf, 512), Sys::fail(d::ENOENT_));
            assert!(!readable(b));
            assert_eq!(call(b, 3, flow, buf + 128, 512), Sys::ok(p.len() as u64));
            finish(a);
            let opt_len = page.add(96).cast::<u32>();
            opt_len.write(16);
            assert_eq!(
                socket_option(
                    fd,
                    &[fd as u64, 0xffff, DARWIN_SO_NECP_CLIENTUUID as u64, buf + 128, opt_len as u64],
                    true
                ),
                Sys::ok(0)
            );
            assert_eq!((flow as *const [u8; 16]).read(), ((buf + 128) as *const [u8; 16]).read());
            assert_eq!(call(b, 2, id, 0, 0), Sys::ok(0));
            net_fd_closed(fd);
            finish(b);
        });
    }

    #[test]
    fn foreign_offers_require_permission_and_do_not_leak_slots() {
        if !proc::tests::isolated_guest_root(
            "bsd_net::delegation::tests::foreign_offers_require_permission_and_do_not_leak_slots",
        ) {
            return;
        }
        shm::init();
        proc::init_first(100);
        let fd = open();
        // SAFETY: distinct client IDs and parameter buffers in a private guest page.
        with_guest_page(|page| unsafe {
            let input = page.add(2048);
            let p = parameters(101);
            ptr::copy_nonoverlapping(p.as_ptr(), input, p.len());
            let add = |index: usize| {
                necp_action(&[fd as u64, 1, page.add(16 * index) as u64, 16, input as u64, p.len() as u64])
            };
            assert_eq!(proc::assume_identity(501, 501), 0);
            assert_eq!(add(0), Sys::fail(d::EPERM_));
            assert!(!readable(fd));
            assert_eq!(proc::assume_identity(proc::kAuthIdNone, 0), 0);
            for index in 0..32 {
                assert_eq!(add(index), Sys::ok(0));
            }
            assert_eq!(add(32), Sys::fail(d::ENOMEM_));
            assert_eq!(necp_action(&[fd as u64, 2, page as u64, 16, 0, 0]), Sys::ok(0));
            assert_eq!(add(32), Sys::ok(0));
            // Simulate an unclaimed offer left behind by a process the guest reaped.
            offers(|slots| slots[0].creator = 999);
            assert_eq!(add(33), Sys::ok(0));
            finish(fd);
            offers(|slots| assert!(slots.iter().all(|slot| slot.creator == 0)));
        });
    }

    #[test]
    fn cross_process_claim_is_single_use_and_expires_on_close() {
        if !proc::tests::isolated_guest_root(
            "bsd_net::delegation::tests::cross_process_claim_is_single_use_and_expires_on_close",
        ) {
            return;
        }
        shm::init();
        crate::ipc::init(100);
        proc::init_first(100);
        crate::memobj::init();
        crate::iosurface::init();
        let creator = open();
        let closing = open();
        let shared = open();
        assert_eq!(necp_clofork(shared, 0), 0);
        // SAFETY: private guest storage is copied at fork. Each side has its own
        // guest descriptor table, while offers and the inherited descriptor are shared.
        with_guest_page(|page| unsafe {
            let id = page as u64;
            let input = page.add(128);
            let buf = page.add(4096) as u64;
            let call = |fd: c_int, action, client, addr, len| necp_action(&[fd as u64, action, client, 16, addr, len]);
            let p = parameters(101);
            ptr::copy_nonoverlapping(p.as_ptr(), input, p.len());
            let make = |fd, client| call(fd, 1, client, input as u64, p.len() as u64);
            assert_eq!(make(creator, id), Sys::ok(0));
            assert_eq!(make(closing, id + 16), Sys::ok(0));
            finish(closing);
            assert_eq!(make(creator, id + 32), Sys::ok(0));
            assert_eq!(call(creator, 2, id + 32, 0, 0), Sys::ok(0));
            assert_eq!(make(shared, id + 48), Sys::ok(0));
            assert_eq!(call(creator, 19, id, 0, 0), Sys::fail(d::ENOENT_));
            assert!(readable(creator));
            let child = proc::fork();
            assert_eq!(child.err, 0);
            if child.v1 == 1 {
                let ok = std::panic::catch_unwind(|| {
                    assert_eq!(proc::self_pid(), 101);
                    let dest = open();
                    assert_eq!(call(dest, 19, id + 16, 0, 0), Sys::fail(d::ENOENT_));
                    assert_eq!(call(dest, 19, id + 32, 0, 0), Sys::fail(d::ENOENT_));
                    assert_eq!(call(dest, 19, id, 0, 0), Sys::ok(0));
                    assert_eq!(call(dest, 19, id, 0, 0), Sys::ok(0));
                    assert!(readable(dest));
                    assert_eq!(call(dest, 3, id, buf, 512), Sys::ok(p.len() as u64));
                    assert_eq!(core::slice::from_raw_parts(buf as *const u8, p.len()), p);
                    assert!(call(dest, 16, id, buf, 512).v0 > 0);
                    assert!(!readable(dest));
                    assert_eq!(call(dest, 2, id, 0, 0), Sys::ok(0));
                    assert_eq!(call(dest, 19, id, 0, 0), Sys::fail(d::ENOENT_));
                    assert_eq!(call(dest, 19, id + 48, 0, 0), Sys::ok(0));
                    assert_eq!(call(shared, 3, id + 48, buf, 512), Sys::fail(d::ENOENT_));
                    assert_eq!(call(dest, 2, id + 48, 0, 0), Sys::ok(0));
                    assert_eq!(call(dest, 19, id + 48, 0, 0), Sys::fail(d::ENOENT_));
                    finish(dest);
                    finish(shared);
                });
                _exit(i32::from(ok.is_err()));
            }
            let pid = proc::host_pid_of(child.v0 as i32);
            assert!(pid > 0);
            let mut status = 0;
            assert_eq!(waitpid(pid, &mut status, 0), pid);
            assert_eq!(status, 0);
            necp_route_tick();
            assert!(!readable(creator));
            assert_eq!(call(creator, 3, id, buf, 512), Sys::fail(d::ENOENT_));
            assert_eq!(call(creator, 2, id, 0, 0), Sys::fail(d::ENOENT_));
            finish(creator);
            finish(shared);
        });
    }
}
