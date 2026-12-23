// SPDX-License-Identifier: Apache-2.0
//! A persistent Linux TAP netdev and its `AF_PACKET` socket: the guest's side of the Wi-Fi bridge when crosvm
//! attaches the TAP with `--virtio-mmio-net --net tap-name=NAME,mac=MAC` (the Gunyah session, `oneios-gunyah
//! wifi-bridge`). From Cris's OneOS `ios/net` (crisazas/OneOS branch ios), Apache-2.0.

use std::ffi::CString;
use std::fs;
use std::io;
use std::mem;
use std::os::fd::{FromRawFd, OwnedFd, RawFd};

const ETH_P_ALL: u16 = 0x0003;
const PACKET_IGNORE_OUTGOING: libc::c_int = 23;
pub const PACKET_OUTGOING: u8 = 4;

const IFF_TAP: libc::c_short = 0x0002;
const IFF_NO_PI: libc::c_short = 0x1000;
const IFF_VNET_HDR: libc::c_short = 0x4000;

// Linux ioctl numbers for /dev/net/tun (identical on aarch64 and x86_64)
const TUNSETIFF: libc::c_ulong = 0x4004_54ca;
const TUNSETPERSIST: libc::c_ulong = 0x4004_54cb;

#[repr(C)]
struct IfreqFlags {
    ifr_name: [libc::c_char; libc::IFNAMSIZ],
    ifr_flags: libc::c_short,
    _pad: [u8; 22],
}

#[repr(C)]
struct IfreqMtu {
    ifr_name: [libc::c_char; libc::IFNAMSIZ],
    ifr_mtu: libc::c_int,
    _pad: [u8; 20],
}

#[repr(C)]
struct IfreqQlen {
    ifr_name: [libc::c_char; libc::IFNAMSIZ],
    ifr_qlen: libc::c_int,
    _pad: [u8; 20],
}

fn fill_ifname(dst: &mut [libc::c_char; libc::IFNAMSIZ], name: &str) -> io::Result<()> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() >= libc::IFNAMSIZ {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid interface name"));
    }
    for (i, &b) in bytes.iter().enumerate() {
        dst[i] = b as libc::c_char;
    }
    Ok(())
}

