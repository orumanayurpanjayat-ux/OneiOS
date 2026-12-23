//! host_processor_info. Reply storage survives until IPC has copied the descriptor.
use super::{ncpu, Reply, ReplySpec, KERN_INVALID_ARGUMENT};
use std::cell::RefCell;
thread_local! {
    static SAMPLE: RefCell<Sample>=RefCell::new(Sample::default());
}
#[derive(Default)]
struct Sample {
    pid: libc::pid_t,
    words: Vec<u32>,
    cores: Vec<Idle>,
}
#[derive(Default, Clone)]
struct Idle {
    previous: Option<(u64, u64, u64)>,
    busy: u64,
    idle: u64,
    estimated: u64,
    carry: u64,
    credited: u64,
}
impl Idle {
    fn update(&mut self, now: u64, raw: u64, usage: u64, slow: impl FnOnce() -> bool) {
        let Some((at, last, entries)) = self.previous.replace((now, raw, usage)) else {
            self.idle = raw.min(now);
            self.busy = now - self.idle;
            return;
        };
        let dt = now.saturating_sub(at);
        if raw < last || usage < entries {
            self.estimated = 0;
            self.carry = 0;
            self.credited = 0;
            self.idle += dt;
            return;
        }
        // NO_HZ_IDLE publishes the current sleep only at wake. Count a frozen
        // low-frequency interval once and subtract that estimate when it lands.
        let available = raw - last + self.carry;
        self.carry = 0;
        let idle = if raw == last && usage == entries && slow() {
            self.estimated += dt.saturating_sub(available);
            self.carry = available.saturating_sub(dt);
            dt
        } else {
            let confirmed = available.saturating_sub(self.estimated);
            self.estimated = self.estimated.saturating_sub(available);
            self.carry = confirmed.saturating_sub(dt).min(self.credited).min(10_000_000);
            self.credited -= self.carry;
            confirmed.min(dt)
        };
        self.busy += dt - idle;
        self.credited += dt - idle;
        self.idle += idle;
    }
}
fn parse_stat(stat: &str, words: &mut [u32]) -> bool {
    let mut found = false;
    for line in stat.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(i) = fields.next().and_then(|s| s.strip_prefix("cpu")).and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if i >= words.len() / 4 {
            continue;
        }
        let mut ticks = [0u32; 7];
        if !ticks.iter_mut().all(|t| {
            fields.next().and_then(|s| s.parse::<u64>().ok()).is_some_and(|v| {
                *t = v as u32;
                true
            })
        }) {
            continue;
        }
        let [user, nice, system, idle, wait, irq, soft] = ticks;
        words[4 * i..4 * i + 4].copy_from_slice(&[
            user,
            system.wrapping_add(irq).wrapping_add(soft),
            idle.wrapping_add(wait),
            nice,
        ]);
        found = true;
    }
    found
}
fn fallback(cores: &mut [Idle], words: &mut [u32]) {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: ts is writable for the duration of the call.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    let now = ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1000;
    for (i, (cpu, row)) in cores.iter_mut().zip(words.chunks_exact_mut(4)).enumerate() {
        let read = |key: &str| {
            std::fs::read_to_string(format!("/sys/devices/system/cpu/cpu{i}/{key}")).ok()?.trim().parse::<u64>().ok()
        };
        let (mut time, mut usage) = (0, 0);
        for state in 0..32 {
            let Some(t) = read(&format!("cpuidle/state{state}/time")) else { break };
            time += t;
            usage += read(&format!("cpuidle/state{state}/usage")).unwrap_or(0);
        }
        if read("online") == Some(0) {
            if let Some((at, _, _)) = cpu.previous {
                cpu.idle += now.saturating_sub(at);
            } else {
                cpu.idle = now;
            }
            cpu.previous = Some((now, u64::MAX, u64::MAX));
        } else if time != 0 || usage != 0 {
            cpu.update(now, time, usage, || {
                match (
                    read("cpufreq/scaling_cur_freq"),
                    read("cpufreq/cpuinfo_min_freq"),
                    read("cpufreq/cpuinfo_max_freq"),
                ) {
                    (Some(cur), Some(min), Some(max)) if max > min => cur <= min + (max - min) / 10,
                    _ => false,
                }
            });
        }
        row[0] = (cpu.busy / 10_000) as u32;
        row[2] = (cpu.idle / 10_000) as u32;
    }
}
pub(super) fn reply(r: &mut Reply, flavor: i32) -> u32 {
    let count = ncpu();
    if count <= 0 || !matches!(flavor, 1 | 2) {
        return r.simple(KERN_INVALID_ARGUMENT, &[]);
    }
    SAMPLE.with_borrow_mut(|s| {
        // SAFETY: getpid takes no pointers. A fork needs a fresh baseline.
        let pid = unsafe { libc::getpid() };
        if pid != s.pid {
            s.cores.clear();
            s.pid = pid;
        }
        s.words.clear();
        if flavor == 1 {
            for i in 0..count {
                s.words.extend([0x0100000c, 2, 1, i as u32, u32::from(i == 0)]);
            }
        } else {
            s.words.resize(count as usize * 4, 0);
            if !std::fs::read_to_string("/proc/stat").is_ok_and(|stat| parse_stat(&stat, &mut s.words)) {
                s.cores.resize(count as usize, Idle::default());
                fallback(&mut s.cores, &mut s.words);
            }
        }
        let mut sp = ReplySpec {
            has_ool: true,
            ool: s.words.as_ptr().cast(),
            ool_len: (s.words.len() * 4) as u32,
            ..Default::default()
        };
        sp.u32(count as u32);
        sp.u32(s.words.len() as u32);
        r.spec(&sp)
    })
}
#[test]
fn cpu_rows_and_deferred_idle() {
    let mut w = [0; 4];
    assert!(parse_stat("cpu 12 3 4 5 6 7 8\ncpu0 1 2 3 4 5 6 7", &mut w));
    assert_eq!(w, [1, 16, 9, 2]);
    let mut c = Idle::default();
    c.update(100, 50, 1, || false);
    c.update(200, 50, 1, || true);
    c.update(300, 190, 2, || false);
    assert_eq!((c.busy, c.idle), (110, 190));
}
