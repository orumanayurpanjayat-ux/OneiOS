//! One line from the operator's terminal to the existing iKernel panel link.
//! No text in argv, scripts, files, clipboard, stdout, error messages or adb shell history.
mod prompt;

use crate::adb::{Adb, STAGE};
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use zeroize::Zeroizing;

const MAX_TEXT: usize = 128;
const PANEL_PORT: u16 = 27042;
const TIMEOUT: Duration = Duration::from_secs(3);

pub(super) fn run(serial: Option<&str>, check: bool, local: bool) -> Result<()> {
    if local {
        return receive(check);
    }
    let adb = Adb::connect(serial)?;
    adb.need_root()?;
    let cmd = format!("{STAGE}/runtime/bin/oneios-tool phone inject text --local");
    // Do the round trip before asking for input. Bind the next call to this same backboardd.
    let ready = adb.shell(&adb.root_cmd(&format!("{cmd} --check")))?;
    if !ready.ok() {
        // Only expose known preflight failures. Never echo data from the receiving command.
        for reason in [
            "iOS is returning",
            "native session required",
            "no live native launchd",
            "no native backboardd",
            "wake iOS and focus a text field first",
            "no live panel connection",
            "panel connection does not belong to backboardd",
        ] {
            if ready.err.contains(reason) || ready.out.contains(reason) {
                bail!("keyboard unavailable: {reason}");
            }
        }
        bail!("keyboard unavailable. Check the installed phone tool, active native session and awake display");
    }
    let session = ready.out.trim().strip_prefix("keyboard ").context("unexpected phone tool reply")?;
    ensure!(session.len() <= 48 && session.bytes().all(|c| c.is_ascii_digit() || c == b'-'), "invalid session");
    if check {
        println!("Native iOS keyboard link ready. Field focus and keyboard layout are not visible to this tool.");
        return Ok(());
    }
    let text = prompt::read()?;
    // -T is essential: a pseudo-terminal can echo and translate bytes. The remote
    // process reads a bounded frame, never a shell script. Discard all child output.
    let mut child = adb
        .adb()
        .args(["shell", "-T", &adb.root_cmd(&cmd)])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let sent = {
        let mut pipe = child.stdin.take().context("missing input pipe")?;
        write!(pipe, "{session}\n")
            .and_then(|()| pipe.write_all(&[text.len() as u8]))
            .and_then(|()| pipe.write_all(&text))
    };
    drop(text);
    let status = child.wait()?;
    ensure!(sent.is_ok() && status.success(), "typing interrupted. Check the field before retrying");
    println!("Sent key events. Check the field on the phone before submitting.");
    Ok(())
}

// The HID client that opens the event service starts the panel link. On iPhone
// this is backboardd, a child of the guest launchd, not launchd itself.
fn live_session() -> Result<(u32, String)> {
    let root = Path::new(STAGE).join("session");
    ensure!(!root.join("return.request").try_exists()?, "iOS is returning");
    let host: u32 = fs::read_to_string(root.join("xnuhost.pid"))?.trim().parse()?;
    let args = fs::read(format!("/proc/{host}/cmdline"))?;
    ensure!(args.windows(b"--mode\0ikernel\0".len()).any(|w| w == b"--mode\0ikernel\0"), "native session required");
    let tree = Command::new("/system/bin/ps").args(["-A", "-o", "PID=,PPID="]).stdin(Stdio::null()).output()?;
    ensure!(tree.status.success(), "cannot verify launchd");
    let tree = std::str::from_utf8(&tree.stdout)?;
    let kernel = Path::new(STAGE).join("runtime/bin/ikernel");
    let child = |pid, name: &str| {
        let base = format!("/proc/{pid}");
        fs::read_to_string(format!("{base}/comm")).is_ok_and(|s| s.trim() == name)
            && fs::metadata(format!("{base}/exe")).is_ok_and(|image| {
                use std::os::unix::fs::MetadataExt;
                fs::metadata(&kernel).is_ok_and(|k| (image.dev(), image.ino()) == (k.dev(), k.ino()))
            })
    };
    let launchd = native_child(tree, host, |pid| child(pid, "launchd")).context("no live native launchd")?;
    let board = native_child(tree, launchd, |pid| child(pid, "backboardd")).context("no native backboardd")?;
    let stat = fs::read_to_string(format!("/proc/{board}/stat"))?;
    let start = stat.split_whitespace().nth(21).context("missing start time")?.parse::<u64>()?;
    Ok((board, format!("{host}-{launchd}-{board}-{start}")))
}

