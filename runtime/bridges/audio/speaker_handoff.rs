// SPDX-License-Identifier: MIT
//! Legacy per-step speaker index lease and switch/return contract tests.
//! Active iKernel takeover audio now pins Android's live MEDIA speaker index to max via
//! `aaudio_helper::Helper::host_volume_full()` (supporting Android 16/17 `set_muted`,
//! muted 0/15 recovery, `initStreamVolume` recovery, and guaranteed restore on exit/signals)
//! while applying iOS's `IDVL` gain once in software.
#![allow(dead_code)]
use super::{system_server_up, terminated, AAudio};

#[derive(Debug)]
pub(super) struct Speaker {
    pid: u32,
    port: i32,
    original: i32,
    max: i32,
    previous: Option<f32>,
    owned: Option<i32>,
    retired: bool,
}

impl Speaker {
    pub(super) fn load() -> Option<Self> {
        if std::env::var("ONEIOS_MODE").as_deref() != Ok("ikernel")
            || std::env::var("ONEIOS_AUDIO_HOST_VOLUME").as_deref() != Ok("ios")
        {
            return None;
        }
        Self::parse(&std::env::var("ONEIOS_IKERNEL_SPEAKER").ok()?)
    }

    fn parse(s: &str) -> Option<Self> {
        let mut parts = s.split(':');
        let pid = parts.next()?.parse::<u32>().ok()?;
        if parts.next()? != "speaker" || parts.next()? != "unmuted" {
            return None;
        }
        let port = parts.next()?.parse::<i32>().ok()?;
        let original = parts.next()?.parse::<i32>().ok()?;
        let max = parts.next()?.parse::<i32>().ok()?;
        if parts.next().is_some() || pid <= 1 || port <= 0 || !(1..=max).contains(&original) || max > 1000 {
            return None;
        }
        Some(Self { pid, port, original, max, previous: None, owned: None, retired: false })
    }

    // A port ID belongs to one audioserver instance, not to a model or a device type.
    fn live(&self) -> bool {
        std::fs::read(format!("/proc/{}/comm", self.pid)).as_deref().is_ok_and(|comm| comm == b"audioserver\n")
            && !system_server_up()
    }

    pub(super) fn open(&mut self, port: i32) {
        self.previous = None;
        if port != self.port {
            self.retired = true;
        }
    }

    /// Return the software gain for this packet. Unity means a verified policy step already
    /// owns volume; zero stays digitally silent even on a device with a non-silent minimum.
    pub(super) fn packet(&mut self, a: &dyn AAudio, port: impl Fn() -> i32, level: f32) -> f32 {
        self.observe(a, port, level, |s| {
            s.live()
                && !terminated()
                && std::fs::read_to_string("/data/control/state").is_ok_and(|s| s.trim() == "running")
        })
    }

    fn observe(&mut self, a: &dyn AAudio, port: impl Fn() -> i32, level: f32, allowed: impl Fn(&Self) -> bool) -> f32 {
        if self.retired {
            return if self.owned.is_some() { 0.0 } else { level };
        }
        if port() != self.port || !(0.0..=1.0).contains(&level) {
            self.retired = true;
            self.release(a, &allowed);
            return if self.owned.is_some() { 0.0 } else { level };
        }
        // First IDVL is a baseline, never a request to increase the live volume. Quantize
        // only when a level changes. No Binder calls on steady PCM.
        let Some(previous) = self.previous.replace(level) else { return level };
        let gain = if level == 0.0 { 0.0 } else { 1.0 };
        if previous == level {
            return if self.owned.is_some() { gain } else { level };
        }
        let old = self.owned.unwrap_or(self.original);
        let step = (level * self.max as f32).round() as i32;
        // A downward gesture must not raise a low One UI ceiling. Until the slider crosses
        // that ceiling again, an upward gesture can only raise it, never lower it.
        let target = if level < previous {
            let ceiling = if self.owned.is_none() { (self.original as f32 * level).floor() as i32 } else { old };
            step.min(ceiling)
        } else {
            step.max(self.owned.unwrap_or(0))
        };
        if self.owned == Some(target) {
            return gain;
        }
        let calls = a.volume_calls();
        if !calls.get
            || !calls.max
            || !calls.set
            || calls.set_muted
            || !allowed(self)
            || a.volume_max() != (0, self.max)
            || a.volume_index() != (0, old)
            || port() != self.port
            || !allowed(self)
        {
            self.retired = true;
            eprintln!("oneios-audio: native speaker kept: policy, route or session mismatch");
            self.release(a, &allowed);
            return if self.owned.is_some() { 0.0 } else { level };
        }
        // A failed Binder transaction can still have taken effect. Track the requested
        // value before entering it; on failure we may still own the previous step.
        self.owned = Some(target);
        let rc = if target == old { 0 } else { a.set_speaker_index_only(target) };
        let now = a.volume_index();
        if rc != 0 || now != (0, target) || port() != self.port || !allowed(self) {
            if now == (0, old) {
                self.owned = Some(old);
            }
            self.retired = true;
            eprintln!("oneios-audio: native speaker step unconfirmed (status {rc}); releasing");
            self.release(a, &allowed);
            return if self.owned.is_some() { 0.0 } else { level };
        }
        eprintln!("oneios-audio: native speaker: iOS {level:.3} -> index {target} of {}", self.max);
        gain
    }

