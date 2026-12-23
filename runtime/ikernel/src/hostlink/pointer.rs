// SPDX-License-Identifier: GPL-3.0-or-later
//! Mac panel input pacing. Only the reader with pending motion has a deadline.

use super::{input, load_sink, Input};
use crate::global::Global;
use std::sync::{Mutex, MutexGuard};

#[derive(Default)]
pub(super) struct Source {
    active: bool,
    buttons: u32,
    fingers: [u32; 2],
}

pub(super) struct Pacer {
    sources: usize,
    pending: Vec<Input>,
    next: u64,
    pad: bool,
}

impl Pacer {
    const fn new() -> Self {
        Self { sources: 0, pending: Vec::new(), next: 0, pad: false }
    }

    fn deadline(&self, fd: i32) -> Option<u64> {
        self.pending.first().filter(|e| e.source == fd).map(|_| self.next)
    }

    fn drain(&mut self, emit: &mut impl FnMut(&Input)) {
        for event in self.pending.drain(..) {
            emit(&event);
        }
    }

    fn submit(&mut self, source: &mut Source, mut event: Input, now: u64, period: u64, mut emit: impl FnMut(&Input)) {
        let pointer = event.kind == input::kPointer;
        let pad = matches!(event.kind, input::kTrackpad | input::kTouch);
        if !source.active && (pointer || pad) {
            source.active = true;
            self.sources += 1;
        } else if event.kind == input::kDisconnected && source.active {
            self.sources -= 1;
            *source = Source::default();
        }
        let motion = pointer && event.b == 1 && event.a == source.buttons;
        if pointer {
            source.buttons = event.a;
        }
        if pad && event.a < 2 {
            let mask = &mut source.fingers[usize::from(event.kind == input::kTrackpad)];
            if event.b < 2 {
                *mask |= 1 << event.a;
            } else {
                *mask &= !(1 << event.a);
            }
        }
        let fingers = source.fingers[0] | source.fingers[1];
        let moving_pad = pad && event.a == 0 && event.b == 1 && fingers & 2 == 0;
        if self.sources > 1 || !(moving_pad || motion) {
            self.drain(&mut emit);
            self.next = 0;
            emit(&event);
            return;
        }
        if self.pad != moving_pad {
            self.drain(&mut emit);
            self.next = 0;
            self.pad = moving_pad;
        }
        // Only an absolute hover supersedes its predecessor. Drags and
        // accelerated trackpad input need every sample and original timestamp.
        if motion && source.buttons == 0 && fingers == 0 {
            self.pending.clear();
        }
        if now + period / 8 < self.next {
            if event.time_ns == 0 {
                event.time_ns = now;
            }
            self.pending.push(event);
            if self.pending.len() == 8 {
                self.drain(&mut emit);
            }
        } else {
            self.drain(&mut emit);
            if self.next == 0 || now >= self.next + period {
                self.next = now;
            }
            self.next += period;
            emit(&event);
        }
    }
}

static PACE: Global<Mutex<Pacer>> = Global::new(Mutex::new(Pacer::new()));

fn lock() -> MutexGuard<'static, Pacer> {
    // SAFETY: reset only in a single-threaded fork child.
    unsafe { &*PACE.get() }.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) unsafe fn reset_after_fork() {
    // SAFETY: only the surviving thread is running, and any old lock belonged to the parent.
    unsafe { PACE.get().write(Mutex::new(Pacer::new())) };
}

fn now_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts is writable.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn period() -> u64 {
    let hz = super::g_refresh_hz.load(std::sync::atomic::Ordering::Relaxed);
    1_000_000_000 / if hz > 0 { hz.min(1000) as u64 } else { 60 }
}

fn emit(event: &Input) {
    if let Some(sink) = load_sink() {
        sink(event);
    }
}

pub(super) fn dispatch(source: &mut Option<Source>, event: Input) {
    if let Some(source) = source {
        let mut state = lock();
        state.submit(source, event, now_ns(), period(), emit);
    } else {
        emit(&event);
    }
}

// Wait once for more bytes or the current batch deadline. No timer or
// extra wakeup while idle. Never hold the input lock across a socket wait.
pub(super) fn before_read(fd: i32) -> std::io::Result<()> {
    let Some(deadline) = lock().deadline(fd) else { return Ok(()) };
    if let Some(ns) = deadline.checked_sub(now_ns()) {
        let timeout = libc::timespec { tv_sec: (ns / 1_000_000_000) as _, tv_nsec: (ns % 1_000_000_000) as _ };
        let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid descriptor, a relative timeout and no signal-mask change.
        let rc = unsafe { libc::ppoll(&mut p, 1, &timeout, core::ptr::null()) };
        if rc < 0 {
            return Err(std::io::Error::last_os_error());
        }
        if rc > 0 {
            return Ok(());
        }
    }
    let mut state = lock();
    if state.deadline(fd) == Some(deadline) {
        state.drain(&mut emit);
        state.next += period();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u32, a: u32, b: u32, when: u64) -> Input {
        Input { kind, a, b, source: 8, time_ns: when, ..Input::default() }
    }

    #[test]
    fn hover_replaces_only_hover_and_drag_flushes_before_release() {
        let mut state = Pacer::new();
        let mut source = Source::default();
        let mut seen = Vec::new();
        for (n, buttons) in [0, 0, 0, 1, 1, 1, 1, 0].into_iter().enumerate() {
            let t = 100 + n as u64;
            state.submit(&mut source, event(input::kPointer, buttons, 1, t), t, 16, |e| seen.push(e.time_ns));
            if n == 2 {
                assert_eq!(state.deadline(8), Some(116));
                assert_eq!(state.deadline(7), None);
            }
        }
        assert_eq!(seen, [100, 102, 103, 104, 105, 106, 107]);
        assert_eq!(state.deadline(8), None);
    }

    #[test]
    fn trackpad_batches_preserve_timing_and_flush_on_multitouch_and_other_readers() {
        let mut state = Pacer::new();
        let mut source = Source::default();
        let mut other = Source::default();
        let mut seen = Vec::new();
        for t in 100..110 {
            state.submit(&mut source, event(input::kTouch, 0, 1, 0), t, 32, |e| seen.push(e.time_ns));
        }
        assert_eq!(seen, [0, 101, 102, 103, 104, 105, 106, 107, 108]);
        state.submit(&mut source, event(input::kTouch, 1, 0, 110), 110, 32, |e| seen.push(e.time_ns));
        assert_eq!(&seen[9..], [109, 110]);
        state.submit(&mut source, event(input::kTouch, 1, 2, 111), 111, 32, |_| {});
        for t in 112..114 {
            state.submit(&mut source, event(input::kTrackpad, 0, 1, t), t, 32, |e| seen.push(e.time_ns));
        }
        let mut mouse = event(input::kPointer, 0, 1, 114);
        mouse.source = 9;
        state.submit(&mut other, mouse, 114, 32, |e| seen.push(e.time_ns));
        assert_eq!(&seen[11..], [112, 113, 114]);
        assert_eq!(state.sources, 2);
        state.submit(&mut source, event(input::kDisconnected, 0, 0, 115), 115, 32, |_| {});
        assert_eq!(state.sources, 1);
    }
}