fn native_child(tree: &str, parent: u32, matches: impl Fn(u32) -> bool) -> Option<u32> {
    let mut found = tree.lines().filter_map(|row| {
        let mut fields = row.split_whitespace();
        let pid = fields.next()?.parse::<u32>().ok()?;
        let ppid = fields.next()?.parse::<u32>().ok()?;
        (ppid == parent && matches(pid)).then_some(pid)
    });
    let pid = found.next()?;
    found.next().is_none().then_some(pid)
}

// Match the server half of this exact loopback connection, not just a listener
// on the expected port. Never send input to another process that holds the port.
fn server_inode(table: &str, port: u16) -> Option<u64> {
    let local = format!("0100007F:{PANEL_PORT:04X}");
    let peer = format!("0100007F:{port:04X}");
    table.lines().find_map(|line| {
        let mut f = line.split_whitespace().skip(1);
        if f.next()? != local || f.next()? != peer || f.next()? != "01" {
            return None;
        }
        f.nth(5)?.parse().ok().filter(|&n| n != 0)
    })
}

fn panel(pid: u32) -> Result<TcpStream> {
    let mut socket = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, PANEL_PORT).into(), TIMEOUT)?;
    socket.set_read_timeout(Some(TIMEOUT))?;
    socket.set_write_timeout(Some(TIMEOUT))?;
    let mut header = [0; 16];
    socket.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"IDPW" && header[4..8] == 1u32.to_le_bytes() && header[8..12] != 1u32.to_le_bytes(),
        "wake iOS and focus a text field first"
    );
    let inode = server_inode(&fs::read_to_string("/proc/net/tcp")?, socket.local_addr()?.port())
        .context("no live panel connection")?;
    let link = format!("socket:[{inode}]");
    let owned = fs::read_dir(format!("/proc/{pid}/fd"))?
        .flatten()
        .any(|fd| fs::read_link(fd.path()).is_ok_and(|p| p == Path::new(&link)));
    ensure!(owned, "panel connection does not belong to backboardd");
    Ok(socket)
}

fn receive(check: bool) -> Result<()> {
    let (pid, session) = live_session()?;
    if check {
        panel(pid)?;
        println!("keyboard {session}");
        return Ok(());
    }
    // Avoid stdio's shared read-ahead buffer for the private frame.
    let mut input = fs::File::from(io::stdin().as_fd().try_clone_to_owned()?);
    ensure!(!input.is_terminal(), "expected a pipe");
    let mut expected = session.into_bytes();
    expected.push(b'\n');
    let mut actual = vec![0; expected.len()];
    input.read_exact(&mut actual)?;
    ensure!(actual == expected, "native session changed");
    let mut len = [0];
    input.read_exact(&mut len)?;
    let n = usize::from(len[0]);
    ensure!((1..=MAX_TEXT).contains(&n), "invalid length");
    let mut text = Zeroizing::new([0; MAX_TEXT]);
    input.read_exact(&mut text[..n])?;
    let events = encode(&text[..n])?;
    drop(text);
    let mut socket = panel(pid)?;
    ensure!(!Path::new(STAGE).join("session/return.request").try_exists()?, "iOS is returning");
    socket.write_all(&events)?;
    socket.shutdown(Shutdown::Write)?;
    Ok(())
}

