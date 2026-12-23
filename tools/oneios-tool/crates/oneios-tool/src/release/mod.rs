//! Host-side release orchestration. Component builders still own their build and validation logic.
mod apk;
mod publish;
mod runtime;

use clap::Args as ClapArgs;
use serde_json::{json, Value};
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

use crate::build_progress::{Mode, PREFIX};

const REPO: &str = "akshaynexus/OneiOS";
type Result<T> = std::result::Result<T, String>;

#[derive(ClapArgs, Clone, Debug)]
pub struct Args {
    /// Runtime version (optionally prefixed with v)
    #[arg(value_parser = parse_version)]
    version: String,
    /// Build and verify assets and notes without publishing
    #[arg(long)]
    build_only: bool,
    /// Exclude the OneOS APK
    #[arg(long, conflicts_with = "apk_only")]
    runtime_only: bool,
    /// Exclude the OneiOS runtime
    #[arg(long)]
    apk_only: bool,
    /// Skip the separate host and APK unit-test lanes, not asset checks
    #[arg(long)]
    skip_tests: bool,
    /// Exclude the separate SAPD companion archive
    #[arg(long)]
    no_kit: bool,
    /// Total concurrent build workers (default: all available CPU cores)
    #[arg(long, value_parser = positive_jobs)]
    jobs: Option<usize>,
    /// Progress display (default: bars on a terminal, text otherwise)
    #[arg(long, value_enum)]
    progress: Option<Mode>,
    /// Explicitly select the metal2vulkan-rt + Turnip guest build instead of UniXNU/NativeMetal
    #[arg(long, conflicts_with = "metal_legacy")]
    metal_rt: bool,
    /// Explicitly select the legacy Metal build (`624bab3`)
    #[arg(long)]
    metal_legacy: bool,
    /// Omit the Adreno guest plug-ins (local build only)
    #[arg(long, conflicts_with_all = ["metal_dir", "metal_legacy", "metal_rt"], requires = "build_only")]
    no_metal: bool,
    /// Reuse an existing Adreno guest build
    #[arg(long)]
    metal_dir: Option<PathBuf>,
    /// Reuse an additional Adreno guest build (repeatable)
    #[arg(long, requires = "metal_dir")]
    metal_more_dir: Vec<PathBuf>,
    /// Omit the Radeon guest plug-ins
    #[arg(long, conflicts_with = "metal_amd_dir")]
    no_metal_amd: bool,
    /// Reuse an existing Radeon guest build
    #[arg(long)]
    metal_amd_dir: Option<PathBuf>,
    /// Omit Gunyah host components
    #[arg(long, conflicts_with_all = ["gunyah_host_dir", "gunyah_loaders", "gunyah_guest_kit"])]
    no_gunyah: bool,
    /// Reuse an existing Gunyah host build
    #[arg(long)]
    gunyah_host_dir: Option<PathBuf>,
    /// Also build the distributable Gunyah EFI loaders
    #[arg(long, conflicts_with = "apk_only")]
    gunyah_loaders: bool,
    /// Also build the EFI loaders and native guest kernel seed
    #[arg(long, conflicts_with = "apk_only")]
    gunyah_guest_kit: bool,
}

fn positive_jobs(value: &str) -> Result<usize> {
    value.parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(|| "jobs must be a positive integer".into())
}

fn release_jobs(args: &Args) -> Result<usize> {
    if let Some(jobs) = args.jobs.or_else(|| oneios_common::job::jobs_given().then(oneios_common::job::jobs)) {
        return Ok(jobs);
    }
    match env::var("JOBS") {
        Ok(value) => positive_jobs(&value).map_err(|error| format!("JOBS: {error}")),
        Err(env::VarError::NotPresent) => Ok(thread::available_parallelism().map_or(1, usize::from)),
        Err(error) => Err(format!("JOBS: {error}")),
    }
}

/// All runnable lanes register together before starting. Later commands can take over slots
/// returned by finished lanes; a command already running keeps the budget it started with.
struct Budget {
    total: usize,
    active: Mutex<Vec<&'static str>>,
}

