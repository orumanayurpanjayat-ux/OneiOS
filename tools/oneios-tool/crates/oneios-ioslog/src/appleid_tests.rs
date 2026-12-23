use super::*;

/// Lines as `ioslog show` writes them, by hand (no Apple file), in the shapes docs/userland.md records for the
/// S24 Ultra 24B156 sign-ins of 2026-12-04 and 2026-12-16.
const IOSLOG: &str = "\
2026-12-16 10:00:00.100000Z akd[169] Default [com.apple.authkit:anisette] Kicking off Anisette provisioning....
2026-12-16 10:00:00.200000Z akd[169] Error [com.apple.authkit:anisette] ADIGetIDMSRouting failed! Error: -45059
2026-12-16 10:00:00.300000Z adid[228] Error [com.apple.adid:core] Error A4: 4294922244
2026-12-16 10:00:01.000000Z akd[169] Default [com.apple.authkit:anisette] Start provisioning response code: 200
2026-12-16 10:00:01.100000Z akd[169] Default [com.apple.authkit:anisette] ADIProvisioningStart succeeded!
2026-12-16 10:00:02.000000Z akd[169] Error [com.apple.authkit:anisette] ADIProvisioningEnd failed. Error: -43004
2026-12-16 10:00:02.100000Z akd[169] Error [com.apple.authkit:anisette] Provisioning failed. No Anisette for you today! Error Domain=AKAnisetteError Code=-8004 \"(null)\" UserInfo={NSUnderlyingError=0x1 {Error Domain=AKUnderlyingADIErrors Code=-43004 \"(null)\"}}
2026-12-16 10:00:03.000000Z ctkd[90] Error [com.apple.ctk:acm] ACMContextCreate failed: -5
2026-12-16 10:00:04.000000Z akd[169] Error [com.apple.authkit:core] Authentication failed for user someone@example.com: Error Domain=AKAuthenticationError Code=-7018 \"(null)\" UserInfo={NSUnderlyingError=0x2 {Error Domain=AKAnisetteError Code=-8004 \"(null)\" UserInfo={NSUnderlyingError=0x3 {Error Domain=AKUnderlyingADIErrors Code=-43004 \"(null)\"}}}}
2026-12-16 10:00:05.000000Z akd[169] Default [com.apple.authkit:anisette] Start provisioning response code: 503
2026-12-16 10:00:06.000000Z SpringBoard[30] Default [com.apple.UIKit:EventDispatch] Error Domain=NSURLErrorDomain Code=-1004 \"not ours\"
";

/// xnuhost.log lines of a native iKernel session with the kernel's Apple ID lines.
const XNUHOST: &str = "\
[ 12218.493] xnuhost I thermal: the SoC rule: heavy from 95.0 C
[ 12280.578] xnuhost I ikernel: appleid: adid[228] IOKit lookup failed: no service: <dict><key>IOProviderClass</key><string>FairPlayIOKit</string></dict>
[ 12281.000] xnuhost I ikernel: appleid: fairplayd.H2[230] exit(0)
";

fn scan() -> Scan {
    let mut scan = Scan::new();
    crate::health::each_text_entry(IOSLOG.as_bytes(), |t, p, m, r| scan.add(Some(t), p, m, r)).unwrap();
    for line in XNUHOST.lines() {
        scan.add(None, "kernel", line, line);
    }
    scan
}

fn step<'a>(json: &'a Value, name: &str) -> &'a Value {
    json["steps"].as_array().unwrap().iter().find(|s| s["step"] == name).unwrap()
}

#[test]
fn the_first_step_that_only_failed_is_where_sign_in_stopped() {
    let json = scan().json(&["test".to_string()]);
    assert_eq!(json["schema"], "oneios-appleid/1");
    // FairPlay found no service (the kernel's line) before Anisette's end failed.
    assert_eq!(json["stopped"]["step"], "fairplay");
    assert_eq!(json["stopped"]["whose"], "ours");
    assert_eq!(step(&json, "anisette-start")["state"], "failed, also ok");
    assert_eq!(step(&json, "anisette-end")["state"], "failed");
    assert_eq!(step(&json, "anisette-end")["failed"], 2);
    assert_eq!(step(&json, "keychain")["state"], "failed");
    assert_eq!(step(&json, "sign-in")["state"], "failed");
    assert_eq!(step(&json, "adid")["state"], "not seen");
    // the network step counts only the account daemons' NSURL errors
    assert_eq!(step(&json, "network")["state"], "not seen");
}

