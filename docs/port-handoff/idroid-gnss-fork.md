# GNSS state across guest fork

[iDroid #4162](https://github.com/tiann/iDroid/pull/4162) moved
[registration of the location reader's fork handler](https://github.com/tiann/iDroid/commit/a70fa0b90df1981adf97c99e4f023de17bed332a)
to startup. OneiOS exposes GNSS through guest device nodes. It has no
`net.idroid.location` sysctl or corresponding entitlement cache.

The [GNSS transport](../../runtime/ikernel/src/gnss.rs) has three process-private
locks. A child that copied one while a sibling held it could wait forever for a
thread that exists only in the parent. Simply resetting a lock could expose a
partly updated descriptor table.

The [guest fork and spawn path](../../runtime/ikernel/src/proc.rs) now acquires
the socket path, descriptor table and latest fix locks in that order just before
the host fork. Ordinary operations hold one lock at a time. Socket I/O, thread
creation and the terminal settings copy to guest memory run outside those locks.
Both processes release their guards in reverse order. A failed fork also releases
the guards and preserves the parent's state.

The child retains its configured socket path and inherited guest descriptors.
It has no copy of the parent's proxy thread. Its cached fix and status start
empty, so `GNSS_IOC_GET_FIX` returns `EAGAIN` until a new fix arrives in that
process. The change adds no location service, permission or connection.

## Verification

```sh
runtime/ikernel/test-host.sh -- --test-threads=8 gnss
(cd runtime/ikernel && cargo check --locked --target aarch64-linux-android --all-targets)
(cd runtime/ikernel && cargo build --locked --target aarch64-linux-android)
```

All ten focused Linux tests passed and the Android arm64 executable linked.
The new regression uses a synthetic socket pair and a barrier with a sibling
updating all three records. It runs a real guest fork with separate timeouts
for parent and child. The child sees complete terminal settings and an empty
cache. Closing its descriptor leaves the parent's registration and cached
reading intact. The same test failed in an isolated build with the two GNSS
fork calls removed.

Phone not booted. Saved sessions 63 and 65 show `ikernel: gnss: opened /dev/gnss`
at lines 416 and 191 and `all guest clients disconnected` with `HAL closed`
at lines 956 and 616. These earlier sessions establish normal open and close
behavior. Neither establishes a GNSS lock hang. A phone check would stage the
updated `bin/ikernel`, exercise guest launches while GNSS is active, and check
for continued client opens and final HAL closure without a stuck guest task.
