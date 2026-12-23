// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from tiann/iDroid f8bb52b4 and 74917edc (gpu/host/gpu_perf.hpp).

//! Linux exposes a leader's affinity in /proc/self/status. A vendor boost
//! can temporarily pin just that thread, so use all live workers first.

use std::collections::BTreeSet;
use std::fs;

type Cpus = BTreeSet<usize>;
const LIMIT: usize = libc::CPU_SETSIZE as usize;

fn cpu_list(text: &str) -> Cpus {
    let mut cpus = Cpus::new();
    // Online and status are comma-separated. related_cpus can use spaces.
    // A partial online set would stop the task walk too early.
    for group in text.trim().split(',') {
        if group.trim().is_empty() {
            return Cpus::new();
        }
        for token in group.split_ascii_whitespace() {
            let (lo, hi) = token.split_once('-').unwrap_or((token, token));
            let (Ok(lo), Ok(hi)) = (lo.parse::<usize>(), hi.parse::<usize>()) else { return Cpus::new() };
            if lo > hi || hi >= LIMIT {
                return Cpus::new();
            }
            cpus.extend(lo..=hi);
        }
    }
    cpus
}

fn status_allowed(text: &str) -> Cpus {
    text.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).map(cpu_list).unwrap_or_default()
}

fn thread_mask(tid: i32) -> Option<Cpus> {
    // SAFETY: cpu_set_t is an integer bitset. The system writes at most
    // its size and CPU_ISSET is used with representable CPU indices.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        if libc::sched_getaffinity(tid, std::mem::size_of_val(&set), &mut set) != 0 {
            return None;
        }
        Some((0..LIMIT).filter(|&cpu| libc::CPU_ISSET(cpu, &set)).collect())
    }
}

fn union_online(online: Cpus, threads: impl Iterator<Item = Cpus>, fallback: impl FnOnce() -> Cpus) -> Option<Cpus> {
    let mut allowed = Cpus::new();
    for mask in threads {
        allowed.extend(mask);
        if !online.is_empty() && allowed.is_superset(&online) {
            return Some(online);
        }
    }
    if allowed.is_empty() {
        allowed = fallback();
    }
    if allowed.is_empty() {
        return (!online.is_empty()).then_some(online);
    }
    if !online.is_empty() {
        allowed.retain(|cpu| online.contains(cpu));
    }
    // Some(empty) is a known empty intersection. None means neither
    // source could be read, so retain the original cpufreq-only fallback.
    Some(allowed)
}

fn process_allowed() -> Option<Cpus> {
    let online = fs::read_to_string("/sys/devices/system/cpu/online").map(|s| cpu_list(&s)).unwrap_or_default();
    let threads = fs::read_dir("/proc/self/task").into_iter().flatten().flatten().filter_map(|entry| {
        let tid = entry.file_name().to_str()?.parse::<i32>().ok()?;
        // A listed thread can exit and its TID can be reused outside this process.
        // SAFETY: signal zero checks membership without delivering a signal.
        if tid <= 0 || unsafe { libc::syscall(libc::SYS_tgkill, std::process::id(), tid, 0) } != 0 {
            return None;
        }
        thread_mask(tid)
    });
    union_online(online, threads, || {
        fs::read_to_string("/proc/self/status").map(|s| status_allowed(&s)).unwrap_or_default()
    })
}

fn policies() -> impl Iterator<Item = (u64, Cpus)> {
    fs::read_dir("/sys/devices/system/cpu/cpufreq").into_iter().flatten().flatten().filter_map(|entry| {
        if !entry.file_name().to_str()?.starts_with("policy") {
            return None;
        }
        let khz = fs::read_to_string(entry.path().join("cpuinfo_max_freq")).ok()?.trim().parse().ok()?;
        let related = fs::read_to_string(entry.path().join("related_cpus")).ok()?;
        Some((khz, cpu_list(&related)))
    })
}

fn performance(allowed: Option<&Cpus>, policies: impl Iterator<Item = (u64, Cpus)>) -> Option<libc::cpu_set_t> {
    let policies: Vec<_> = policies
        .filter_map(|(khz, mut cpus)| {
            if let Some(allowed) = allowed {
                cpus.retain(|c| allowed.contains(c));
            }
            (khz != 0 && !cpus.is_empty()).then_some((khz, cpus))
        })
        .take(16)
        .collect();
    let min = policies.iter().map(|p| p.0).min()?;
    let max = policies.iter().map(|p| p.0).max()?;
    if max <= min.saturating_add(min / 10) {
        return None;
    }
    let cpus: Cpus =
        policies.into_iter().filter(|(khz, _)| *khz > min.saturating_add(min / 20)).flat_map(|p| p.1).collect();
    if cpus.len() < 4 {
        return None;
    }
    // SAFETY: all policy members came from the bounded cpu_list parser.
    unsafe {
        let mut out = std::mem::zeroed();
        for cpu in cpus {
            libc::CPU_SET(cpu, &mut out);
        }
        Some(out)
    }
}

