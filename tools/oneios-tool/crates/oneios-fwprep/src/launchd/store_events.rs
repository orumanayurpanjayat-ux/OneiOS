// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep stock wakeups for Store and Music work that can finish after a
//! client exits. Copy the whole registration: its key can differ from the
//! delivered notification, and downloads have per-job client identifiers.

use plist::{Dictionary, Value};

const WEATHERD: &str = "com.apple.weatherd";
const NOTIFY: &str = "com.apple.notifyd.matching";
const DIST: &str = "com.apple.distnoted.matching";
const TRUSTED: &str = "com.apple.distnoted.matching.trusted";
const DOWNLOAD: &str = "com.apple.nsurlsessiond-events";
const CHANGE: &str = "com.apple.itunesstored.accountschanged";
const FAMILY: &str = "com.apple.family.family_updated";
const REGISTER: &str = "com.apple.LaunchServices.applicationRegistered";
const UNREGISTER: &str = "com.apple.LaunchServices.applicationUnregistered";

// Match all three keys. Never grant another job the same wakeup just because
// it uses a similarly named event or a shared delivery mechanism.
const RULES: &[(&str, &str, &[&str])] = &[
    ("com.apple.appstored", DOWNLOAD, &["LaunchOnDemand"]),
    ("com.apple.itunesstored", DOWNLOAD, &["LaunchOnDemand"]),
    ("com.apple.amsaccountsd", DOWNLOAD, &["LaunchOnDemand"]),
    ("com.apple.managedappdistributiond", DOWNLOAD, &["LaunchOnDemand"]),
    ("com.apple.passd", DOWNLOAD, &["LaunchOnDemand"]),
    ("com.apple.appleaccountd", "com.apple.accounts.changes", &["AppleAccountChanges"]),
    (
        "com.apple.appleaccountd",
        DIST,
        &["com.apple.authkit.trusted-device-list-changed", "com.apple.authkit.device-list-category-changed"],
    ),
    ("com.apple.askpermissiond", "com.apple.usernotificationcenter.matching", &["askpermissiond"]),
    (
        "com.apple.appstored",
        NOTIFY,
        &["com.apple.StoreServices.StorefrontChanged", "com.apple.itunesstored.invalidatebags"],
    ),
    (
        "com.apple.appstored",
        TRUSTED,
        &[REGISTER, UNREGISTER, "com.apple.appstored.ASDItunesAccountDidChangeNotification"],
    ),
    (
        "com.apple.appstored",
        DIST,
        &[
            REGISTER,
            UNREGISTER,
            "com.apple.appstored.ASDAppleIDDidChangeNotification",
            "com.apple.managedconfiguration.effectivesettingschanged",
            "com.lsinstallprogress.appcontrols.pause",
            "com.lsinstallprogress.appcontrols.resume",
            "com.lsinstallprogress.appcontrols.cancel",
            "com.lsinstallprogress.appcontrols.prioritize",
        ],
    ),
    ("com.apple.storekitd", DIST, &[REGISTER, UNREGISTER, "com.apple.storekit.accountchangednotification"]),
    ("com.apple.storekitd", TRUSTED, &["ApplicationRegistered", "ApplicationUnregistered"]),
    ("com.apple.itunesstored", NOTIFY, &["com.apple.itunesstored.invalidatebags"]),
    ("com.apple.itunesstored", DIST, &[REGISTER, UNREGISTER]),
    (
        "com.apple.amsaccountsd",
        NOTIFY,
        &[
            "com.apple.StoreServices.SSAccountStore.activeaccountchanged",
            "com.apple.AppleMediaServices.accountCachedData.dataUpdated",
            "com.apple.AppleMediaServices.activeicloudaccountchanged",
            "com.apple.authkit.simple-profile-list-changed",
            "com.apple.ams.privateListeningChanged",
        ],
    ),
    (
        "com.apple.amsengagementd",
        NOTIFY,
        &[
            FAMILY,
            "com.apple.appstored.AppStoreSubEntitlementsCacheUpdated",
            "com.apple.appstored.MusicSubEntitlementsCacheUpdated",
        ],
    ),
    (
        "com.apple.amsengagementd",
        DIST,
        &["com.apple.itunescloud.ICMusicSubscriptionStatusDidChangeDistributedNotification"],
    ),
    (
        "com.apple.atc",
        NOTIFY,
        &[
            CHANGE,
            "com.apple.Music-keeplocalstatuschanged",
            "com.apple.mobileipod.keeplocalstatechanged",
            "com.apple.Music-AllowsCellularDataDownloads",
            "com.apple.itunescloudd.artworkDownloadsDidCompleteNotification",
        ],
    ),
    (
        "com.apple.itunescloudd",
        NOTIFY,
        &[
            CHANGE,
            FAMILY,
            "com.apple.mobileipod.libraryimportdidfinish",
            "com.apple.itunesstored.autodownloaddefaultschange",
            "com.apple.managedconfiguration.restrictionchanged",
        ],
    ),
    ("com.apple.itunescloudd", DIST, &["com.apple.StoreServices.SSVFamilyContentDeletionNotification"]),
    ("com.apple.medialibraryd", NOTIFY, &["com.apple.UserProfiles.ProfileStoreDidUpdate"]),
];

