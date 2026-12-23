// SPDX-License-Identifier: GPL-3.0-or-later

//! macOS Ethernet IPv4 and DNS synchronization from iDroid's `tools/fwprep/macnet.go`.

use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use plist::{Dictionary, Value};

use crate::plistx::{b, dict, marshal_binary, marshal_xml, s, unmarshal};
use crate::util::{errorf, read_file, stat, write_file_atomic_mode, Result};

pub const MAC_SC_PREFS_REL_PATH: &str = "Library/Preferences/SystemConfiguration/preferences.plist";
/// Marks an en0 IPv4 configuration this file wrote, so a later boot may move it to the
/// next network's address while a configuration the user made stays theirs.
pub const MAC_AUTO_IPV4_KEY: &str = "dev.idroid.auto";
/// Records the exact DNS ServerAddresses list this file last wrote, so later boots can
/// update or clear it (e.g. when Android Private DNS becomes active) while leaving any
/// user-configured or user-edited DNS servers untouched.
pub const MAC_AUTO_DNS_KEY: &str = "dev.idroid.auto-dns";

/// The Android default network's IPv4 address, as the host writes it beside the root
/// before every boot (`network-v4`: address, mask, gateway, flags (bit 0: has-default),
/// each 4 bytes in network order), and its DNS servers (`network-dns`, one per line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacIpv4 {
    pub addr: Ipv4Addr,
    pub mask: Ipv4Addr,
    pub router: Option<Ipv4Addr>,
    pub dns: Vec<String>,
}

/// Returns the host's outbound IPv4 source address for an Internet destination,
/// matching `kernel/bsd_if.cpp`'s unconnected UDP connect probe (sends no packet).
pub fn default_mac_ipv4_source() -> Option<Ipv4Addr> {
    let sock = UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:80").ok()?;
    match sock.local_addr().ok()? {
        SocketAddr::V4(v4) => Some(*v4.ip()),
        SocketAddr::V6(_) => None,
    }
}

pub fn read_mac_ipv4(home: &Path, ipv4_source: Option<&dyn Fn() -> Option<Ipv4Addr>>) -> Result<Option<MacIpv4>> {
    let raw = match read_file(home.join("network-v4")) {
        Ok(raw) => raw,
        Err(err) if err.is_not_exist() => return Ok(None),
        Err(err) => return Err(err),
    };
    if raw.len() % 16 != 0 {
        return Err(errorf!("network-v4 has {} trailing bytes", raw.len() % 16));
    }
    let mut candidates = Vec::new();
    for chunk in raw.chunks_exact(16) {
        let flags = u32::from_be_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
        if flags & 1 == 0 {
            continue; // an address with no default route reaches no Internet
        }
        let addr = Ipv4Addr::new(chunk[0], chunk[1], chunk[2], chunk[3]);
        if addr.is_unspecified() {
            continue;
        }
        let mask = Ipv4Addr::new(chunk[4], chunk[5], chunk[6], chunk[7]);
        let gw = Ipv4Addr::new(chunk[8], chunk[9], chunk[10], chunk[11]);
        let router = (!gw.is_unspecified()).then_some(gw);
        candidates.push(MacIpv4 { addr, mask, router, dns: Vec::new() });
    }
    if candidates.is_empty() {
        return Ok(None);
    }
    let mut chosen = candidates[0].clone();
    if candidates.len() > 1 {
        if let Some(src) = ipv4_source.and_then(|f| f()) {
            if let Some(found) = candidates.into_iter().find(|cand| cand.addr == src) {
                chosen = found;
            }
        }
    }
    match read_file(home.join("network-dns")) {
        Ok(dns_raw) => {
            let text = String::from_utf8_lossy(&dns_raw);
            for token in text.split_whitespace() {
                if token.contains(':') {
                    continue;
                }
                if let Ok(ip4) = token.parse::<Ipv4Addr>() {
                    chosen.dns.push(ip4.to_string());
                }
            }
        }
        Err(err) if err.is_not_exist() => {}
        Err(err) => return Err(err),
    }
    Ok(Some(chosen))
}