pub(super) struct Plan {
    allowed: Option<Cpus>,
    pub(super) mask: Option<libc::cpu_set_t>,
}

impl Plan {
    pub(super) fn read() -> Self {
        let allowed = process_allowed();
        Self { mask: performance(allowed.as_ref(), policies()), allowed }
    }

    /// Called on the existing throttled discovery path. No reads on present.
    pub(super) fn refresh(&mut self) -> bool {
        let allowed = process_allowed();
        if allowed == self.allowed {
            return false;
        }
        self.mask = performance(allowed.as_ref(), policies());
        self.allowed = allowed;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_a_narrow_leader_mask_and_stop_once_all_online_cpus_are_known() {
        let online = cpu_list("0-7");
        let mut reads = 0;
        let threads = ["7", "4-7", "0-3", "0"].into_iter().map(|s| {
            reads += 1;
            cpu_list(s)
        });
        let allowed = union_online(online.clone(), threads, || panic!("status is only a fallback"));
        assert_eq!(allowed, Some(online));
        assert_eq!(reads, 3);
    }

    #[test]
    fn respect_cpuset_and_offline_cores_even_when_thread_discovery_fails() {
        let union = |online: &str, threads: &[&str], fallback: &str| {
            union_online(cpu_list(online), threads.iter().map(|s| cpu_list(s)), || status_allowed(fallback))
        };
        assert_eq!(union("0-6", &["7", "0-7"], ""), Some(cpu_list("0-6")));
        assert_eq!(union("0-7", &["0,1", "2 3", "0-3"], ""), Some(cpu_list("0-3")));
        assert_eq!(union("0-4", &[], "Cpus_allowed:\tff\nCpus_allowed_list:\t3-6\n"), Some(cpu_list("3,4")));
        assert_eq!(union("0-7", &[], ""), Some(cpu_list("0-7")));
        assert_eq!(union("", &["3,1", "1 0"], ""), Some(cpu_list("0 1 3")));
        assert_eq!(union("0-3", &["4-7"], ""), Some(Cpus::new()));
        assert_eq!(union("", &[], ""), None);
        for text in ["", "0-3,broken", "3-1", "1-", "2,", "-1 3-2 9a", "0-18446744073709551615"] {
            assert!(cpu_list(text).is_empty());
        }
        assert!(cpu_list(&format!("0-{LIMIT}")).is_empty());
    }

    #[test]
    fn unrestricted_and_restricted_task_walks_stop_only_at_complete_coverage() {
        for (range, expected) in [("0-7", 1), ("0-6", 64)] {
            let mut reads = 0;
            let masks = (0..64).map(|_| {
                reads += 1;
                cpu_list(range)
            });
            assert_eq!(union_online(cpu_list("0-7"), masks, || panic!("active tasks")), Some(cpu_list(range)));
            assert_eq!(reads, expected);
        }
    }

    #[test]
    fn pinned_process_leader_does_not_hide_a_live_workers_mask() {
        const CHILD: &str = "ONEIOS_GPU_MASK_TEST";
        if std::env::var_os(CHILD).is_none() {
            let name = std::thread::current().name().unwrap().to_string();
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", &name])
                .env(CHILD, "1")
                .output()
                .unwrap();
            let out = String::from_utf8_lossy(&result.stdout);
            assert!(
                result.status.success() && out.contains("1 passed"),
                "{out}{}",
                String::from_utf8_lossy(&result.stderr)
            );
            return;
        }
        // Only the throwaway child process changes affinity. The worker
        // running this test keeps the full inherited cpuset.
        let Some(worker) = thread_mask(0) else { return };
        if worker.len() < 2 {
            return;
        }
        let cpu = *worker.first().unwrap();
        // SAFETY: the bit came from the kernel and fits cpu_set_t. getpid
        // targets the child process leader, separate from this test thread.
        let leader = unsafe {
            let mut mask: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut mask);
            let pid = libc::getpid();
            if libc::sched_setaffinity(pid, std::mem::size_of_val(&mask), &mask) != 0 {
                return;
            }
            pid
        };
        assert_eq!(thread_mask(leader), Some(Cpus::from([cpu])));
        assert!(process_allowed().unwrap().is_superset(&worker));
    }

    #[test]
    fn intersect_the_policy_before_counting_performance_cores() {
        let fake = || [(1000, cpu_list("0-3")), (2000, cpu_list("4 5 6")), (3000, cpu_list("7"))].into_iter();
        assert!(performance(Some(&cpu_list("0-6")), fake()).is_none());
        assert!(performance(Some(&Cpus::new()), fake()).is_none());
        let mask = performance(Some(&cpu_list("0-7")), fake()).unwrap();
        for c in 0..8 {
            // SAFETY: 0..8 fits libc::cpu_set_t.
            assert_eq!(unsafe { libc::CPU_ISSET(c, &mask) }, c >= 4);
        }
    }
}
