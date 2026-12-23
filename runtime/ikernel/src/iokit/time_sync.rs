// SPDX-License-Identifier: GPL-3.0-or-later
//! Local TimeSync clock services for iPhone. Both nanosecond timelines are
//! derived from the same Mach counter. No network oscillator is implied.

use super::{
    chain, conforms, kIOReturnBadArgument, kIOReturnUnsupported, kvs, make_num, vstr, Node, Reader, ReplySpec, T,
};
use crate::commpage::{kTimebaseDenom as DENOM, kTimebaseNumer as NUMER};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const CLIENT_TYPE: u32 = 42;
const SYNC_TYPE: u32 = 24;
const MANAGER: &[u8] = b"IOTimeSyncClockManager";
const CLOCK: &[u8] = b"IOTimeSyncService";
const LOCAL: &[u8] = b"OneiOSMachClock";
const TRANSLATION: &[u8] = b"OneiOSMachTranslationClock";
const LOCAL_MANAGER: &[u8] = b"OneiOSMachClockManager";
const DAEMON: &[u8] = b"IOTimeSyncDaemonService";
const BROKER: &[u8] = b"OneiOSLocalClockBroker";
const GPTP: &[u8] = b"IOTimeSyncgPTPManager";
const PORT_MANAGER: &[u8] = b"OneiOSLocalPortManager";
const MAX_BATCH: usize = 12;

pub(super) fn local(node: &Node) -> bool {
    matches!(
        (node.cls.as_slice(), node.name.as_slice()),
        (MANAGER, LOCAL_MANAGER) | (CLOCK, LOCAL | TRANSLATION) | (DAEMON, BROKER) | (GPTP, PORT_MANAGER)
    )
}

pub(super) fn supports(node: &Node, kind: u32) -> bool {
    kind == CLIENT_TYPE || (kind == SYNC_TYPE && node.cls == CLOCK)
}

// Both local clocks follow the same physical counter. A nonzero CoreAudio
// domain shared by those two devices is stable across processes.
const AUDIO_DOMAIN: u64 = u32::from_be_bytes(*b"1iOS") as u64;

pub(super) fn publish(nodes: &mut Vec<Node>) {
    if nodes.iter().any(|n| [MANAGER, CLOCK, DAEMON, GPTP].iter().any(|class| conforms(n, class))) {
        return;
    }
    let Some(parent) = nodes.iter().position(|n| n.cls == b"IOResources") else { return };
    let top = nodes.iter().map(|n| n.id).max().unwrap_or_default();
    // 24B156 TSDClockManager gets the base clock ID from selector 0 and
    // matches the translation service at base + 1. Reserve both together.
    if top >= u64::MAX - 5 {
        return;
    }
    let manager = nodes.len();
    for (index, (cls, name, provider, parent)) in [
        (MANAGER, LOCAL_MANAGER, b"IOResources".as_slice(), parent),
        (CLOCK, LOCAL, MANAGER, manager),
        (CLOCK, TRANSLATION, MANAGER, manager),
        (DAEMON, BROKER, b"IOResources", parent),
        (GPTP, PORT_MANAGER, MANAGER, manager),
    ]
    .into_iter()
    .enumerate()
    {
        let id = top + index as u64 + 1;
        let mut n = Node {
            name: name.to_vec(),
            cls: cls.to_vec(),
            id,
            planes: 1,
            parent: parent as i32,
            chain: chain(&[cls, b"IOService", b"IORegistryEntry", b"OSObject"]),
            ..Node::default()
        };
        n.props.t = T::kDict;
        n.props.dict = kvs(vec![(b"IOClass", vstr(cls)), (b"IOProviderClass", vstr(provider))]);
        if cls == DAEMON {
            // clocksyncd can use full registry IDs directly instead of translating
            // them through legacy IOTimeSyncDaemonServiceUniqueID properties.
            n.props.dict.push((b"IOTimeSyncDaemonClientEntryIDMatching".to_vec(), make_num(1, 32)));
        } else if cls == GPTP {
            // The manager exists for discovery. There is no external domain or port.
            n.props.dict.push((b"SystemDomainIdentifier".to_vec(), make_num(0, 64)));
        } else {
            n.props.dict.push((b"ClockIdentifier".to_vec(), make_num(if index == 0 { id + 1 } else { id }, 64)));
        }
        if cls == CLOCK {
            n.props.dict.push((b"ClockName".to_vec(), vstr(name)));
        } else if cls == MANAGER {
            n.props.dict.push((b"TimeSyncTimeCoreAudioClockDomain".to_vec(), make_num(AUDIO_DOMAIN, 32)));
        }
        let at = nodes.len() as i32;
        nodes[parent].children.push(at);
        nodes.push(n);
    }
}

