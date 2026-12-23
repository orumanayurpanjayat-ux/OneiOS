//! Terminal multi-progress display for the independent `build all` lanes.
//!
//! The parent owns this value and shares it (usually in an `Arc`) with the lane
//! output threads. Calls only redraw in response to output; no timer or polling
//! thread is needed. Ordinary output retains its stdout/stderr destination.

use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::build_progress::{format_duration, human_bytes, is_bytes, Record as ProgressRecord};

const REDRAW_INTERVAL: Duration = Duration::from_millis(120);
const BAR_WIDTH: usize = 24;
const COMPACT_COLUMNS: usize = 80;

/// A collection of lane progress bars, or line-oriented output when stderr is
/// not a terminal. This type is safe to share between lane output threads.
pub struct Bars {
    active: bool,
    state: Mutex<State>,
}

struct State {
    lanes: Vec<Lane>,
    drawn: usize,
    last_draw: Option<Instant>,
}

#[derive(Clone, Copy)]
enum Outcome {
    Done,
    Failed,
    Blocked,
}

impl Outcome {
    fn label(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Failed => "FAILED",
            Self::Blocked => "BLOCKED",
        }
    }
}

struct Lane {
    name: String,
    record: ProgressRecord,
    started: Instant,
    outcome: Option<(Outcome, u64)>,
}

impl State {
    fn update(&mut self, lane: &str, record: ProgressRecord) -> bool {
        match self.lanes.iter().position(|entry| entry.name == lane) {
            Some(index) => {
                self.lanes[index].record = record;
                self.lanes[index].outcome = None;
                false
            }
            None => {
                self.lanes.push(Lane { name: lane.to_owned(), record, started: Instant::now(), outcome: None });
                true
            }
        }
    }

    fn finish(&mut self, lane: &str, outcome: Outcome) {
        if !self.lanes.iter().any(|entry| entry.name == lane) {
            self.update(lane, ProgressRecord::default());
        }
        if let Some(entry) = self.lanes.iter_mut().find(|entry| entry.name == lane) {
            entry.outcome = Some((outcome, entry.started.elapsed().as_secs()));
        }
    }
}

impl Bars {
    /// Create a renderer. Bars are active only when stderr is a terminal;
    /// otherwise progress and ordinary messages are emitted as complete lines.
    pub fn new() -> Self {
        Self {
            active: io::stderr().is_terminal()
                && std::env::var_os("TERM").as_deref() != Some(std::ffi::OsStr::new("dumb")),
            state: Mutex::new(State { lanes: Vec::new(), drawn: 0, last_draw: None }),
        }
    }

    pub fn is_interactive(&self) -> bool {
        self.active
    }

    /// Report a transformed `@@BUILD_PROGRESS` JSON value for one lane.
    pub fn progress(&self, lane: &str, value: &Value) {
        let record = ProgressRecord::parse(lane, value);
        let mut state = lock(&self.state);
        let new_lane = state.update(lane, record);
        let entry = state.lanes.iter().find(|entry| entry.name == lane).expect("the updated lane exists");
        if !self.active {
            let elapsed = entry.record.elapsed_secs.unwrap_or_else(|| entry.started.elapsed().as_secs());
            write_plain(lane, true, &format_text(&entry.record, elapsed));
            return;
        }

        let due = state.last_draw.is_none_or(|last| last.elapsed() >= REDRAW_INTERVAL);
        if new_lane || due {
            draw(&mut state);
        }
    }

    /// Refresh elapsed times when an interactive caller keeps child lines in a file.
    pub fn refresh(&self) {
        if self.active {
            let mut state = lock(&self.state);
            if state.last_draw.is_some_and(|last| last.elapsed() >= REDRAW_INTERVAL) {
                draw(&mut state);
            }
        }
    }

    /// Report one ordinary stdout or stderr line without losing it behind the
    /// bars. The original destination and the existing lane prefix are kept.
    pub fn line(&self, lane: &str, stderr: bool, line: &str) {
        let mut state = lock(&self.state);
        if self.active {
            clear(&mut state);
        }
        write_plain(lane, stderr, line);
        if self.active {
            draw(&mut state);
        }
    }

    /// Mark a lane finished and immediately redraw it (or emit a fallback line).
    pub fn finish(&self, lane: &str) {
        self.complete(lane, Outcome::Done);
    }

    pub fn fail(&self, lane: &str) {
        self.complete(lane, Outcome::Failed);
    }

    pub fn block(&self, lane: &str) {
        self.complete(lane, Outcome::Blocked);
    }

    /// Display a short notice above the live rows; the final message and log
    /// keep the complete diagnostic.
    pub fn notice(&self, lane: &str, message: &str) {
        let mut state = lock(&self.state);
        if self.active {
            clear(&mut state);
            eprintln!("{}", clip_row(&format!("[{lane}] {message}"), terminal_columns().saturating_sub(1)));
            draw(&mut state);
        } else {
            write_plain(lane, true, message);
        }
    }