impl Budget {
    fn share(&self, lane: &str) -> usize {
        let active = self.active.lock().unwrap();
        let index = active.iter().position(|&name| name == lane).expect("lane registered before starting");
        self.total / active.len() + usize::from(index < self.total % active.len())
    }

    fn finish(&self, lane: &str) {
        self.active.lock().unwrap().retain(|&name| name != lane);
    }
}

fn default_mode() -> Mode {
    if std::io::stderr().is_terminal() {
        Mode::Bars
    } else {
        Mode::Text
    }
}

fn parse_version(input: &str) -> Result<String> {
    let version = input.strip_prefix('v').unwrap_or(input);
    let (number, suffix) = version.split_once('-').map_or((version, None), |(n, s)| (n, Some(s)));
    let mut parts = number.split('.');
    let numbers_ok = (0..3)
        .all(|_| parts.next().is_some_and(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit())))
        && parts.next().is_none();
    let suffix_ok = suffix.is_none_or(|s| {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')
    });
    if numbers_ok && suffix_ok {
        Ok(version.to_owned())
    } else {
        Err("expected X.Y.Z or X.Y.Z-suffix".into())
    }
}

struct Context {
    root: PathBuf,
    out: PathBuf,
    files: PathBuf,
    tool: PathBuf,
    version: String,
    sha: String,
    tag: String,
    mode: Mode,
    jobs: usize,
    sdk: Option<PathBuf>,
    ndk: Option<PathBuf>,
    path: Option<std::ffi::OsString>,
    gunyah_host_cache_key: Option<String>,
}

impl Context {
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command.current_dir(&self.root).stdin(Stdio::null());
        command.env("ONEIOS_TOOL", &self.tool);
        if let Some(sdk) = &self.sdk {
            command.env("ANDROID_HOME", sdk);
        }
        if let Some(ndk) = &self.ndk {
            command.env("ANDROID_NDK_ROOT", ndk);
        }
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }
}

struct Lane {
    ctx: Arc<Context>,
    name: &'static str,
    log: Mutex<File>,
    budget: Option<Arc<Budget>>,
}

impl Lane {
    fn new(ctx: Arc<Context>, name: &'static str) -> Result<Self> {
        let log =
            File::create(ctx.out.join("logs").join(format!("{name}.log"))).map_err(|e| format!("{name} log: {e}"))?;
        Ok(Self { ctx, name, log: Mutex::new(log), budget: None })
    }

    fn jobs(&self) -> usize {
        self.budget.as_ref().map_or(self.ctx.jobs, |budget| budget.share(self.name))
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = self.ctx.command(program);
        let jobs = self.jobs().to_string();
        command.env("JOBS", &jobs).env("CARGO_BUILD_JOBS", &jobs).env("RAYON_NUM_THREADS", jobs);
        command
    }

    fn exec(&self, program: &str, args: &[&str]) -> Command {
        let mut command = self.command(program);
        command.args(args);
        command
    }

    fn tool(&self, args: &[&str]) -> Command {
        let mut command = self.command(&self.ctx.tool);
        if args.first() == Some(&"build") {
            command.arg("build").args(["--progress", "json"]).args(&args[1..]);
        } else {
            command.args(args);
        }
        command
    }

    fn progress(&self, value: &Value) {
        match self.ctx.mode {
            Mode::Bars => crate::build_bars::shared().progress(self.name, value),
            Mode::Json => eprintln!("{PREFIX}{value}"),
            Mode::Text => {
                let phase = value.get("phase").and_then(Value::as_str).unwrap_or("working");
                if let (Some(done), Some(total), Some(unit)) = (
                    value.get("done").and_then(Value::as_u64),
                    value.get("total").and_then(Value::as_u64),
                    value.get("unit").and_then(Value::as_str),
                ) {
                    eprintln!("[{}] {phase}: {done}/{total} {unit}", self.name);
                } else {
                    eprintln!("[{}] {phase}", self.name);
                }
            }
            Mode::Off => {}
        }
    }

