// SPDX-License-Identifier: GPL-3.0-or-later

//! Per-executable CPU selection for the standalone ikernel command (iDroid #3886).

use super::{affinity, choose, cpu_list, efficiency_ceiling, read_policies, set_affinity};
use crate::proc::program_matches;
use core::mem::zeroed;
use std::path::Path;

/// The host argument strings live for the lifetime of the process and its forked children.
#[derive(Default)]
pub struct Programs {
    pub performance: &'static [u8],
    pub efficiency: &'static [u8],
}

pub(super) struct Policy {
    names: Programs,
    performance: libc::cpu_set_t,
    efficiency: libc::cpu_set_t,
}

impl Programs {
    pub(super) fn configured(&self) -> Option<usize> {
        if self.performance.is_empty() && self.efficiency.is_empty() {
            return None;
        }
        // SAFETY: sysconf has no pointer arguments.
        let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_CONF) };
        (n > 0).then_some((n as usize).min(libc::CPU_SETSIZE as usize))
    }

    pub(super) fn detect(self, root: &Path, n: usize, hardware: &[(u64, Vec<usize>)]) -> Option<Policy> {
        let mut online = std::fs::read_to_string(root.join("online")).map(|s| cpu_list(&s)).unwrap_or_default();
        if online.is_empty() {
            online.extend(0..n);
        }
        // Never mix a thermally limited scaling_max_freq with another policy's hardware maximum.
        if hardware.iter().map(|p| p.1.len()).sum::<usize>() < n {
            let scaling = read_policies(root, "scaling_max_freq", Some(n));
            if scaling.len() > hardware.len() {
                return self.classify(&scaling, &online);
            }
        }
        self.classify(hardware, &online)
    }

    fn classify(self, policies: &[(u64, Vec<usize>)], online: &[usize]) -> Option<Policy> {
        let ceiling = efficiency_ceiling(policies)?;
        // SAFETY: plain bitsets. Both lists come from cpu_list, bounded by CPU_SETSIZE.
        unsafe {
            let mut performance: libc::cpu_set_t = zeroed();
            let mut efficiency: libc::cpu_set_t = zeroed();
            for (khz, cpus) in policies {
                for &c in cpus {
                    if libc::CPU_ISSET(c, &performance) || libc::CPU_ISSET(c, &efficiency) {
                        return None;
                    }
                    libc::CPU_SET(c, if *khz > ceiling { &mut performance } else { &mut efficiency });
                }
            }
            if online.iter().any(|&c| !libc::CPU_ISSET(c, &performance) && !libc::CPU_ISSET(c, &efficiency)) {
                return None;
            }
            Some(Policy { names: self, performance, efficiency })
        }
    }
}

impl Policy {
    pub(super) fn select(&self, path: &[u8]) -> Option<&libc::cpu_set_t> {
        if program_matches(path, self.names.performance) {
            Some(&self.performance)
        } else if program_matches(path, self.names.efficiency) {
            Some(&self.efficiency)
        } else {
            None
        }
    }
}

/// A fork inherits both the selected mask and this record of what it replaced.
pub(super) struct SavedAffinity {
    original: libc::cpu_set_t,
    applied: libc::cpu_set_t,
}

