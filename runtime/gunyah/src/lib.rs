// SPDX-License-Identifier: MIT
//! Opt-in hypervisor-agnostic (`crosvm` on `/dev/kvm` primary, Qualcomm `/dev/gunyah` workaround) native EL1 XNU
//! runner for OneiOS bridged to Project Treble host HALs (Session ABI 1, clean-room MIT).
//!
//! `xnuhost` remains the untouched default on Galaxy S24 Ultra. `oneios-gunyah` provides read-only host readiness
//! probing, strict locked-firmware preflight safety, deterministic `crosvm run` command planning, and an event-driven
//! (`poll(2)` + self-pipe + `inotify`) Session ABI 1 supervisor with zero `sleep` or polling loops.

pub mod config;
pub mod crosvm;
/// The host hardware bridge of the Galaxy S25 session (`oneios-gunyah hw-bridge`; Apache-2.0, from Cris's OneOS ios/hw).
pub mod hw_bridge;
pub mod imageset;
/// The display guard of the Galaxy S25 session (`oneios-gunyah kms-sentinel`; Apache-2.0, from Cris's OneOS ios/display).
pub mod kms_sentinel;
/// The Galaxy S25 session's crosvm launch (`oneios-gunyah launch`, `profile`; Apache-2.0, from Cris's OneOS ios/scripts).
pub mod s25;
pub mod session;
/// The Wi-Fi bridge of the Galaxy S25 session (`oneios-gunyah wifi-bridge`; Apache-2.0, from Cris's OneOS ios/net).
pub mod wifi_bridge;

#[cfg(test)]
mod tests;

/// Clean guest shutdown or successful probe/check/dry-run.
pub const EXIT_OK: i32 = 0;
/// Unexpected runtime or I/O failure.
pub const EXIT_ERROR: i32 = 1;
/// Preflight refusal (locked firmware, unsupported host, invalid CLI/config, missing image files).
pub const EXIT_REFUSED: i32 = 2;
/// Guest/hypervisor child exited with non-zero status.
pub const EXIT_GUEST_FAIL: i32 = 4;

/// crosvm's `--input custom[...,config-path=FILE]` descriptions of the side keys and the motion sensors (Cris's OneOS
/// `ios/hw`), written into the session directory by `oneios-gunyah input-config DIR`.
pub const INPUT_CONFIGS: [(&str, &str); 2] = [
    ("buttons-input.json", include_str!("../input/buttons-input.json")),
    ("motion-input.json", include_str!("../input/motion-input.json")),
];
