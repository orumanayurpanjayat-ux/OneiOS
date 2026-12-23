// SPDX-License-Identifier: GPL-3.0-or-later

//! One epoll thread wakes completion and shared-event waits on peer disconnect
//! (iDroid #1829). Register only sockets that actually block, once per connection.
//! Both the disconnect flag and the sleep decision are protected by Host::lock.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{peer_gone, Host, HostState};

struct Watch {
    token: u64,
    changed: Arc<Condvar>,
    gone: bool,
}

#[derive(Default)]
pub(super) struct Watches {
    sockets: HashMap<RawFd, Watch>,
    generation: u32,
    failed: bool,
}

impl Watches {
    fn disconnected(&mut self, token: u64) {
        // An event already returned by epoll_wait may outlive close and fd reuse.
        if let Some(w) = self.sockets.get_mut(&(token as RawFd)) {
            if w.token == token {
                w.gone = true;
                w.changed.notify_all();
            }
        }
    }

    fn fail(&mut self) {
        self.failed = true;
        for w in self.sockets.values() {
            w.changed.notify_all();
        }
    }
}

pub(super) struct Watcher {
    epoll: Arc<OwnedFd>,
    stop: OwnedFd,
    worker: Option<std::thread::JoinHandle<()>>,
}

fn owned(fd: RawFd) -> io::Result<OwnedFd> {
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        // SAFETY: only used with new descriptors returned by epoll_create1 and eventfd.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

impl Watcher {
    fn start(state: Arc<Mutex<HostState>>) -> io::Result<Self> {
        let epoll = Arc::new(owned(unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) })?);
        let stop = owned(unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) })?;
        let mut ev = libc::epoll_event { events: libc::EPOLLIN as u32, u64: 0 };
        if unsafe { libc::epoll_ctl(epoll.as_raw_fd(), libc::EPOLL_CTL_ADD, stop.as_raw_fd(), &mut ev) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let poll = Arc::clone(&epoll);
        let worker = std::thread::Builder::new().name("peer-watch".into()).spawn(move || {
            let mut events = [libc::epoll_event { events: 0, u64: 0 }; 16];
            loop {
                // SAFETY: epoll stays open and events has room for the requested batch.
                let n = unsafe { libc::epoll_wait(poll.as_raw_fd(), events.as_mut_ptr(), events.len() as i32, -1) };
                if n < 0 {
                    if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    state.lock().unwrap_or_else(|e| e.into_inner()).peers.fail();
                    return;
                }
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                for event in &events[..n as usize] {
                    if event.u64 == 0 {
                        return;
                    }
                    st.peers.disconnected(event.u64);
                }
            }
        })?;
        Ok(Self { epoll, stop, worker: Some(worker) })
    }

    // None selects the bounded fallback for an unsupported fd or failed watcher.
    fn gone(&self, peers: &mut Watches, fd: RawFd, changed: &Arc<Condvar>) -> Option<bool> {
        if peers.failed {
            return None;
        }
        if let Some(w) = peers.sockets.get_mut(&fd) {
            // Requests are serialized on a connection. The next one may wait
            // on a display event instead of its client's completion generation.
            if !Arc::ptr_eq(&w.changed, changed) {
                w.changed = Arc::clone(changed);
            }
            return Some(w.gone);
        }
        peers.generation = peers.generation.wrapping_add(1).max(1);
        let token = ((peers.generation as u64) << 32) | fd as u64;
        let mut event = libc::epoll_event {
            events: (libc::EPOLLRDHUP | libc::EPOLLHUP | libc::EPOLLERR | libc::EPOLLONESHOT) as u32,
            u64: token,
        };
        if unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), libc::EPOLL_CTL_ADD, fd, &mut event) } < 0 {
            return None;
        }
        peers.sockets.insert(fd, Watch { token, changed: Arc::clone(changed), gone: false });
        Some(false)
    }

    pub(super) fn remove(&self, peers: &mut Watches, fd: RawFd) {
        if peers.sockets.remove(&fd).is_some() {
            unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), libc::EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        let one = 1u64;
        // SAFETY: stop is a live eventfd. Its sole writer signals it once.
        while unsafe { libc::write(self.stop.as_raw_fd(), (&raw const one).cast(), 8) } < 0 {
            if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                break;
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

pub(super) struct PeerWait<'a> {
    fd: RawFd,
    changed: &'a Arc<Condvar>,
    deadline: Option<Instant>,
    fallback: Option<Instant>,
}

impl<'a> PeerWait<'a> {
    pub(super) fn new(fd: RawFd, changed: &'a Arc<Condvar>, deadline: Option<Instant>) -> Self {
        Self { fd, changed, deadline, fallback: None }
    }

    /// Returns the lock and a disconnect indication. Recheck the guest's
    /// condition before aborting, as a completion may have won the race.
    pub(super) fn wait<'s>(
        &mut self,
        host: &'s Host,
        mut st: MutexGuard<'s, HostState>,
    ) -> (MutexGuard<'s, HostState>, bool) {
        const CHECK: Duration = Duration::from_millis(200);
        if self.fallback.is_none() {
            let watcher = host.peer_watcher.get_or_init(|| Watcher::start(Arc::clone(&host.lock)).ok());
            match watcher.as_ref().and_then(|w| w.gone(&mut st.peers, self.fd, self.changed)) {
                Some(true) => return (st, true),
                Some(false) => {}
                None => self.fallback = Some(Instant::now() + CHECK),
            }
        }
        let until = match (self.deadline, self.fallback) {
            (Some(a), Some(b)) => a.min(b),
            (Some(t), None) | (None, Some(t)) => t,
            (None, None) => return (self.changed.wait(st).unwrap_or_else(|e| e.into_inner()), false),
        };
        let delay = until.saturating_duration_since(Instant::now());
        let (st, _) = self.changed.wait_timeout(st, delay).unwrap_or_else(|e| e.into_inner());
        if self.fallback.is_some_and(|t| Instant::now() >= t) {
            drop(st);
            let gone = peer_gone(self.fd);
            self.fallback = Some(Instant::now() + CHECK);
            return (host.lock.lock().unwrap_or_else(|e| e.into_inner()), gone);
        }
        (st, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostConfig;
    use std::os::unix::net::UnixStream;

    #[test]
    fn reused_descriptor_rejects_stale_disconnect_and_wakes_the_current_wait() {
        let state = Arc::new(Mutex::new(HostState::new()));
        let watcher = Watcher::start(Arc::clone(&state)).unwrap();
        let (socket, peer) = UnixStream::pair().unwrap();
        let fd = socket.as_raw_fd();
        let mut st = state.lock().unwrap();
        let first = Arc::new(Condvar::new());
        assert_eq!(watcher.gone(&mut st.peers, fd, &first), Some(false));
        let old = st.peers.sockets[&fd].token;
        watcher.remove(&mut st.peers, fd);
        assert_eq!(watcher.gone(&mut st.peers, fd, &first), Some(false));
        st.peers.disconnected(old);
        let second = Arc::new(Condvar::new());
        assert_eq!(watcher.gone(&mut st.peers, fd, &second), Some(false));
        // The worker cannot deliver the hangup until the waiter has unlocked.
        drop(peer);
        let (mut st, _) =
            second.wait_timeout_while(st, Duration::from_secs(2), |s| !s.peers.sockets[&fd].gone).unwrap();
        assert_eq!(watcher.gone(&mut st.peers, fd, &second), Some(true));
        watcher.remove(&mut st.peers, fd);
        assert!(st.peers.sockets.is_empty());
    }

    #[test]
    fn watcher_failure_preserves_a_live_peer_and_the_guest_deadline() {
        let host = Host::new(HostConfig::default(), |_| {});
        let (socket, _peer) = UnixStream::pair().unwrap();
        let mut st = host.lock.lock().unwrap();
        st.peers.fail();
        let mut wait = PeerWait::new(socket.as_raw_fd(), &host.events_changed, Some(Instant::now()));
        let (_guard, disconnected) = wait.wait(&host, st);
        assert!(!disconnected);
        assert!(wait.fallback.is_some());
    }
}