    fn phase(&self, label: &str) {
        self.progress(&json!({"lane": self.name, "phase": label}));
    }

    fn complete(&self) {
        if self.ctx.mode == Mode::Bars {
            crate::build_bars::shared().finish(self.name);
        } else {
            self.phase("Passed");
        }
    }

    fn line(&self, stderr: bool, line: &str) -> Result<()> {
        writeln!(self.log.lock().unwrap_or_else(|poisoned| poisoned.into_inner()), "{line}")
            .map_err(|e| format!("{} log: {e}", self.name))?;
        if let Some(mut record) = line.strip_prefix(PREFIX).and_then(|body| serde_json::from_str::<Value>(body).ok()) {
            if let Some(fields) = record.as_object_mut() {
                fields.insert("lane".into(), self.name.into());
                self.progress(&record);
                return Ok(());
            }
        }
        // A real terminal gets a stable dashboard. Unabridged child output
        // stays in the lane log; pipes and --progress text still stream it.
        if self.ctx.mode == Mode::Bars {
            let bars = crate::build_bars::shared();
            if bars.is_interactive() {
                bars.refresh();
                return Ok(());
            }
        }
        if stderr {
            eprintln!("[{}] {line}", self.name);
        } else {
            println!("[{}] {line}", self.name);
        }
        Ok(())
    }

    fn run(&self, command: &mut Command) -> Result<()> {
        self.run_redacted(command, "")
    }

    fn run_redacted(&self, command: &mut Command, secret: &str) -> Result<()> {
        let name = command.get_program().to_string_lossy().into_owned();
        // Keep the foreground process group. Ctrl+C reaches the CLI and all
        // lane children, and Rust does not start them with SIGINT ignored.
        let mut child =
            command.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("{name}: {e}"))?;
        let stdout = child.stdout.take().expect("piped stdout");
        let stderr = child.stderr.take().expect("piped stderr");
        let (status, out, err) = thread::scope(|scope| {
            let out = scope.spawn(|| self.stream(stdout, false, secret));
            let err = scope.spawn(|| self.stream(stderr, true, secret));
            (child.wait(), out.join(), err.join())
        });
        let out = out.map_err(|_| format!("{name}: stdout reader failed"))??;
        let err = err.map_err(|_| format!("{name}: stderr reader failed"))??;
        let status = status.map_err(|e| format!("{name}: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            let reason = out.into_iter().chain(err).max_by_key(|(priority, _)| *priority);
            Err(match reason {
                Some((_, message)) => format!("{message} ({name}: {status})"),
                None => format!("{name} exited with {status}"),
            })
        }
    }