// Use an integer transform over the whole uptime. Periodic re-anchoring or a
// cached floating-point ratio would let one domain drift relative to the other.
fn scale(value: u64, to_ns: bool) -> Result<u64, i32> {
    if value == u64::MAX {
        return Err(kIOReturnBadArgument);
    }
    let (num, den) = if to_ns { (NUMER, DENOM) } else { (DENOM, NUMER) };
    // Match Mach's truncation on reads. Nearest tick in the inverse recovers
    // the source even when its exact wall duration has fractional nanoseconds.
    let rounding = if to_ns { 0 } else { den / 2 };
    let result = (u128::from(value) * u128::from(num) + u128::from(rounding)) / u128::from(den);
    if result >= u128::from(u64::MAX) {
        return Err(kIOReturnBadArgument);
    }
    Ok(result as u64)
}

fn method(node: &Node, selector: u32, input: &[u64], output: &mut [u64]) -> Result<(), i32> {
    if node.cls != MANAGER && node.cls != CLOCK {
        return Err(kIOReturnUnsupported);
    }
    if node.cls == MANAGER {
        return match (selector, input, output) {
            (0, [], [id]) => {
                *id = node.props.get(b"ClockIdentifier").ok_or(kIOReturnBadArgument)?.num;
                Ok(())
            }
            // TimeSyncTime here is mach_absolute_time, including its epoch and rate.
            (15, [], [mach]) => {
                *mach = 1;
                Ok(())
            }
            (0 | 15, _, _) => Err(kIOReturnBadArgument),
            _ => Err(kIOReturnUnsupported),
        };
    }
    match (selector, input, output) {
        // The simple mach conversion uses two words. The extra word is zero
        // in both directions on 24B156. Reject any other form.
        (0 | 1, [t, 0], [converted, extra]) => {
            *converted = scale(*t, selector == 0)?;
            *extra = 0;
        }
        (2, [], [state]) => *state = 0, // no external lock
        (3, [], [num, den]) => {
            *num = NUMER;
            *den = DENOM;
        }
        (4 | 5 | 13 | 14, values, result) if !values.is_empty() && values.len() == result.len() => {
            for (src, dst) in values.iter().zip(result) {
                *dst = scale(*src, matches!(selector, 4 | 13))?;
            }
        }
        (8 | 15, [], [num, den, source, domain]) => {
            *num = NUMER;
            *den = DENOM;
            // Both local clocks start at the kernel's shared BOOT_COUNTER.
            *source = 0;
            *domain = 0;
        }
        (9..=12 | 16 | 17, [v], [result]) => *result = scale(*v, matches!(selector, 9 | 11 | 16))?,
        (0..=5 | 8..=17, _, _) => return Err(kIOReturnBadArgument),
        _ => return Err(kIOReturnUnsupported),
    }
    Ok(())
}

#[derive(Default)]
struct Client {
    mappings: [u32; 2],
    port_manager_refs: u32,
    subscribed: bool,
}

