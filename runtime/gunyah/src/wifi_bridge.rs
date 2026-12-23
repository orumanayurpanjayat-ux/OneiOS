// SPDX-License-Identifier: Apache-2.0
//! HAL-free host Wi-Fi TAP bridge for OneOS iOS on Qualcomm Gunyah (crosvm --virtio-mmio-net).
//!
//! Connects a Linux persistent TAP netdev (`oneos0`, attached by `crosvm --net tap-name=oneos0,mac=...`)
//! to `onebridges::wifi::wlan` (`AF_PACKET` + `nl80211` + `wpa_supplicant` station control on `wlan0`),
//! delivering both normal Ethernet frames (IPv4/IPv6/ARP/DHCP) and OneiOS `0x88b5` Wi-Fi control
//! frames directly between iOS `en0` (`OneiOSWifi.cpp`) and the S25 Wi-Fi 7 radio.

use std::fs;
use std::io;
use std::mem;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use onebridges::net::{NetConfig, RxFn};
use onebridges::wifi::wlan;

use onebridges::net::tap::{
    configure_tap_netdev, open_tap_packet_socket, send_frame_to_tap, tap_set_persist, PACKET_OUTGOING,
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_sig: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

fn usage() {
    eprintln!(
        "usage: oneios-gunyah wifi-bridge [--tap oneos0] [--wlan wlan0] [--state-dir DIR] [--mac-file PATH] [--ready-file PATH]"
    );
}

/// The subcommand: ARGS are the words after its name.
pub fn run(args: Vec<String>) -> i32 {
    let mut tap_name = String::from("oneos0");
    let mut wlan_name = String::from("wlan0");
    let mut state_dir = String::from("/data/local/tmp/oneos-ios");
    let mut mac_file = String::new();
    let mut ready_file = String::new();

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tap" => tap_name = args.next().unwrap_or_default(),
            "--wlan" => wlan_name = args.next().unwrap_or_default(),
            "--state-dir" => state_dir = args.next().unwrap_or_default(),
            "--mac-file" => mac_file = args.next().unwrap_or_default(),
            "--ready-file" => ready_file = args.next().unwrap_or_default(),
            "-h" | "--help" => {
                usage();
                std::process::exit(0);
            }
            other => {
                eprintln!("[oneos-wifi-bridge] unknown arg: {other}");
                usage();
                std::process::exit(2);
            }
        }
    }

    // SAFETY: on_signal only stores to an atomic, which is async-signal-safe; SIG_IGN takes no handler.
    unsafe {
        libc::signal(libc::SIGTERM, on_signal as *const () as usize);
        libc::signal(libc::SIGINT, on_signal as *const () as usize);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }

    if !ready_file.is_empty() {
        let _ = fs::remove_file(&ready_file);
    }

    // 1. Create persistent TAP netdev (crosvm attaches with --virtio-mmio-net --net tap-name=oneos0,mac=...)
    if let Err(e) = tap_set_persist(&tap_name, true) {
        eprintln!("[oneos-wifi-bridge] ERROR: failed to create TAP {tap_name}: {e}");
        std::process::exit(1);
    }
    let tap_ifindex = match configure_tap_netdev(&tap_name) {
        Ok(idx) => idx,
        Err(e) => {
            eprintln!("[oneos-wifi-bridge] ERROR: failed to configure TAP {tap_name}: {e}");
            let _ = tap_set_persist(&tap_name, false);
            std::process::exit(1);
        }
    };
    let tap_sock = match open_tap_packet_socket(tap_ifindex) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("[oneos-wifi-bridge] ERROR: failed to open AF_PACKET on {tap_name}: {e}");
            let _ = tap_set_persist(&tap_name, false);
            std::process::exit(1);
        }
    };

    // 2. Prepare OneiOS direct wlan0 bridge (AF_PACKET + nl80211 + wpa_supplicant station)
    let _ = fs::create_dir_all(&state_dir);
    let (net_open, mac) = match wlan::prepare(&wlan_name, Some(&state_dir)) {
        Some(pair) => pair,
        None => {
            eprintln!("[oneos-wifi-bridge] ERROR: wlan::prepare({wlan_name}) failed");
            let _ = tap_set_persist(&tap_name, false);
            std::process::exit(1);
        }
    };

    let mac_str = format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}", mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]);
    eprintln!("[oneos-wifi-bridge] ready: tap={tap_name}(ifindex={tap_ifindex}) <-> wlan={wlan_name} mac={mac_str}");
    if !mac_file.is_empty() {
        if let Err(e) = fs::write(&mac_file, format!("{mac_str}\n")) {
            eprintln!("[oneos-wifi-bridge] WARN: failed writing {mac_file}: {e}");
        }
    }

    let rx_ok = Arc::new(AtomicU64::new(0));
    let rx_drop = Arc::new(AtomicU64::new(0));
    let rx_sock = Arc::clone(&tap_sock);
    let rx_ok_c = Arc::clone(&rx_ok);
    let rx_drop_c = Arc::clone(&rx_drop);

    let rx_cb: RxFn = Arc::new(move |frame: &[u8]| {
        let ok = send_frame_to_tap(rx_sock.as_raw_fd(), tap_ifindex, frame);
        if ok {
            rx_ok_c.fetch_add(1, Ordering::Relaxed);
        } else {
            rx_drop_c.fetch_add(1, Ordering::Relaxed);
        }
        ok
    });

    let net_cfg = NetConfig::default();
    let backend = match net_open(&net_cfg, rx_cb) {
        Some(b) => b,
        None => {
            eprintln!("[oneos-wifi-bridge] ERROR: wlan backend open failed");
            wlan::close();
            let _ = tap_set_persist(&tap_name, false);
            std::process::exit(1);
        }
    };

    if !ready_file.is_empty() {
        let _ = fs::write(&ready_file, format!("{mac_str}\n"));
    }

    // 3. Pump guest TX frames (crosvm -> oneos0 -> AF_PACKET) into wlan backend
    let mut buf = [0u8; 2048];
    let mut tx_ok: u64 = 0;
    let mut tx_err: u64 = 0;
    let fd = tap_sock.as_raw_fd();

    while !STOP.load(Ordering::Relaxed) {
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: the pollfd memory is live and the count passed matches it.
        let pr = unsafe { libc::poll(&mut pfd, 1, 250) };
        if pr <= 0 {
            continue;
        }
        if (pfd.revents & libc::POLLIN) == 0 {
            continue;
        }
        loop {
            // SAFETY: a plain C struct of integers and byte arrays, for which all zero bytes is a valid value.
            let mut sll: libc::sockaddr_ll = unsafe { mem::zeroed() };
            let mut slen = mem::size_of::<libc::sockaddr_ll>() as libc::socklen_t;
            // SAFETY: the descriptor is open, the buffer, sll and slen are live, and their sizes are passed.
            let n = unsafe {
                libc::recvfrom(
                    fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                    libc::MSG_DONTWAIT,
                    &mut sll as *mut _ as *mut libc::sockaddr,
                    &mut slen,
                )
            };
            if n < 0 {
                let err = io::Error::last_os_error().raw_os_error().unwrap_or(0);
                if err == libc::EAGAIN || err == libc::EWOULDBLOCK || err == libc::EINTR {
                    break;
                }
                break;
            }
            if n < 14 || sll.sll_pkttype == PACKET_OUTGOING {
                continue;
            }
            match backend.send(&buf[..n as usize]) {
                Ok(()) => tx_ok += 1,
                Err(_) => tx_err += 1,
            }
        }
    }

    eprintln!(
        "[oneos-wifi-bridge] stopping (tx_ok={tx_ok} tx_err={tx_err} rx_ok={} rx_drop={})...",
        rx_ok.load(Ordering::Relaxed),
        rx_drop.load(Ordering::Relaxed)
    );
    drop(backend);
    wlan::close();
    drop(tap_sock);
    if Path::new(&ready_file).exists() {
        let _ = fs::remove_file(&ready_file);
    }
    let _ = tap_set_persist(&tap_name, false);
    eprintln!("[oneos-wifi-bridge] exited cleanly; wlan0 restored.");
    0
}
