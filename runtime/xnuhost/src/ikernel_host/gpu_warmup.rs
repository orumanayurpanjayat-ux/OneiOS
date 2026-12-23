// SPDX-License-Identifier: MIT
//! Requests one optional, deadline-bounded replay before starting the guest.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use xh_core::{loge, logi};

use super::run::set_env_var;

pub(super) struct Request {
    directory: PathBuf,
    id: String,
    deadline_ns: u64,
}

impl Request {
    pub(super) fn wait(self) {
        wait_for_gpu_warmup(&self.directory, &self.id, self.deadline_ns);
    }
}

pub(super) fn prepare(env: &mut Vec<String>) -> Option<Request> {
    let (directory, started) = configure_gpu_precompile(env)?;
    let mut started = Some(started);
    match warmup_request(env, &directory, || started.take().unwrap_or_else(monotonic_ns)) {
        Ok((id, deadline_ns)) => Some(Request { directory, id, deadline_ns }),
        Err(error) => {
            loge!("ikernel: GPU pipeline warmup request unavailable ({}); continuing boot", error.kind());
            None
        }
    }
}

const GPU_PRECOMPILE_ENV: &str = "REIMS_VGPU_PRECOMPILE";
fn configured_precompile_dir(env: &mut Vec<String>) -> Option<PathBuf> {
    let value = env.iter().find_map(|entry| {
        let (name, value) = entry.split_once('=')?;
        (name == GPU_PRECOMPILE_ENV).then_some(value)
    })?;
    let path = PathBuf::from(value);
    if value.is_empty() {
        return None;
    }
    // Never create a journal relative to the GPU host's working directory or at root.
    if !path.is_absolute() || path == Path::new("/") {
        set_env_var(env, GPU_PRECOMPILE_ENV, "");
        return None;
    }
    Some(path)
}

// This only checks eligibility; the worker parses and validates each key under the deadline.
fn has_hot_list(directory: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(directory.join("hot.list")) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    if !metadata.file_type().is_file() || metadata.len() > GPU_HOT_LIST_MAX_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid precompile hot.list"));
    }
    Ok(metadata.len() >= 64)
}

fn clear_gpu_warmup_request(env: &mut Vec<String>) {
    env.retain(|entry| {
        !entry.split_once('=').is_some_and(|(name, _)| matches!(name, GPU_WARMUP_ID_ENV | GPU_WARMUP_DEADLINE_ENV))
    });
}

fn configure_gpu_precompile(env: &mut Vec<String>) -> Option<(PathBuf, io::Result<u64>)> {
    clear_gpu_warmup_request(env);
    let directory = configured_precompile_dir(env)?;
    let started = monotonic_ns();
    match has_hot_list(&directory) {
        Ok(true) => {
            logi!("ikernel: selective GPU pipeline warmup enabled ({})", directory.display());
            Some((directory, started))
        }
        Ok(false) => None,
        Err(error) => {
            logi!("ikernel: GPU pipeline warmup unavailable ({}); continuing boot", error.kind());
            None
        }
    }
}

const GPU_WARMUP_ID_ENV: &str = "REIMS_VGPU_WARMUP_ID";
const GPU_WARMUP_DEADLINE_ENV: &str = "REIMS_VGPU_WARMUP_DEADLINE_NS";
const NS_PER_SECOND: u64 = 1_000_000_000;
const GPU_WARMUP_BUDGET_NS: u64 = NS_PER_SECOND;
const GPU_HOT_LIST_MAX_BYTES: u64 = 4096 * 66;
const GPU_WARMUP_ID_ATTEMPTS: u64 = 16;
static GPU_WARMUP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn monotonic_ns() -> io::Result<u64> {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: `time` is a valid writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let seconds = u64::try_from(time.tv_sec)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "negative monotonic clock"))?;
    let nanoseconds = u64::try_from(time.tv_nsec)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "negative monotonic clock"))?;
    seconds
        .checked_mul(NS_PER_SECOND)
        .and_then(|ns| ns.checked_add(nanoseconds))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "monotonic clock overflow"))
}

fn warmup_request_id(pid: u32, monotonic_ns: u64, sequence: u64) -> io::Result<String> {
    if sequence > 9_999_999_999 {
        return Err(io::Error::other("warmup request ID space exhausted"));
    }
    Ok(format!("{pid:010}{monotonic_ns:020}{sequence:010}"))
}