    fn stream(&self, pipe: impl std::io::Read, stderr: bool, secret: &str) -> Result<Option<(u8, String)>> {
        let mut pipe = BufReader::new(pipe);
        let mut bytes = Vec::new();
        let mut first_error = None;
        let mut diagnostic: Option<(u8, String)> = None;
        let mut gradle_reason = false;
        loop {
            bytes.clear();
            if pipe.read_until(b'\n', &mut bytes).map_err(|e| format!("read build output: {e}"))? == 0 {
                break;
            }
            let line = String::from_utf8_lossy(&bytes);
            let line = if secret.is_empty() { line } else { line.replace(secret, "[redacted]").into() };
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some((priority, message)) = failure_diagnostic(line, &mut gradle_reason) {
                if diagnostic.as_ref().is_none_or(|(previous, _)| priority > *previous) {
                    diagnostic = Some((priority, message));
                }
            }
            if let Err(error) = self.line(stderr, line) {
                // Drain both streams even if the disk filling prevents keeping a log.
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(diagnostic), Err)
    }

    fn capture(&self, command: &mut Command) -> Result<String> {
        checked_output(command)
    }
}

// Pick a useful reason from already redacted child output. Keep only the
// first diagnostic at each priority; generic build trailers must not replace it.
fn failure_diagnostic(line: &str, gradle_reason: &mut bool) -> Option<(u8, String)> {
    let trimmed = line.trim();
    let priority = if let Some(heading) = trimmed.strip_prefix("* ") {
        *gradle_reason = heading == "What went wrong:";
        return None;
    } else if *gradle_reason && trimmed.starts_with("> ") {
        4
    } else if trimmed.starts_with("error:") || trimmed.starts_with("error[") || trimmed.starts_with("fatal:") {
        3
    } else if *gradle_reason && !trimmed.is_empty() {
        2
    } else if trimmed.starts_with("FAILURE:") {
        1
    } else {
        return None;
    };
    let message = trimmed.chars().filter(|ch| !ch.is_control()).take(240).collect::<String>();
    Some((priority, message))
}

const GUNYAH_BLOCKED: &str = "runtime package blocked by Gunyah";

fn report_lane_failure(mode: Mode, lane: &str, error: &str, block_release: bool) {
    let message = error.lines().next().unwrap_or("failed");
    let blocked = lane == "runtime" && message.starts_with(GUNYAH_BLOCKED);
    if mode == Mode::Bars {
        let bars = crate::build_bars::shared();
        if blocked {
            bars.block(lane);
        } else {
            bars.fail(lane);
        }
        if block_release {
            bars.block("release");
        }
        bars.notice(lane, &format!("{message} (see {lane}.log)"));
    } else if mode == Mode::Json {
        let phase = if blocked { "Blocked" } else { "Failed" };
        eprintln!("{PREFIX}{}", json!({"lane": lane, "phase": phase, "reason": message}));
        if block_release {
            eprintln!("{PREFIX}{}", json!({"lane": "release", "phase": "Blocked", "dependency": lane}));
        }
    } else {
        eprintln!("[{lane}] {message} (see {lane}.log)");
    }
}

fn after_prerequisites<T>(errors: Vec<String>, out: &Path, finalize: impl FnOnce() -> Result<T>) -> Result<T> {
    if errors.is_empty() {
        finalize()
    } else {
        Err(format!("{}; see {}/logs; nothing was published", errors.join("; "), out.display()))
    }
}

fn checked_output(command: &mut Command) -> Result<String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let output = command.output().map_err(|e| format!("{name}: {e}"))?;
    if !output.status.success() {
        return Err(format!("{name}: {} ({})", String::from_utf8_lossy(&output.stderr).trim(), output.status));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn git(root: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command.current_dir(root).args(args).stdin(Stdio::null());
    command
}

fn git_ok(root: &Path, args: &[&str]) -> Result<()> {
    checked_output(&mut git(root, args)).map(|_| ())
}

fn gh_release_absent(tag: &str) -> Result<()> {
    // A failed API call is not the same thing as a nonexistent tag.
    let output = Command::new("gh")
        .args(["api", "--include", &format!("repos/{REPO}/releases/tags/{tag}")])
        .output()
        .map_err(|e| format!("gh: {e}"))?;
    if output.status.success() {
        return Err(format!("release {tag} already exists"));
    }
    let response = String::from_utf8_lossy(&output.stdout);
    if response
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("HTTP/") && line.split_whitespace().nth(1) == Some("404"))
    {
        Ok(())
    } else {
        Err(format!("could not check whether release {tag} exists"))
    }
}

const GUNYAH_TARGETS: &[&str] = &["aarch64-linux-android", "aarch64-unknown-none-softfloat"];

fn needs_gunyah_build(args: &Args) -> bool {
    !args.apk_only && !args.no_gunyah && args.gunyah_host_dir.is_none()
}

fn missing_gunyah_targets(installed: &str) -> Vec<&'static str> {
    GUNYAH_TARGETS.iter().copied().filter(|target| !installed.lines().any(|line| line.trim() == *target)).collect()
}