/// Called for the exec thread before its first guest thread is created. Linux applies its current
/// online and cgroup restrictions to every request, including a restore.
pub(super) fn apply(active: &mut Option<SavedAffinity>, cluster: Option<&libc::cpu_set_t>) {
    if active.is_none() && cluster.is_none() {
        return;
    }
    let Some(now) = affinity(0) else { return };
    // SAFETY: CPU_EQUAL only reads the two bitsets.
    if active.as_ref().is_some_and(|a| unsafe { !libc::CPU_EQUAL(&a.applied, &now) }) {
        // An outside change supersedes this program's saved affinity.
        *active = None;
    }
    let original = active.as_ref().map_or(now, |a| a.original);
    if let Some(target) = cluster.and_then(|c| choose(c, &original)) {
        // SAFETY: plain bitsets.
        if unsafe { libc::CPU_EQUAL(&target, &now) } {
            return;
        }
        if set_affinity(0, &target) {
            let applied = affinity(0);
            *active = Some(SavedAffinity { original, applied: applied.unwrap_or(target) });
            // A cgroup change can leave a successful request with just one usable core.
            // SAFETY: CPU_COUNT only reads the returned bitset.
            if applied.is_some_and(|set| unsafe { libc::CPU_COUNT(&set) >= 2 }) {
                return;
            }
        }
    }
    if active.is_some() && set_affinity(0, &original) {
        *active = None;
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{same, set};
    use super::super::{before_fork, kSpringBoard, on_exec, Placements, POLICY};
    use super::*;

    fn programs() -> Programs {
        Programs { performance: b"ui,shared", efficiency: b"shared,media" }
    }

    #[test]
    fn lists_select_exact_basenames_and_performance_wins_ties() {
        assert!(Programs::default().configured().is_none());
        let s23 = [(2016, vec![0, 1, 2]), (2803, vec![3, 4, 5, 6]), (3360, vec![7])];
        let s24 = [(2265, vec![0, 1]), (3148, vec![2, 3, 4]), (2956, vec![5, 6]), (3398, vec![7])];
        for (policies, split) in [(&s23[..], 3), (&s24[..], 2)] {
            let online = [0, 1, 2, 3, 4, 5, 6, 7];
            let p = programs().classify(policies, &online).unwrap();
            assert!(same(p.select(b"/bin/ui").unwrap(), &set(&online[split..])));
            assert!(same(p.select(b"shared").unwrap(), &set(&online[split..])));
            assert!(same(p.select(b"/bin/media").unwrap(), &set(&online[..split])));
            for other in [b"UI".as_slice(), b"/ui/helper", b"media2", b"sha", b"/", b""] {
                assert!(p.select(other).is_none());
            }
        }
    }

    #[test]
    fn require_a_clear_nonoverlapping_split_covering_every_online_cpu() {
        let online = [0, 1, 2, 3];
        let boundary = [(100, vec![0]), (105, vec![1]), (110, vec![2, 3])];
        let p = programs().classify(&boundary, &online).unwrap();
        assert!(same(&p.efficiency, &set(&[0, 1])));
        assert!(same(&p.performance, &set(&[2, 3])));
        assert!(programs().classify(&[(100, vec![0, 1]), (109, vec![2, 3])], &online).is_none());
        assert!(programs().classify(&[(100, vec![0, 1]), (200, vec![1, 2, 3])], &online).is_none());
        assert!(programs().classify(&boundary, &[0, 1, 2, 3, 4]).is_none());
        assert!(programs().classify(&[], &online).is_none());
    }

    #[test]
    fn fallback_uses_one_frequency_source_and_ignores_out_of_range_policies() {
        use std::fs;
        let root = std::env::temp_dir().join(format!("ikernel-cores-{}", std::process::id()));
        let freq = root.join("cpufreq");
        for c in [0, 2, 4] {
            let policy = freq.join(format!("policy{c}"));
            fs::create_dir_all(&policy).unwrap();
            fs::write(policy.join("affected_cpus"), format!("{c} {}\n", c + 1)).unwrap();
            fs::write(policy.join("scaling_max_freq"), "150\n").unwrap();
            if c != 2 {
                fs::write(policy.join("cpuinfo_max_freq"), "200\n").unwrap();
            }
        }
        let hardware = read_policies(&root, "cpuinfo_max_freq", Some(4));
        assert_eq!(hardware, [(200, vec![0, 1])]);
        assert!(programs().detect(&root, 4, &hardware).is_none(), "two equal scaling maxima");
        fs::write(freq.join("policy2/scaling_max_freq"), "180\n").unwrap();
        let p = programs().detect(&root, 4, &hardware).unwrap();
        assert!(same(&p.efficiency, &set(&[0, 1])));
        assert!(same(&p.performance, &set(&[2, 3])));
        fs::remove_dir_all(root).unwrap();
    }

    struct Restore(libc::cpu_set_t);
    impl Drop for Restore {
        fn drop(&mut self) {
            assert!(set_affinity(0, &self.0));
        }
    }

    fn fixture() -> Option<(Restore, Vec<usize>, Policy)> {
        let restore = Restore(affinity(0).unwrap());
        // SAFETY: the indices are bounded by CPU_SETSIZE.
        let cpus: Vec<_> =
            (0..libc::CPU_SETSIZE as usize).filter(|c| unsafe { libc::CPU_ISSET(*c, &restore.0) }).collect();
        if cpus.len() < 4 {
            return None;
        }
        let policy = programs().classify(&[(100, cpus[..2].to_vec()), (200, cpus[2..].to_vec())], &cpus).unwrap();
        // The host may have more cores than the guest was allowed at first exec.
        assert!(set_affinity(0, &set(&cpus[..4])));
        Some((restore, cpus, policy))
    }

    #[test]
    fn child_can_switch_clusters_and_restore_the_inherited_mask_independently() {
        // The actual exec hook reads a process-wide OnceLock. Keep its test policy in its own process.
        if !crate::proc::tests::isolated_guest_root(std::thread::current().name().unwrap()) {
            return;
        }
        let Some((_restore, cpus, policy)) = fixture() else { return };
        let (original, fast, slow) = (set(&cpus[..4]), set(&cpus[2..4]), set(&cpus[..2]));
        on_exec(b"/ui");
        assert!(same(&affinity(0).unwrap(), &original), "no lists by default");
        assert!(POLICY.set(policy).is_ok());
        on_exec(b"/ui");
        on_exec(b"/shared");
        assert!(same(&affinity(0).unwrap(), &fast));
        assert!(std::thread::spawn(move || same(&affinity(0).unwrap(), &fast)).join().unwrap());
        let guard = before_fork().unwrap();
        // SAFETY: the child releases its copy of the guard and uses the allocation-free affinity
        // path with no watcher or other users of the mutex, then exits without unwinding.
        unsafe {
            let child = libc::fork();
            drop(guard);
            if child == 0 {
                on_exec(b"/media");
                let switched = affinity(0).is_some_and(|s| same(&s, &slow));
                on_exec(b"/helper");
                let restored = affinity(0).is_some_and(|s| same(&s, &original));
                libc::_exit(i32::from(!switched || !restored));
            }
            assert!(child > 0);
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            assert_eq!(status, 0);
        }
        assert!(same(&affinity(0).unwrap(), &fast));
        on_exec(b"/helper");
        assert!(same(&affinity(0).unwrap(), &original));
    }

    #[test]
    fn an_unusable_cluster_restores_and_a_new_external_mask_takes_precedence() {
        let Some((_restore, cpus, policy)) = fixture() else { return };
        let limited = set(&cpus[..3]);
        assert!(set_affinity(0, &limited));
        let mut active = None;
        apply(&mut active, policy.select(b"media"));
        assert!(same(&affinity(0).unwrap(), &set(&cpus[..2])));
        apply(&mut active, policy.select(b"ui"));
        assert!(active.is_none() && same(&affinity(0).unwrap(), &limited), "only one P core available");
        apply(&mut active, policy.select(b"media"));
        let external = set(&cpus[..1]);
        assert!(set_affinity(0, &external));
        apply(&mut active, policy.select(b"helper"));
        assert!(active.is_none() && same(&affinity(0).unwrap(), &external));
    }

    #[test]
    fn exec_retires_a_touch_placement_before_changing_the_image_affinity() {
        let Some((_restore, cpus, policy)) = fixture() else { return };
        let mut state = Placements { home: None, image: None };
        state.enter(0, false, true, Some(&policy), kSpringBoard);
        state.home.as_mut().unwrap().place(&policy.performance);
        assert!(same(&affinity(0).unwrap(), &set(&cpus[2..4])));
        state.enter(0, true, false, Some(&policy), b"/media");
        assert!(state.home.is_none() && same(&affinity(0).unwrap(), &set(&cpus[..2])));
        state.enter(0, true, true, Some(&policy), kSpringBoard);
        let home = state.home.as_mut().unwrap();
        home.place(&policy.performance);
        home.restore();
        assert!(same(&affinity(0).unwrap(), &set(&cpus[..4])));
    }
}
