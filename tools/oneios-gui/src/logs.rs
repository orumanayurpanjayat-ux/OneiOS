use crate::device::ConnectedDevice;
use std::sync::Arc;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogFilter {
    All,
    ErrorsFaults,
    GpuMetal,
    DisplayKms,
    CpuPerf,
    NonPac,
    TouchInput,
}

impl LogFilter {
    pub const ALL_CHIPS: &'static [LogFilter] = &[
        LogFilter::All,
        LogFilter::ErrorsFaults,
        LogFilter::GpuMetal,
        LogFilter::DisplayKms,
        LogFilter::CpuPerf,
        LogFilter::NonPac,
        LogFilter::TouchInput,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::ErrorsFaults => "Errors",
            Self::GpuMetal => "GPU",
            Self::DisplayKms => "Display",
            Self::CpuPerf => "CPU/Perf",
            Self::NonPac => "Non-PAC",
            Self::TouchInput => "Input",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogSeverity {
    Error,
    Warning,
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CategoryFlags {
    pub error_fault: bool,
    pub gpu_metal: bool,
    pub display_kms: bool,
    pub cpu_perf: bool,
    pub non_pac: bool,
    pub touch_input: bool,
}

impl CategoryFlags {
    pub fn matches(&self, filter: LogFilter) -> bool {
        match filter {
            LogFilter::All => true,
            LogFilter::ErrorsFaults => self.error_fault,
            LogFilter::GpuMetal => self.gpu_metal,
            LogFilter::DisplayKms => self.display_kms,
            LogFilter::CpuPerf => self.cpu_perf,
            LogFilter::NonPac => self.non_pac,
            LogFilter::TouchInput => self.touch_input,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub line_no: usize,
    /// Shared: a visible row, a snapshot or a copy takes the text by refcount, never a copy.
    pub text: Arc<str>,
    pub severity: LogSeverity,
    pub flags: CategoryFlags,
}

impl LogEntry {
    pub fn parse(line_no: usize, text: impl Into<String>) -> Self {
        let text: String = text.into();
        let (severity, flags) = classify_log_line(&text);
        Self {
            line_no,
            text: Arc::from(text),
            severity,
            flags,
        }
    }

    /// `search_lower` must already be ASCII-lowercased. Allocates nothing.
    pub fn matches(&self, filter: LogFilter, search_lower: &str) -> bool {
        self.flags.matches(filter) && contains_ignore_ascii_case(&self.text, search_lower)
    }
}

/// `hay` contains `needle_lower` (already ASCII-lowercase), ignoring ASCII case, without
/// allocating a lowercased copy of `hay` (the old per-line `to_ascii_lowercase()` cost one
/// allocation per log line per frame).
pub fn contains_ignore_ascii_case(hay: &str, needle_lower: &str) -> bool {
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    let h = hay.as_bytes();
    if n.len() > h.len() {
        return false;
    }
    let first = n[0];
    let last_start = h.len() - n.len();
    let mut i = 0;
    while i <= last_start {
        if h[i].to_ascii_lowercase() == first
            && h[i + 1..i + n.len()]
                .iter()
                .zip(&n[1..])
                .all(|(a, b)| a.to_ascii_lowercase() == *b)
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Number of filter chips ([`LogFilter::ALL_CHIPS`]).
pub const CHIP_COUNT: usize = 7;

/// The log viewport's filtered rows and per-chip counts, kept up to date as lines arrive
/// instead of being recomputed from every entry on every frame.
///
/// `indices` holds positions into the entry buffer of the lines that pass the active filter and
/// search. Appends are folded in incrementally ([`Self::append`]), dropping the oldest lines of a
/// capped live buffer shifts them ([`Self::drop_front`]), and only a filter or search change
/// rebuilds from scratch ([`Self::rebuild`]).
#[derive(Debug, Clone)]
pub struct LogView {
    pub indices: Vec<usize>,
    pub counts: [usize; CHIP_COUNT],
    filter: LogFilter,
    query_lower: String,
}

impl Default for LogView {
    fn default() -> Self {
        Self {
            indices: Vec::new(),
            counts: [0; CHIP_COUNT],
            filter: LogFilter::All,
            query_lower: String::new(),
        }
    }
}

impl LogView {
    pub fn filter(&self) -> LogFilter {
        self.filter
    }

    pub fn query_lower(&self) -> &str {
        &self.query_lower
    }

    /// True when `filter` and `query` (raw, any case) are what the view was built for.
    pub fn is_for(&self, filter: LogFilter, query: &str) -> bool {
        self.filter == filter
            && self.query_lower.len() == query.len()
            && self.query_lower.eq_ignore_ascii_case(query)
    }

    fn count(&mut self, e: &LogEntry, add: bool) {
        let f = &e.flags;
        let hits = [
            true,
            f.error_fault,
            f.gpu_metal,
            f.display_kms,
            f.cpu_perf,
            f.non_pac,
            f.touch_input,
        ];
        for (c, hit) in self.counts.iter_mut().zip(hits) {
            if hit {
                if add {
                    *c += 1;
                } else {
                    *c = c.saturating_sub(1);
                }
            }
        }
    }

    pub fn rebuild(&mut self, entries: &[LogEntry], filter: LogFilter, query: &str) {
        self.filter = filter;
        self.query_lower = query.to_ascii_lowercase();
        self.indices.clear();
        self.counts = [0; CHIP_COUNT];
        self.append(entries, 0);
    }

    /// Fold in `entries[start..]`, just appended to the buffer.
    pub fn append(&mut self, entries: &[LogEntry], start: usize) {
        for (i, e) in entries.iter().enumerate().skip(start) {
            self.count(e, true);
            if e.matches(self.filter, &self.query_lower) {
                self.indices.push(i);
            }
        }
    }

    /// Account for `dropped`, the oldest lines, about to be drained from the buffer's front.
    pub fn drop_front(&mut self, dropped: &[LogEntry]) {
        let n = dropped.len();
        for e in dropped {
            self.count(e, false);
        }
        let keep_from = self.indices.partition_point(|&i| i < n);
        self.indices.drain(..keep_from);
        for i in &mut self.indices {
            *i -= n;
        }
    }

    pub fn clear(&mut self) {
        self.indices.clear();
        self.counts = [0; CHIP_COUNT];
    }
}

/// A log file read and classified off the UI thread.
pub struct LoadedLog {
    pub path: PathBuf,
    pub entries: Vec<LogEntry>,
    pub total_lines: usize,
}

/// Read and classify the last `max_lines` lines of `path`. Runs on a worker thread.
pub fn load_log_file(path: PathBuf, max_lines: usize) -> Result<LoadedLog, String> {
    let bytes = fs::read(&path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let content = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = content.lines().collect();
    let total_lines = lines.len();
    let start = total_lines.saturating_sub(max_lines);
    let entries = lines[start..]
        .iter()
        .enumerate()
        .map(|(i, line)| LogEntry::parse(start + i + 1, *line))
        .collect();
    Ok(LoadedLog {
        path,
        entries,
        total_lines,
    })
}

/// Classify a single OneiOS/xnuhost/iOS log line by severity and subsystem tags.
pub fn classify_log_line(line: &str) -> (LogSeverity, CategoryFlags) {
    let lower = line.to_ascii_lowercase();
    let mut flags = CategoryFlags::default();

    let is_error = lower.contains("panic(")
        || lower.contains("anic(cpu")
        || lower.contains("xnuhost e")
        || lower.contains("sigill")
        || lower.contains("sigsegv")
        || lower.contains("sigbus")
        || lower.contains("sigabrt")
        || lower.contains("fatal")
        || lower.contains("error:")
        || lower.contains(" error ")
        || lower.contains("[err]")
        || lower.contains("fault")
        || lower.contains("crash")
        || lower.contains("watchdog")
        || lower.contains("jetsam")
        || lower.contains("failed")
        || lower.contains("abort");

    let is_warn = !is_error
        && (lower.contains("warn")
            || lower.contains("timeout")
            || lower.contains("hang detected")
            || lower.contains("refused")
            || lower.contains("short of memory"));

    flags.error_fault = is_error || is_warn;

    if lower.contains("gpu")
        || lower.contains("metal")
        || lower.contains("vulkan")
        || lower.contains("agx")
        || lower.contains("kgsl")
        || lower.contains("drm2kgsl")
        || lower.contains("shader")
        || lower.contains("spirv")
    {
        flags.gpu_metal = true;
    }

    if lower.contains("display")
        || lower.contains("frame:")
        || lower.contains("kms")
        || lower.contains("/dev/dri")
        || lower.contains("drm")
        || lower.contains("surfaceflinger")
        || lower.contains("hwc")
        || lower.contains("backlight")
        || lower.contains("vsync")
        || lower.contains("iosurface")
    {
        flags.display_kms = true;
    }

    if lower.contains("perf:")
        || lower.contains("oneios-cpu")
        || lower.contains("oneios-top")
        || lower.contains("oneios-mem")
        || lower.contains("oneios-disk")
        || lower.contains("thermal")
        || lower.contains("vcpu")
        || lower.contains("cpu:")
        || lower.contains("schedstat")
    {
        flags.cpu_perf = true;
    }

    if lower.contains("non-pac")
        || lower.contains("non_pac")
        || lower.contains("a64t")
        || lower.contains("a64-patch")
        || lower.contains("pac_emu")
        || lower.contains("pac:")
        || lower.contains("lse")
        || lower.contains("rcpc")
        || lower.contains("sigill")
        || lower.contains("arm64e")
    {
        flags.non_pac = true;
    }

    if lower.contains("touch")
        || lower.contains("hid")
        || lower.contains("pen:")
        || lower.contains("epen")
        || lower.contains("keyboard")
        || lower.contains("haptic")
        || lower.contains("input")
        || lower.contains("backboardd")
    {
        flags.touch_input = true;
    }

    let severity = if is_error {
        LogSeverity::Error
    } else if is_warn {
        LogSeverity::Warning
    } else {
        LogSeverity::Info
    };

    (severity, flags)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionLogFile {
    pub name: String,
    pub group: String,
    pub rel_path: String,
    pub full_path: PathBuf,
    pub size_bytes: u64,
    pub modified_secs: u64,
}

impl SessionLogFile {
    pub fn human_size(&self) -> String {
        if self.size_bytes >= 1024 * 1024 {
            format!("{:.1} MiB", self.size_bytes as f64 / (1024.0 * 1024.0))
        } else if self.size_bytes >= 1024 {
            format!("{:.1} KiB", self.size_bytes as f64 / 1024.0)
        } else {
            format!("{} B", self.size_bytes)
        }
    }
}

/// Discover saved session logs under `out/session-logs/` and `out/logs/`.
pub fn discover_session_logs(repo_root: &Path) -> Vec<SessionLogFile> {
    let mut results = Vec::new();
    let roots = [
        ("session-logs", repo_root.join("out").join("session-logs")),
        ("logs", repo_root.join("out").join("logs")),
    ];

    for (root_label, dir) in roots {
        if dir.is_dir() {
            collect_logs_recursive(repo_root, root_label, &dir, 0, &mut results);
        }
    }

    results.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| a.rel_path.cmp(&b.rel_path))
    });
    results
}

fn collect_logs_recursive(
    repo_root: &Path,
    default_group: &str,
    dir: &Path,
    depth: usize,
    out: &mut Vec<SessionLogFile>,
) {
    if depth > 3 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            collect_logs_recursive(repo_root, default_group, &path, depth + 1, out);
        } else if meta.is_file() && is_log_like_file(&path) {
            let name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let group = path
                .parent()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| default_group.to_string());
            let rel_path = path
                .strip_prefix(repo_root)
                .unwrap_or(&path)
                .display()
                .to_string();
            let modified_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            out.push(SessionLogFile {
                name,
                group,
                rel_path,
                full_path: path,
                size_bytes: meta.len(),
                modified_secs,
            });
        }
    }
}

fn is_log_like_file(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    matches!(ext.as_deref(), Some("log" | "txt"))
}

/// Pull a remote log file from the phone (works on root `adb` AND `su -c` phones, including
/// `chmod 600` files like `/data/local/tmp/oneios/logs/xnuhost.log`) into `out/session-logs/<date>/`.
pub fn pull_remote_log_to_session(
    repo_root: &Path,
    serial: Option<&str>,
    remote_path: &str,
) -> Result<PathBuf, String> {
    let now = chrono::Local::now();
    let date_dir = repo_root
        .join("out")
        .join("session-logs")
        .join(now.format("%Y-%m-%d").to_string());
    fs::create_dir_all(&date_dir)
        .map_err(|e| format!("Failed to create {}: {e}", date_dir.display()))?;

    let base = remote_path
        .rsplit('/')
        .next()
        .unwrap_or("xnuhost.log")
        .trim_end_matches(".log");
    let filename = format!("{base}-{}.log", now.format("%H%M%S"));
    let dest = date_dir.join(filename);

    let quoted = format!("'{}'", remote_path.replace('\'', "'\\''"));
    let inner = format!("cat {quoted}");
    let shell_cmd = format!(
        "if [ \"$(id -u)\" = 0 ]; then {inner}; else su -c '{}'; fi",
        inner.replace('\'', "'\\''")
    );

    let mut cmd = Command::new("adb");
    if let Some(ser) = serial.filter(|s| !s.trim().is_empty()) {
        cmd.args(["-s", ser.trim()]);
    }
    let out = cmd
        .args(["shell", &shell_cmd])
        .output()
        .map_err(|e| format!("Failed to run adb to pull {remote_path}: {e}"))?;

    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("Could not pull {remote_path}: {err}"));
    }
    if out.stdout.is_empty() {
        return Err(format!("Remote log {remote_path} was empty or unreadable."));
    }