pub fn tap_set_persist(name: &str, persist: bool) -> io::Result<()> {
    let tun_path = CString::new("/dev/net/tun").unwrap();
    // SAFETY: the path is a NUL-terminated CString that lives for the call.
    let fd = unsafe { libc::open(tun_path.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
    let _guard = unsafe { OwnedFd::from_raw_fd(fd) };

    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut ifr: IfreqFlags = unsafe { mem::zeroed() };
    fill_ifname(&mut ifr.ifr_name, name)?;
    ifr.ifr_flags = IFF_TAP | IFF_NO_PI | IFF_VNET_HDR;

    // SAFETY: the descriptor is open, and the argument is a live value of the layout this request expects.
    if unsafe { libc::ioctl(fd, TUNSETIFF as _, &mut ifr) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let val: libc::c_int = if persist { 1 } else { 0 };
    // SAFETY: the descriptor is open, and the argument is a live value of the layout this request expects.
    if unsafe { libc::ioctl(fd, TUNSETPERSIST as _, val) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn configure_tap_netdev(name: &str) -> io::Result<i32> {
    // SAFETY: socket() takes no pointers.
    let sock = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM | libc::SOCK_CLOEXEC, 0) };
    if sock < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
    let _guard = unsafe { OwnedFd::from_raw_fd(sock) };

    // Disable IPv6 autoconfig and rp_filter on the host side of the TAP so Linux never
    // injects host Neighbor Discovery / Router Solicitation packets into iOS en0.
    let _ = fs::write(format!("/proc/sys/net/ipv6/conf/{name}/disable_ipv6"), b"1\n");
    let _ = fs::write(format!("/proc/sys/net/ipv4/conf/{name}/rp_filter"), b"0\n");

    // Set MTU 1650 so regular 1514 B Ethernet frames AND 1600 B AWDL 0x88b5 control frames fit.
    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut mtu_ifr: IfreqMtu = unsafe { mem::zeroed() };
    fill_ifname(&mut mtu_ifr.ifr_name, name)?;
    mtu_ifr.ifr_mtu = 1650;
    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let _ = unsafe { libc::ioctl(sock, libc::SIOCSIFMTU as _, &mut mtu_ifr) };

    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut qlen_ifr: IfreqQlen = unsafe { mem::zeroed() };
    fill_ifname(&mut qlen_ifr.ifr_name, name)?;
    qlen_ifr.ifr_qlen = 1000;
    // SAFETY: the descriptor is open, and the argument is a live value of the layout this request expects.
    let _ = unsafe { libc::ioctl(sock, libc::SIOCSIFTXQLEN as _, &mut qlen_ifr) };

    // Bring interface UP + PROMISC (so AF_PACKET delivers frames addressed to wlan0 MAC or ow_address).
    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut flags_ifr: IfreqFlags = unsafe { mem::zeroed() };
    fill_ifname(&mut flags_ifr.ifr_name, name)?;
    // SAFETY: the descriptor is open, and the argument is a live value of the layout this request expects.
    if unsafe { libc::ioctl(sock, libc::SIOCGIFFLAGS as _, &mut flags_ifr) } < 0 {
        return Err(io::Error::last_os_error());
    }
    flags_ifr.ifr_flags |= (libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_PROMISC) as libc::c_short;
    // SAFETY: the descriptor is open, and the argument is a live value of the layout this request expects.
    if unsafe { libc::ioctl(sock, libc::SIOCSIFFLAGS as _, &mut flags_ifr) } < 0 {
        return Err(io::Error::last_os_error());
    }

    let c_name = CString::new(name).unwrap();
    // SAFETY: the name is a NUL-terminated CString that lives for the call.
    let ifindex = unsafe { libc::if_nametoindex(c_name.as_ptr()) };
    if ifindex == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ifindex as i32)
}

pub fn open_tap_packet_socket(ifindex: i32) -> io::Result<OwnedFd> {
    let proto = ETH_P_ALL.to_be() as libc::c_int;
    // SAFETY: socket() takes no pointers.
    let fd = unsafe { libc::socket(libc::AF_PACKET, libc::SOCK_RAW | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK, proto) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the descriptor was just returned by a successful call and nothing else owns it.
    let sock = unsafe { OwnedFd::from_raw_fd(fd) };

    let one: libc::c_int = 1;
    // SAFETY: the descriptor is open, and the option value is a live c_int whose size is passed.
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_PACKET,
            PACKET_IGNORE_OUTGOING,
            &one as *const _ as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };

    // Generous socket buffers to handle Wi-Fi 7 bursts without drops.
    let buf_sz: libc::c_int = 2 * 1024 * 1024;
    // SAFETY: the descriptor is open, and the option value is a live c_int whose size is passed.
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &buf_sz as *const _ as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    // SAFETY: the descriptor is open, and the option value is a live c_int whose size is passed.
    let _ = unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            &buf_sz as *const _ as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };

    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut sll: libc::sockaddr_ll = unsafe { mem::zeroed() };
    sll.sll_family = libc::AF_PACKET as u16;
    sll.sll_protocol = ETH_P_ALL.to_be();
    sll.sll_ifindex = ifindex;

    // SAFETY: the descriptor is open, and sll is a live sockaddr_ll whose size is passed.
    if unsafe {
        libc::bind(
            fd,
            &sll as *const _ as *const libc::sockaddr,
            mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }

    Ok(sock)
}

pub fn send_frame_to_tap(fd: RawFd, ifindex: i32, frame: &[u8]) -> bool {
    if frame.len() < 14 {
        return false;
    }
    // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
    let mut sll: libc::sockaddr_ll = unsafe { mem::zeroed() };
    sll.sll_family = libc::AF_PACKET as u16;
    sll.sll_ifindex = ifindex;
    sll.sll_halen = 6;
    sll.sll_addr[..6].copy_from_slice(&frame[..6]);

    // SAFETY: the descriptor is open, the frame and sll are live, and their sizes are passed.
    let n = unsafe {
        libc::sendto(
            fd,
            frame.as_ptr() as *const libc::c_void,
            frame.len(),
            libc::MSG_DONTWAIT,
            &sll as *const _ as *const libc::sockaddr,
            mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t,
        )
    };
    n == frame.len() as isize
}
