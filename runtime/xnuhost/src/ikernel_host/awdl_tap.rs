// SPDX-License-Identifier: MIT
//! Session-owned Ethernet interface for the native AWDL engine.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind};
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::fs::OpenOptionsExt;

use xh_core::{fd, ioctl};

const NAME: &[u8; 5] = b"awdl0";
const MTU: usize = 1560;
const ETH_HEADER_LEN: usize = 14;
pub(super) const FRAME_MAX: usize = MTU + ETH_HEADER_LEN;

/// IPv6 routing table for awdl0. Linux puts the TAP's `fe80::/64` route in `main`, which Android's `netd` rules never
/// consult, so guest sockets on awdl0 (AirDrop TCP, unicast mDNS) got `ENETUNREACH` from rule 32000. Table 208 and
/// its rule (`net_uplink`) cover only `wlan0`, and only while it is associated.
pub(super) const AWDL_TABLE: u32 = 209;
/// `oif awdl0 lookup 209`: just above the ikernel uplink rule (16015), below netd's per-netId fwmark rules.
pub(super) const AWDL_RULE_PRIORITY: u32 = 16014;
// Android's netd rules (10000-15000 marked, 17000+ per interface, 32000 unreachable) and the ikernel uplink's own.
const _: () = assert!(
    AWDL_RULE_PRIORITY > 15000
        && AWDL_RULE_PRIORITY < super::net_uplink::RULE_PRIORITY
        && AWDL_TABLE != super::net_uplink::TABLE_IKERNEL
);

/// The Linux interface exists only while this TAP descriptor is open.
pub(super) struct AwdlTap {
    tun: OwnedFd,
    ifindex: i32,
    routed: bool,
}

impl AwdlTap {
    pub(super) fn open(mac: [u8; 6]) -> io::Result<Self> {
        if mac[0] & 1 != 0 || mac == [0; 6] {
            return Err(io::Error::new(ErrorKind::InvalidInput, "AWDL TAP needs a unicast MAC address"));
        }
        let open = |path| OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open(path);
        let tun = match open("/dev/net/tun") {
            Err(e) if e.kind() == ErrorKind::NotFound => open("/dev/tun")?,
            first => first?,
        };
        // SAFETY: ifreq contains only integer fields and a union of C representations. Zero initializes all bytes.
        let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
        for (out, &byte) in req.ifr_name.iter_mut().zip(NAME) {
            *out = byte as libc::c_char;
        }
        req.ifr_ifru.ifru_flags = (libc::IFF_TAP | libc::IFF_NO_PI | libc::IFF_TUN_EXCL) as libc::c_short;
        // SAFETY: TUNSETIFF reads and writes an ifreq despite its encoded argument size of sizeof(int).
        // EXCL rejects a named device that already exists. Persistence is never enabled.
        unsafe { ioctl::ioctl(tun.as_raw_fd(), ioctl::iow(b'T', 202, 4), &mut req) }?;

        // SAFETY: socket returns a new descriptor, checked before taking ownership.
        let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
        if sock < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: sock is a fresh socket with no other owners.
        let sock = unsafe { OwnedFd::from_raw_fd(sock) };
        let mut addr = libc::sockaddr { sa_family: libc::ARPHRD_ETHER as libc::sa_family_t, sa_data: [0; 14] };
        for (out, byte) in addr.sa_data.iter_mut().zip(mac) {
            *out = byte as libc::c_char;
        }
        req.ifr_ifru.ifru_hwaddr = addr;
        // SAFETY: the ioctl requests operate on an ifreq for our still-down TAP device.
        unsafe { ioctl::ioctl(sock.as_raw_fd(), libc::SIOCSIFHWADDR as u32, &mut req) }?;
        req.ifr_ifru.ifru_mtu = MTU as libc::c_int;
        // SAFETY: same ifreq, with its MTU member populated.
        unsafe { ioctl::ioctl(sock.as_raw_fd(), libc::SIOCSIFMTU as u32, &mut req) }?;

        // Give awdl0 its own EUI-64 link-local address and scope, without accepting nearby peers as IPv6 routers.
        // These controls belong to the new interface and disappear automatically when the descriptor closes.
        for key in ["accept_ra", "autoconf", "accept_redirects", "forwarding", "addr_gen_mode", "disable_ipv6"] {
            fs::write(format!("/proc/sys/net/ipv6/conf/awdl0/{key}"), b"0\n")?;
        }
        // SAFETY: these ioctls use the same ifreq. Each getter fills its corresponding union member on success.
        let ifindex = unsafe {
            ioctl::ioctl(sock.as_raw_fd(), libc::SIOCGIFFLAGS as u32, &mut req)?;
            req.ifr_ifru.ifru_flags |= (libc::IFF_UP | libc::IFF_MULTICAST) as libc::c_short;
            ioctl::ioctl(sock.as_raw_fd(), libc::SIOCSIFFLAGS as u32, &mut req)?;
            ioctl::ioctl(sock.as_raw_fd(), libc::SIOCGIFINDEX as u32, &mut req)?;
            req.ifr_ifru.ifru_ifindex
        };
        let mut tap = Self { tun: tun.into(), ifindex, routed: false };
        tap.route()?;
        Ok(tap)
    }