    fn complete(&self, lane: &str, outcome: Outcome) {
        let mut state = lock(&self.state);
        state.finish(lane, outcome);
        if self.active {
            draw(&mut state);
        } else {
            write_plain(lane, true, outcome.label());
        }
    }
}

impl Default for Bars {
    fn default() -> Self {
        Self::new()
    }
}

/// The process-wide renderer shared by lane readers and in-process build steps.
pub fn shared() -> Arc<Bars> {
    static SHARED: OnceLock<Arc<Bars>> = OnceLock::new();
    SHARED.get_or_init(|| Arc::new(Bars::new())).clone()
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

fn write_plain(lane: &str, stderr: bool, line: &str) {
    if stderr {
        let mut output = io::stderr().lock();
        let _ = writeln!(output, "[{lane}] {line}");
        let _ = output.flush();
    } else {
        let mut output = io::stdout().lock();
        let _ = writeln!(output, "[{lane}] {line}");
        let _ = output.flush();
    }
}

/// Remove the drawn bars and leave the cursor where ordinary output can be
/// written. Lane contents remain in `state` and are redrawn afterwards.
fn clear(state: &mut State) {
    if state.drawn == 0 {
        return;
    }
    let mut output = io::stderr().lock();
    let _ = write!(output, "\x1b[{}F", state.drawn);
    for _ in 0..state.drawn {
        let _ = write!(output, "\x1b[2K\x1b[1E");
    }
    let _ = write!(output, "\x1b[{}F", state.drawn);
    let _ = output.flush();
    state.drawn = 0;
}

fn terminal_columns() -> usize {
    #[cfg(unix)]
    {
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // TIOCGWINSZ writes the current PTY dimensions into this winsize.
        if unsafe { libc::ioctl(libc::STDERR_FILENO, libc::TIOCGWINSZ, &mut size) } == 0 && size.ws_col > 0 {
            return usize::from(size.ws_col);
        }
    }
    40
}

fn draw(state: &mut State) {
    let mut output = io::stderr().lock();
    if state.drawn > 0 {
        let _ = write!(output, "\x1b[{}F", state.drawn);
    }
    // Leave the last column unused so the cursor never enters pending-wrap.
    let columns = terminal_columns().saturating_sub(1);
    let mut rows = 0;
    if state.lanes.len() > 1 {
        let finished = state.lanes.iter().filter(|lane| matches!(lane.outcome, Some((Outcome::Done, _)))).count();
        let failed = state.lanes.iter().filter(|lane| matches!(lane.outcome, Some((Outcome::Failed, _)))).count();
        let mut header = format!("Progress: {finished}/{} done", state.lanes.len());
        if failed > 0 {
            header.push_str(&format!(" | {failed} failed"));
        }
        let _ = write!(output, "\r\x1b[2K{}\n", clip_row(&header, columns));
        rows += 1;
    }
    for lane in &state.lanes {
        let _ = write!(output, "\r\x1b[2K{}\n", render_lane(lane, columns));
        rows += 1;
    }
    let _ = output.flush();
    state.drawn = rows;
    state.last_draw = Some(Instant::now());
}

// Dashboard labels are ASCII on purpose: CJK, emoji, tabs, and control
// characters must not move the cursor or create unaccounted physical rows.
// The original text is retained in normal output and in the release logs.
fn clip_row(text: &str, columns: usize) -> String {
    let mut row: String =
        text.chars().take(columns).map(|ch| if ch.is_ascii_graphic() || ch == ' ' { ch } else { ' ' }).collect();
    if text.chars().nth(columns).is_some() && columns > 3 {
        row.truncate(columns - 3);
        row.push_str("...");
    }
    row
}

fn render_lane(lane: &Lane, columns: usize) -> String {
    if columns >= COMPACT_COLUMNS && lane.outcome.is_none() && lane.record.total.is_some() {
        let detailed = format_lane(lane);
        if detailed.chars().count() <= columns {
            return clip_row(&detailed, columns);
        }
    }
    let name = clip_row(&lane.name, 10);
    if let Some((outcome, seconds)) = lane.outcome {
        return clip_row(&format!("{name:<8} {} {}", outcome.label(), format_duration(seconds)), columns);
    }

    let elapsed = format_duration(lane.record.elapsed_secs.unwrap_or_else(|| lane.started.elapsed().as_secs()));
    let progress = lane.record.done.zip(lane.record.total).and_then(|(done, total)| percentage(done, total));
    let mut suffix = elapsed;
    if let Some(pct) = progress {
        let percent = format!("{:.0}%", pct.floor());
        suffix = format!("{percent} {suffix}");
        if columns >= 38 {
            let width = if columns >= 48 { 8 } else { 4 };
            let filled = (pct * width as f64 / 100.0) as usize;
            suffix = format!("[{}{}] {suffix}", "=".repeat(filled), "-".repeat(width - filled));
        }
    }
    let prefix = format!("{name:<8} ");
    let budget = columns.saturating_sub(prefix.len() + 1 + suffix.len());
    if budget == 0 {
        return clip_row(&format!("{name} {suffix}"), columns);
    }
    let phase = clip_row(&lane.record.phase, budget);
    format!("{prefix}{phase:<budget$} {suffix}")
}

fn format_lane(lane: &Lane) -> String {
    let elapsed = lane.record.elapsed_secs.unwrap_or_else(|| lane.started.elapsed().as_secs());
    let (bar, percentage) = progress_bar(lane.record.done, lane.record.total, lane.outcome.is_some());
    let percentage = if lane.outcome.is_some() {
        "  done".to_owned()
    } else {
        percentage.map_or_else(|| "   --%".to_owned(), |percentage| format!("{percentage:>5.1}%"))
    };
    let mut line = format!("{:<10} [{bar}] {percentage}", lane.name);
    if let Some(done) = lane.record.done {
        let unit = lane.record.unit.as_deref().unwrap_or("items");
        line.push_str("  ");
        line.push_str(&format_amount(done, unit));
        if let Some(total) = lane.record.total {
            line.push_str(" / ");
            line.push_str(&format_amount(total, unit));
        }
    }
    if !lane.outcome.is_some() {
        if let Some(rate) = lane.record.rate {
            line.push_str("  ");
            line.push_str(&format_rate(rate, lane.record.unit.as_deref()));
        }
        if let Some(eta) = lane.record.eta() {
            line.push_str("  ETA ");
            line.push_str(&format_duration(eta));
        }
    }
    line.push(' ');
    line.push_str(if lane.outcome.is_some() { "finished" } else { &lane.record.phase });
    line.push(' ');
    line.push_str(&format_duration(elapsed));
    line
}

fn format_text(record: &ProgressRecord, elapsed: u64) -> String {
    let mut line = record.phase.clone();
    if let Some(done) = record.done {
        let unit = record.unit.as_deref().unwrap_or("items");
        line.push_str("  ");
        line.push_str(&format_amount(done, unit));
        if let Some(total) = record.total {
            line.push_str(" / ");
            line.push_str(&format_amount(total, unit));
            line.push_str(&format!(" ({:.1}%)", percentage(done, total).unwrap_or(0.0)));
        }
    }
    if let Some(rate) = record.rate {
        line.push_str("  ");
        line.push_str(&format_rate(rate, record.unit.as_deref()));
    }
    if let Some(eta) = record.eta() {
        line.push_str("  ETA ");
        line.push_str(&format_duration(eta));
    }
    line.push(' ');
    line.push_str(&format_duration(elapsed));
    line
}

fn percentage(done: u64, total: u64) -> Option<f64> {
    (total > 0).then(|| (100.0 * done as f64 / total as f64).clamp(0.0, 100.0))
}

fn progress_bar(done: Option<u64>, total: Option<u64>, finished: bool) -> (String, Option<f64>) {
    if finished {
        return ("=".repeat(BAR_WIDTH), Some(100.0));
    }
    match (done, total) {
        (Some(done), Some(total)) if total > 0 => {
            let filled = (done.min(total) as u128 * BAR_WIDTH as u128 / total as u128) as usize;
            let bar = format!("{}{}", "=".repeat(filled), "-".repeat(BAR_WIDTH - filled));
            (bar, percentage(done, total))
        }
        _ => ("-".repeat(BAR_WIDTH), None),
    }
}

fn format_amount(amount: u64, unit: &str) -> String {
    if is_bytes(unit) {
        human_bytes(amount as f64)
    } else {
        format!("{amount} {unit}")
    }
}

fn format_rate(rate: f64, unit: Option<&str>) -> String {
    let unit = unit.unwrap_or("items");
    if is_bytes(unit) {
        format!("{}/s", human_bytes(rate))
    } else {
        format!("{rate:.1} {unit}/s")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn parses_transformed_records_and_removes_the_duplicate_lane_prefix() {
        let value = json!({
            "phase": "kernel: hosted kernel compile",
            "done": 2,
            "total": 8,
            "unit": "files",
            "rate": 1.5,
            "eta_secs": 4,
            "elapsed_secs": 9
        });
        assert_eq!(
            ProgressRecord::parse("kernel", &value),
            ProgressRecord {
                phase: "hosted kernel compile".to_owned(),
                done: Some(2),
                total: Some(8),
                unit: Some("files".to_owned()),
                rate: Some(1.5),
                eta_secs: Some(4),
                elapsed_secs: Some(9),
            }
        );
    }

    #[test]
    fn formats_human_units_measured_rate_eta_phase_and_elapsed_time() {
        let lane = Lane {
            name: "kernel".to_owned(),
            record: ProgressRecord::parse(
                "kernel",
                &json!({
                    "phase": "kernel: compile",
                    "done": 2048,
                    "total": 8192,
                    "unit": "bytes",
                    "rate": 1536.0,
                    "eta_secs": 4,
                    "elapsed_secs": 65
                }),
            ),
            started: Instant::now(),
            outcome: None,
        };
        let line = format_lane(&lane);
        assert!(line.contains("25.0%"), "{line}");
        assert!(line.contains("2.0 KiB / 8.0 KiB"), "{line}");
        assert!(line.contains("1.5 KiB/s"), "{line}");
        assert!(line.contains("ETA 4s"), "{line}");
        assert!(line.contains("compile 1m05s"), "{line}");
        let (bar, _) = progress_bar(Some(2048), Some(8192), false);
        assert_eq!(bar.len(), BAR_WIDTH);
    }

    #[test]
    fn zero_and_missing_totals_are_indeterminate_without_nan() {
        for value in [
            json!({"phase":"fetch: download", "done":12, "total":0, "unit":"files"}),
            json!({"phase":"fetch: download", "done":12, "unit":"files"}),
        ] {
            let record = ProgressRecord::parse("fetch", &value);
            assert_eq!(record.total, None);
            assert_eq!(record.eta(), None);
            let lane = Lane { name: "fetch".to_owned(), record, started: Instant::now(), outcome: None };
            let line = format_lane(&lane);
            assert!(line.contains("--%"), "{line}");
            assert!(line.contains("12 files"), "{line}");
            assert!(line.contains("----"), "{line}");
            assert!(!line.contains("NaN"), "{line}");
            assert!(!line.contains("inf"), "{line}");
        }
    }

    #[test]
    fn phase_only_records_and_finished_unknown_totals_remain_well_formed() {
        let record = ProgressRecord::parse("helpers", &json!({"phase":"helpers: working"}));
        assert!(format_text(&record, 3).contains("working 3s"));
        let (bar, percentage) = progress_bar(record.done, record.total, false);
        assert_eq!(bar, "-".repeat(BAR_WIDTH));
        assert_eq!(percentage, None);

        let (bar, _) = progress_bar(record.done, record.total, true);
        assert_eq!(bar, "=".repeat(BAR_WIDTH));
        let lane =
            Lane { name: "helpers".to_owned(), record, started: Instant::now(), outcome: Some((Outcome::Done, 3)) };
        let line = format_lane(&lane);
        assert!(line.contains("done"), "{line}");
        assert!(line.contains("finished"), "{line}");
        assert!(!line.contains("NaN"), "{line}");
    }

    #[test]
    fn portrait_rows_fit_and_keep_the_stage_and_count() {
        let value = json!({"phase": "Compile runtime libraries", "done": 17, "total": 50, "elapsed_secs": 63});
        let mut lane = Lane {
            name: "runtime".to_owned(),
            record: ProgressRecord::parse("runtime", &value),
            started: Instant::now(),
            outcome: None,
        };
        for width in [20, 28, 32, 39, 47, 63, 79, 80, 119] {
            let row = render_lane(&lane, width);
            assert!(row.len() <= width, "{width}: {row}");
            assert!(row.contains("34%") || row.contains("34.0%"), "{row}");
            if width >= 32 {
                assert!(row.contains("Compile"), "{row}");
            }
        }

        lane.record = ProgressRecord::parse("runtime", &json!({"phase": "Compile\nMetal\t界", "elapsed_secs": 63}));
        let row = render_lane(&lane, 39);
        assert!(!row.contains(['?', '%', '\n', '\t']), "{row}");
        assert!(row.ends_with("1m03s"), "{row}");

        lane.outcome = Some((Outcome::Failed, 65));
        assert_eq!(render_lane(&lane, 39), "runtime  FAILED 1m05s");
        lane.outcome = Some((Outcome::Done, 65));
        assert_eq!(render_lane(&lane, 39), "runtime  done 1m05s");
        lane.outcome = Some((Outcome::Blocked, 65));
        assert_eq!(render_lane(&lane, 39), "runtime  BLOCKED 1m05s");
    }

    #[test]
    fn derives_eta_only_from_a_finite_positive_measured_rate() {
        let record = ProgressRecord::parse("guest", &json!({"done":2, "total":10, "unit":"files", "rate":2.0}));
        assert_eq!(record.eta(), Some(4));
        let unknown = ProgressRecord::parse("guest", &json!({"done":2, "total":0, "unit":"files", "rate":2.0}));
        assert_eq!(unknown.eta(), None);
        assert!(ProgressRecord::parse("guest", &json!({"rate":null})).rate.is_none());
    }
}