fn reserve_warmup_id(directory: &Path, pid: u32, timestamp: u64, first_sequence: u64) -> io::Result<(String, PathBuf)> {
    for offset in 0..GPU_WARMUP_ID_ATTEMPTS {
        let sequence =
            first_sequence.checked_add(offset).ok_or_else(|| io::Error::other("warmup request ID space exhausted"))?;
        let id = warmup_request_id(pid, timestamp, sequence)?;
        let path = directory.join(format!("progress.{id}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut marker) => {
                if let Err(error) = writeln!(marker, "{id} pending") {
                    drop(marker);
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
                return Ok((id, path));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "warmup request ID collisions exhausted"))
}

fn warmup_request(
    env: &mut Vec<String>,
    directory: &Path,
    mut clock: impl FnMut() -> io::Result<u64>,
) -> io::Result<(String, u64)> {
    let timestamp = clock()?;
    let deadline = timestamp
        .checked_add(GPU_WARMUP_BUDGET_NS)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "warmup deadline overflow"))?;
    let expired = || io::Error::new(io::ErrorKind::TimedOut, "warmup deadline reached");
    if clock()? >= deadline {
        return Err(expired());
    }
    let sequence = GPU_WARMUP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (id, marker_path) = reserve_warmup_id(directory, std::process::id(), timestamp, sequence)?;
    match clock() {
        Ok(now) if now < deadline => {}
        result => {
            let _ = fs::remove_file(marker_path);
            return Err(result.err().unwrap_or_else(expired));
        }
    }
    set_env_var(env, GPU_WARMUP_ID_ENV, &id);
    set_env_var(env, GPU_WARMUP_DEADLINE_ENV, &deadline.to_string());
    Ok((id, deadline))
}

fn read_warmup_status(directory: &Path, id: &str) -> io::Result<Option<&'static str>> {
    let path = directory.join(format!("progress.{id}"));
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() <= 256 => {
            use std::os::unix::fs::OpenOptionsExt;
            let file = OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(path)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "warmup progress is no longer a file"));
            }
            let mut contents = String::new();
            file.take(257).read_to_string(&mut contents)?;
            if contents.len() > 256 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "oversized warmup progress"));
            }
            let mut fields = contents.split_whitespace();
            let Some(status_id) = fields.next() else { return Ok(None) };
            let Some(state) = fields.next() else { return Ok(None) };
            if status_id != id {
                return Ok(None);
            }
            Ok(match state {
                "done" => Some("done"),
                "partial" => Some("partial"),
                _ => None,
            })
        }
        Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidData, "warmup progress is not a file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn wait_for_gpu_warmup_with(
    directory: &Path,
    id: &str,
    deadline_ns: u64,
    mut clock: impl FnMut() -> io::Result<u64>,
    mut wait_event: impl FnMut(u64) -> io::Result<()>,
) -> bool {
    loop {
        let now = match clock() {
            Ok(now) => now,
            Err(error) => {
                loge!(
                    "ikernel: GPU pipeline warmup partial (request {id}); clock unavailable ({}), continuing boot",
                    error.kind()
                );
                return false;
            }
        };
        if now >= deadline_ns {
            loge!("ikernel: GPU pipeline warmup partial (request {id}); deadline reached, continuing boot");
            return false;
        }
        match read_warmup_status(directory, id) {
            Ok(Some(status)) => {
                logi!("ikernel: GPU pipeline warmup {status} (request {id})");
                return true;
            }
            Ok(None) => {}
            Err(error) => {
                loge!(
                    "ikernel: GPU pipeline warmup partial (request {id}); progress unavailable ({}), continuing boot",
                    error.kind()
                );
                return false;
            }
        }
        // Reading progress can take time; never pass a stale relative timeout to ppoll.
        let remaining_ns = match clock() {
            Ok(now) if now < deadline_ns => deadline_ns - now,
            Ok(_) => {
                loge!("ikernel: GPU pipeline warmup partial (request {id}); deadline reached, continuing boot");
                return false;
            }
            Err(error) => {
                loge!(
                    "ikernel: GPU pipeline warmup partial (request {id}); clock unavailable ({}), continuing boot",
                    error.kind()
                );
                return false;
            }
        };
        if let Err(error) = wait_event(remaining_ns) {
            loge!(
                "ikernel: GPU pipeline warmup partial (request {id}); watcher unavailable ({}), continuing boot",
                error.kind()
            );
            return false;
        }
    }
}

