//! Read one hidden line directly from the controlling terminal. No stdin fallback.
use super::MAX_TEXT;
use anyhow::{bail, ensure, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use zeroize::Zeroizing;

const PROMPT: &[u8] =
    b"\x1b[?2004hFocus the intended iOS field. Enter sends text only. Ctrl-C cancels.\r\nText (hidden): ";
const END: &[u8] = b"\x1b[?2004l\r\n";

pub(super) fn read() -> Result<Zeroizing<Vec<u8>>> {
    let tty = OpenOptions::new().read(true).write(true).open("/dev/tty").context("typing requires a terminal")?;
    prompt(&tty)
}

struct Terminal<'a> {
    tty: &'a File,
    saved: Option<libc::termios>,
}

impl Terminal<'_> {
    fn restore(&mut self) -> io::Result<()> {
        let Some(mode) = &self.saved else { return Ok(()) };
        // Discard any pending input before returning control to the shell.
        let written = self.tty.write_all(END);
        set_mode(self.tty, mode)?;
        self.saved = None;
        written
    }
}

impl Drop for Terminal<'_> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

fn set_mode(tty: &File, mode: &libc::termios) -> io::Result<()> {
    // SAFETY: the borrowed fd and termios remain valid for the call.
    if unsafe { libc::tcsetattr(tty.as_raw_fd(), libc::TCSAFLUSH, mode) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn prompt(mut tty: &File) -> Result<Zeroizing<Vec<u8>>> {
    let mut saved = std::mem::MaybeUninit::uninit();
    // SAFETY: tcgetattr initializes the output on success. Raw mode makes Ctrl-C
    // an input byte so cancellation follows the same cleanup path as other errors.
    let mut guard = unsafe {
        if libc::tcgetattr(tty.as_raw_fd(), saved.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        let saved = saved.assume_init();
        let mut raw = saved;
        libc::cfmakeraw(&mut raw);
        set_mode(tty, &raw)?;
        Terminal { tty, saved: Some(saved) }
    };
    tty.write_all(PROMPT)?;
    let result = line(tty);
    guard.restore().context("restoring terminal input")?;
    result
}

fn line(mut input: impl Read) -> Result<Zeroizing<Vec<u8>>> {
    let mut text = Zeroizing::new(Vec::with_capacity(MAX_TEXT));
    let mut buf = Zeroizing::new([0u8; 512]);
    let mut paste = false;
    let mut marker: &[u8] = &[];
    let mut invalid = false;
    loop {
        let n = input.read(&mut *buf)?;
        ensure!(n > 0, "typing cancelled");
        for (i, &byte) in buf[..n].iter().enumerate() {
            match byte {
                3 | 4 => bail!("typing cancelled"),
                b'\r' | b'\n' if !paste => {
                    ensure!(
                        !invalid && marker.is_empty() && i + 1 == n && !text.is_empty(),
                        "enter one line of 1–{MAX_TEXT} printable US ASCII characters"
                    );
                    return Ok(text);
                }
                _ if !marker.is_empty() => {
                    if marker[0] != byte {
                        invalid = true;
                        marker = &[];
                    } else {
                        marker = &marker[1..];
                        if marker.is_empty() {
                            paste = !paste;
                        }
                    }
                }
                // Bracketed paste keeps embedded line breaks from submitting a prefix.
                27 => marker = if paste { b"[201~" } else { b"[200~" },
                8 | 127 if !paste => {
                    text.pop();
                }
                b' '..=b'~' if text.len() < MAX_TEXT => text.push(byte),
                _ => invalid = true,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn terminal_hides_text_and_restores_flags_on_submit_or_cancel() {
        use std::os::fd::FromRawFd;
        use std::ptr::null_mut;

        fn flags(file: &File) -> libc::tcflag_t {
            let mut mode = std::mem::MaybeUninit::uninit();
            // SAFETY: tcgetattr initializes the output on success.
            unsafe {
                assert_eq!(libc::tcgetattr(file.as_raw_fd(), mode.as_mut_ptr()), 0);
                mode.assume_init().c_lflag
            }
        }
        for end in [b'\r', 3, 4] {
            let (mut master, mut slave) = (-1, -1);
            // SAFETY: openpty returns two new descriptors owned by these Files.
            let (mut master, slave) = unsafe {
                assert_eq!(libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()), 0);
                (File::from_raw_fd(master), File::from_raw_fd(slave))
            };
            let original = flags(&slave);
            let worker = std::thread::spawn(move || (prompt(&slave), flags(&slave)));
            let mut shown = [0u8; PROMPT.len()];
            master.read_exact(&mut shown).unwrap();
            assert_eq!(shown, PROMPT);
            master.write_all(&[b'a', b'b', end]).unwrap();
            let (result, restored) = worker.join().unwrap();
            assert_eq!(result.is_ok(), end == b'\r');
            assert_eq!(restored, original);
            let mut tail = [0u8; END.len()];
            master.read_exact(&mut tail).unwrap();
            assert_eq!(tail, END);
        }
    }

    #[test]
    fn edits_locally_and_strips_the_submit_key() {
        assert_eq!(&**line(&b"Az!\x7f\x08 123\r"[..]).unwrap(), b"A 123");
        let pasted = (&b"\x1b[20"[..]).chain(&b"0~A! @z\x1b[201~\n"[..]);
        assert_eq!(&**line(pasted).unwrap(), b"A! @z");
    }

    #[test]
    fn rejects_invalid_input_without_returning_a_prefix_or_echoing_text() {
        for input in [
            "",
            "\r",
            "demo",
            "demo\x03",
            "demo\x04",
            "demo\t\n",
            "demoé\r",
            "demo\nnext\n",
            "\x1b[200~demo\nnext\x1b[201~\r",
            "\x1b[200~demo\x08\x1b[201~\r",
        ] {
            assert!(!line(input.as_bytes()).unwrap_err().to_string().contains("demo"));
        }
        assert!(line(format!("{}\n", "a".repeat(MAX_TEXT)).as_bytes()).is_ok());
        assert!(line(format!("{}\n", "a".repeat(MAX_TEXT + 1)).as_bytes()).is_err());
    }
}
