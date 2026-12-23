// SPDX-License-Identifier: GPL-3.0-or-later

//! What an exec starts, checked before the old image or a new process depends on it (iDroid #3373 and #2207): the
//! file itself, or the interpreter that a script's `#!` line names. Once the image is replaced an error can only end
//! the process, so `execve` and `posix_spawn` ask here first.

use core::ffi::{c_int, c_void, CStr};
use core::ptr::null_mut;
use std::ffi::CString;

use crate::darwin as d;
use crate::path;
use crate::sys::errno;

/// XNU's IMG_SHSIZE: how much of a script's first line counts.
const kShebangRead: usize = 512;

/// The program to start.
#[derive(Debug, PartialEq, Eq)]
pub struct Target {
    pub path: CString,
    /// A script: what goes before the caller's arguments after the first (the interpreter, the words of its line, and
    /// the script's path). Empty for a program.
    pub script_args: Vec<CString>,
}

/// The words of a script's first line. As XNU splits it: on spaces and tabs, ended by a newline or a `#`. None where
/// the file is no script, or the line does not end within what was read.
fn parse_shebang(head: &[u8]) -> Option<Vec<CString>> {
    let line = head.strip_prefix(b"#!")?;
    let end = line.iter().position(|&b| b == b'\n' || b == b'#')?;
    let words: Vec<CString> = line[..end]
        .split(|&b| b == b' ' || b == b'\t')
        .filter(|w| !w.is_empty())
        .map(CString::new)
        .collect::<Result<_, _>>()
        .ok()?;
    (!words.is_empty()).then_some(words)
}

/// The host path of an executable regular file.
fn executable(guest: &CStr, base: Option<&CStr>) -> Result<[u8; path::kMax], c_int> {
    let mut host = [0u8; path::kMax];
    let e = path::resolve(guest, true, &mut host, None, base);
    if e != 0 {
        return Err(e);
    }
    // SAFETY: path::resolve terminated the path, and st is a local.
    unsafe {
        if libc::access(host.as_ptr().cast(), libc::X_OK) != 0 {
            return Err(d::err(errno()));
        }
        let mut st: libc::stat = core::mem::zeroed();
        if libc::stat(host.as_ptr().cast(), &mut st) != 0 {
            return Err(d::err(errno()));
        }
        if st.st_mode & libc::S_IFMT != libc::S_IFREG {
            return Err(d::EACCES_);
        }
    }
    Ok(host)
}

struct Read<'a> {
    host: &'a [u8; path::kMax],
    head: [u8; kShebangRead],
    result: Result<usize, c_int>,
}

fn read_head(r: &mut Read) {
    // SAFETY: a terminated path, and a buffer of its stated length. Without O_NONBLOCK a FIFO put there since the
    // check would hold the caller.
    unsafe {
        let fd = libc::open(r.host.as_ptr().cast(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC);
        if fd < 0 {
            r.result = match errno() {
                // No descriptor to look with: the loader finds out.
                libc::EMFILE | libc::ENFILE => Ok(0),
                e => Err(d::err(e)),
            };
            return;
        }
        let n = libc::pread(fd, r.head.as_mut_ptr().cast(), kShebangRead, 0);
        r.result = if n < 0 { Err(d::err(errno())) } else { Ok(n as usize) };
        libc::close(fd);
    }
}

/// With a file table of its own, so that its close drops no record lock of the process: the host releases all of a
/// process's locks on a file when it closes any descriptor of it.
extern "C" fn read_apart(arg: *mut c_void) -> *mut c_void {
    // SAFETY: the caller's Read, which it keeps until this thread is joined.
    unsafe {
        if libc::unshare(libc::CLONE_FILES) == 0 {
            read_head(&mut *arg.cast());
        }
    }
    null_mut()
}

/// The start of a file that can be executed.
fn head_of(host: &[u8; path::kMax]) -> Result<Vec<u8>, c_int> {
    let mut r = Read { host, head: [0; kShebangRead], result: Ok(0) };
    if crate::bsd_lock::took_record_lock() {
        let mut t: libc::pthread_t = 0;
        let arg = (&raw mut r).cast();
        // Where no thread can be made the file goes unread: the loader finds out what it is.
        if crate::signals::create_host_thread(&mut t, core::ptr::null(), read_apart, arg) == 0 {
            // SAFETY: the thread made above.
            unsafe { libc::pthread_join(t, null_mut()) };
        }
    } else {
        read_head(&mut r);
    }
    r.result.map(|n| r.head[..n].to_vec())
}

/// Where a jailbreak keeps the programs a script expects at their usual place.
fn fallback(interpreter: &CStr) -> Option<&'static CStr> {
    match interpreter.to_bytes() {
        b"/bin/sh" => Some(c"/var/jb/bin/sh"),
        b"/bin/bash" => Some(c"/var/jb/bin/bash"),
        b"/usr/bin/env" => Some(c"/var/jb/usr/bin/env"),
        _ => None,
    }
}

