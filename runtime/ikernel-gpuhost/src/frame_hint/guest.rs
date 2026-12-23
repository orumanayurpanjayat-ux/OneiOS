//! Bounded main-thread accounting for the guest ADPF session (iDroid #3871).
use std::{fs::File, os::unix::fs::FileExt};
const SCAN: i64 = 500_000_000;
const STALE: i64 = 2_000_000_000;
#[derive(Default)]
struct Counter {
    tid: i32,
    last: Option<(i64, u64)>,
    load: u64,
}
#[derive(Default)]
pub(super) struct Work {
    apps: Vec<Counter>,
    cursor: usize,
    active: i32,
    fd: Option<File>,
    previous: Option<(i64, i64, u64)>,
}
fn runtime(tid: i32, file: &mut Option<File>) -> Option<u64> {
    if file.is_none() {
        *file = File::open(format!("/proc/{tid}/schedstat")).ok();
    }
    let mut buf = [0; 96];
    let n = file.as_ref()?.read_at(&mut buf, 0).ok()?;
    std::str::from_utf8(&buf[..n]).ok()?.split_ascii_whitespace().next()?.parse().ok()
}
impl Work {
    pub(super) fn members(&mut self, ids: Vec<i32>) {
        let resume = self
            .apps
            .iter()
            .cycle()
            .skip(self.cursor)
            .take(self.apps.len())
            .find_map(|a| ids.iter().position(|&id| id == a.tid));
        self.cursor = resume.unwrap_or(0);
        if !ids.contains(&self.active) {
            self.select(0);
        }
        self.apps = ids
            .into_iter()
            .map(|tid| {
                self.apps
                    .iter_mut()
                    .find(|a| a.tid == tid)
                    .map(std::mem::take)
                    .unwrap_or(Counter { tid, ..Default::default() })
            })
            .collect();
    }
    pub(super) fn forget(&mut self, tid: i32) {
        if self.active == tid {
            self.select(0);
        }
        if let Some(c) = self.apps.iter_mut().find(|a| a.tid == tid) {
            c.last = None;
            c.load = 0;
        }
    }
    fn select(&mut self, id: i32) {
        if self.active != id {
            self.active = id;
            self.previous = None;
            self.fd = None;
        }
    }
    pub(super) fn sample(&mut self, now: i64, period: i64) -> i64 {
        self.measure(now, period, runtime)
    }
    fn measure(&mut self, now: i64, period: i64, mut read: impl FnMut(i32, &mut Option<File>) -> Option<u64>) -> i64 {
        if self.apps.is_empty() {
            return 0;
        }
        let i = self.cursor;
        self.cursor = (i + 1) % self.apps.len();
        let c = &mut self.apps[i];
        let tid = c.tid;
        let mut sampled = None;
        if c.last.is_none_or(|(at, _)| now - at >= SCAN) {
            let mut other = None;
            sampled = read(tid, if self.active == tid { &mut self.fd } else { &mut other });
            c.load = c
                .last
                .zip(sampled)
                .and_then(|((at, old), ns)| {
                    let dt = now - at;
                    let delta = ns.checked_sub(old)?;
                    (dt <= STALE && delta <= dt as u64).then(|| 1024 * delta / dt as u64)
                })
                .unwrap_or(0);
            c.last = Some((now, sampled.unwrap_or(u64::MAX)));
            let best = self
                .apps
                .iter()
                .filter(|a| a.load >= 128 && a.last.is_some_and(|(at, _)| now - at <= STALE))
                .max_by_key(|a| a.load)
                .map_or(0, |a| a.tid);
            self.select(best);
        }
        if self.active == 0 {
            return 0;
        }
        let Some(ns) = sampled.filter(|_| self.active == tid).or_else(|| read(self.active, &mut self.fd)) else {
            self.forget(self.active);
            return 0;
        };
        let Some((at, p, old)) = self.previous.replace((now, period, ns)) else { return 0 };
        let gap = now - at;
        if p != period || !(1..=50_000_000).contains(&period) || !(1..=50_000_000).contains(&gap) || gap >= 4 * period {
            return 0;
        }
        ns.checked_sub(old).filter(|&d| d <= gap as u64).unwrap_or(0) as i64
    }
}
#[test]
fn only_a_busy_member_with_consecutive_frames_counts() {
    let mut w = Work::default();
    w.members(vec![12]);
    let mut measure = |t, p, n| w.measure(t, p, |_, _| Some(n));
    assert_eq!(measure(0, 8_000_000, 0), 0);
    assert_eq!(measure(SCAN, 8_000_000, 200_000_000), 0);
    assert_eq!(measure(SCAN + 8_000_000, 8_000_000, 206_000_000), 6_000_000);
    assert_eq!(measure(SCAN + 16_000_000, 8_000_000, 220_000_000), 0);
    assert_eq!(measure(SCAN + 24_000_000, 16_000_000, 225_000_000), 0);
    w.members(vec![]);
    assert_eq!(w.measure(SCAN + 32_000_000, 16_000_000, |_, _| panic!()), 0);
}