impl Client {
    fn call(&mut self, node: &Node, kind: u32, selector: u32, input: &[u64], output: &mut [u64]) -> Result<(), i32> {
        if node.cls == MANAGER {
            match (selector, input, output) {
                (3 | 4, [id], result) => {
                    let base = node.props.get(b"ClockIdentifier").ok_or(kIOReturnBadArgument)?.num;
                    let index = id.wrapping_sub(base);
                    if index > 1 {
                        return Err(super::kIOReturnNotFound);
                    }
                    let refs = &mut self.mappings[index as usize];
                    match (selector, result) {
                        (3, [domain]) => {
                            *refs = refs.checked_add(1).ok_or(super::kIOReturnNoResources)?;
                            *domain = AUDIO_DOMAIN;
                        }
                        (4, []) => *refs = refs.checked_sub(1).ok_or(super::kIOReturnNotFound)?,
                        _ => return Err(kIOReturnBadArgument),
                    }
                    return Ok(());
                }
                // The port manager is published at startup. Acquire and release
                // its service per client. No network port or peer lock is implied.
                (5, [], []) => {
                    self.port_manager_refs =
                        self.port_manager_refs.checked_add(1).ok_or(super::kIOReturnNoResources)?;
                    return Ok(());
                }
                (6, [], []) => {
                    self.port_manager_refs = self.port_manager_refs.checked_sub(1).ok_or(super::kIOReturnNotFound)?;
                    return Ok(());
                }
                (3..=6, _, _) => return Err(kIOReturnBadArgument),
                (_, _, result) => return method(node, selector, input, result),
            }
        }
        if node.cls == CLOCK && (kind == SYNC_TYPE || matches!(selector, 6 | 7)) {
            let register = if kind == SYNC_TYPE { 0 } else { 6 };
            if !input.is_empty() || !output.is_empty() || !matches!(selector, s if s == register || s == register + 1) {
                return Err(kIOReturnBadArgument);
            }
            self.subscribed = selector == register;
            return Ok(());
        }
        method(node, selector, input, output)
    }
}

struct Registered {
    pid: u64,
    index: usize,
    kind: u32,
    client: Client,
}

/// The 24C69 clocksyncd daemon owns one user client. Its process registrations
/// and child client IDs are local to that connection and end with it.
#[derive(Default)]
pub(super) struct Daemon {
    processes: BTreeSet<u64>,
    clients: BTreeMap<u64, Registered>,
    direct: Client,
    next: u32,
    listener: Option<(u32, [u64; 8])>,
}

impl Daemon {
    fn control(
        &mut self,
        nodes: &[Node],
        args: &[u64],
        out: &mut [u64],
        listener: Option<(u32, [u64; 8])>,
    ) -> Result<(), i32> {
        if let Some((port, refs)) = listener {
            if port == 0 || args != [2] || !out.is_empty() {
                return Err(kIOReturnBadArgument);
            }
            // Only changes to clock state would notify this registration.
            // Local clock rates and lock state are constant.
            self.listener = Some((port, refs));
            return Ok(());
        }
        match (args, out) {
            ([0, pid], [existing]) if (1..=i32::MAX as u64).contains(pid) => {
                if self.processes.len() >= 1024 && !self.processes.contains(pid) {
                    return Err(super::kIOReturnNoResources);
                }
                *existing = u64::from(!self.processes.insert(*pid));
            }
            ([1, pid], []) if self.processes.remove(pid) => self.clients.retain(|_, c| c.pid != *pid),
            ([3], []) => self.listener = None,
            ([4, pid, entry, kind], [handle]) if self.processes.contains(pid) => {
                let index = nodes
                    .iter()
                    .position(|n| n.id == *entry && local(n) && n.cls != DAEMON)
                    .ok_or(super::kIOReturnNoDevice)?;
                let kind = u32::try_from(*kind).map_err(|_| kIOReturnBadArgument)?;
                if !supports(&nodes[index], kind) {
                    return Err(kIOReturnUnsupported);
                }
                if self.clients.len() >= 4096 {
                    return Err(super::kIOReturnNoResources);
                }
                self.next = self.next.checked_add(1).ok_or(super::kIOReturnNoResources)?;
                *handle = u64::from(self.next);
                self.clients.insert(*handle, Registered { pid: *pid, index, kind, client: Client::default() });
            }
            ([5, pid, handle], []) if self.clients.get(handle).is_some_and(|c| c.pid == *pid) => {
                self.clients.remove(handle);
            }
            _ => return Err(kIOReturnBadArgument),
        }
        Ok(())
    }