    /// Route awdl0's link-local unicast and multicast through [`AWDL_TABLE`] for sockets whose output interface is
    /// awdl0 (a scoped `fe80::` peer, `IPV6_MULTICAST_IF`, or a bound device). The routes go away with the TAP;
    /// [`Drop`] removes the rule. Rules left by killed sessions are removed first, so they never pile up.
    fn route(&mut self) -> io::Result<()> {
        // A killed session cannot remove its rule. Each session removes at most one, so a few suffice.
        for _ in 0..4 {
            match netlink_request(libc::RTM_DELRULE, 0, &rule_body()) {
                Ok(()) => continue,
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => break,
                Err(e) => return Err(e),
            }
        }
        let replace = libc::NLM_F_CREATE | libc::NLM_F_REPLACE;
        for (prefix, len) in [([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 64), (multicast(), 8)] {
            netlink_request(libc::RTM_NEWROUTE, replace, &route_body(prefix, len, self.ifindex))?;
        }
        netlink_request(libc::RTM_NEWRULE, libc::NLM_F_CREATE, &rule_body())?;
        self.routed = true;
        Ok(())
    }

    /// AWDL exchanges peer MACs in action frames. Install the corresponding link-local neighbor on this TAP
    /// so traffic does not wait for a separate IPv6 neighbor solicitation on the air.
    pub(super) fn set_peer(&self, mac: [u8; 6], present: bool) -> io::Result<()> {
        if mac[0] & 1 != 0 || mac == [0; 6] {
            return Err(io::Error::new(ErrorKind::InvalidInput, "AWDL peer needs a unicast MAC address"));
        }
        let (kind, flags) = if present {
            (libc::RTM_NEWNEIGH, libc::NLM_F_CREATE | libc::NLM_F_REPLACE)
        } else {
            (libc::RTM_DELNEIGH, 0)
        };
        netlink_request(kind, flags, &neighbor_body(mac, present, self.ifindex)).or_else(|e| match e.raw_os_error() {
            Some(libc::ENOENT | libc::ESRCH) if !present => Ok(()),
            _ => Err(e),
        })
    }

    /// The caller supplies room for at least [`FRAME_MAX`] bytes. Each read yields one Linux Ethernet frame.
    pub(super) fn read_frame(&self, buf: &mut [u8]) -> io::Result<usize> {
        debug_assert!(buf.len() >= FRAME_MAX);
        // SAFETY: buf names a writable allocation for the requested length.
        fd::retry(|| unsafe { libc::read(self.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) }).map(|n| n as usize)
    }

    /// Write one complete Ethernet frame. A partial write may never be retried as a second frame.
    pub(super) fn write_frame(&self, frame: &[u8]) -> io::Result<()> {
        if !(ETH_HEADER_LEN..=FRAME_MAX).contains(&frame.len()) {
            return Err(io::Error::new(ErrorKind::InvalidInput, "invalid AWDL Ethernet frame size"));
        }
        // SAFETY: frame names a readable allocation for the requested length.
        let written = fd::retry(|| unsafe { libc::write(self.as_raw_fd(), frame.as_ptr().cast(), frame.len()) })?;
        if written as usize != frame.len() {
            return Err(io::Error::new(ErrorKind::WriteZero, "incomplete AWDL TAP frame"));
        }
        Ok(())
    }
}

impl AsRawFd for AwdlTap {
    fn as_raw_fd(&self) -> RawFd {
        self.tun.as_raw_fd()
    }
}

impl Drop for AwdlTap {
    fn drop(&mut self) {
        // The kernel deletes awdl0's routes with the interface. The rule names the interface, so it would outlive it.
        if self.routed {
            if let Err(error) = netlink_request(libc::RTM_DELRULE, 0, &rule_body()) {
                xh_core::loge!("ikernel: native awdl: awdl0 rule removal failed: {error}");
            }
        }
    }
}

fn multicast() -> [u8; 16] {
    let mut prefix = [0; 16];
    prefix[0] = 0xff;
    prefix
}

/// One rtnetlink attribute, padded to four bytes.
fn push_attr(out: &mut Vec<u8>, kind: u16, data: &[u8]) {
    let len = 4 + data.len();
    out.extend_from_slice(&(len as u16).to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(data);
    out.resize(out.len() + (len.next_multiple_of(4) - len), 0);
}

/// ndmsg with NDA_DST (the peer's EUI-64 link-local address) and, for an add, a permanent NDA_LLADDR.
fn neighbor_body(mac: [u8; 6], present: bool, ifindex: i32) -> Vec<u8> {
    let mut body = vec![0; 12];
    body[0] = libc::AF_INET6 as u8;
    body[4..8].copy_from_slice(&ifindex.to_ne_bytes());
    if present {
        body[8..10].copy_from_slice(&libc::NUD_PERMANENT.to_ne_bytes());
    }
    let mut dst = [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xfe, 0, 0, 0];
    dst[8..11].copy_from_slice(&[mac[0] ^ 2, mac[1], mac[2]]);
    dst[13..16].copy_from_slice(&mac[3..6]);
    push_attr(&mut body, libc::NDA_DST, &dst);
    if present {
        push_attr(&mut body, libc::NDA_LLADDR, &mac);
    }
    body
}

/// rtmsg for `prefix/len dev awdl0 metric 256 table AWDL_TABLE`.
fn route_body(prefix: [u8; 16], len: u8, ifindex: i32) -> Vec<u8> {
    let mut body = vec![0; 12];
    body[0] = libc::AF_INET6 as u8;
    body[1] = len;
    body[4] = libc::RT_TABLE_UNSPEC;
    body[5] = libc::RTPROT_STATIC;
    body[6] = libc::RT_SCOPE_UNIVERSE;
    body[7] = libc::RTN_UNICAST;
    push_attr(&mut body, libc::RTA_DST, &prefix);
    push_attr(&mut body, libc::RTA_OIF, &ifindex.to_ne_bytes());
    push_attr(&mut body, libc::RTA_PRIORITY, &256u32.to_ne_bytes());
    push_attr(&mut body, libc::RTA_TABLE, &AWDL_TABLE.to_ne_bytes());
    body
}

/// fib_rule_hdr for `oif awdl0 lookup AWDL_TABLE pref AWDL_RULE_PRIORITY` (the selector of both the add and the delete).
fn rule_body() -> Vec<u8> {
    const FR_ACT_TO_TBL: u8 = 1;
    const FRA_PRIORITY: u16 = 6;
    const FRA_TABLE: u16 = 15;
    const FRA_OIFNAME: u16 = 17;
    let mut body = vec![0; 12];
    body[0] = libc::AF_INET6 as u8;
    body[4] = libc::RT_TABLE_UNSPEC;
    body[7] = FR_ACT_TO_TBL;
    push_attr(&mut body, FRA_PRIORITY, &AWDL_RULE_PRIORITY.to_ne_bytes());
    push_attr(&mut body, FRA_TABLE, &AWDL_TABLE.to_ne_bytes());
    let mut name = [0; NAME.len() + 1];
    name[..NAME.len()].copy_from_slice(NAME);
    push_attr(&mut body, FRA_OIFNAME, &name);
    body
}

/// One rtnetlink request and its ACK. A separate socket per request keeps a timed-out request or a late reply
/// from affecting a later one.
fn netlink_request(kind: u16, flags: libc::c_int, body: &[u8]) -> io::Result<()> {
    // SAFETY: socket returns a fresh descriptor, checked before it becomes owned.
    let sock = unsafe { libc::socket(libc::AF_NETLINK, libc::SOCK_RAW | libc::SOCK_CLOEXEC, libc::NETLINK_ROUTE) };
    if sock < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: sock is a fresh descriptor with no other owners.
    let sock = unsafe { OwnedFd::from_raw_fd(sock) };
    // SAFETY: sockaddr_nl consists of integers and zero denotes the kernel port and no multicast groups.
    let mut kernel: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    kernel.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let addr_len = size_of::<libc::sockaddr_nl>() as libc::socklen_t;
    let seq = 1u32;
    let mut msg = Vec::with_capacity(16 + body.len());
    msg.extend_from_slice(&((16 + body.len()) as u32).to_ne_bytes());
    msg.extend_from_slice(&kind.to_ne_bytes());
    msg.extend_from_slice(&((libc::NLM_F_REQUEST | libc::NLM_F_ACK | flags) as u16).to_ne_bytes());
    msg.extend_from_slice(&seq.to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(body);

    // SAFETY: sendto reads msg's bytes and one sockaddr_nl identifying the kernel route endpoint.
    let written = fd::retry(|| unsafe {
        libc::sendto(
            sock.as_raw_fd(),
            msg.as_ptr().cast(),
            msg.len(),
            libc::MSG_DONTWAIT,
            (&raw const kernel).cast(),
            addr_len,
        )
    })?;
    if written as usize != msg.len() {
        return Err(io::Error::new(ErrorKind::WriteZero, "incomplete AWDL netlink request"));
    }
    if fd::poll_one(sock.as_fd(), libc::POLLIN, 25, false)? == 0 {
        return Err(io::Error::new(ErrorKind::TimedOut, "AWDL netlink ACK timed out"));
    }

    let mut reply = [0u8; 128];
    let mut sender = kernel;
    let mut sender_len = addr_len;
    // SAFETY: recvfrom writes into reply and the sockaddr_nl. MSG_TRUNC lets us detect an oversized datagram.
    let n = unsafe {
        libc::recvfrom(
            sock.as_raw_fd(),
            reply.as_mut_ptr().cast(),
            reply.len(),
            libc::MSG_DONTWAIT | libc::MSG_TRUNC,
            (&raw mut sender).cast(),
            &mut sender_len,
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    ack_status(
        &reply,
        n as usize,
        kind,
        seq,
        sender_len == addr_len && sender.nl_family == kernel.nl_family && sender.nl_pid == 0,
    )
}

fn ack_status(reply: &[u8], n: usize, kind: u16, seq: u32, from_kernel: bool) -> io::Result<()> {
    let ack_len = u32::from_ne_bytes(reply[..4].try_into().unwrap()) as usize;
    if !from_kernel
        || n > reply.len()
        || ack_len < 36
        || ack_len > n
        || u16::from_ne_bytes(reply[4..6].try_into().unwrap()) != libc::NLMSG_ERROR as u16
        || u32::from_ne_bytes(reply[8..12].try_into().unwrap()) != seq
        || u16::from_ne_bytes(reply[24..26].try_into().unwrap()) != kind
    {
        return Err(io::Error::new(ErrorKind::InvalidData, "invalid AWDL netlink ACK"));
    }
    let status = i32::from_ne_bytes(reply[16..20].try_into().unwrap());
    match status.checked_neg() {
        Some(0) => Ok(()),
        Some(errno) if errno > 0 => Err(io::Error::from_raw_os_error(errno)),
        _ => Err(io::Error::new(ErrorKind::InvalidData, "invalid AWDL netlink status")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::{Read, Write};

    #[test]
    fn transports_whole_ethernet_frames_and_respects_nonblocking_reads() {
        let (local, peer) = fd::socket_pair(libc::SOCK_DGRAM | libc::SOCK_CLOEXEC).unwrap();
        fd::set_nonblocking(local.as_fd(), true).unwrap();
        fd::set_nonblocking(peer.as_fd(), true).unwrap();
        let tap = AwdlTap { tun: local, ifindex: 0, routed: false };
        let mut peer = File::from(peer);
        let mut buf = [0; FRAME_MAX];
        assert_eq!(tap.read_frame(&mut buf).unwrap_err().kind(), ErrorKind::WouldBlock);

        let first = [0xaa; 64];
        let second = [0x55; FRAME_MAX];
        peer.write_all(&first).unwrap();
        peer.write_all(&second).unwrap();
        let n = tap.read_frame(&mut buf).unwrap();
        assert_eq!(&buf[..n], &first);
        let n = tap.read_frame(&mut buf).unwrap();
        assert_eq!(&buf[..n], &second);

        tap.write_frame(&second).unwrap();
        let n = peer.read(&mut buf).unwrap();
        assert_eq!(&buf[..n], &second);
        assert_eq!(tap.write_frame(&[0; 13]).unwrap_err().kind(), ErrorKind::InvalidInput);
        assert_eq!(tap.write_frame(&[0; FRAME_MAX + 1]).unwrap_err().kind(), ErrorKind::InvalidInput);
    }

    fn attrs(mut rest: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        while rest.len() >= 4 {
            let len = u16::from_ne_bytes([rest[0], rest[1]]) as usize;
            let kind = u16::from_ne_bytes([rest[2], rest[3]]);
            assert!(len >= 4 && len <= rest.len(), "attribute length {len}");
            out.push((kind, rest[4..len].to_vec()));
            rest = &rest[len.next_multiple_of(4).min(rest.len())..];
        }
        assert!(rest.is_empty());
        out
    }

    #[test]
    fn neighbor_requests_keep_their_previous_wire_layout() {
        let mac = [0x16, 0xf3, 0x6c, 0x36, 0xfa, 0xf2];
        // The request as set_peer built it before the shared netlink helper, from ndmsg onwards.
        let mut old = [0u8; 44];
        old[0] = libc::AF_INET6 as u8;
        old[4..8].copy_from_slice(&7i32.to_ne_bytes());
        old[8..10].copy_from_slice(&libc::NUD_PERMANENT.to_ne_bytes());
        old[12..14].copy_from_slice(&20u16.to_ne_bytes());
        old[14..16].copy_from_slice(&libc::NDA_DST.to_ne_bytes());
        old[16..32].copy_from_slice(&[0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0x14, 0xf3, 0x6c, 0xff, 0xfe, 0x36, 0xfa, 0xf2]);
        old[32..34].copy_from_slice(&10u16.to_ne_bytes());
        old[34..36].copy_from_slice(&libc::NDA_LLADDR.to_ne_bytes());
        old[36..42].copy_from_slice(&mac);
        assert_eq!(neighbor_body(mac, true, 7), old);
        let mut removal = old[..32].to_vec();
        removal[8..10].fill(0);
        assert_eq!(neighbor_body(mac, false, 7), removal);
    }

    #[test]
    fn awdl0_routes_its_link_local_and_multicast_prefixes_through_its_own_table() {
        let body = route_body([0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], 64, 42);
        assert_eq!(body[..8], [libc::AF_INET6 as u8, 64, 0, 0, 0, libc::RTPROT_STATIC, 0, libc::RTN_UNICAST]);
        let a = attrs(&body[12..]);
        assert_eq!(a[0], (libc::RTA_DST, [0xfe, 0x80, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0].to_vec()));
        assert_eq!(a[1], (libc::RTA_OIF, 42i32.to_ne_bytes().to_vec()));
        assert_eq!(a[2], (libc::RTA_PRIORITY, 256u32.to_ne_bytes().to_vec()));
        assert_eq!(a[3], (libc::RTA_TABLE, AWDL_TABLE.to_ne_bytes().to_vec()));

        let body = route_body(multicast(), 8, 42);
        assert_eq!(body[1], 8);
        assert_eq!(attrs(&body[12..])[0].1[..2], [0xff, 0]);
    }

    #[test]
    fn awdl0_rule_selects_by_output_interface_name_above_the_uplink_rule() {
        let body = rule_body();
        assert_eq!(body[..12], [libc::AF_INET6 as u8, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
        let a = attrs(&body[12..]);
        assert_eq!(a[0], (6, AWDL_RULE_PRIORITY.to_ne_bytes().to_vec()));
        assert_eq!(a[1], (15, AWDL_TABLE.to_ne_bytes().to_vec()));
        assert_eq!(a[2], (17, b"awdl0\0".to_vec()));
    }

    #[test]
    fn netlink_acks_report_the_kernel_status() {
        let ack = |status: i32, kind: u16, seq: u32| {
            let mut r = [0u8; 128];
            r[..4].copy_from_slice(&36u32.to_ne_bytes());
            r[4..6].copy_from_slice(&(libc::NLMSG_ERROR as u16).to_ne_bytes());
            r[8..12].copy_from_slice(&seq.to_ne_bytes());
            r[16..20].copy_from_slice(&status.to_ne_bytes());
            r[24..26].copy_from_slice(&kind.to_ne_bytes());
            r
        };
        assert!(ack_status(&ack(0, libc::RTM_NEWRULE, 1), 36, libc::RTM_NEWRULE, 1, true).is_ok());
        let missing = ack_status(&ack(-libc::ENOENT, libc::RTM_DELRULE, 1), 36, libc::RTM_DELRULE, 1, true);
        assert_eq!(missing.unwrap_err().raw_os_error(), Some(libc::ENOENT));
        assert!(ack_status(&ack(0, libc::RTM_NEWROUTE, 1), 36, libc::RTM_NEWRULE, 1, true).is_err());
        assert!(ack_status(&ack(0, libc::RTM_NEWRULE, 2), 36, libc::RTM_NEWRULE, 1, true).is_err());
        assert!(ack_status(&ack(0, libc::RTM_NEWRULE, 1), 36, libc::RTM_NEWRULE, 1, false).is_err());
        assert!(ack_status(&ack(0, libc::RTM_NEWRULE, 1), 20, libc::RTM_NEWRULE, 1, true).is_err());
    }
}