    pub(super) fn close(&mut self, a: &dyn AAudio) {
        self.release(a, Self::live);
    }

    fn release(&mut self, a: &dyn AAudio, live: impl Fn(&Self) -> bool) {
        self.previous = None;
        let Some(last) = self.owned else { return };
        if last == self.original {
            self.owned = None;
            return;
        }
        // Never overwrite a subsequent mute, external change or new audio policy. On hard exit
        // oneios_return.sh replaces audioserver before AudioService reads the untouched settings.
        if !live(self) || a.volume_max() != (0, self.max) {
            self.retired = true;
            return;
        }
        let (rc, current) = a.volume_index();
        if rc != 0 || current != last {
            if rc == 0 {
                self.owned = None;
            }
            self.retired = true;
            eprintln!("oneios-audio: native speaker: policy changed or unavailable, not overwriting");
            return;
        }
        let rc = a.set_speaker_index_only(self.original);
        if rc == 0 && a.volume_index() == (0, self.original) {
            self.owned = None;
        } else {
            self.retired = true;
        }
        eprintln!(
            "oneios-audio: native speaker: restore {} of {} (status {rc}, verified={})",
            self.original,
            self.max,
            self.owned.is_none()
        );
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Mock {
        index: Mutex<i32>,
        writes: Mutex<Vec<i32>>,
        fail_after_set: bool,
        mute_abi: bool,
        no_index_abi: bool,
        // A wired headset can become the active route during a Binder call.
        headset: Mutex<Option<(i32, bool)>>,
        switch_after_write: bool,
    }

    impl AAudio for Mock {
        fn open(&self, _: &super::super::StreamRequest) -> Result<std::sync::Arc<dyn super::super::AStream>, i32> {
            unreachable!()
        }
        fn result_text(&self, _: i32) -> String {
            unreachable!()
        }
        fn set_mmap_policy(&self, _: i32) -> Option<i32> {
            unreachable!()
        }
        fn volume_calls(&self) -> super::super::VolumeCalls {
            super::super::VolumeCalls {
                get: true,
                max: true,
                set: !self.no_index_abi,
                set_muted: self.mute_abi,
                init: false,
            }
        }
        fn volume_index(&self) -> (i32, i32) {
            (0, *self.index.lock().unwrap())
        }
        fn volume_max(&self) -> (i32, i32) {
            (0, 15)
        }
        fn set_volume_index(&self, index: i32) -> i32 {
            if let Some(active) = self.headset.lock().unwrap().as_mut() {
                *active = (index, false);
                return 0;
            }
            panic!("handoff must never use a setter that can overwrite mute")
        }
        fn set_speaker_index_only(&self, i: i32) -> i32 {
            assert!(!self.no_index_abi && !self.mute_abi);
            self.writes.lock().unwrap().push(i);
            *self.index.lock().unwrap() = i;
            if self.switch_after_write && i == 15 {
                *self.headset.lock().unwrap() = Some((4, true));
            }
            if self.fail_after_set && i == 15 {
                -1
            } else {
                0
            }
        }
        fn init_volume(&self) -> (i32, i32) {
            unreachable!()
        }
    }

    fn setup() -> (Speaker, Mock) {
        let mut s = Speaker::parse("42:speaker:unmuted:9:7:15").unwrap();
        s.open(9);
        (s, Mock { index: Mutex::new(7), ..Mock::default() })
    }
    #[test]
    fn switch_scope_and_hard_return_restore_model() {
        // Run the real decision block against fake Android commands. A stale snapshot is
        // never a grant. The process cannot call the real display helper or a service.
        let switch = include_str!("../../scripts/oneios_switch.sh");
        let start = switch.find("unset ONEIOS_IKERNEL_SPEAKER").unwrap();
        let block = switch[start..].split("# The stop lock (above)").next().unwrap();
        let sim = format!(
            r#"
            pidof() {{ echo 42; }}
            timeout() {{
                [ "$SNAPSHOT" = verified ] || return 1
                echo speaker:unmuted:9:7:15
            }}
            STAGE=/NONEXISTENT ONEIOS_IKERNEL_SPEAKER=stale
            {block}
            printf 'result:%s:%s' "${{ONEIOS_AUDIO_HOST_VOLUME:-}}" "${{ONEIOS_IKERNEL_SPEAKER:-}}"
        "#
        );
        for (mode, model, engine, session, snapshot, expected) in [
            ("", "SM-S928B", "ikernel", "takeover", "verified", "ios:42:speaker:unmuted:9:7:15"),
            ("", "CPH2745", "ikernel", "takeover", "verified", "ios:42:speaker:unmuted:9:7:15"),
            ("keep", "CPH2745", "ikernel", "takeover", "verified", "keep:"),
            ("", "SM-S928B", "ikernel", "takeover", "unsupported", "ios:"),
            ("", "SM-S928B", "xnu", "takeover", "verified", ":"),
            ("", "SM-S928B", "xnu", "hosted", "verified", ":"),
            ("ios", "SM-S928B", "ikernel", "hosted", "verified", "ios:"),
        ] {
            let result = std::process::Command::new("sh")
                .args(["-c", &sim])
                .env_clear()
                .env("ENGINE", engine)
                .env("P_MODEL", model)
                .env("SMODE", session)
                .env("SNAPSHOT", snapshot)
                .env("ONEIOS_AUDIO_HOST_VOLUME", mode)
                .output()
                .unwrap();
            assert!(result.status.success());
            assert!(String::from_utf8(result.stdout).unwrap().ends_with(&format!("result:{expected}")));
        }

        // SIGKILL skips close(). Test the return script's actual stop/start sequence
        // against a mock policy reset before Android reloads its separate saved volume.
        let script = include_str!("../../scripts/oneios_return.sh");
        let start = script.find("setprop ctl.stop audioserver").unwrap();
        let end = script.find("wait_found media.audio_policy 20").unwrap();
        assert!(end < script.find("setprop ctl.start zygote").unwrap());
        let commands = &script[start..end];
        let sim = format!(
            r#"
            saved=7 live=15
            setprop() {{
                [ "$2" = audioserver ] || exit 1
                case "$1:$live" in
                    ctl.stop:15) live=stopped ;;
                    ctl.start:stopped) live=fresh ;;
                    *) exit 1 ;;
                esac
            }}
            {commands}
            [ "$live" = fresh ] && [ "$saved" = 7 ]
        "#
        );
        assert!(std::process::Command::new("sh").args(["-c", &sim]).env_clear().status().unwrap().success());
    }
    #[test]
    fn refuse_unconfirmed_muted_or_invalid_snapshots() {
        for s in [
            "",
            "0:speaker:unmuted:9:7:15",
            "42:speaker:muted:9:7:15",
            "42:headphone:unmuted:9:7:15",
            "42:speaker:unmuted:0:7:15",
            "42:speaker:unmuted:9:0:15",
            "42:speaker:unmuted:9:16:15",
            "42:speaker:unmuted:9:7:15:",
        ] {
            assert!(Speaker::parse(s).is_none(), "{s}");
        }
    }
    #[test]
    fn headset_connected_during_step_restores_only_speaker_and_retires() {
        let (mut s, mut a) = setup();
        a.switch_after_write = true;
        let port = || if a.headset.lock().unwrap().is_some() { 23 } else { 9 };
        s.observe(&a, port, 0.5, |_| true);
        assert_eq!(port(), 9);
        // The route changes between writing the speaker and confirming the step.
        s.observe(&a, port, 1.0, |_| true);
        assert_eq!(port(), 23);
        assert_eq!(a.volume_index(), (0, 7));
        for v in [0.8, 0.0, 0.9] {
            assert_eq!(s.observe(&a, port, v, |_| true), v);
        }
        s.release(&a, |_| true);
        assert_eq!(*a.headset.lock().unwrap(), Some((4, true)));
        assert_eq!(*a.writes.lock().unwrap(), [15, 7]);
    }

    #[test]
    fn never_write_a_mute_argument_even_with_both_exports() {
        for (no_index_abi, mute_abi) in [(true, true), (false, true), (true, false)] {
            let (mut s, mut a) = setup();
            a.no_index_abi = no_index_abi;
            a.mute_abi = mute_abi;
            for v in [0.5, 1.0, 0.2] {
                assert_eq!(s.observe(&a, || 9, v, |_| true), v);
            }
            s.release(&a, |_| true);
            assert!(a.writes.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn no_startup_or_reopen_jump_and_exact_restore() {
        let (mut s, a) = setup();

        assert_eq!(s.observe(&a, || 9, 0.4, |_| true), 0.4);
        assert_eq!(s.observe(&a, || 9, 0.4, |_| true), 0.4);
        assert_eq!(a.volume_index(), (0, 7));
        for (v, step) in [(0.6, 9), (1.0, 15), (0.8, 12), (0.79, 12), (0.0, 0), (0.2, 3)] {
            assert_eq!(s.observe(&a, || 9, v, |_| true), if v == 0.0 { 0.0 } else { 1.0 });
            assert_eq!(a.volume_index(), (0, step));
        }
        s.release(&a, |_| true);
        s.open(9);
        s.observe(&a, || 9, 1.0, |_| true);
        assert_eq!(a.volume_index(), (0, 7));
        assert_eq!(*a.writes.lock().unwrap(), [9, 15, 12, 0, 3, 7]);
    }
    #[test]
    fn lowering_volume_never_raises_the_initial_ceiling_and_zero_restores() {
        let (mut s, a) = setup();
        for v in [1.0, 0.9, 0.8, 0.4, 0.2, 0.0] {
            let before = a.volume_index().1;
            s.observe(&a, || 9, v, |_| true);
            assert!(a.volume_index().1 <= before);
        }
        assert_eq!(a.volume_index(), (0, 0));
        s.release(&a, |_| true);
        assert_eq!(a.volume_index(), (0, 7));
    }
    #[test]
    fn reject_wrong_port_server_and_stale_level() {
        for (open, live, index, allowed) in
            [(4, 9, 7, true), (9, 4, 7, true), (9, 9, 7, false), (9, 9, 0, true), (9, 9, 8, true)]
        {
            let (mut s, a) = setup();
            *a.index.lock().unwrap() = index;
            s.open(open);
            for v in [0.5, 1.0] {
                s.observe(&a, || live, v, |_| allowed);
            }
            assert!(a.writes.lock().unwrap().is_empty());
        }
    }
    #[test]
    fn release_on_route_change_or_failed_write_but_preserve_later_mute() {
        for (fail, mute) in [(true, false), (false, false), (false, true)] {
            let (mut s, mut a) = setup();
            a.fail_after_set = fail;
            for v in [0.5, 1.0] {
                s.observe(&a, || 9, v, |_| true);
            }
            if fail {
                assert_eq!(a.volume_index(), (0, 7));
            }
            if mute {
                *a.index.lock().unwrap() = 0;
            }
            s.observe(&a, || 4, 1.0, |_| true);
            s.release(&a, |_| true);
            assert_eq!(a.volume_index(), (0, if mute { 0 } else { 7 }));
            assert_eq!(a.writes.lock().unwrap().len(), if mute { 1 } else { 2 });
        }
    }
}
