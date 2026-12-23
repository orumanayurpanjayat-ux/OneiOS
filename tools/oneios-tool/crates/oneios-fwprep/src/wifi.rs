// SPDX-License-Identifier: GPL-3.0-or-later

//! SystemConfiguration Wi-Fi service registration and proxy mirroring (`wifi.go`).

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use plist::{Dictionary, Value};

use crate::flags::FlagSet;
use crate::plistx::{dict, marshal_binary, s, unmarshal};
use crate::util::{errorf, read_file, rename, stat, write_file_atomic_mode, Error, Result};

pub const WIFI_SERVICE_ID: &str = "dev.idroid.en0";
pub const SC_PREFS_REL_PATH: &str = "private/var/preferences/SystemConfiguration/preferences.plist";

pub fn wifi_cmd(args: &[String]) -> Result<()> {
    let mut fl = FlagSet::new("wifi");
    fl.string("root", "", "the root");
    fl.bool("remove", false, "remove the dev.idroid.en0 Wi-Fi service");
    fl.parse(args)?;
    let root = fl.get_str("root");
    if root.is_empty() || fl.narg() != 0 {
        return Err(Error::Usage);
    }
    sync_wifi_service(Path::new(&root), !fl.get_bool("remove"))
}

/// Registers or removes `Setup:/Network/Service/dev.idroid.en0` in iOS's
/// SystemConfiguration `preferences.plist` so `wifid` recognizes `idroid-dns`'s
/// `State:/Network/Service/dev.idroid.en0/IPv4` as `en0`'s primary IPv4 service.
/// When another `en0` service was primary before this sync, its `Proxies` are copied
/// to `dev.idroid.en0` so IPMonitor publishes the system proxy for the service
/// `idroid-dns` exposes. On a first boot before iOS creates `preferences.plist`,
/// this is a no-op.
pub fn sync_wifi_service(root: &Path, enable: bool) -> Result<()> {
    let path = root.join(SC_PREFS_REL_PATH);
    let raw = match read_file(&path) {
        Ok(raw) => raw,
        Err(err) if err.is_not_exist() => return Ok(()),
        Err(err) => return Err(err),
    };
    let mut doc = match unmarshal(&raw).and_then(|v| v.into_dictionary().ok_or_else(|| errorf!("not a dictionary"))) {
        Ok(doc) => doc,
        Err(err) => {
            if !raw.is_empty() && raw.iter().all(|&b| b == 0) {
                // Zero-filled: an interrupted write (or a bad copy of the Data volume) left it
                // with no content. iOS cannot read it either, and it holds nothing to keep: set it
                // aside so the system writes its defaults again, instead of failing every boot.
                let mut corrupt = OsString::from(path.as_os_str());
                corrupt.push(".corrupt");
                if rename(&path, Path::new(&corrupt)).is_err() {
                    return Err(err.wrap(format!("read {SC_PREFS_REL_PATH}")));
                }
                let base = path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
                eprintln!("fwprep: {SC_PREFS_REL_PATH} was zero-filled; kept as {base}.corrupt");
                return Ok(());
            }
            return Err(err.wrap(format!("read {SC_PREFS_REL_PATH}")));
        }
    };

    let Some(cur_set) = doc.get("CurrentSet").and_then(Value::as_string) else {
        return Ok(());
    };
    let Some(set_id) = cur_set.strip_prefix("/Sets/") else {
        return Ok(());
    };
    if set_id.is_empty() {
        return Ok(());
    }
    let set_id = set_id.to_string();
    if doc
        .get("Sets")
        .and_then(Value::as_dictionary)
        .and_then(|sets| sets.get(&set_id))
        .and_then(Value::as_dictionary)
        .is_none()
    {
        return Ok(());
    }

    let mut changed = false;

    if enable {
        // Compute current ServiceOrder snapshot before mutating NetworkServices so we can
        // read the real primary en0 service's Proxies dictionary without borrow conflicts.
        let cur_order: Vec<Value> = doc
            .get("Sets")
            .and_then(Value::as_dictionary)
            .and_then(|sets| sets.get(&set_id))
            .and_then(Value::as_dictionary)
            .and_then(|set| set.get("Network"))
            .and_then(Value::as_dictionary)
            .and_then(|net| net.get("Global"))
            .and_then(Value::as_dictionary)
            .and_then(|global| global.get("IPv4"))
            .and_then(Value::as_dictionary)
            .and_then(|ipv4| ipv4.get("ServiceOrder"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        if !doc.get("NetworkServices").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            doc.insert("NetworkServices".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        let mirrored_proxies = doc
            .get("NetworkServices")
            .and_then(Value::as_dictionary)
            .and_then(|services| primary_service_proxies(services, &cur_order).cloned());

        let services = doc.get_mut("NetworkServices").and_then(Value::as_dictionary_mut).unwrap();
        // iOS can add settings to this service between boots. Update the
        // interface identity in place and keep the other settings and names.
        if !services.get(WIFI_SERVICE_ID).is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            services.insert(WIFI_SERVICE_ID.into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        let svc = services.get_mut(WIFI_SERVICE_ID).and_then(Value::as_dictionary_mut).unwrap();
        if !svc.get("Interface").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            svc.insert("Interface".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        {
            let iface = svc.get_mut("Interface").and_then(Value::as_dictionary_mut).unwrap();
            for (key, value) in [("DeviceName", "en0"), ("Hardware", "AirPort"), ("Type", "Ethernet")] {
                if iface.get(key).and_then(Value::as_string) != Some(value) {
                    iface.insert(key.into(), s(value));
                    changed = true;
                }
            }
            if !iface.contains_key("UserDefinedName") {
                iface.insert("UserDefinedName".into(), s("Wi-Fi"));
                changed = true;
            }
        }
        if !svc.contains_key("UserDefinedName") {
            svc.insert("UserDefinedName".into(), s("Wi-Fi"));
            changed = true;
        }
        // Settings writes proxy changes to the real Wi-Fi service, not to dev.idroid.en0.
        // Mirror that service whenever it has a Proxies dictionary, including the disabled
        // dictionary Settings leaves after the user clears the proxy.
        if let Some(proxies) = mirrored_proxies {
            let proxies_val = Value::Dictionary(proxies);
            if svc.get("Proxies") != Some(&proxies_val) {
                svc.insert("Proxies".into(), proxies_val);
                changed = true;
            }
        }

        let set = doc
            .get_mut("Sets")
            .and_then(Value::as_dictionary_mut)
            .and_then(|sets| sets.get_mut(&set_id))
            .and_then(Value::as_dictionary_mut)
            .unwrap();
        if !set.get("Network").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            set.insert("Network".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        let net_map = set.get_mut("Network").and_then(Value::as_dictionary_mut).unwrap();
        if !net_map.get("Service").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            net_map.insert("Service".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        {
            let set_svc = net_map.get_mut("Service").and_then(Value::as_dictionary_mut).unwrap();
            let want_link = dict([("__LINK__", s(&format!("/NetworkServices/{WIFI_SERVICE_ID}")))]);
            if set_svc.get(WIFI_SERVICE_ID) != Some(&want_link) {
                set_svc.insert(WIFI_SERVICE_ID.into(), want_link);
                changed = true;
            }
        }
        if !net_map.get("Global").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            net_map.insert("Global".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        let global = net_map.get_mut("Global").and_then(Value::as_dictionary_mut).unwrap();
        if !global.get("IPv4").is_some_and(|v| matches!(v, Value::Dictionary(_))) {
            global.insert("IPv4".into(), Value::Dictionary(Dictionary::new()));
            changed = true;
        }
        let ipv4 = global.get_mut("IPv4").and_then(Value::as_dictionary_mut).unwrap();
        let mut new_order = Vec::with_capacity(cur_order.len() + 1);
        new_order.push(s(WIFI_SERVICE_ID));
        for item in &cur_order {
            if item.as_string() == Some(WIFI_SERVICE_ID) {
                continue;
            }
            new_order.push(item.clone());
        }
        if ipv4.get("ServiceOrder").and_then(Value::as_array) != Some(&new_order) {
            ipv4.insert("ServiceOrder".into(), Value::Array(new_order));
            changed = true;
        }
    } else {
        if let Some(services) = doc.get_mut("NetworkServices").and_then(Value::as_dictionary_mut) {
            if services.remove(WIFI_SERVICE_ID).is_some() {
                changed = true;
            }
        }
        if let Some(net_map) = doc
            .get_mut("Sets")
            .and_then(Value::as_dictionary_mut)
            .and_then(|sets| sets.get_mut(&set_id))
            .and_then(Value::as_dictionary_mut)
            .and_then(|set| set.get_mut("Network"))
            .and_then(Value::as_dictionary_mut)
        {
            if let Some(set_svc) = net_map.get_mut("Service").and_then(Value::as_dictionary_mut) {
                if set_svc.remove(WIFI_SERVICE_ID).is_some() {
                    changed = true;
                }
            }
            if let Some(ipv4) = net_map
                .get_mut("Global")
                .and_then(Value::as_dictionary_mut)
                .and_then(|g| g.get_mut("IPv4"))
                .and_then(Value::as_dictionary_mut)
            {
                if let Some(cur_order) = ipv4.get("ServiceOrder").and_then(Value::as_array) {
                    if !cur_order.is_empty() {
                        let new_order: Vec<Value> = cur_order
                            .iter()
                            .filter(|item| item.as_string() != Some(WIFI_SERVICE_ID))
                            .cloned()
                            .collect();
                        if new_order.len() != cur_order.len() {
                            ipv4.insert("ServiceOrder".into(), Value::Array(new_order));
                            changed = true;
                        }
                    }
                }
            }
        }
    }

    if !changed {
        return Ok(());
    }
    let out =
        marshal_binary(&Value::Dictionary(doc)).map_err(|err| err.wrap(format!("marshal {SC_PREFS_REL_PATH}")))?;
    let perm = stat(&path)?.permissions().mode() & 0o777;
    write_file_atomic_mode(&path, &out, if perm == 0 { 0o644 } else { perm })
}

/// Returns the `Proxies` dictionary of the first real `en0` service in `ServiceOrder`.
/// A disabled dictionary (no `HTTPEnable`) is still mirrored so clearing the proxy
/// clears `dev.idroid.en0` too. Missing services and services on other interfaces are skipped.
fn primary_service_proxies<'a>(services: &'a Dictionary, order: &[Value]) -> Option<&'a Dictionary> {
    for item in order {
        let Some(id) = item.as_string() else {
            continue;
        };
        if id == WIFI_SERVICE_ID {
            continue;
        }
        let Some(svc) = services.get(id).and_then(Value::as_dictionary) else {
            continue;
        };
        let Some(iface) = svc.get("Interface").and_then(Value::as_dictionary) else {
            continue;
        };
        if iface.get("DeviceName").and_then(Value::as_string) != Some("en0") {
            continue;
        }
        return svc.get("Proxies").and_then(Value::as_dictionary);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plistx::{int, strs, write_plist};
    use crate::util::testutil::TempDir;
    use std::fs;

    fn read_doc(path: &Path) -> Dictionary {
        unmarshal(&fs::read(path).unwrap()).unwrap().into_dictionary().unwrap()
    }

    #[test]
    fn test_sync_wifi_service_ignores_current_set_without_prefix() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        const SET_ID: &str = "F9010AE2-1709-456F-BAF5-E721C802085C";
        let initial = dict([
            ("CurrentSet", s(SET_ID)),
            ("NetworkServices", dict([])),
            ("Sets", dict([(SET_ID, dict([("Network", dict([("Global", dict([("IPv4", dict([]))]))]))]))])),
        ]);
        write_plist(&path, &initial).unwrap();
        let before = fs::read(&path).unwrap();
        sync_wifi_service(root.path(), true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), before, "malformed CurrentSet was modified");
    }

    #[test]
    fn test_sync_wifi_service_missing_file() {
        let root = TempDir::new();
        sync_wifi_service(root.path(), true).unwrap();
    }

    #[test]
    fn test_sync_wifi_service_zero_filled_preferences() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = vec![0u8; 4096];
        fs::write(&path, &raw).unwrap();
        sync_wifi_service(root.path(), true).unwrap();
        assert!(!path.exists(), "zero-filled preferences.plist should be moved aside");
        let mut corrupt = OsString::from(path.as_os_str());
        corrupt.push(".corrupt");
        let kept = fs::read(Path::new(&corrupt)).unwrap();
        assert_eq!(kept, raw);
    }

    #[test]
    fn test_sync_wifi_service_truncated_preferences_kept() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let raw = b"bplist00\x00\x01";
        fs::write(&path, raw).unwrap();
        assert!(sync_wifi_service(root.path(), true).is_err());
        assert_eq!(fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn test_sync_wifi_service_add_idempotent_and_remove() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        const EXISTING_ID: &str = "E40D1108-3E5F-47E8-B96A-BCFCB75DAF61";
        const SET_ID: &str = "E1FC4270-9AAB-4A24-91C3-8A29BE0824D2";
        let initial = dict([
            ("CurrentSet", s(&format!("/Sets/{SET_ID}"))),
            (
                "NetworkServices",
                dict([(
                    EXISTING_ID,
                    dict([(
                        "Interface",
                        dict([("DeviceName", s("en0")), ("Hardware", s("AirPort")), ("Type", s("Ethernet"))]),
                    )]),
                )]),
            ),
            (
                "Sets",
                dict([(
                    SET_ID,
                    dict([(
                        "Network",
                        dict([
                            ("Global", dict([("IPv4", dict([("ServiceOrder", strs(&[EXISTING_ID]))]))])),
                            (
                                "Service",
                                dict([(
                                    EXISTING_ID,
                                    dict([("__LINK__", s(&format!("/NetworkServices/{EXISTING_ID}")))]),
                                )]),
                            ),
                        ]),
                    )]),
                )]),
            ),
        ]);
        write_plist(&path, &initial).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        sync_wifi_service(root.path(), true).unwrap();
        let first_bytes = fs::read(&path).unwrap();
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let doc = read_doc(&path);
        assert!(doc["NetworkServices"].as_dictionary().unwrap().contains_key(WIFI_SERVICE_ID));
        let order = doc["Sets"].as_dictionary().unwrap()[SET_ID].as_dictionary().unwrap()["Network"]
            .as_dictionary()
            .unwrap()["Global"]
            .as_dictionary()
            .unwrap()["IPv4"]
            .as_dictionary()
            .unwrap()["ServiceOrder"]
            .as_array()
            .unwrap();
        assert_eq!(order, &vec![s(WIFI_SERVICE_ID), s(EXISTING_ID)]);

        // Idempotent second call.
        sync_wifi_service(root.path(), true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), first_bytes);

        // Remove restores original order and deletes dev.idroid.en0.
        wifi_cmd(&["-root".into(), root.path().to_string_lossy().into_owned(), "-remove".into()]).unwrap();
        let doc = read_doc(&path);
        assert!(!doc["NetworkServices"].as_dictionary().unwrap().contains_key(WIFI_SERVICE_ID));
        let order = doc["Sets"].as_dictionary().unwrap()[SET_ID].as_dictionary().unwrap()["Network"]
            .as_dictionary()
            .unwrap()["Global"]
            .as_dictionary()
            .unwrap()["IPv4"]
            .as_dictionary()
            .unwrap()["ServiceOrder"]
            .as_array()
            .unwrap();
        assert_eq!(order, &vec![s(EXISTING_ID)]);
    }

    #[test]
    fn test_sync_wifi_service_mirrors_primary_proxy() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        const EXISTING_ID: &str = "E40D1108-3E5F-47E8-B96A-BCFCB75DAF61";
        const SET_ID: &str = "E1FC4270-9AAB-4A24-91C3-8A29BE0824D2";
        let proxy = dict([
            ("HTTPEnable", int(1)),
            ("HTTPProxy", s("192.0.2.10")),
            ("HTTPPort", int(8089)),
            ("HTTPSEnable", int(1)),
            ("HTTPSProxy", s("192.0.2.10")),
            ("HTTPSPort", int(8089)),
        ]);
        let initial = dict([
            ("CurrentSet", s(&format!("/Sets/{SET_ID}"))),
            (
                "NetworkServices",
                dict([(
                    EXISTING_ID,
                    dict([
                        (
                            "Interface",
                            dict([("DeviceName", s("en0")), ("Hardware", s("AirPort")), ("Type", s("Ethernet"))]),
                        ),
                        ("Proxies", proxy.clone()),
                    ]),
                )]),
            ),
            (
                "Sets",
                dict([(
                    SET_ID,
                    dict([(
                        "Network",
                        dict([
                            ("Global", dict([("IPv4", dict([("ServiceOrder", strs(&[EXISTING_ID]))]))])),
                            (
                                "Service",
                                dict([(
                                    EXISTING_ID,
                                    dict([("__LINK__", s(&format!("/NetworkServices/{EXISTING_ID}")))]),
                                )]),
                            ),
                        ]),
                    )]),
                )]),
            ),
        ]);
        write_plist(&path, &initial).unwrap();

        sync_wifi_service(root.path(), true).unwrap();
        let mut doc = read_doc(&path);
        {
            let services = doc["NetworkServices"].as_dictionary().unwrap();
            assert_eq!(
                services[WIFI_SERVICE_ID].as_dictionary().unwrap().get("Proxies"),
                services[EXISTING_ID].as_dictionary().unwrap().get("Proxies")
            );
        }

        // Settings writes to the real Wi-Fi service, so its new value must replace a stale value on dev.idroid.en0.
        {
            let services = doc.get_mut("NetworkServices").unwrap().as_dictionary_mut().unwrap();
            services
                .get_mut(WIFI_SERVICE_ID)
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .get_mut("Proxies")
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .insert("HTTPProxy".into(), s("127.0.0.1"));
            services
                .get_mut(EXISTING_ID)
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .get_mut("Proxies")
                .unwrap()
                .as_dictionary_mut()
                .unwrap()
                .insert("HTTPProxy".into(), s("192.0.2.20"));
        }
        write_plist(&path, &Value::Dictionary(doc)).unwrap();
        sync_wifi_service(root.path(), true).unwrap();
        let mut doc = read_doc(&path);
        assert_eq!(
            doc["NetworkServices"].as_dictionary().unwrap()[WIFI_SERVICE_ID].as_dictionary().unwrap()["Proxies"]
                .as_dictionary()
                .unwrap()["HTTPProxy"]
                .as_string(),
            Some("192.0.2.20")
        );

        // Clearing the proxy leaves a disabled Proxies dictionary on the real service; dev.idroid.en0 must mirror it.
        doc.get_mut("NetworkServices")
            .unwrap()
            .as_dictionary_mut()
            .unwrap()
            .get_mut(EXISTING_ID)
            .unwrap()
            .as_dictionary_mut()
            .unwrap()
            .insert("Proxies".into(), dict([("ExceptionsList", strs(&["*.local"])), ("FTPPassive", int(1))]));
        write_plist(&path, &Value::Dictionary(doc)).unwrap();
        sync_wifi_service(root.path(), true).unwrap();
        let doc = read_doc(&path);
        let got_proxies = doc["NetworkServices"].as_dictionary().unwrap()[WIFI_SERVICE_ID].as_dictionary().unwrap()
            ["Proxies"]
            .as_dictionary()
            .unwrap();
        assert!(!got_proxies.contains_key("HTTPEnable"));
        assert_eq!(got_proxies.get("FTPPassive").and_then(Value::as_signed_integer), Some(1));
    }

    #[test]
    fn test_sync_wifi_service_skips_missing_and_non_en0_services() {
        let root = TempDir::new();
        let path = root.join(SC_PREFS_REL_PATH);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        const OTHER_ID: &str = "B9E1B4B0-1A2B-4C3D-8E4F-111111111111";
        const EN0_ID: &str = "C0E2B5C1-2B3C-4D4E-9F50-222222222222";
        const SET_ID: &str = "D1F3C6D2-3C4D-4E5F-A061-333333333333";
        const MISSING: &str = "00000000-0000-0000-0000-000000000000";
        let initial = dict([
            ("CurrentSet", s(&format!("/Sets/{SET_ID}"))),
            (
                "NetworkServices",
                dict([
                    (
                        OTHER_ID,
                        dict([
                            (
                                "Interface",
                                dict([("DeviceName", s("en1")), ("Hardware", s("AirPort")), ("Type", s("Ethernet"))]),
                            ),
                            (
                                "Proxies",
                                dict([("HTTPEnable", int(1)), ("HTTPProxy", s("192.0.2.30")), ("HTTPPort", int(8089))]),
                            ),
                        ]),
                    ),
                    (
                        EN0_ID,
                        dict([
                            (
                                "Interface",
                                dict([("DeviceName", s("en0")), ("Hardware", s("AirPort")), ("Type", s("Ethernet"))]),
                            ),
                            (
                                "Proxies",
                                dict([("HTTPEnable", int(1)), ("HTTPProxy", s("192.0.2.40")), ("HTTPPort", int(8089))]),
                            ),
                        ]),
                    ),
                ]),
            ),
            (
                "Sets",
                dict([(
                    SET_ID,
                    dict([(
                        "Network",
                        dict([
                            ("Global", dict([("IPv4", dict([("ServiceOrder", strs(&[MISSING, OTHER_ID, EN0_ID]))]))])),
                            (
                                "Service",
                                dict([
                                    (OTHER_ID, dict([("__LINK__", s(&format!("/NetworkServices/{OTHER_ID}")))])),
                                    (EN0_ID, dict([("__LINK__", s(&format!("/NetworkServices/{EN0_ID}")))])),
                                ]),
                            ),
                        ]),
                    )]),
                )]),
            ),
        ]);
        write_plist(&path, &initial).unwrap();
        sync_wifi_service(root.path(), true).unwrap();
        let doc = read_doc(&path);
        assert_eq!(
            doc["NetworkServices"].as_dictionary().unwrap()[WIFI_SERVICE_ID].as_dictionary().unwrap()["Proxies"]
                .as_dictionary()
                .unwrap()["HTTPProxy"]
                .as_string(),
            Some("192.0.2.40")
        );
        let order = doc["Sets"].as_dictionary().unwrap()[SET_ID].as_dictionary().unwrap()["Network"]
            .as_dictionary()
            .unwrap()["Global"]
            .as_dictionary()
            .unwrap()["IPv4"]
            .as_dictionary()
            .unwrap()["ServiceOrder"]
            .as_array()
            .unwrap();
        assert_eq!(order, &vec![s(WIFI_SERVICE_ID), s(MISSING), s(OTHER_ID), s(EN0_ID)]);
    }
}
