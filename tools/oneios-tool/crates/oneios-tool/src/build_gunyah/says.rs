//! What `build gunyah prepare` tells the app: the running step, its share of the bytes and the time left. The app stops
//! a setup that says nothing, so a step without numbers of its own is said again every half minute.

use oneios_common::job::{self, Reading, Sink, Snapshot};
use std::io::Write;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The least time between two lines with numbers.
const EVERY: Duration = Duration::from_secs(3);
/// The most time without a line.
const QUIET: Duration = Duration::from_secs(30);

struct State {
    version: &'static str,
    message: String,
    since: Instant,
    said: Instant,
}

struct Lines(Mutex<State>);

impl Lines {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn begin(&self, message: &str) {
        let now = Instant::now();
        let mut state = self.state();
        *state = State { version: state.version, message: message.to_owned(), since: now, said: now };
        drop(state);
        say(message);
    }
}

impl Sink for Lines {
    fn step(&self, _step: &str) {}

    fn progress(&self, snapshot: &Snapshot) {
        let mut state = self.state();
        if snapshot.done == 0 || state.said.elapsed() < EVERY {
            return;
        }
        if let Some(text) = numbers(snapshot, state.version) {
            state.said = Instant::now();
            say(&text);
        }
    }

    fn row(&self, _kind: &str, _fields: &[(&str, serde_json::Value)]) {}

    fn heat(&self, _state: &str, _why: &str, _text: &str, _reading: &Reading) {}
}

/// One line for the root script. A reader that is gone does not end the setup.
fn say(message: &str) {
    let _ = writeln!(std::io::stdout(), "gunyah prepare: {message}");
}

/// The work of a step in plain words.
fn work(step: &str, version: &str) -> String {
    match step {
        "download" => format!("Downloading iOS {version}"),
        "decrypt" => format!("Unpacking iOS {version}"),
        "copy" | "data" => "Copying files".into(),
        _ => "Checking files".into(),
    }
}

fn numbers(s: &Snapshot, version: &str) -> Option<String> {
    if s.unit != "bytes" || s.total == 0 {
        return None;
    }
    let gb = |bytes: u64| bytes as f64 / 1e9;
    let percent = s.done.min(s.total) as u128 * 100 / s.total as u128;
    let mut text =
        format!("{}: {percent}% ({:.1} of {:.1} GB)", work(&s.step, version), gb(s.done.min(s.total)), gb(s.total));
    if let Some(left) = s.eta.filter(|left| *left >= 60) {
        text.push_str(&format!(", about {} min left", left.div_ceil(60)));
    }
    Some(text)
}

pub(super) struct Says {
    lines: Arc<Lines>,
    stop: Option<Sender<()>>,
    again: Option<JoinHandle<()>>,
}

impl Says {
    pub(super) fn start(message: &str) -> Self {
        let now = Instant::now();
        let lines =
            Arc::new(Lines(Mutex::new(State { version: "27", message: message.to_owned(), since: now, said: now })));
        lines.begin(message);
        job::set_sink(Some(lines.clone()));
        let (stop, stopped) = channel::<()>();
        let held = lines.clone();
        let again = std::thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(QUIET) {
                let mut state = held.state();
                if state.said.elapsed() >= QUIET {
                    state.said = Instant::now();
                    say(&format!("{} ({} min)", state.message, state.since.elapsed().as_secs() / 60));
                }
            }
        });
        Says { lines, stop: Some(stop), again: Some(again) }
    }

    /// The iOS version the download and unpack lines name.
    pub(super) fn version(&self, version: &'static str) {
        self.lines.state().version = version;
    }

    pub(super) fn step(&self, message: &str) {
        self.lines.begin(message);
    }
}

impl Drop for Says {
    fn drop(&mut self) {
        job::set_sink(None);
        drop(self.stop.take());
        if let Some(again) = self.again.take() {
            let _ = again.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_with_bytes_says_its_share_and_the_time_left() {
        let mut s = Snapshot {
            step: "download".into(),
            unit: "bytes",
            done: 3_400_000_000,
            total: 10_000_000_000,
            items_done: 0,
            items_total: 0,
            rate: Some(9e6),
            eta: Some(733),
        };
        assert_eq!(numbers(&s, "27.3").unwrap(), "Downloading iOS 27.3: 34% (3.4 of 10.0 GB), about 13 min left");
        (s.step, s.eta, s.done) = ("verify".into(), Some(5), 11_000_000_000);
        assert_eq!(numbers(&s, "27.3").unwrap(), "Checking files: 100% (10.0 of 10.0 GB)");
        s.total = 0;
        assert_eq!(numbers(&s, "27.3"), None);
    }
}