    fs::write(&dest, &out.stdout)
        .map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Save the currently buffered log lines to `out/session-logs/<date>/` so analyzers can run on them.
pub fn save_entries_snapshot(
    repo_root: &Path,
    stem: &str,
    entries: &[LogEntry],
) -> Result<PathBuf, String> {
    if entries.is_empty() {
        return Err("No log lines in buffer to save.".to_string());
    }
    let now = chrono::Local::now();
    let date_dir = repo_root
        .join("out")
        .join("session-logs")
        .join(now.format("%Y-%m-%d").to_string());
    fs::create_dir_all(&date_dir)
        .map_err(|e| format!("Failed to create {}: {e}", date_dir.display()))?;

    let safe_stem: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let dest = date_dir.join(format!("{safe_stem}-{}.log", now.format("%H%M%S")));
    let mut body = String::with_capacity(entries.len() * 80);
    for e in entries {
        body.push_str(&e.text);
        body.push('\n');
    }
    fs::write(&dest, body).map_err(|e| format!("Failed to write {}: {e}", dest.display()))?;
    Ok(dest)
}

/// Inputs used to format a paste-ready Markdown bug report summary.
pub struct BugReportContext<'a> {
    pub device: Option<&'a ConnectedDevice>,
    pub log_source: &'a str,
    pub active_filter: LogFilter,
    pub search_query: &'a str,
    pub entries: &'a [LogEntry],
    pub analyzer_summary: Option<&'a str>,
}

