//! `oneios-tool phone wifi speed OUT`: iOS's own download speed through the Wi-Fi bridge, measured the way a person
//! does it and on the host at the same time (docs/hardware.md 3, "Measuring the speed"). During a session:
//!
//! 1. Safari opens fast.com: Home, Safari's dock icon, the address bar, "fast.com" typed on iOS's own keyboard (taps
//!    on the touch screen, session::inject: there is no key path into iOS), Go. fast.com starts its test on load.
//!    `--no-open` skips this (fast.com already showing, or another test started by hand).
//! 2. wlan0's byte counters (`/sys/class/net/wlan0/statistics`), read on the phone once a second for `--seconds`:
//!    everything the radio carried, iOS's traffic and One UI's (One UI is idle in a session). Each second's Mb/s, the
//!    peak, and the mean over the busy part (the seconds above a tenth of the peak) are printed and kept.
//! 3. fast.com's own result as a screenshot (screenshot::run, the guest's normal screenshot), and the bridge's
//!    `wifi:` lines that came during the test (xnuhost.log: `dropped to iOS: N the guest's ring full`, the ring's
//!    waits): the host's side of the same seconds.
//!
//! Files in OUT: `speed.tsv` (uptime, rx bytes, tx bytes), `summary.txt`, `wifi.log`, `fast.png`.
use crate::adb::Adb;
use crate::session::{self, Gesture};
use anyhow::{bail, Context, Result};
use std::path::PathBuf;
use std::time::Duration;

pub struct Speed {
    pub out: PathBuf,
    pub seconds: u32,
    /// Safari's icon on the Home Screen or the dock, in percent of the screen
    pub safari: (f64, f64),
    pub open: bool,
    pub screenshot: bool,
}

/// Safari's compact address bar (iOS 27, portrait, bottom of the screen), in percent.
const ADDRESS_BAR: (f64, f64) = (50.0, 91.5);
/// The keyboard's three letter rows (centres, percent of the screen height) and the Go key, iPhone18,2 portrait at
/// 1440x3120, read from a guest screenshot of Safari's address field.
const ROWS_Y: [f64; 3] = [70.6, 76.4, 82.2];
const BOTTOM_Y: f64 = 88.0;
const GO_X: f64 = 88.0;
const DOT_X: f64 = 63.5;

/// A key's centre in percent of the screen: the QWERTY letters and the URL keyboard's dot.
pub fn key(c: char) -> Option<(f64, f64)> {
    const ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
    if c == '.' {
        return Some((DOT_X, BOTTOM_Y));
    }
    let c = c.to_ascii_lowercase();
    ROWS.iter().enumerate().find_map(|(row, keys)| {
        let i = keys.find(c)? as f64;
        // Ten keys across the first row; the second is inset by half a key, the third (shift and delete at its
        // ends) by a key and a half.
        let x = match row {
            0 => (i + 0.5) * 10.0,
            1 => (i + 1.0) * 10.0,
            _ => (i + 2.0) * 10.0,
        };
        Some((x, ROWS_Y[row]))
    })
}

/// The taps that type `text` and press Go.
pub fn typing(text: &str) -> Result<Vec<Gesture>> {
    let mut taps = Vec::with_capacity(text.len() + 1);
    for c in text.chars() {
        let Some((x, y)) = key(c) else { bail!("{c:?} has no key in the tool's keyboard map (letters and '.')") };
        taps.push(Gesture::Tap { x, y });
    }
    taps.push(Gesture::Tap { x: GO_X, y: BOTTOM_Y });
    Ok(taps)
}

/// The phone's sampler: `uptime rx tx` once a second for `seconds` seconds, then `done`.
pub fn sampler(seconds: u32) -> String {
    format!(
        "S=/sys/class/net/wlan0/statistics; [ -r $S/rx_bytes ] || {{ echo 'no wlan0'; exit 2; }}\n\
         i=0; while [ $i -le {seconds} ]; do read u _ </proc/uptime; echo \"$u $(cat $S/rx_bytes) $(cat $S/tx_bytes)\"; \
         i=$((i+1)); [ $i -le {seconds} ] && sleep 1; done; echo done\n"
    )
}

/// One sample: uptime (s), rx and tx bytes.
pub fn samples(out: &str) -> Vec<(f64, u64, u64)> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.split_whitespace();
            Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.parse().ok()?))
        })
        .collect()
}

pub struct Rates {
    /// each interval's download rate, Mb/s
    pub per_second: Vec<f64>,
    pub peak: f64,
    /// the mean over the intervals above a tenth of the peak (the test, without its start and its end)
    pub busy_mean: f64,
    pub busy_seconds: f64,
    pub rx_mb: f64,
    pub tx_mb: f64,
}

pub fn rates(s: &[(f64, u64, u64)]) -> Option<Rates> {
    let (first, last) = (s.first()?, s.last()?);
    let per: Vec<(f64, f64)> = s
        .windows(2)
        .filter(|w| w[1].0 > w[0].0)
        .map(|w| (w[1].0 - w[0].0, w[1].1.saturating_sub(w[0].1) as f64 * 8.0 / 1e6))
        .collect();
    let per_second: Vec<f64> = per.iter().map(|(dt, mbit)| mbit / dt).collect();
    let peak = per_second.iter().copied().fold(0.0, f64::max);
    let (mut bits, mut secs) = (0.0, 0.0);
    for (dt, mbit) in &per {
        if mbit / dt > peak / 10.0 {
            bits += mbit;
            secs += dt;
        }
    }
    Some(Rates {
        per_second,
        peak,
        busy_mean: if secs > 0.0 { bits / secs } else { 0.0 },
        busy_seconds: secs,
        rx_mb: last.1.saturating_sub(first.1) as f64 / 1e6,
        tx_mb: last.2.saturating_sub(first.2) as f64 / 1e6,
    })
}

