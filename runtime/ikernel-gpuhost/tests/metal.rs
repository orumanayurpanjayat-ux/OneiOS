// SPDX-License-Identifier: GPL-3.0-or-later
//! The supervisor's hardware requirement must survive a conflicting CLI environment setting.

#[test]
fn no_scanout_never_advertises_metal_or_listening() {
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_ikernel-gpuhost"))
        .env("ONEIOS_REQUIRE_METAL", "1")
        .args(["--env", "ONEIOS_REQUIRE_METAL=0", &format!("@oneios-test-metal-{}", std::process::id())])
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&result.stderr);
    assert_eq!(result.status.code(), Some(1), "{log}");
    assert!(log.contains("Metal requires a working scanout window"), "{log}");
    assert!(!log.contains("hardware Metal ready on") && !log.contains("listening on"), "{log}");
}