pub(super) fn has_rules(label: &str) -> bool {
    label == WEATHERD || RULES.iter().any(|&(job, _, _)| label == job)
}

fn selected(stock: &Dictionary) -> Option<Value> {
    let label = stock.get("Label")?.as_string()?;
    let events = stock.get("LaunchEvents")?.as_dictionary()?;
    // On iOS, weatherd relies on the firmware's XPC activity and background
    // URL session events to wake before Weather opens (iDroid #2592).
    if label == WEATHERD {
        return Some(Value::Dictionary(events.clone()));
    }
    let mut keep = Dictionary::new();
    for &(job, stream, names) in RULES {
        if job != label {
            continue;
        }
        let Some(group) = events.get(stream).and_then(Value::as_dictionary) else { continue };
        let mut matches = Dictionary::new();
        for &name in names {
            if let Some(value @ Value::Dictionary(_)) = group.get(name) {
                matches.insert(name.into(), value.clone());
            }
        }
        if !matches.is_empty() {
            keep.insert(stream.into(), Value::Dictionary(matches));
        }
    }
    (!keep.is_empty()).then_some(Value::Dictionary(keep))
}

pub(super) fn prune(job: &mut Dictionary, watch: bool) {
    if let Some(events) = (!watch).then(|| selected(job)).flatten() {
        job.insert("LaunchEvents".into(), events);
    } else {
        job.remove("LaunchEvents");
    }
}

/// Older native caches deleted the entire LaunchEvents key. Do not overwrite
/// locally supplied events (including an empty dictionary) or a replacement job.
pub(super) fn restore(current: &mut Dictionary, stock: &Dictionary) -> bool {
    if current.contains_key("LaunchEvents")
        || ["Label", "Program", "ProgramArguments", "UserName"]
            .iter()
            .any(|&field| current.get(field) != stock.get(field))
    {
        return false;
    }
    let Some(events) = selected(stock) else { return false };
    current.insert("LaunchEvents".into(), events);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plistx::{dict, s};

    #[test]
    fn music_download_wakeup_keeps_the_firmware_payload_and_stream() {
        let name = "com.apple.Music-keeplocalstatuschanged";
        let value = dict([("Notification", s("com.apple.atc.xpc.runkeeplocaltask"))]);
        let expected = dict([(NOTIFY, dict([(name, value.clone())]))]);
        let events = dict([
            (NOTIFY, dict([(name, value.clone()), ("com.apple.springboard.pluggedin", dict([]))])),
            (DIST, dict([(name, value)])),
        ]);
        let mut job = dict([("Label", s("com.apple.atc")), ("LaunchEvents", events)]).into_dictionary().unwrap();
        let mut watch = job.clone();
        prune(&mut watch, true);
        assert!(!watch.contains_key("LaunchEvents"));
        prune(&mut job, false);
        assert_eq!(job["LaunchEvents"], expected);
        prune(&mut job, false);
        assert_eq!(job["LaunchEvents"], expected);
    }

    #[test]
    fn each_stream_is_unique_and_all_rules_require_a_stock_registration() {
        let mut seen = std::collections::HashSet::new();
        for &(label, stream, names) in RULES {
            assert!(seen.insert((label, stream)));
            let mut job = dict([("Label", s(label))]).into_dictionary().unwrap();
            assert!(selected(&job).is_none());
            for &name in names {
                let event = dict([(stream, dict([(name, dict([]))]))]);
                job.insert("LaunchEvents".into(), event.clone());
                assert_eq!(selected(&job), Some(event));
            }
            job.insert("LaunchEvents".into(), dict([(stream, dict([(names[0], s("malformed"))]))]));
            assert!(selected(&job).is_none());
        }
    }

    #[test]
    fn weatherd_keeps_firmware_launch_events_on_ios_only() {
        let events = dict([
            ("com.apple.xpc.activity", dict([("com.apple.weather.refresh", dict([]))])),
            (DOWNLOAD, dict([("com.apple.weatherd.bg", dict([]))])),
        ]);
        let mut ios = dict([("Label", s(WEATHERD)), ("LaunchEvents", events.clone())]).into_dictionary().unwrap();
        let mut watch = ios.clone();
        prune(&mut ios, false);
        assert_eq!(ios.get("LaunchEvents"), Some(&events));
        prune(&mut watch, true);
        assert!(!watch.contains_key("LaunchEvents"));

        // Job without LaunchEvents stays without one.
        let mut plain = dict([("Label", s(WEATHERD))]).into_dictionary().unwrap();
        prune(&mut plain, false);
        assert!(!plain.contains_key("LaunchEvents"));
        assert!(has_rules(WEATHERD));
    }
}