// USB HID keyboard page (US layout). Both rows use the same usage indices.
// Only printable keys and Left Shift can be emitted, never Return or shortcuts.
fn encode(text: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    const SYMBOLS: &[u8] = b"1234567890-=[]\\;'\x60,./";
    const SHIFTED: &[u8] = b"!@#$%^&*()_+{}|:\"~<>?";
    const CODES: &[u8] = &[30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 45, 46, 47, 48, 49, 51, 52, 53, 54, 55, 56];
    let mut out = Zeroizing::new(Vec::with_capacity(text.len() * 80));
    let mut key = |usage: u8, down: bool| {
        out.extend_from_slice(b"IDKY");
        for word in [7u32, u32::from(usage), u32::from(down), 0] {
            out.extend_from_slice(&word.to_le_bytes());
        }
    };
    for &c in text {
        let (usage, shifted) = match c {
            b'a'..=b'z' => (c - b'a' + 4, false),
            b'A'..=b'Z' => (c - b'A' + 4, true),
            b' ' => (44, false),
            _ => {
                let (idx, shift) = SYMBOLS
                    .iter()
                    .position(|&v| v == c)
                    .map(|i| (i, false))
                    .or_else(|| SHIFTED.iter().position(|&v| v == c).map(|i| (i, true)))
                    .context("expected printable US ASCII")?;
                (CODES[idx], shift)
            }
        };
        if shifted {
            key(225, true);
        }
        key(usage, true);
        key(usage, false);
        if shifted {
            key(225, false);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn printable_ascii_has_distinct_balanced_keys_and_no_return() {
        let mut layouts = HashSet::new();
        for byte in b' '..=b'~' {
            let events = encode(&[byte]).unwrap();
            let mut keys = Vec::new();
            for record in events.chunks_exact(20) {
                assert_eq!(&record[..4], b"IDKY");
                assert_eq!(&record[4..8], &7u32.to_le_bytes());
                assert_eq!(&record[9..12], &[0; 3]);
                assert_eq!(&record[13..], &[0; 7]);
                assert!(matches!(record[8], 4..=39 | 44..=49 | 51..=56 | 225));
                keys.push((record[8], record[12]));
            }
            assert!(matches!(keys.as_slice(), [(a,1),(b,0)] | [(225,1),(a,1),(b,0),(225,0)] if a == b));
            assert!(layouts.insert(keys));
        }
        for c in [0, 3, 8, 9, 10, 13, 27, 127, 255] {
            assert!(encode(&[b'a', c]).is_err());
        }
    }

    #[test]
    fn us_shift_and_special_characters_match_the_native_panel_abi() {
        let data = encode(b"aA@0+'\\ ").unwrap();
        let down: Vec<_> = data.chunks_exact(20).filter(|r| r[12] == 1).map(|r| r[8]).collect();
        assert_eq!(down, [4, 225, 4, 225, 31, 39, 225, 46, 52, 49, 44]);
    }

    #[test]
    fn panel_must_own_the_established_ipv4_connection() {
        let row = format!("  0: 0100007F:{PANEL_PORT:04X} 0100007F:BEEF 01 0:0 00:0 0 0 0 7654 1 0");
        assert_eq!(server_inode(&row, 0xbeef), Some(7654));
        assert_eq!(server_inode(&row, 0xbeee), None);
        assert_eq!(server_inode(&row.replace(" 01 ", " 0A "), 0xbeef), None);
        assert_eq!(server_inode(&row.replace("0100007F", "00000000"), 0xbeef), None);
    }

    #[test]
    fn panel_owner_is_a_unique_child_of_this_native_launchd() {
        let tree = "14 1\n20 14\n23 20\n34 20\n35 14\n50 49\n";
        let launchd = native_child(tree, 14, |pid| pid == 20).unwrap();
        let board = |pid| pid == 34 || pid == 50;
        assert_eq!(native_child(tree, launchd, board), Some(34));
        assert_eq!(native_child(tree, 14, board), None);
        assert_eq!(native_child(tree, launchd, |_| true), None);
    }
}