fn check_gunyah_rust(path: Option<&std::ffi::OsStr>) -> Result<()> {
    use crate::build_gunyah::CROSVM_RUST;

    let rustup = || {
        let mut command = Command::new("rustup");
        if let Some(path) = path {
            command.env("PATH", path);
        }
        command
    };
    let install_hint = |error| {
        format!(
        "cannot check Gunyah Rust {CROSVM_RUST}: {error}; install rustup if needed, then run: rustup toolchain install {CROSVM_RUST} --profile minimal --target {}",
        GUNYAH_TARGETS.join(",")
    )
    };
    // Unlike `target list`, `rustup run` without --install does not provision a missing toolchain.
    checked_output(rustup().args(["run", CROSVM_RUST, "rustc", "--version"])).map_err(install_hint)?;
    let installed = checked_output(rustup().args(["target", "list", "--installed", "--toolchain", CROSVM_RUST]))
        .map_err(install_hint)?;
    let missing = missing_gunyah_targets(&installed);
    if !missing.is_empty() {
        return Err(format!(
            "Gunyah Rust {CROSVM_RUST} is missing {}; run: rustup target add --toolchain {CROSVM_RUST} {}",
            missing.join(", "),
            missing.join(" ")
        ));
    }
    Ok(())
}

fn preflight(root: &Path, args: &Args) -> Result<Context> {
    if !args.apk_only {
        runtime::validate(root, args)?;
    }
    git_ok(root, &["diff", "--quiet", "HEAD", "--", ".", ":!app"])
        .map_err(|_| "uncommitted changes to tracked OneiOS files; commit or stash first".to_owned())?;
    let sha = checked_output(&mut git(root, &["rev-parse", "HEAD"]))?;
    let tag = format!("v{}", args.version);
    if !args.build_only {
        git_ok(root, &["fetch", "-q", "origin", "main"])?;
        git_ok(root, &["merge-base", "--is-ancestor", &sha, "refs/remotes/origin/main"])
            .map_err(|_| format!("HEAD {sha} is not on origin/main"))?;
        let login = checked_output(Command::new("gh").args(["api", "user", "--jq", ".login"]))?;
        if login != "akshaynexus" {
            return Err("publishing requires gh authenticated as akshaynexus".into());
        }
        for candidate in
            std::iter::once(tag.clone()).chain((!args.no_kit).then(|| format!("sapd-kit-{}", args.version)))
        {
            gh_release_absent(&candidate)?;
            let git_tag =
                checked_output(&mut git(root, &["ls-remote", "--tags", "origin", &format!("refs/tags/{candidate}")]))?;
            if !git_tag.is_empty() {
                return Err(format!("tag {candidate} already exists on origin"));
            }
        }
    }
    let tool = env::current_exe().map_err(|e| format!("locate oneios-tool: {e}"))?;
    let home = env::var_os("HOME").map(PathBuf::from);
    let sdk_roots = env::var_os("ANDROID_HOME")
        .into_iter()
        .chain(env::var_os("ANDROID_SDK_ROOT"))
        .map(PathBuf::from)
        .chain(home.iter().flat_map(|home| [home.join("Android/Sdk"), home.join("Library/Android/sdk")]));
    let sdk = sdk_roots.clone().find(|dir| dir.join("build-tools/37.0.0/apksigner").is_file());
    let ndk = env::var_os("ANDROID_NDK_ROOT").filter(|value| !value.is_empty()).map(PathBuf::from).or_else(|| {
        sdk_roots.map(|sdk| sdk.join("ndk/28.2.13676358")).find(|dir| dir.join("source.properties").is_file())
    });
    if !args.apk_only && ndk.is_none() {
        return Err("no NDK 28.2.13676358 (set ANDROID_NDK_ROOT)".into());
    }
    let path = home.map(|home| home.join(".cargo/bin")).filter(|dir| dir.join("rustup").is_file()).and_then(|dir| {
        env::join_paths(std::iter::once(dir).chain(env::split_paths(&env::var_os("PATH").unwrap_or_default()))).ok()
    });
    let out = root.join("out/release-local").join(&args.version);
    let files = out.join("files");
    let mut ctx = Context {
        root: root.to_owned(),
        out,
        files,
        tool,
        version: args.version.clone(),
        sha,
        tag,
        mode: args.progress.unwrap_or_else(default_mode),
        jobs: release_jobs(args)?,
        sdk,
        ndk,
        path,
        gunyah_host_cache_key: None,
    };
    let host = needs_gunyah_build(args);
    if host {
        ctx.gunyah_host_cache_key = runtime::warm_gunyah_host_key(&ctx);
    }
    let build_host = host && ctx.gunyah_host_cache_key.is_none();
    if build_host {
        check_gunyah_rust(ctx.path.as_deref())?;
    }
    crate::build_gunyah::ensure_build_dependencies(
        build_host,
        args.gunyah_loaders || args.gunyah_guest_kit,
        args.gunyah_guest_kit,
    )?;
    Ok(ctx)
}