fn pause(ms: u64) -> Result<()> {
    if crate::log::sleep_or_stop(Duration::from_millis(ms)) {
        bail!("speed test interrupted");
    }
    Ok(())
}

fn open_fast_com(adb: &Adb, safari: (f64, f64)) -> Result<()> {
    session::inject(adb, &Gesture::Swipe { x1: 50.0, y1: 99.5, x2: 50.0, y2: 60.0, steps: 12, ms: 200 })?;
    pause(1500)?;
    session::inject(adb, &Gesture::Tap { x: safari.0, y: safari.1 })?;
    pause(3000)?;
    session::inject(adb, &Gesture::Tap { x: ADDRESS_BAR.0, y: ADDRESS_BAR.1 })?;
    pause(1500)?;
    for g in typing("fast.com")? {
        session::inject(adb, &g)?;
        pause(150)?;
    }
    Ok(())
}

pub fn run(adb: &Adb, s: &Speed) -> Result<()> {
    if !(5..=300).contains(&s.seconds) {
        bail!("--seconds {} is not 5 to 300", s.seconds);
    }
    std::fs::create_dir_all(&s.out).with_context(|| format!("making {}", s.out.display()))?;
    adb.need_root()?;
    if !adb.session_open()? {
        bail!("no session is open: the speed test measures iOS's Wi-Fi (`phone switch` first)");
    }
    let log = crate::log::path_of("xnuhost")?;
    let at: u64 = adb.root_ok(&format!("stat -c %s {log}\n"), "the host log's size")?.trim().parse().unwrap_or(0);
    if s.open {
        open_fast_com(adb, s.safari)?;
        println!("speed: fast.com asked in Safari; sampling wlan0 for {} s", s.seconds);
    } else {
        println!("speed: sampling wlan0 for {} s", s.seconds);
    }
    let raw = adb.root_ok(&sampler(s.seconds), "sampling wlan0's counters")?;
    let got = samples(&raw);
    let tsv: String = got.iter().map(|(t, rx, tx)| format!("{t}\t{rx}\t{tx}\n")).collect();
    std::fs::write(s.out.join("speed.tsv"), tsv)?;
    let r = rates(&got).context("no samples from wlan0")?;
    let mut summary = String::new();
    summary += &format!(
        "wlan0 download: peak {:.0} Mb/s, mean {:.0} Mb/s over {:.0} busy s; {:.1} MB down, {:.1} MB up in {} s\n",
        r.peak, r.busy_mean, r.busy_seconds, r.rx_mb, r.tx_mb, s.seconds
    );
    summary += &format!(
        "per second (Mb/s): {}\n",
        r.per_second.iter().map(|v| format!("{v:.0}")).collect::<Vec<_>>().join(" ")
    );
    let wifi = adb.root_ok(
        &format!("tail -c +{} {log} | tr -d '\\000' | grep -a -E 'wifi: |ONEIOS WIFI: 60 s' || true\n", at + 1),
        "the bridge's lines",
    )?;
    std::fs::write(s.out.join("wifi.log"), &wifi)?;
    for l in wifi.lines().filter(|l| l.contains("wifi: 60 s:")) {
        let drops = l.split("dropped to iOS: ").nth(1).and_then(|t| t.split(';').next()).unwrap_or("?");
        let waits = l.split("ring full and waited ").nth(1).and_then(|t| t.split(';').next()).unwrap_or("?");
        summary += &format!("bridge: dropped to iOS: {drops}; ring full and waited {waits}\n");
    }
    if s.screenshot {
        let png = s.out.join("fast.png");
        let _ = std::fs::remove_file(&png);
        match crate::screenshot::run(adb, &png) {
            Ok(()) => summary += &format!("fast.com's result: {}\n", png.display()),
            Err(e) => summary += &format!("no screenshot: {e:#}\n"),
        }
    }
    print!("{summary}");
    std::fs::write(s.out.join("summary.txt"), &summary)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_typing() {
        assert_eq!(key('q'), Some((5.0, ROWS_Y[0])));
        assert_eq!(key('a'), Some((10.0, ROWS_Y[1])));
        assert_eq!(key('m'), Some((80.0, ROWS_Y[2])));
        assert_eq!(key('.'), Some((DOT_X, BOTTOM_Y)));
        assert!(key('/').is_none());
        let t = typing("fast.com").unwrap();
        assert_eq!(t.len(), 9);
        assert_eq!(t[8], Gesture::Tap { x: GO_X, y: BOTTOM_Y });
        assert!(typing("a/b").is_err());
    }

    #[test]
    fn rates_from_samples() {
        let s = samples("100.00 0 0\n101.00 12500000 100000\n102.00 62500000 200000\n103.00 62600000 200000\ndone\n");
        assert_eq!(s.len(), 4);
        let r = rates(&s).unwrap();
        assert_eq!(r.per_second.len(), 3);
        assert!((r.per_second[0] - 100.0).abs() < 1e-9 && (r.peak - 400.0).abs() < 1e-9);
        // 100 and 400 Mb/s are above a tenth of the peak, 0.8 is not.
        assert!((r.busy_mean - 250.0).abs() < 1e-9 && (r.busy_seconds - 2.0).abs() < 1e-9);
        assert!((r.rx_mb - 62.6).abs() < 1e-9 && (r.tx_mb - 0.2).abs() < 1e-9);
        assert!(rates(&[]).is_none());
    }

    #[test]
    fn the_sampler_reads_wlan0_only() {
        let s = sampler(30);
        assert!(s.contains("/sys/class/net/wlan0/statistics") && s.contains("-le 30") && s.ends_with("echo done\n"));
    }
}
