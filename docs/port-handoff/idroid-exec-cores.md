# CPU selection at exec in native iKernel

[iDroid #3886](https://github.com/tiann/iDroid/pull/3886) added
[executable-based CPU selection](https://github.com/tiann/iDroid/commit/d989ed7527cc0d335948751c77f4d2e489a2d415).
The [Rust command](../../runtime/ikernel/src/main.rs) accepts `--p-cores PROGRAMS` and
`--e-cores PROGRAMS` before the guest path. Each list matches exact, case-sensitive
executable basenames separated by commas. The performance list wins a tie.
Both lists default to empty. These options leave device profiles, takeover
defaults, frequency limits, thermal safeguards, cgroups and realtime policy unchanged.

## How the mask is chosen

The [program policy](../../runtime/ikernel/src/home_cores/programs.rs) uses the
[upstream topology rules](https://github.com/tiann/iDroid/blob/409148180bd899feae6a7394d98bbe96addc552f/kernel/cpu_topo.h).
At startup, iKernel detects CPU topology. It prefers hardware maxima
and uses scaling maxima only if they cover more policies. The two sources never
mix. A split requires at least a 10% spread with no duplicate assignments across
policies and coverage of every online CPU. Policies within 5% of the lowest
maximum form the efficiency group. Only cores identified by a policy qualify.

At exec, iKernel intersects the requested group with the thread's inherited
affinity. Linux further restricts each request to online CPUs and the current
cpuset. A selection must leave at least two available cores. New threads inherit
the result. A fork preserves the original mask so a child can switch clusters
or recover the mask when it runs an unlisted helper or cannot use its requested
cluster. An external affinity change supersedes the saved selection.

The [SpringBoard touch watcher](../../runtime/ikernel/src/home_cores.rs) shares
the placement lock with fork and exec. An exec ends any temporary placement
before changing the program's mask. The watcher then uses the new program's
affinity as its restore target.

## Verification

```sh
runtime/ikernel/test-host.sh -- --test-threads=8 home_cores::
runtime/ikernel/test-host.sh -- --test-threads=8
(cd runtime/ikernel && cargo check --locked --target aarch64-linux-android --all-targets)
(cd runtime/ikernel && cargo build --locked --target aarch64-linux-android)
```

All ten focused tests passed on a 32-CPU Linux host and again under
`taskset --cpu-list 0-3` on that host. They include a real thread
and fork, cross-cluster exec, narrower inherited and external masks, an unusable
cluster, and a touch placement active at exec. The full host suite passed,
and the Android arm64 executable linked. The tests that change affinity need
at least four available CPUs to exercise both groups.

Phone not booted. Saved sessions 63 and 65 show `cpuset / (cpus 0-7)` and
`ikernel: cpus=8`. Their `thermal: 30 s clocks:` lines supplied the S24 Ultra
and S23 Ultra policy layouts for the host tests. These sessions predate the
options and provide no evidence of a change in temperature or battery life.

For a phone check, [stage the matching standalone runtime](../building.md)
including `bin/ikernel`, then use a prepared root and an explicit Android serial.

```sh
oneios-tool phone ikernel boot -- --p-cores SpringBoard,backboardd --e-cores analyticsd
oneios-tool phone ikernel status
```

Check the running processes' `Cpus_allowed_list` lines in `/proc/<pid>/status`
before running `oneios-tool phone ikernel stop`. With all eight CPUs available
and the saved frequency layouts,
expect P CPUs 2–7 and E CPUs 0–1 on the S24 Ultra, or P CPUs 3–7 and E CPUs 0–2
on the S23 Ultra. An unlisted helper should recover the inherited mask.
To return to the default, omit both options on the next standalone boot.