#[cfg(unix)]
fn lock(root: &Path, version: &str) -> Result<File> {
    use std::os::fd::AsRawFd;
    let parent = root.join("out/release-local");
    fs::create_dir_all(&parent).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(parent.join(format!("{version}.lock")))
        .map_err(|e| e.to_string())?;
    // SAFETY: the File keeps this owned descriptor live until the release ends.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(format!("could not lock release {version}: {}", std::io::Error::last_os_error()));
    }
    Ok(lock)
}

fn kit(lane: &mut Lane, _: &Args) -> Result<()> {
    lane.phase("Build SAPD kit");
    lane.run(
        lane.tool(&["build", "kit", &lane.ctx.version, "--out"])
            .arg(&lane.ctx.files)
            .arg("--work")
            .arg(lane.ctx.out.join("kit")),
    )
}

#[cfg(unix)]
fn execute(root: &Path, args: &Args) -> Result<()> {
    let ctx = Arc::new(preflight(root, args)?);
    // Component builders also use shared repo outputs, so lock across versions.
    let _guard = lock(root, "active")?;
    if ctx.out.exists() {
        fs::remove_dir_all(&ctx.out).map_err(|e| format!("clear {}: {e}", ctx.out.display()))?;
    }
    fs::create_dir_all(&ctx.files)
        .and_then(|()| fs::create_dir_all(ctx.out.join("logs")))
        .map_err(|e| e.to_string())?;
    eprintln!(
        "release {} at {}; {} build jobs; logs in {}",
        ctx.tag,
        ctx.sha,
        ctx.jobs,
        ctx.out.join("logs").display()
    );
    let use_gunyah = !args.apk_only
        && !args.no_gunyah
        && (args.gunyah_host_dir.is_none() || args.gunyah_loaders || args.gunyah_guest_kit);
    let lanes: Vec<_> = [
        ("gunyah", use_gunyah),
        ("runtime", !args.apk_only),
        ("apk", !args.runtime_only),
        ("kit", !args.no_kit),
        ("tests", !args.skip_tests),
    ]
    .into_iter()
    .filter_map(|(name, enabled)| enabled.then_some(name))
    .collect();
    let (sender, receiver) = mpsc::sync_channel::<Result<()>>(1);
    let (mut sender, mut receiver) = (Some(sender), Some(receiver));
    let mut errors = Vec::new();
    for wave in lanes.chunks(ctx.jobs) {
        let budget = Arc::new(Budget { total: ctx.jobs, active: Mutex::new(wave.to_vec()) });
        let mut wave_errors = thread::scope(|scope| {
            let workers: Vec<_> = wave
                .iter()
                .map(|&name| {
                    let ctx = ctx.clone();
                    let budget = budget.clone();
                    let ready = if name == "gunyah" { sender.take() } else { None };
                    let prerequisite = if name == "runtime" && use_gunyah { receiver.take() } else { None };
                    (
                        name,
                        scope.spawn(move || {
                            let mode = ctx.mode;
                            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                let mut lane = Lane::new(ctx, name)?;
                                lane.budget = Some(budget.clone());
                                lane.phase("Starting");
                                match name {
                                    "gunyah" => runtime::prepare_gunyah(&mut lane, args),
                                    "runtime" => runtime::run(&mut lane, args, prerequisite),
                                    "apk" => apk::run(&mut lane, args),
                                    "kit" => kit(&mut lane, args),
                                    "tests" => apk::tests(&mut lane),
                                    _ => unreachable!("unregistered release lane"),
                                }?;
                                lane.complete();
                                Ok(())
                            }))
                            .unwrap_or_else(|_| Err("worker panicked".into()));
                            budget.finish(name);
                            if let Some(ready) = ready {
                                let _ = ready.send(result.clone());
                            }
                            if let Err(error) = &result {
                                report_lane_failure(mode, name, error, true);
                            }
                            result
                        }),
                    )
                })
                .collect();
            workers
                .into_iter()
                .filter_map(|(name, worker)| match worker.join() {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(format!("{name}: {error}")),
                    Err(_) => Some(format!("{name}: worker panicked")),
                })
                .collect::<Vec<_>>()
        });
        errors.append(&mut wave_errors);
    }
    after_prerequisites(errors, &ctx.out, || {
        let mut lane = Lane::new(ctx.clone(), "release")?;
        match publish::finish(&mut lane, args) {
            Ok(()) => {
                lane.complete();
                Ok(())
            }
            Err(error) => {
                report_lane_failure(ctx.mode, "release", &error, false);
                Err(format!("{error}; see {}/logs/release.log", lane.ctx.out.display()))
            }
        }
    })
}

