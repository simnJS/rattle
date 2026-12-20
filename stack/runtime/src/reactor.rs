//! The reactor: one wait for the next timer, a ready socket or a wake from
//! another thread.
//!
//! Owns: the sockets tasks wait on, the wake pipe and the `poll(2)` call,
//! the crate's only `unsafe`. Never absorbs: reading or writing, which
//! stays in `net`, or which task runs next, which stays in `executor`.
//! Without Unix there are no sockets to wait on: the wait sleeps on the
//! thread until a timer is due or a waker unparks it.

use std::task::Waker;
use std::time::Duration;

/// What a socket is waited on for.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Interest {
    Read,
    Write,
}

#[cfg(unix)]
mod sys {
    use std::io::{self, Read, Write};
    use std::os::fd::{AsRawFd, RawFd};
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub(crate) const POLLIN: i16 = 0x1;
    pub(crate) const POLLOUT: i16 = 0x4;

    /// `struct pollfd`, the same on Linux and macOS.
    #[repr(C)]
    pub(crate) struct PollFd {
        pub(crate) fd: i32,
        pub(crate) events: i16,
        pub(crate) revents: i16,
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    type Count = std::os::raw::c_ulong;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    type Count = std::os::raw::c_uint;

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, count: Count, timeout_ms: i32) -> i32;
    }

    /// Waits until one of `fds` is ready or `timeout_ms` passes (-1: no
    /// limit). An interrupted wait returns as if it timed out.
    pub(crate) fn wait(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<()> {
        let count = Count::try_from(fds.len()).map_err(|_| io::Error::other("too many sockets"))?;
        // SAFETY: `fds` is a live, exclusively borrowed slice of `count`
        // `#[repr(C)]` pollfd records, which poll(2) reads and whose
        // `revents` it writes, and nothing else; it keeps no pointer.
        let result = unsafe { poll(fds.as_mut_ptr(), count, timeout_ms) };
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        Ok(())
    }

    /// A pipe a waker on any thread writes a byte to, so a waiting poll(2)
    /// returns. Only while the runtime waits, so most wakes write nothing.
    pub(crate) struct Notify {
        read: UnixStream,
        write: UnixStream,
        waiting: AtomicBool,
    }

    impl Notify {
        pub(crate) fn new() -> io::Result<Notify> {
            let (read, write) = UnixStream::pair()?;
            read.set_nonblocking(true)?;
            write.set_nonblocking(true)?;
            Ok(Notify { read, write, waiting: AtomicBool::new(false) })
        }

        pub(crate) fn wake(&self) {
            if self.waiting.swap(false, Ordering::SeqCst) {
                // A full pipe already holds a wake.
                let _ = (&self.write).write(&[1]);
            }
        }

        pub(crate) fn fd(&self) -> RawFd {
            self.read.as_raw_fd()
        }

        /// Called before the executor last looks at its ready queue: a
        /// waker that pushes after that look sees `waiting` and writes.
        pub(crate) fn start_waiting(&self) {
            self.waiting.store(true, Ordering::SeqCst);
        }

        pub(crate) fn stop_waiting(&self) {
            self.waiting.store(false, Ordering::SeqCst);
            let mut buffer = [0; 64];
            while matches!((&self.read).read(&mut buffer), Ok(n) if n > 0) {}
        }
    }
}

#[cfg(unix)]
pub(crate) use sys::Notify;

#[cfg(not(unix))]
pub(crate) struct Notify {
    thread: std::thread::Thread,
}

#[cfg(not(unix))]
impl Notify {
    pub(crate) fn new() -> std::io::Result<Notify> {
        Ok(Notify { thread: std::thread::current() })
    }

    pub(crate) fn wake(&self) {
        self.thread.unpark();
    }

    /// A park token already keeps a wake that comes before the wait.
    pub(crate) fn start_waiting(&self) {}
}

#[derive(Default)]
pub(crate) struct Reactor {
    /// One-shot: each is woken once, at the first wait it is ready in.
    #[cfg(unix)]
    waiting: Vec<(u64, std::os::fd::RawFd, Interest, Waker)>,
    #[cfg(unix)]
    next_key: u64,
}

impl Reactor {
    /// Wakes `waker` once `fd` is ready for `interest`. The key forgets it.
    #[cfg(unix)]
    pub(crate) fn register(&mut self, fd: std::os::fd::RawFd, interest: Interest, waker: Waker) -> u64 {
        let key = self.next_key;
        self.next_key += 1;
        self.waiting.push((key, fd, interest, waker));
        key
    }

    #[cfg(unix)]
    pub(crate) fn forget(&mut self, key: u64) {
        self.waiting.retain(|entry| entry.0 != key);
    }

    /// Sockets waited on, for tests.
    #[cfg(unix)]
    pub(crate) fn len(&self) -> usize {
        self.waiting.len()
    }

    pub(crate) fn clear(&mut self) {
        #[cfg(unix)]
        self.waiting.clear();
    }

    /// Waits up to `timeout` (`None`: until something happens) and returns
    /// the wakers of the sockets that became ready. A waker from another
    /// thread ends the wait through `notify`.
    #[cfg(unix)]
    pub(crate) fn wait(&mut self, timeout: Option<Duration>, notify: &Notify) -> Vec<Waker> {
        use sys::{PollFd, POLLIN, POLLOUT};
        let mut fds: Vec<PollFd> = Vec::with_capacity(self.waiting.len() + 1);
        fds.push(PollFd { fd: notify.fd(), events: POLLIN, revents: 0 });
        for &(_, fd, interest, _) in &self.waiting {
            let events = if interest == Interest::Read { POLLIN } else { POLLOUT };
            fds.push(PollFd { fd, events, revents: 0 });
        }
        let timeout_ms = milliseconds(timeout);
        // A failed poll(2) wakes every socket: each retries and sees why.
        let failed = sys::wait(&mut fds, timeout_ms).is_err();
        notify.stop_waiting();
        let mut woken = Vec::new();
        let mut index = 0;
        self.waiting.retain_mut(|entry| {
            index += 1;
            // Any of POLLERR, POLLHUP and POLLNVAL counts as ready too.
            if failed || fds[index].revents != 0 {
                woken.push(entry.3.clone());
                false
            } else {
                true
            }
        });
        woken
    }

    #[cfg(not(unix))]
    pub(crate) fn wait(&mut self, timeout: Option<Duration>, _notify: &Notify) -> Vec<Waker> {
        match timeout {
            Some(timeout) if timeout.is_zero() => {}
            Some(timeout) => std::thread::park_timeout(timeout),
            None => std::thread::park(),
        }
        Vec::new()
    }
}

/// A poll(2) timeout: rounded up, so a timer is never woken early and
/// waited on again in a busy loop.
#[cfg(unix)]
fn milliseconds(timeout: Option<Duration>) -> i32 {
    match timeout {
        None => -1,
        Some(timeout) => {
            let ms = timeout.as_nanos().div_ceil(1_000_000);
            i32::try_from(ms).unwrap_or(i32::MAX)
        }
    }
}