#[test]
fn errors_keep_their_whole_chain_and_meaning() {
    let json = scan().json(&["test".to_string()]);
    let errors = json["errors"].as_array().unwrap();
    let key = |k: &str| errors.iter().find(|e| e["key"] == k).unwrap_or_else(|| panic!("{k}: {errors:#?}"));
    let signin = key("AKAuthenticationError -7018 < AKAnisetteError -8004 < AKUnderlyingADIErrors -43004");
    assert_eq!(signin["count"], 1);
    assert_eq!(signin["chain"][2]["whose"], "ours");
    assert!(signin["chain"][2]["meaning"].as_str().unwrap().contains("end Anisette provisioning"));
    assert_eq!(key("AKAnisetteError -8004 < AKUnderlyingADIErrors -43004")["count"], 1);
    assert_eq!(key("ADI -43004")["processes"]["akd"], 1);
    assert_eq!(key("ADI -45059")["chain"][0]["whose"], "expected");
    // adid's unsigned code is the negative OSStatus
    assert_eq!(key("adid A4 -45052")["chain"][0]["whose"], "expected");
    assert_eq!(key("ACM -5")["processes"]["ctkd"], 1);
    assert_eq!(key("HTTP 503")["chain"][0]["whose"], "apple");
    // SpringBoard's network error is no account program's
    assert!(!errors.iter().any(|e| e["key"].as_str().unwrap().contains("NSURLErrorDomain")));
}

#[test]
fn examples_have_no_account_name() {
    let s = scan();
    let json = s.json(&["test".to_string()]);
    let text = serde_json::to_string(&json).unwrap();
    assert!(!text.contains("someone@example.com"), "{text}");
    assert!(text.contains("<email>"));
    assert!(!s.text("test", true).contains("someone@example.com"));
}

#[test]
fn kernel_lines_are_listed_and_name_their_process() {
    let s = scan();
    let json = s.json(&["test".to_string()]);
    let kernel = json["kernel"].as_array().unwrap();
    assert_eq!(kernel.len(), 2);
    assert!(kernel[0].as_str().unwrap().starts_with("adid[228] IOKit lookup failed: no service"));
    let text = s.text("test", false);
    assert!(text.contains("stopped at: fairplay"), "{text}");
    assert!(text.contains("next: native iKernel has no FairPlayIOKit driver"), "{text}");
}

#[test]
fn a_log_without_the_chain_says_to_sign_in_first() {
    let mut scan = Scan::new();
    scan.add(None, "kernel", "[ 1.0] xnuhost I thermal: nothing here", "");
    let text = scan.text("x", false);
    assert!(text.contains("nothing of the Apple ID chain"), "{text}");
    assert!(scan.json(&[]).get("stopped").unwrap().is_null());
}

#[test]
fn plain_and_ioslog_text_files_are_read_together() {
    let dir = std::env::temp_dir().join(format!("oneios-appleid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ioslog = dir.join("ioslog.txt");
    let xnuhost = dir.join("xnuhost.log");
    std::fs::write(&ioslog, IOSLOG).unwrap();
    std::fs::write(&xnuhost, XNUHOST).unwrap();
    let out = dir.join("appleid.txt");
    let json_out = dir.join("appleid.json");
    let sources = vec![ioslog.display().to_string(), xnuhost.display().to_string()];
    let stopped = write(&sources, &out, &json_out).unwrap();
    assert!(stopped.starts_with("stopped at: fairplay"), "{stopped}");
    let json: Value = serde_json::from_str(&std::fs::read_to_string(&json_out).unwrap()).unwrap();
    assert_eq!(json["entries"], 14);
    assert_eq!(json["kernel"].as_array().unwrap().len(), 2);
    std::fs::remove_dir_all(&dir).unwrap();
}