pub fn main(args: Args, root: &Path) -> i32 {
    #[cfg(unix)]
    let result = execute(root, &args);
    #[cfg(not(unix))]
    let result: Result<()> = Err("release builds require a Unix host".into());
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("release: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        release: Args,
    }

    #[test]
    fn clean_local_commit_is_allowed_for_build_only_but_not_publication() {
        let dir = env::temp_dir().join(format!("oneios-release-preflight-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        git_ok(&dir, &["init", "-q"]).unwrap();
        git_ok(
            &dir,
            &[
                "-c",
                "user.name=Release Test",
                "-c",
                "user.email=release-test@example.invalid",
                "commit",
                "-q",
                "--allow-empty",
                "--no-gpg-sign",
                "-m",
                "test release",
            ],
        )
        .unwrap();
        let output = |flags: &[&str]| {
            let args =
                Cli::try_parse_from(["release", "0.1.97", "--apk-only"].into_iter().chain(flags.iter().copied()))
                    .unwrap()
                    .release;
            preflight(&dir, &args)
        };
        assert!(output(&["--build-only"]).is_ok());
        assert!(output(&[]).is_err(), "publication with no upstream must fail before gh runs");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn child_failure_preserves_both_streams_without_logging_secrets() {
        let dir = env::temp_dir().join(format!("oneios-release-streams-{}", std::process::id()));
        fs::create_dir_all(dir.join("logs")).unwrap();
        let context = Context {
            root: dir.clone(),
            out: dir.clone(),
            files: dir.join("files"),
            tool: env::current_exe().unwrap(),
            version: "0.1.97".into(),
            sha: "test".into(),
            tag: "v0.1.97".into(),
            mode: Mode::Off,
            jobs: 1,
            sdk: None,
            ndk: None,
            path: None,
            gunyah_host_cache_key: None,
        };
        let lane = Lane::new(Arc::new(context), "apk").unwrap();
        let status = lane.run_redacted(
            &mut lane.exec("sh", &["-c", "echo out; printf '%s\n' 'FAILURE: build failed' '* What went wrong:' 'Task failed' '> SDK not found: secret-fixture' '* Try:' >&2; exit 17"]),
            "secret-fixture",
        );
        let log = fs::read_to_string(dir.join("logs/apk.log")).unwrap();
        fs::remove_dir_all(dir).unwrap();
        let error = status.unwrap_err();
        assert!(error.contains("17"));
        assert!(error.contains("SDK not found: [redacted]"), "{error}");
        assert!(!error.contains("secret-fixture"));
        assert!(log.contains("out"));
        assert!(log.contains("[redacted]"));
        assert!(!log.contains("secret-fixture"));
    }

    #[test]
    fn failed_prerequisite_never_starts_release_finalization() {
        let result = after_prerequisites::<()>(vec!["apk: missing SDK".into()], Path::new("out"), || {
            panic!("a failed APK lane must block finalization");
        });
        assert!(result.unwrap_err().contains("apk: missing SDK"));
        assert_eq!(after_prerequisites(Vec::new(), Path::new("out"), || Ok(42)), Ok(42));
    }

    #[test]
    fn normalizes_versions_and_rejects_path_or_tag_injection() {
        assert_eq!(parse_version("v0.1.97-rc.1").unwrap(), "0.1.97-rc.1");
        for invalid in ["", "../0.1.97", "0.1.97/", "0.1.97-../tmp", "0.1.97--rc", "0.1", "0.1.2.3"] {
            assert!(parse_version(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn gunyah_rust_preflight_checks_both_pinned_targets_only_for_local_builds() {
        let args = |flags: &[&str]| {
            Cli::try_parse_from(["release", "0.1.97", "--build-only"].into_iter().chain(flags.iter().copied()))
                .unwrap()
                .release
        };
        assert!(needs_gunyah_build(&args(&[])));
        assert!(needs_gunyah_build(&args(&["--gunyah-guest-kit"])));
        for flags in [&["--apk-only"][..], &["--no-gunyah"][..], &["--gunyah-host-dir", "prebuilt"][..]] {
            assert!(!needs_gunyah_build(&args(flags)));
        }
        assert_eq!(
            missing_gunyah_targets("aarch64-linux-android\naarch64-unknown-none\n"),
            ["aarch64-unknown-none-softfloat"]
        );
        assert!(missing_gunyah_targets("aarch64-linux-android\naarch64-unknown-none-softfloat").is_empty());
    }

    #[test]
    fn release_budget_balances_lanes_and_returns_cores_to_the_remaining_producer() {
        let budget = Budget { total: 10, active: Mutex::new(vec!["gunyah", "runtime", "apk", "kit"]) };
        assert_eq!(
            [budget.share("gunyah"), budget.share("runtime"), budget.share("apk"), budget.share("kit")],
            [3, 3, 2, 2]
        );
        budget.finish("apk");
        budget.finish("kit");
        assert_eq!(budget.share("runtime"), 5);
        budget.finish("gunyah");
        assert_eq!(budget.share("runtime"), 10);
    }

    #[test]
    fn jobs_flag_accepts_a_positive_worker_limit() {
        let args = Cli::try_parse_from(["release", "0.1.97", "--jobs", "8"]).unwrap().release;
        assert_eq!(release_jobs(&args).unwrap(), 8);
        assert!(Cli::try_parse_from(["release", "0.1.97", "--jobs", "0"]).is_err());
    }

    #[test]
    fn cli_defaults_keep_all_lanes_and_require_explicit_opt_outs() {
        let args = Cli::try_parse_from(["release", "0.1.97", "--build-only", "--progress", "bars"]).unwrap().release;
        assert!(args.build_only && !args.runtime_only && !args.apk_only && !args.skip_tests && !args.no_kit);
        assert!(!args.no_metal && !args.metal_legacy && !args.no_metal_amd && !args.no_gunyah);
        assert!(Cli::try_parse_from(["release", "0.1.97", "--no-metal"]).is_err());
        assert!(Cli::try_parse_from(["release", "0.1.97", "--apk-only", "--gunyah-guest-kit"]).is_err());
        assert!(Cli::try_parse_from(["release", "0.1.97", "--apk-only", "--runtime-only"]).is_err());
        assert!(Cli::try_parse_from(["release", "0.1.97", "--no-gunyah", "--gunyah-loaders"]).is_err());
    }
}