/// Gives macOS's `en0` service Android's IPv4 address by hand. Its DHCP client cannot run
/// here (an Android app may not bind port 68), so `en0` stays without an address and macOS
/// shows no network at all, though ikernel carries its sockets over Android's connection.
/// A service the user set up by hand (or without an IPv4 configuration) is left alone; one
/// still on DHCP, or one this function set up on an earlier boot, follows Android's network
/// of this boot. DNS ownership is tracked independently of IPv4 so custom or edited DNS
/// servers are preserved while auto-installed servers follow `network-dns` (and are cleared
/// when Android Private DNS publishes an empty list). With no network at boot the file stays
/// as it is.
pub fn sync_mac_ethernet(root: &Path) -> Result<()> {
    sync_mac_ethernet_with_source(root, Some(&default_mac_ipv4_source))
}

pub fn sync_mac_ethernet_with_source(root: &Path, ipv4_source: Option<&dyn Fn() -> Option<Ipv4Addr>>) -> Result<()> {
    let path = root.join(MAC_SC_PREFS_REL_PATH);
    let raw = match read_file(&path) {
        Ok(raw) => raw,
        Err(err) if err.is_not_exist() => return Ok(()),
        Err(err) => return Err(err),
    };
    let Some(home) = root.parent() else {
        return Ok(());
    };
    let Some(v) = read_mac_ipv4(home, ipv4_source)? else {
        return Ok(());
    };
    let is_binary = raw.starts_with(b"bplist");
    let mut doc = unmarshal(&raw)
        .map_err(|err| err.wrap(format!("read {MAC_SC_PREFS_REL_PATH}")))?
        .into_dictionary()
        .ok_or_else(|| errorf!("read {MAC_SC_PREFS_REL_PATH}: expected dictionary"))?;

    let mut changed = false;
    if let Some(services) = doc.get_mut("NetworkServices").and_then(Value::as_dictionary_mut) {
        for raw_svc in services.values_mut() {
            let Some(svc) = raw_svc.as_dictionary_mut() else {
                continue;
            };
            let is_en0 = svc
                .get("Interface")
                .and_then(Value::as_dictionary)
                .and_then(|iface| iface.get("DeviceName"))
                .and_then(Value::as_string)
                == Some("en0");
            if !is_en0 {
                continue;
            }
            let (method, auto_managed) = match svc.get("IPv4").and_then(Value::as_dictionary) {
                Some(ipv4) => {
                    let m = ipv4.get("ConfigMethod").and_then(Value::as_string).unwrap_or("");
                    let managed =
                        m == "Manual" && ipv4.get(MAC_AUTO_IPV4_KEY).and_then(Value::as_boolean) == Some(true);
                    (m.to_owned(), managed)
                }
                None => (String::new(), false),
            };
            if method != "DHCP" && !auto_managed {
                continue;
            }
            let mut want = Dictionary::new();
            want.insert("ConfigMethod".into(), s("Manual"));
            want.insert("Addresses".into(), Value::Array(vec![s(&v.addr.to_string())]));
            want.insert("SubnetMasks".into(), Value::Array(vec![s(&v.mask.to_string())]));
            want.insert(MAC_AUTO_IPV4_KEY.into(), b(true));
            if let Some(router) = v.router {
                want.insert("Router".into(), s(&router.to_string()));
            }
            let want_val = Value::Dictionary(want);
            if svc.get("IPv4") != Some(&want_val) {
                svc.insert("IPv4".into(), want_val);
                changed = true;
            }
            if sync_mac_dns(svc, &v.dns) {
                changed = true;
            }
        }
    }
    if !changed {
        return Ok(());
    }
    let val = Value::Dictionary(doc);
    let out = if is_binary {
        marshal_binary(&val).map_err(|err| err.wrap(format!("marshal {MAC_SC_PREFS_REL_PATH}")))?
    } else {
        marshal_xml(&val).map_err(|err| err.wrap(format!("marshal {MAC_SC_PREFS_REL_PATH}")))?
    };
    let mode = stat(&path)?.permissions().mode() & 0o777;
    write_file_atomic_mode(&path, &out, mode)
}