    fn forward(
        &mut self,
        nodes: &[Node],
        selector: u32,
        input: &[u64],
        output: &mut [u64],
        listener: Option<(u32, [u64; 8])>,
    ) -> Result<(), i32> {
        if selector == 0 {
            return self.control(nodes, input, output, listener);
        }
        let [handle, op, args @ ..] = input else { return Err(kIOReturnBadArgument) };
        if selector != 1 || listener.is_some() || args.len() > MAX_BATCH {
            return Err(kIOReturnUnsupported);
        }
        let c = self.clients.get_mut(handle).ok_or(super::kIOReturnNotFound)?;
        let op = u32::try_from(*op).map_err(|_| kIOReturnBadArgument)?;
        c.client.call(&nodes[c.index], c.kind, op, args, output)
    }
}

/// Local clock calls are scalar-only. A broker request can prefix a client
/// ID and method number. Never dereference guest out-of-line buffers.
pub(super) fn call(
    node: &Node,
    kind: u32,
    rd: &mut Reader,
    out: &mut ReplySpec,
    state: &mut super::ConnectionState,
    async_port: Option<u32>,
) -> Result<(), i32> {
    const HEADER: usize = 5 * 4 + 4 * 8;
    let listener = if let Some(port) = async_port {
        if port == 0 || (node.cls != DAEMON && node.cls != CLOCK) || rd.left() < 4 + 8 * 8 + HEADER || rd.u32() != 8 {
            return Err(kIOReturnUnsupported);
        }
        Some((port, std::array::from_fn(|_| rd.u64())))
    } else {
        None
    };
    if rd.left() < HEADER {
        return Err(kIOReturnBadArgument);
    }
    let selector = rd.u32();
    let n = rd.u32() as usize;
    if n > MAX_BATCH + if node.cls == DAEMON { 2 } else { 0 } || rd.left() != HEADER - 8 + n * 8 {
        return Err(kIOReturnBadArgument);
    }
    let mut input = [0u64; MAX_BATCH + 2];
    for value in &mut input[..n] {
        *value = rd.u64();
    }
    if rd.u32() != 0 || rd.u64() != 0 || rd.u64() != 0 || rd.u32() != 0 {
        return Err(kIOReturnBadArgument);
    }
    let nout = rd.u32() as usize;
    if nout > MAX_BATCH || rd.u64() != 0 || rd.u64() != 0 {
        return Err(kIOReturnBadArgument);
    }
    let mut output = [0u64; MAX_BATCH];
    let connection = state.time_sync.get_or_insert_with(Default::default);
    if node.cls == DAEMON {
        connection.forward(super::g_nodes(), selector, &input[..n], &mut output[..nout], listener)?;
    } else {
        let register = if kind == SYNC_TYPE { 0 } else { 6 };
        if listener.is_some() && selector != register {
            return Err(kIOReturnUnsupported);
        }
        connection.direct.call(node, kind, selector, &input[..n], &mut output[..nout])?;
        if node.cls == CLOCK && matches!(selector, s if s == register || s == register + 1) {
            connection.listener = listener;
        }
    }
    out.inband(&[]);
    out.u32(nout as u32);
    for value in &output[..nout] {
        out.u64(*value);
    }
    out.u64(0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn local_services() -> Vec<Node> {
        let mut nodes = vec![Node { cls: b"IOResources".to_vec(), id: 0x1_0000_0100, ..Default::default() }];
        publish(&mut nodes);
        publish(&mut nodes);
        assert_eq!(nodes.len(), 6);
        nodes
    }

    #[test]
    fn clocksyncd_forwards_only_live_local_clock_handles() {
        let nodes = local_services();
        let mut broker = Daemon::default();
        assert!(conforms(&nodes[4], DAEMON));
        assert!(conforms(&nodes[5], GPTP));
        assert_eq!(nodes[5].props.get(b"SystemDomainIdentifier").unwrap().num, 0);
        assert!(nodes[4].props.get(b"IOTimeSyncDaemonClientEntryIDMatching").is_some());
        let mut value = [0];
        let mut control = |args: &[u64], out: &mut [u64]| broker.forward(&nodes, 0, args, out, None);
        let open = |index: usize| [4, 114, nodes[index].id, 42];
        assert!(control(&open(1), &mut value).is_err());
        control(&[0, 114], &mut value).unwrap();
        assert_eq!(value, [0]);
        assert!(control(&open(0), &mut value).is_err());
        assert!(control(&open(4), &mut value).is_err());
        assert!(control(&[4, 114, nodes[1].id, 0], &mut value).is_err());
        control(&open(1), &mut value).unwrap();
        let manager = value[0];
        assert_ne!(manager, 0);
        control(&open(2), &mut value).unwrap();
        let base = value[0];
        assert_ne!(base, manager);
        assert!(control(&[5, 115, base], &mut []).is_err());
        broker.forward(&nodes, 1, &[manager, 0], &mut value, None).unwrap();
        assert_eq!(value[0], nodes[2].id);
        broker.forward(&nodes, 1, &[base, 9, 24_000_000], &mut value, None).unwrap();
        assert_eq!(value, [1_000_000_000]);
        broker.forward(&nodes, 0, &[5, 114, base], &mut [], None).unwrap();
        assert!(broker.forward(&nodes, 1, &[base, 9, 0], &mut value, None).is_err());
        broker.forward(&nodes, 0, &[1, 114], &mut [], None).unwrap();
        assert!(broker.forward(&nodes, 1, &[manager, 0], &mut value, None).is_err());
        assert!(broker.clients.is_empty());
        assert!(broker.processes.is_empty());
    }

    #[test]
    fn clock_manager_balances_port_service_and_audio_domains_per_handle() {
        let nodes = local_services();
        let mut broker = Daemon::default();
        let mut value = [0];
        broker.forward(&nodes, 0, &[0, 114], &mut value, None).unwrap();
        let mut open = || {
            broker.forward(&nodes, 0, &[4, 114, nodes[1].id, 42], &mut value, None).unwrap();
            value[0]
        };
        let first = open();
        let second = open();
        for _ in 0..3 {
            broker.forward(&nodes, 1, &[first, 5], &mut [], None).unwrap();
        }
        assert!(broker.forward(&nodes, 1, &[second, 6], &mut [], None).is_err());
        for _ in 0..3 {
            broker.forward(&nodes, 1, &[first, 6], &mut [], None).unwrap();
        }
        assert!(broker.forward(&nodes, 1, &[first, 6], &mut [], None).is_err());
        for node in &nodes[2..4] {
            broker.forward(&nodes, 1, &[first, 3, node.id], &mut value, None).unwrap();
            assert_eq!(value, [AUDIO_DOMAIN]);
            assert!(broker.forward(&nodes, 1, &[second, 4, node.id], &mut [], None).is_err());
            broker.forward(&nodes, 1, &[first, 4, node.id], &mut [], None).unwrap();
            assert!(broker.forward(&nodes, 1, &[first, 4, node.id], &mut [], None).is_err());
        }
        assert!(broker.forward(&nodes, 1, &[first, 3, nodes[4].id], &mut value, None).is_err());
        assert!(broker.forward(&nodes, 1, &[first, 5, 1], &mut [], None).is_err());
        assert!(broker.forward(&nodes, 1, &[first, 6], &mut value, None).is_err());
    }

    #[test]
    fn local_clock_and_sync_subscriptions_have_distinct_selectors() {
        let nodes = local_services();
        let mut broker = Daemon::default();
        let mut value = [0];
        broker.forward(&nodes, 0, &[0, 114], &mut value, None).unwrap();
        for (kind, op) in [(42, 6), (24, 0)] {
            broker.forward(&nodes, 0, &[4, 114, nodes[2].id, kind], &mut value, None).unwrap();
            let handle = value[0];
            broker.forward(&nodes, 1, &[handle, op], &mut [], None).unwrap();
            assert!(broker.clients[&handle].client.subscribed);
            broker.forward(&nodes, 1, &[handle, op + 1], &mut [], None).unwrap();
            assert!(!broker.clients[&handle].client.subscribed);
            assert!(broker.forward(&nodes, 1, &[handle, op, 1], &mut [], None).is_err());
        }
        assert!(broker.forward(&nodes, 0, &[4, 114, nodes[1].id, 24], &mut value, None).is_err());
    }

    #[test]
    fn daemon_listener_lifetime_is_separate_from_client_requests() {
        let nodes = local_services();
        let mut broker = Daemon::default();
        let callback = (0x3403, [7; 8]);
        assert!(broker.forward(&nodes, 0, &[2], &mut [], None).is_err());
        assert!(broker.forward(&nodes, 0, &[2], &mut [], Some((0, [0; 8]))).is_err());
        broker.forward(&nodes, 0, &[2], &mut [], Some(callback)).unwrap();
        assert_eq!(broker.listener, Some(callback));
        broker.forward(&nodes, 0, &[3], &mut [], None).unwrap();
        assert_eq!(broker.listener, None);
    }

    #[test]
    fn local_domain_and_translation_follow_real_guest_ticks() {
        let nodes = local_services();
        let mut id = [0];
        method(&nodes[1], 0, &[], &mut id).unwrap();
        for (i, n) in nodes[2..4].iter().enumerate() {
            assert_eq!(n.props.get(b"ClockIdentifier").unwrap().num, id[0] + i as u64);
            let mut rate = [0; 4];
            method(n, 8, &[], &mut rate).unwrap();
            assert_eq!(rate, [125, 3, 0, 0]);
            let values =
                [0, 1, 2, 3, 23_999_999, 24_000_000, crate::commpage::absolute_time(), 24_000_000 * 86400 * 30];
            let mut ns = [0; 8];
            let mut ticks = [0; 8];
            method(n, 4, &values, &mut ns).unwrap();
            assert_eq!(ns[5], 1_000_000_000);
            assert_eq!(ns[7], 30 * 86400 * 1_000_000_000);
            method(n, 5, &ns, &mut ticks).unwrap();
            assert_eq!(ticks, values);
            for (raw, t) in values.into_iter().zip(ns) {
                let mut pair = [0; 2];
                method(n, 0, &[raw, 0], &mut pair).unwrap();
                assert_eq!(pair, [t, 0]);
                method(n, 1, &[t, 0], &mut pair).unwrap();
                assert_eq!(pair, [raw, 0]);
            }
        }
    }

    #[test]
    fn scalar_request_uses_mach_timebase_and_rejects_malformed_messages() {
        let nodes = local_services();
        let mut request = ReplySpec::default();
        request.u32(9);
        request.u32(1);
        request.u64(24_000_001);
        request.inband(&[]);
        request.u64(0);
        request.u64(0);
        request.u32(0);
        request.u32(1);
        request.u64(0);
        request.u64(0);
        let convert = |bytes: &[u8]| {
            let rq = crate::mig::Request { data: bytes.as_ptr(), data_size: bytes.len() as u32, ..Default::default() };
            let mut out = ReplySpec::default();
            call(&nodes[2], CLIENT_TYPE, &mut Reader::new(&rq), &mut out, &mut Default::default(), None)?;
            Ok(out.payload)
        };
        let payload = &mut request.payload;
        let result = convert(payload).unwrap();
        assert_eq!(result.len(), 24);
        assert_eq!(u64::from_le_bytes(result[8..16].try_into().unwrap()), 1_000_000_041);
        for n in 0..payload.len() {
            assert_eq!(convert(&payload[..n]), Err(kIOReturnBadArgument));
        }
        payload[20] = 1;
        assert_eq!(convert(payload), Err(kIOReturnBadArgument));
        payload[20] = 0;
        payload[4] = 255;
        assert_eq!(convert(payload), Err(kIOReturnBadArgument));
    }

    #[test]
    fn no_external_sync_without_a_clock_source() {
        let nodes = local_services();
        assert_eq!(method(&nodes[5], 0, &[], &mut [0]), Err(kIOReturnUnsupported));
        assert_eq!(method(&nodes[2], 0, &[u64::MAX, 0], &mut [0; 2]), Err(kIOReturnBadArgument));
        assert_eq!(method(&nodes[2], 9, &[u64::MAX - 1], &mut [0]), Err(kIOReturnBadArgument));
        assert_eq!(method(&nodes[2], 11, &[1], &mut []), Err(kIOReturnBadArgument));
        let mut state = [99];
        method(&nodes[2], 2, &[], &mut state).unwrap();
        assert_eq!(state, [0]);
    }
}