/// Format a crisp, ready-to-paste Markdown bug report for GitHub Issues or chat.
pub fn format_bug_report(ctx: &BugReportContext<'_>) -> String {
    let mut out = String::new();
    let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S %Z");
    out.push_str("## OneiOS Diagnostics Report\n\n");
    out.push_str(&format!("- **Generated:** {ts}\n"));
    out.push_str(&format!("- **Log Source:** `{}`\n", ctx.log_source));

    if let Some(dev) = ctx.device {
        out.push_str(&format!(
            "- **Device:** {} (`{}`) — **{}**\n",
            dev.display_name(),
            dev.serial,
            dev.platform.label()
        ));
        if !dev.soc.is_empty() {
            out.push_str(&format!("- **SoC / Hardware:** `{}`\n", dev.soc));
        }
        out.push_str(&format!(
            "- **A/B Slot:** `{}` | **Root:** {} | **xnuhost:** {}\n",
            dev.active_slot,
            dev.root_status,
            if dev.xnuhost_running {
                format!("running ({})", dev.xnuhost_pids)
            } else {
                "idle".to_string()
            }
        ));
    } else {
        out.push_str("- **Device:** No active device selected\n");
    }

    let total = ctx.entries.len();
    let errors = ctx
        .entries
        .iter()
        .filter(|e| e.severity == LogSeverity::Error)
        .count();
    let warns = ctx
        .entries
        .iter()
        .filter(|e| e.severity == LogSeverity::Warning)
        .count();
    let gpu = ctx.entries.iter().filter(|e| e.flags.gpu_metal).count();
    let display = ctx.entries.iter().filter(|e| e.flags.display_kms).count();
    let non_pac = ctx.entries.iter().filter(|e| e.flags.non_pac).count();

    out.push_str(&format!(
        "- **Log Stats:** {total} lines ({errors} errors/faults, {warns} warnings, {gpu} GPU/Metal, {display} Display/KMS, {non_pac} Non-PAC)\n"
    ));
    if ctx.active_filter != LogFilter::All || !ctx.search_query.is_empty() {
        out.push_str(&format!(
            "- **Active View Filter:** `{}` (search: `{}`)\n",
            ctx.active_filter.label(),
            ctx.search_query
        ));
    }

    if let Some(summary) = ctx.analyzer_summary.filter(|s| !s.trim().is_empty()) {
        out.push_str("\n### Analyzer Output\n\n```text\n");
        let lines: Vec<&str> = summary.lines().take(60).collect();
        out.push_str(&lines.join("\n"));
        out.push_str("\n```\n");
    }

    let mut highlight: Vec<&LogEntry> = ctx
        .entries
        .iter()
        .filter(|e| e.severity == LogSeverity::Error)
        .collect();
    let section_title = if !highlight.is_empty() {
        if highlight.len() > 40 {
            highlight = highlight.split_off(highlight.len() - 40);
        }
        "Key Errors & Faults (up to last 40)"
    } else {
        let search_lower = ctx.search_query.to_ascii_lowercase();
        highlight = ctx
            .entries
            .iter()
            .filter(|e| e.matches(ctx.active_filter, &search_lower))
            .collect();
        if highlight.len() > 40 {
            highlight = highlight.split_off(highlight.len() - 40);
        }
        "Relevant Log Excerpt (up to last 40)"
    };

    out.push_str(&format!("\n### {section_title}\n\n```text\n"));
    for e in highlight {
        out.push_str(&format!("{:>6} | {}\n", e.line_no, e.text));
    }
    out.push_str("```\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_subsystems_and_severities() {
        let (sev, flags) = classify_log_line("[12.34] xnuhost E non-pac: SIGILL at 0x18001234 (LSE)");
        assert_eq!(sev, LogSeverity::Error);
        assert!(flags.error_fault);
        assert!(flags.non_pac);

        let (sev2, flags2) = classify_log_line("[45.10] metal2vulkan: Vulkan device ready (KGSL)");
        assert_eq!(sev2, LogSeverity::Info);
        assert!(flags2.gpu_metal);

        let (_, flags3) = classify_log_line("[88.01] frame: 60.0 fps /dev/dri/card0 KMS scanout");
        assert!(flags3.display_kms);

        let (_, flags4) = classify_log_line("[90.00] perf: oneios-cpu vcpu0 18% thermal=37C");
        assert!(flags4.cpu_perf);

        let (_, flags5) = classify_log_line("[91.00] touch: HID finger down pen: hover");
        assert!(flags5.touch_input);
    }

    #[test]
    fn discovers_nested_session_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let d1 = tmp.path().join("out").join("session-logs").join("2026-11-30-test");
        fs::create_dir_all(&d1).unwrap();
        fs::write(d1.join("xnuhost.log"), "hello\n").unwrap();
        fs::write(d1.join("archive.zip"), "binary\n").unwrap();

        let logs = discover_session_logs(tmp.path());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].name, "xnuhost.log");
        assert_eq!(logs[0].group, "2026-11-30-test");
    }

    #[test]
    fn saves_snapshot_to_session_logs() {
        let tmp = tempfile::tempdir().unwrap();
        let entries = vec![
            LogEntry::parse(1, "[1.0] xnuhost boot"),
            LogEntry::parse(2, "[2.0] frame: 1"),
        ];
        let path = save_entries_snapshot(tmp.path(), "live-xnuhost", &entries).unwrap();
        assert!(path.is_file());
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("[1.0] xnuhost boot"));
        assert!(saved.contains("[2.0] frame: 1"));
    }

    #[test]
    fn formats_markdown_bug_report() {
        let entries = vec![
            LogEntry::parse(1, "[1.0] versions: runtime=v0.1.50"),
            LogEntry::parse(2, "[2.0] panic(cpu 0 caller 0xffff): test fault"),
        ];
        let report = format_bug_report(&BugReportContext {
            device: None,
            log_source: "out/session-logs/test/xnuhost.log",
            active_filter: LogFilter::All,
            search_query: "",
            entries: &entries,
            analyzer_summary: Some("boot stages: ok"),
        });
        assert!(report.contains("## OneiOS Diagnostics Report"));
        assert!(report.contains("1 errors/faults"));
        assert!(report.contains("panic(cpu 0 caller 0xffff)"));
        assert!(report.contains("boot stages: ok"));
    }
}