/// Finds what an exec of `guest` starts, or the Darwin errno it fails with. `base` is the directory a relative path
/// starts from (None: the caller's). A script's interpreter cannot be a script itself.
pub fn find(guest: &CStr, base: Option<&CStr>, jailbreak: bool) -> Result<Target, c_int> {
    let host = executable(guest, base)?;
    let Some(mut words) = parse_shebang(&head_of(&host)?) else {
        return Ok(Target { path: guest.to_owned(), script_args: Vec::new() });
    };
    let found = executable(&words[0], base);
    let host = match (found, jailbreak.then(|| fallback(&words[0])).flatten()) {
        (Err(e), Some(other)) => {
            let host = executable(other, base).map_err(|_| e)?;
            words[0] = other.to_owned();
            host
        }
        (found, _) => found?,
    };
    if parse_shebang(&head_of(&host)?).is_some() {
        return Err(d::err(libc::ENOEXEC));
    }
    let path = words[0].clone();
    words.push(guest.to_owned());
    Ok(Target { path, script_args: words })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(head: &[u8]) -> Option<Vec<String>> {
        parse_shebang(head).map(|w| w.into_iter().map(|w| w.into_string().unwrap()).collect())
    }

    #[test]
    fn a_first_line_is_split_as_xnu_does() {
        assert_eq!(words(b"#!/bin/sh\necho").unwrap(), ["/bin/sh"]);
        assert_eq!(words(b"#! \t/usr/bin/env  perl -w\t\n").unwrap(), ["/usr/bin/env", "perl", "-w"]);
        assert_eq!(words(b"#!/bin/sh -e # why\n").unwrap(), ["/bin/sh", "-e"]);
        for none in [&b""[..], b"#", b"#!", b"#!\n", b"#!  \n", b"#!/bin/sh", b"\xcf\xfa\xed\xfe", b"#!/bin/\0sh\n"] {
            assert_eq!(words(none), None, "{none:?}");
        }
    }

    #[test]
    fn an_exec_is_checked_before_anything_is_replaced() {
        use std::fs;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        if !crate::proc::tests::isolated_guest_root(
            "exec_target::tests::an_exec_is_checked_before_anything_is_replaced",
        ) {
            return;
        }
        let root = std::env::temp_dir().join(format!("ikernel-exec-{}", std::process::id()));
        for dir in ["bin", "var/jb/bin", "work"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        path::set_root(&CString::new(root.as_os_str().as_bytes()).unwrap());
        let write = |name: &str, data: &[u8], mode| {
            let file = root.join(name);
            fs::write(&file, data).unwrap();
            fs::set_permissions(&file, fs::Permissions::from_mode(mode)).unwrap();
        };
        let program = |path: &CStr| Ok(Target { path: path.to_owned(), script_args: Vec::new() });
        let script = |words: &[&CStr]| {
            Ok(Target { path: words[0].to_owned(), script_args: words.iter().map(|&w| w.to_owned()).collect() })
        };

        write("bin/tool", b"\xcf\xfa\xed\xfe", 0o755);
        write("bin/plain", b"\xcf\xfa\xed\xfe", 0o644);
        write("work/run", b"#!/bin/tool -x y\n", 0o755);
        write("work/twice", b"#!/work/run\n", 0o755);
        write("work/lost", b"#!/bin/gone\n", 0o755);
        write("work/shell", b"#!/bin/sh\n", 0o755);
        write("var/jb/bin/sh", b"\xcf\xfa\xed\xfe", 0o755);

        assert_eq!(find(c"/bin/tool", None, false), program(c"/bin/tool"));
        assert_eq!(find(c"/bin/gone", None, false), Err(d::ENOENT_));
        assert_eq!(find(c"/bin/plain", None, false), Err(d::EACCES_));
        assert_eq!(find(c"/bin", None, false), Err(d::EACCES_), "a directory");
        assert_eq!(find(c"/work/run", None, false), script(&[c"/bin/tool", c"-x", c"y", c"/work/run"]));
        assert_eq!(find(c"run", Some(c"/work"), false), script(&[c"/bin/tool", c"-x", c"y", c"run"]));
        assert_eq!(find(c"/work/twice", None, false), Err(d::err(libc::ENOEXEC)));
        assert_eq!(find(c"/work/lost", None, false), Err(d::ENOENT_));
        assert_eq!(find(c"/work/shell", None, false), Err(d::ENOENT_));
        assert_eq!(find(c"/work/shell", None, true), script(&[c"/var/jb/bin/sh", c"/work/shell"]));

        // A FIFO is refused without waiting for its writer.
        let fifo = CString::new(root.join("work/fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o755) }, 0);
        assert_eq!(find(c"/work/fifo", None, false), Err(d::EACCES_));

        // The look at a file this process has locked leaves the lock: another process still finds it.
        let locked = fs::OpenOptions::new().read(true).write(true).open(root.join("work/run")).unwrap();
        let held = || {
            let host = CString::new(root.join("work/run").as_os_str().as_bytes()).unwrap();
            // SAFETY: the child only makes system calls on locals, and exits.
            unsafe {
                let pid = libc::fork();
                if pid == 0 {
                    let mut lock: libc::flock = core::mem::zeroed();
                    lock.l_type = libc::F_WRLCK as _;
                    let fd = libc::open(host.as_ptr(), libc::O_RDWR);
                    let free = fd >= 0 && libc::fcntl(fd, libc::F_SETLK, &lock) == 0;
                    libc::_exit(free as c_int);
                }
                let mut status = 0;
                assert_eq!(libc::waitpid(pid, &mut status, 0), pid);
                libc::WEXITSTATUS(status) == 0
            }
        };
        use std::os::fd::AsRawFd;
        let mut lock: libc::flock = unsafe { core::mem::zeroed() };
        lock.l_type = libc::F_WRLCK as _;
        // SAFETY: a live descriptor and flock.
        assert_eq!(unsafe { libc::fcntl(locked.as_raw_fd(), libc::F_SETLK, &lock) }, 0);
        crate::bsd_lock::note_record_lock();
        assert!(held());
        assert!(find(c"/work/run", None, false).is_ok());
        assert!(held(), "the lock went with the look");
        fs::remove_dir_all(root).unwrap();
    }
}
