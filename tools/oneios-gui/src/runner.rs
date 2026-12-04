use async_channel::{Receiver, unbounded};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;

/// A command ready to be executed or displayed in the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub display_label: String,
}

impl CommandSpec {
    pub fn new(program: impl Into<String>, args: Vec<String>, display_label: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args,
            cwd: None,
            env: Vec::new(),
            display_label: display_label.into(),
        }
    }

    pub fn with_cwd(mut self, cwd: PathBuf) -> Self {
        self.cwd = Some(cwd);
        self
    }

    pub fn with_env(mut self, key: impl Into<String>, val: impl Into<String>) -> Self {
        self.env.push((key.into(), val.into()));
        self
    }

    /// Render a clean shell-like preview string for showing in the UI.
    pub fn preview_command(&self) -> String {
        let mut parts = Vec::new();
        for (k, v) in &self.env {
            parts.push(format!("{k}={v}"));
        }
        parts.push(self.program.clone());
        for a in &self.args {
            if a.contains(' ') || a.contains('\t') {
                parts.push(format!("\"{a}\""));
            } else {
                parts.push(a.clone());
            }
        }
        parts.join(" ")
    }

    pub fn to_std_command(&self) -> Command {
        let mut cmd = Command::new(&self.program);
        cmd.args(&self.args);
        if let Some(cwd) = &self.cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in &self.env {
            cmd.env(k, v);
        }
        cmd
    }
}

/// Incremental event emitted by a streaming subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Line { is_stderr: bool, text: String },
    Exited { code: Option<i32>, cancelled: bool },
    Error(String),
}

/// Handle to cancel a running background process.
#[derive(Clone)]
pub struct CancelHandle {
    pid: u32,
    cancelled: Arc<AtomicBool>,
}

impl CancelHandle {
    /// True when both handles control the same spawned process.
    pub fn same_as(&self, other: &CancelHandle) -> bool {
        Arc::ptr_eq(&self.cancelled, &other.cancelled)
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Request process termination without blocking the UI thread.
    pub fn cancel(&self) {
        if self.cancelled.swap(true, Ordering::SeqCst) {
            return;
        }
        let pid = self.pid;
        thread::spawn(move || {
            #[cfg(unix)]
            {
                // Send SIGTERM first so scripts/tools can clean up gracefully.
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status();
            }
            #[cfg(windows)]
            {
                let _ = Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/T", "/F"])
                    .status();
            }
        });
    }
}

/// Spawn a subprocess and stream stdout/stderr lines asynchronously over an `async_channel`.
/// Uses blocking pipe reads on dedicated OS threads (no sleep, no polling loops).
pub fn spawn_streaming(spec: CommandSpec) -> Result<(CancelHandle, Receiver<StreamEvent>), String> {
    let mut cmd = spec.to_std_command();
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to start `{}`: {e}", spec.program))?;

    let pid = child.id();
    let cancelled = Arc::new(AtomicBool::new(false));
    let handle = CancelHandle {
        pid,
        cancelled: Arc::clone(&cancelled),
    };

    let (tx, rx) = unbounded();

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let tx_out = tx.clone();
    let out_thread = thread::spawn(move || {
        if let Some(out) = stdout {
            let mut reader = BufReader::new(out);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = buf.trim_end_matches(['\r', '\n']).to_string();
                        if tx_out
                            .send_blocking(StreamEvent::Line {
                                is_stderr: false,
                                text: line,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_out.send_blocking(StreamEvent::Error(format!(
                            "stdout read error: {e}"
                        )));
                        break;
                    }
                }
            }
        }
    });

    let tx_err = tx.clone();
    let err_thread = thread::spawn(move || {
        if let Some(err) = stderr {
            let mut reader = BufReader::new(err);
            let mut buf = String::new();
            loop {
                buf.clear();
                match reader.read_line(&mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let line = buf.trim_end_matches(['\r', '\n']).to_string();
                        if tx_err
                            .send_blocking(StreamEvent::Line {
                                is_stderr: true,
                                text: line,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    Err(e) => {
                        let _ = tx_err.send_blocking(StreamEvent::Error(format!(
                            "stderr read error: {e}"
                        )));
                        break;
                    }
                }
            }
        }
    });

    thread::spawn(move || {
        let _ = out_thread.join();
        let _ = err_thread.join();
        match child.wait() {
            Ok(status) => {
                let _ = tx.send_blocking(StreamEvent::Exited {
                    code: status.code(),
                    cancelled: cancelled.load(Ordering::SeqCst),
                });
            }
            Err(e) => {
                let _ = tx.send_blocking(StreamEvent::Error(format!("wait error: {e}")));
            }
        }
    });

    Ok((handle, rx))
}

/// Run a short command to completion and capture its combined output.
pub fn run_capture(spec: &CommandSpec) -> Result<(Option<i32>, String, String), String> {
    let out = spec
        .to_std_command()
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Failed to run `{}`: {e}", spec.program))?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_stdout_and_stderr_lines_to_completion() {
        let spec = CommandSpec::new(
            "sh",
            vec![
                "-c".to_string(),
                "echo hello-out; echo hello-err >&2; exit 0".to_string(),
            ],
            "test echo",
        );
        let (_handle, rx) = spawn_streaming(spec).unwrap();
        let mut saw_out = false;
        let mut saw_err = false;
        let mut exit_code = None;

        while let Ok(ev) = rx.recv_blocking() {
            match ev {
                StreamEvent::Line {
                    is_stderr: false,
                    text,
                } if text == "hello-out" => saw_out = true,
                StreamEvent::Line {
                    is_stderr: true,
                    text,
                } if text == "hello-err" => saw_err = true,
                StreamEvent::Exited { code, cancelled } => {
                    assert!(!cancelled);
                    exit_code = code;
                }
                _ => {}
            }
        }

        assert!(saw_out);
        assert!(saw_err);
        assert_eq!(exit_code, Some(0));
    }

    #[test]
    fn preview_command_formats_env_and_quotes() {
        let spec = CommandSpec::new(
            "sh",
            vec!["script.sh".into(), "path with space".into()],
            "demo",
        )
        .with_env("HOSTED_OUT", "gui-test");
        assert_eq!(
            spec.preview_command(),
            "HOSTED_OUT=gui-test sh script.sh \"path with space\""
        );
    }
}