#[cfg(test)]
mod view_tests {
    use super::*;

    fn buf(lines: &[&str]) -> Vec<LogEntry> {
        lines
            .iter()
            .enumerate()
            .map(|(i, l)| LogEntry::parse(i + 1, *l))
            .collect()
    }

    #[test]
    fn case_insensitive_contains_without_alloc() {
        assert!(contains_ignore_ascii_case("Metal2Vulkan READY", "vulkan ready"));
        assert!(contains_ignore_ascii_case("abc", ""));
        assert!(!contains_ignore_ascii_case("ab", "abc"));
        assert!(!contains_ignore_ascii_case("frame: 60", "fps"));
        assert!(contains_ignore_ascii_case("xxFPS", "fps"));
    }

    #[test]
    fn incremental_view_matches_full_rebuild() {
        let mut entries = buf(&[
            "[1] boot",
            "[2] metal2vulkan: gpu ready",
            "[3] panic(cpu 0): fault",
            "[4] frame: 60 KMS",
            "[5] GPU hang detected",
        ]);
        let mut view = LogView::default();
        view.rebuild(&entries[..2], LogFilter::GpuMetal, "");
        view.append(&entries, 2);
        let mut full = LogView::default();
        full.rebuild(&entries, LogFilter::GpuMetal, "");
        assert_eq!(view.indices, full.indices);
        assert_eq!(view.counts, full.counts);
        assert_eq!(view.indices, vec![1, 4]);
        assert_eq!(view.counts[0], 5);

        // Drop the two oldest lines the way a capped live buffer does.
        view.drop_front(&entries[..2]);
        entries.drain(..2);
        full.rebuild(&entries, LogFilter::GpuMetal, "");
        assert_eq!(view.indices, full.indices);
        assert_eq!(view.counts, full.counts);
        assert_eq!(view.indices, vec![2]);
    }

    #[test]
    fn view_tracks_query_and_filter() {
        let entries = buf(&["Touch: down", "touch: up", "frame"]);
        let mut view = LogView::default();
        view.rebuild(&entries, LogFilter::All, "TOUCH");
        assert!(view.is_for(LogFilter::All, "touch"));
        assert!(!view.is_for(LogFilter::GpuMetal, "touch"));
        assert_eq!(view.indices, vec![0, 1]);
    }

    #[test]
    fn loads_tail_of_log_file() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("x.log");
        fs::write(&p, "a\nb\nc\nd\n").unwrap();
        let loaded = load_log_file(p, 2).unwrap();
        assert_eq!(loaded.total_lines, 4);
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].line_no, 3);
        assert_eq!(&*loaded.entries[1].text, "d");
    }
}