fn wait_for_gpu_warmup(directory: &Path, id: &str, deadline_ns: u64) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let path = match std::ffi::CString::new(directory.as_os_str().as_bytes()) {
        Ok(path) => path,
        Err(_) => {
            loge!("ikernel: GPU pipeline warmup directory path is invalid; continuing boot");
            return false;
        }
    };
    // SAFETY: no pointers are retained; the descriptor is closed below.
    let watcher = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if watcher < 0 {
        loge!(
            "ikernel: GPU pipeline warmup partial (request {id}); watcher unavailable ({}), continuing boot",
            io::Error::last_os_error()
        );
        return false;
    }
    let mask = libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_CREATE;
    // SAFETY: `path` is NUL-terminated and watcher is a valid inotify descriptor.
    if unsafe { libc::inotify_add_watch(watcher, path.as_ptr(), mask) } < 0 {
        loge!(
            "ikernel: GPU pipeline warmup partial (request {id}); watcher unavailable ({}), continuing boot",
            io::Error::last_os_error()
        );
        // SAFETY: watcher was opened above and is still owned here.
        unsafe { libc::close(watcher) };
        return false;
    }

    let result = wait_for_gpu_warmup_with(directory, id, deadline_ns, monotonic_ns, |remaining_ns| {
        let timeout = libc::timespec {
            tv_sec: (remaining_ns / NS_PER_SECOND) as libc::time_t,
            tv_nsec: (remaining_ns % NS_PER_SECOND) as libc::c_long,
        };
        let mut descriptor = libc::pollfd { fd: watcher, events: libc::POLLIN, revents: 0 };
        // SAFETY: one valid pollfd and a live relative timeout.
        let polled = unsafe { libc::ppoll(&mut descriptor, 1, &timeout, std::ptr::null()) };
        if polled < 0 {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(error) };
        }
        if polled == 0 {
            return Ok(());
        }
        let mut events = [0u8; 4096];
        // SAFETY: events is writable for its full length; watcher is nonblocking. Drain one bounded batch so
        // continuous unrelated directory activity cannot keep this callback from returning to the deadline check.
        let count = unsafe { libc::read(watcher, events.as_mut_ptr().cast(), events.len()) };
        if count >= 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if matches!(error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock) {
            Ok(())
        } else {
            Err(error)
        }
    });
    // SAFETY: watcher was opened above and is still owned here.
    unsafe { libc::close(watcher) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_precompile_preserves_explicit_location_and_disable() {
        let mut env = vec!["REIMS_VGPU_PRECOMPILE=/custom/precompile".to_owned()];
        assert_eq!(configured_precompile_dir(&mut env), Some(PathBuf::from("/custom/precompile")));
        assert_eq!(env, ["REIMS_VGPU_PRECOMPILE=/custom/precompile"]);
        for path in ["", "/", "relative"] {
            let mut env = vec![format!("REIMS_VGPU_PRECOMPILE={path}")];
            assert_eq!(configured_precompile_dir(&mut env), None);
            assert_eq!(env, ["REIMS_VGPU_PRECOMPILE="]);
        }
    }

    #[test]
    fn gpu_warmup_launcher_does_not_reject_a_list_with_missing_entries() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-list-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(!has_hot_list(&root).unwrap());
        fs::write(root.join("hot.list"), format!("{}\n", "a".repeat(64))).unwrap();
        assert!(has_hot_list(&root).unwrap());
        fs::write(root.join("hot.list"), vec![b'a'; GPU_HOT_LIST_MAX_BYTES as usize + 1]).unwrap();
        assert!(has_hot_list(&root).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_strips_inherited_requests_without_touching_cache_settings() {
        let mut env = vec![
            "REIMS_VGPU_WARMUP_ID=123".to_owned(),
            "REIMS_VGPU_WARMUP_DEADLINE_NS=9999999999999".to_owned(),
            "REIMS_VGPU_PRECOMPILE=/journal".to_owned(),
        ];
        clear_gpu_warmup_request(&mut env);
        assert_eq!(env, ["REIMS_VGPU_PRECOMPILE=/journal"]);
    }

    #[test]
    fn gpu_warmup_progress_read_does_not_extend_the_deadline() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-progress-clock-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let mut times = [1, 9, 10].into_iter();
        let mut polls = 0;
        assert!(!wait_for_gpu_warmup_with(
            &root,
            "123",
            10,
            || Ok(times.next().unwrap()),
            |remaining| {
                polls += 1;
                assert_eq!(remaining, 1);
                Ok(())
            }
        ));
        assert_eq!(polls, 1);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn gpu_warmup_no_acknowledgement_ends_at_the_deadline() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-no-ack-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let now = std::cell::Cell::new(100);
        let deadline = 130;
        let completed = wait_for_gpu_warmup_with(
            &root,
            "123",
            deadline,
            || Ok(now.get()),
            |remaining| {
                now.set(now.get() + remaining.min(10));
                Ok(())
            },
        );
        assert!(!completed);
        assert_eq!(now.get(), deadline);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_ignores_stale_request_markers() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-stale-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("progress.111"), "111 done\n").unwrap();
        fs::write(root.join("progress.222"), "111 done\n").unwrap();
        let now = std::cell::Cell::new(10);
        let completed = wait_for_gpu_warmup_with(
            &root,
            "222",
            20,
            || Ok(now.get()),
            |remaining| {
                now.set(now.get() + remaining);
                Ok(())
            },
        );
        assert!(!completed);
        assert!(root.join("progress.111").exists());
        assert!(root.join("progress.222").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_deadline_includes_host_spawn_time() {
        let mut env = Vec::new();
        let clock = std::cell::Cell::new(500);
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-request-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let (id, deadline) = warmup_request(&mut env, &root, || Ok(clock.get())).unwrap();
        assert_eq!(deadline, 500 + GPU_WARMUP_BUDGET_NS);
        clock.set(deadline);
        assert!(!wait_for_gpu_warmup_with(&root, &id, deadline, || Ok(clock.get()), |_| unreachable!()));
        assert!(env.iter().any(|entry| entry == &format!("{GPU_WARMUP_ID_ENV}={id}")));
        assert!(env.iter().any(|entry| entry == &format!("{GPU_WARMUP_DEADLINE_ENV}={deadline}")));
        assert_eq!(fs::read_to_string(root.join(format!("progress.{id}"))).unwrap(), format!("{id} pending\n"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_ids_include_timestamp_pid_and_sequence() {
        let first = warmup_request_id(42, 1_234, 7).unwrap();
        let next_request_time = warmup_request_id(42, 1_235, 7).unwrap();
        let next_sequence = warmup_request_id(42, 1_234, 8).unwrap();
        assert_eq!(first.len(), 40);
        assert!(first.bytes().all(|byte| byte.is_ascii_digit()));
        assert_ne!(first, next_request_time);
        assert_ne!(first, next_sequence);
    }

    #[test]
    fn gpu_warmup_reserves_a_new_marker_when_an_old_id_collides() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-collision-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let old_id = warmup_request_id(42, 1_234, 7).unwrap();
        let old_path = root.join(format!("progress.{old_id}"));
        fs::write(&old_path, format!("{old_id} done\n")).unwrap();

        let (new_id, new_path) = reserve_warmup_id(&root, 42, 1_234, 7).unwrap();
        assert_ne!(new_id, old_id);
        assert_eq!(new_id, warmup_request_id(42, 1_234, 8).unwrap());
        assert_eq!(fs::read_to_string(&old_path).unwrap(), format!("{old_id} done\n"));
        assert_eq!(fs::read_to_string(new_path).unwrap(), format!("{new_id} pending\n"));
        assert_eq!(read_warmup_status(&root, &new_id).unwrap(), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_marker_collisions_are_bounded() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-collision-limit-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        for sequence in 0..GPU_WARMUP_ID_ATTEMPTS {
            let id = warmup_request_id(42, 1_234, sequence).unwrap();
            fs::write(root.join(format!("progress.{id}")), format!("{id} done\n")).unwrap();
        }
        assert_eq!(reserve_warmup_id(&root, 42, 1_234, 0).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_dir(&root).unwrap().count(), GPU_WARMUP_ID_ATTEMPTS as usize);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_clock_failure_does_not_schedule_or_wait() {
        let mut env = Vec::new();
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-clock-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(warmup_request(&mut env, &root, || Err(io::Error::from(io::ErrorKind::Unsupported))).is_err());
        assert!(env.is_empty());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_warmup_accepts_partial_for_the_current_request() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-partial-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("progress.123"), "123 partial\n").unwrap();
        assert_eq!(read_warmup_status(&root, "123").unwrap(), Some("partial"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gpu_precompile_unset_preserves_caches_and_clears_inherited_requests() {
        let mut env = vec![
            "PATH=/system/bin".to_owned(),
            "MESA_SHADER_CACHE_DIR=/existing-cache".to_owned(),
            "REIMS_VGPU_WARMUP_ID=inherited".to_owned(),
            "REIMS_VGPU_WARMUP_DEADLINE_NS=123".to_owned(),
        ];
        assert!(configure_gpu_precompile(&mut env).is_none());
        assert_eq!(env, ["PATH=/system/bin", "MESA_SHADER_CACHE_DIR=/existing-cache"]);
    }

    #[test]
    fn gpu_precompile_records_without_replay_if_hot_list_is_absent() {
        let root = std::env::temp_dir().join(format!("oneios-gpu-warmup-record-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let recorded = format!("REIMS_VGPU_PRECOMPILE={}", root.display());
        let mut env = vec![recorded.clone()];
        assert!(configure_gpu_precompile(&mut env).is_none());
        assert_eq!(env, [recorded]);
        fs::remove_dir_all(root).unwrap();
    }
}