/// Updates `svc`'s DNS `ServerAddresses` only when the list is unconfigured or still matches
/// the last list fwprep installed. An empty `want_dns` clears fwprep-installed servers (for
/// Android Private DNS) while leaving user-configured servers alone.
pub fn sync_mac_dns(svc: &mut Dictionary, want_dns: &[String]) -> bool {
    let (unconfigured, owned, has_auto_key) = match svc.get("DNS").and_then(Value::as_dictionary) {
        Some(dns) => {
            let cur_val = dns.get("ServerAddresses");
            let cur_servers = cur_val.and_then(Value::as_array);
            let auto_val = dns.get(MAC_AUTO_DNS_KEY);
            let auto_servers = auto_val.and_then(Value::as_array);
            let unconfigured = cur_val.is_none() || cur_servers.is_some_and(Vec::is_empty);
            let owned = matches!((cur_servers, auto_servers), (Some(cur), Some(auto)) if cur == auto);
            (unconfigured, owned, auto_val.is_some())
        }
        None => (true, false, false),
    };

    if !unconfigured && !owned {
        // User owns ServerAddresses (either pre-existing on DHCP or edited since last boot).
        // Drop any stale ownership marker without touching ServerAddresses.
        if has_auto_key {
            if let Some(dns) = svc.get_mut("DNS").and_then(Value::as_dictionary_mut) {
                dns.remove(MAC_AUTO_DNS_KEY);
                return true;
            }
        }
        return false;
    }

    if want_dns.is_empty() {
        let Some(dns) = svc.get_mut("DNS").and_then(Value::as_dictionary_mut) else {
            return false;
        };
        let mut changed = false;
        if owned {
            dns.remove("ServerAddresses");
            changed = true;
        }
        if has_auto_key {
            dns.remove(MAC_AUTO_DNS_KEY);
            changed = true;
        }
        return changed;
    }

    if !svc.get("DNS").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
        svc.insert("DNS".into(), dict([]));
    }
    let dns = svc.get_mut("DNS").and_then(Value::as_dictionary_mut).unwrap();
    let servers = Value::Array(want_dns.iter().map(|d| s(d)).collect());
    if dns.get("ServerAddresses") == Some(&servers) && dns.get(MAC_AUTO_DNS_KEY) == Some(&servers) {
        return false;
    }
    dns.insert("ServerAddresses".into(), servers.clone());
    dns.insert(MAC_AUTO_DNS_KEY.into(), servers);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plistx::{strs, write_plist, write_xml_plist};
    use crate::util::testutil::TempDir;
    use crate::util::{mkdir_all, write_file};

    fn v4_entry(ip: [u8; 4], mask: [u8; 4], gw: [u8; 4], flags: u32) -> [u8; 16] {
        let mut buf = [0u8; 16];
        buf[0..4].copy_from_slice(&ip);
        buf[4..8].copy_from_slice(&mask);
        buf[8..12].copy_from_slice(&gw);
        buf[12..16].copy_from_slice(&flags.to_be_bytes());
        buf
    }

    fn prefs_doc(en0_ipv4: Value, en0_dns: Option<Value>) -> Value {
        let mut svc = Dictionary::new();
        svc.insert("Interface".into(), dict([("DeviceName", s("en0"))]));
        svc.insert("IPv4".into(), en0_ipv4);
        if let Some(dns) = en0_dns {
            svc.insert("DNS".into(), dns);
        }
        let mut en1 = Dictionary::new();
        en1.insert("Interface".into(), dict([("DeviceName", s("en1"))]));
        en1.insert("IPv4".into(), dict([("ConfigMethod", s("DHCP"))]));
        dict([("NetworkServices", dict([("SVC-0", Value::Dictionary(svc)), ("SVC-1", Value::Dictionary(en1))]))])
    }

    #[test]
    fn sync_mac_ethernet_updates_dhcp_tracks_auto_and_preserves_manual() {
        let tmp = TempDir::new();
        let root = tmp.join("mac-root");
        let prefs_path = root.join(MAC_SC_PREFS_REL_PATH);
        mkdir_all(prefs_path.parent().unwrap(), 0o755).unwrap();

        // Start with en0 on DHCP, XML format.
        write_xml_plist(&prefs_path, &prefs_doc(dict([("ConfigMethod", s("DHCP"))]), None)).unwrap();
        write_file(
            tmp.join("network-v4"),
            &v4_entry([192, 168, 1, 50], [255, 255, 255, 0], [192, 168, 1, 1], 1),
            0o644,
        )
        .unwrap();
        write_file(tmp.join("network-dns"), b"8.8.8.8\n2001:4860:4860::8888\n1.1.1.1\n", 0o644).unwrap();

        sync_mac_ethernet_with_source(&root, None).unwrap();

        let raw = read_file(&prefs_path).unwrap();
        assert!(raw.starts_with(b"<?xml"), "XML format must be preserved");
        let doc = unmarshal(&raw).unwrap().into_dictionary().unwrap();
        let svcs = doc["NetworkServices"].as_dictionary().unwrap();
        let en0 = svcs["SVC-0"].as_dictionary().unwrap();
        let ipv4 = en0["IPv4"].as_dictionary().unwrap();
        assert_eq!(ipv4["ConfigMethod"], s("Manual"));
        assert_eq!(ipv4["Addresses"], strs(&["192.168.1.50"]));
        assert_eq!(ipv4["SubnetMasks"], strs(&["255.255.255.0"]));
        assert_eq!(ipv4["Router"], s("192.168.1.1"));
        assert_eq!(ipv4[MAC_AUTO_IPV4_KEY], b(true));
        let dns = en0["DNS"].as_dictionary().unwrap();
        assert_eq!(dns["ServerAddresses"], strs(&["8.8.8.8", "1.1.1.1"]));
        assert_eq!(dns[MAC_AUTO_DNS_KEY], strs(&["8.8.8.8", "1.1.1.1"]));
        // Unrelated en1 stays on DHCP.
        assert_eq!(svcs["SVC-1"].as_dictionary().unwrap()["IPv4"].as_dictionary().unwrap()["ConfigMethod"], s("DHCP"));

        // Network changes IP and Private DNS clears network-dns -> both follow.
        let mut two = Vec::new();
        two.extend_from_slice(&v4_entry([10, 0, 0, 2], [255, 255, 0, 0], [10, 0, 0, 1], 1));
        two.extend_from_slice(&v4_entry([172, 16, 0, 9], [255, 255, 255, 0], [172, 16, 0, 1], 1));
        write_file(tmp.join("network-v4"), &two, 0o644).unwrap();
        write_file(tmp.join("network-dns"), b"", 0o644).unwrap();
        let pick_second = || Some(Ipv4Addr::new(172, 16, 0, 9));
        sync_mac_ethernet_with_source(&root, Some(&pick_second)).unwrap();

        let doc = unmarshal(&read_file(&prefs_path).unwrap()).unwrap().into_dictionary().unwrap();
        let en0 = doc["NetworkServices"].as_dictionary().unwrap()["SVC-0"].as_dictionary().unwrap();
        assert_eq!(en0["IPv4"].as_dictionary().unwrap()["Addresses"], strs(&["172.16.0.9"]));
        assert!(!en0["DNS"].as_dictionary().unwrap().contains_key("ServerAddresses"));
        assert!(!en0["DNS"].as_dictionary().unwrap().contains_key(MAC_AUTO_DNS_KEY));

        // User-configured manual IPv4 (no dev.idroid.auto) is untouched.
        let manual = dict([
            ("ConfigMethod", s("Manual")),
            ("Addresses", strs(&["10.9.9.9"])),
            ("SubnetMasks", strs(&["255.255.255.0"])),
        ]);
        write_plist(&prefs_path, &prefs_doc(manual.clone(), Some(dict([("ServerAddresses", strs(&["9.9.9.9"]))]))))
            .unwrap();
        sync_mac_ethernet_with_source(&root, None).unwrap();
        let after = unmarshal(&read_file(&prefs_path).unwrap()).unwrap().into_dictionary().unwrap();
        let en0 = after["NetworkServices"].as_dictionary().unwrap()["SVC-0"].as_dictionary().unwrap();
        assert_eq!(en0["IPv4"], manual);
        assert_eq!(en0["DNS"].as_dictionary().unwrap()["ServerAddresses"], strs(&["9.9.9.9"]));
    }

    #[test]
    fn sync_mac_dns_preserves_user_edited_servers_and_drops_stale_marker() {
        let mut svc = Dictionary::new();
        svc.insert(
            "DNS".into(),
            dict([("ServerAddresses", strs(&["9.9.9.9"])), (MAC_AUTO_DNS_KEY, strs(&["8.8.8.8"]))]),
        );
        assert!(sync_mac_dns(&mut svc, &["1.1.1.1".into()]));
        let dns = svc["DNS"].as_dictionary().unwrap();
        assert_eq!(dns["ServerAddresses"], strs(&["9.9.9.9"]));
        assert!(!dns.contains_key(MAC_AUTO_DNS_KEY));
        // Second call is a no-op.
        assert!(!sync_mac_dns(&mut svc, &["1.1.1.1".into()]));
    }
}
