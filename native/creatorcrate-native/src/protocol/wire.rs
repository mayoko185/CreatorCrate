//! The physical ends of a protocol session: where frames are read from and
//! written to, and how a wait for either is interrupted.
//!
//! Any `Read` and any `Write + Send` serve as ends that never wait for
//! readiness (in-memory streams, the qualification adapters). The worker's
//! own stdin and stdout ([`Stdin`], [`Stdout`], Linux) wait for readiness
//! with `poll` together with an `eventfd` ([`Wake`]), so a wait for input or
//! for room in the output pipe ends at the retirement deadline, or when the
//! session is told to end, instead of blocking in a read or write that only
//! the peer could end. stdout is made non-blocking for the session and its
//! flags are restored afterwards; stdin is read only once `poll` reports it
//! readable, so its own flags are never changed.
//!
//! The worker's stderr ([`Diagnostics`], Linux) is the session's advisory
//! diagnostic stream: non-blocking from before a protocol invocation's first
//! diagnostic until after its retirement's last, so a full or unread stderr
//! never holds up a request, a communication thread, the retirement or the
//! process's exit. What it cannot take at once is dropped and counted.

use std::io::{self, ErrorKind, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// How a wait for readiness ended.
pub enum Step {
    Done(usize),
    /// The session's [`Wake`] was signalled: re-evaluate.
    Woken,
    /// The deadline passed first.
    TimedOut,
}

pub trait Input {
    /// Reads at least one byte into `buf`, or 0 at end of input, waiting no
    /// later than `until` and no longer than until `wake` is signalled.
    fn read_some(&mut self, buf: &mut [u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step>;

    /// Whether waits of this end are interruptible ([`Wake::new`]).
    fn waits(&self) -> bool {
        false
    }
}

pub trait Output: Send {
    /// Writes at least one byte of `buf`, waiting as [`Input::read_some`].
    fn write_some(&mut self, buf: &[u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step>;

    /// One write of `buf` that never waits for room: `Ok(None)` when the
    /// output can take nothing now. The transport makes this attempt while
    /// holding its state, so it must not block; it is used only on ends
    /// that wait ([`Output::waits`]), whose output is non-blocking.
    fn write_now(&mut self, buf: &[u8]) -> io::Result<Option<usize>>;

    /// Waits until the output may take bytes, as [`Output::write_some`]
    /// waits, without writing any.
    fn writable(&mut self, until: Option<Instant>, wake: &Wake) -> io::Result<Step>;

    /// Called once each complete frame is written.
    fn frame_written(&mut self) -> io::Result<()>;

    fn waits(&self) -> bool {
        false
    }
}

impl<R: Read> Input for R {
    fn read_some(&mut self, buf: &mut [u8], _: Option<Instant>, _: &Wake) -> io::Result<Step> {
        loop {
            match self.read(buf) {
                Ok(n) => return Ok(Step::Done(n)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

impl<W: Write + Send> Output for W {
    fn write_some(&mut self, buf: &[u8], _: Option<Instant>, _: &Wake) -> io::Result<Step> {
        loop {
            match self.write(buf) {
                Ok(0) => return Err(io::Error::from(ErrorKind::WriteZero)),
                Ok(n) => return Ok(Step::Done(n)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }

    fn write_now(&mut self, buf: &[u8]) -> io::Result<Option<usize>> {
        loop {
            match self.write(buf) {
                Ok(0) => return Err(io::Error::from(ErrorKind::WriteZero)),
                Ok(n) => return Ok(Some(n)),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => return Ok(None),
                Err(e) => return Err(e),
            }
        }
    }

    fn writable(&mut self, _: Option<Instant>, _: &Wake) -> io::Result<Step> {
        Ok(Step::Done(0))
    }

    fn frame_written(&mut self) -> io::Result<()> {
        self.flush()
    }
}

/// Interrupts one end's wait: `nudge` makes it re-evaluate its deadline and
/// the session's state; `stop` additionally marks the session ending.
pub struct Wake {
    stop: AtomicBool,
    #[cfg(target_os = "linux")]
    event: Option<std::os::fd::OwnedFd>,
}

impl Wake {
    /// With `event`, waits of an interruptible end can be woken.
    pub fn new(event: bool) -> io::Result<Wake> {
        #[cfg(target_os = "linux")]
        {
            use rustix::event::{EventfdFlags, eventfd};
            let event = if event {
                Some(eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?)
            } else {
                None
            };
            Ok(Wake {
                stop: AtomicBool::new(false),
                event,
            })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = event;
            Ok(Wake {
                stop: AtomicBool::new(false),
            })
        }
    }

    pub fn nudge(&self) {
        #[cfg(target_os = "linux")]
        if let Some(event) = &self.event {
            // A full counter already wakes the waiter.
            let _ = rustix::io::write(event, &1u64.to_ne_bytes());
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.nudge();
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    #[cfg(target_os = "linux")]
    fn drain(&self) {
        if let Some(event) = &self.event {
            let mut counter = [0u8; 8];
            let _ = rustix::io::read(event, &mut counter);
        }
    }
}

#[cfg(target_os = "linux")]
mod stdio {
    use std::io;
    use std::os::fd::{AsFd, BorrowedFd};
    use std::time::Instant;

    use rustix::event::{PollFd, PollFlags, Timespec, poll};
    use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
    use rustix::io::Errno;

    use super::{Input, Output, Step, Wake};

    /// Waits until `fd` is ready for `events`, `until` passes or `wake` is
    /// signalled.
    fn ready(fd: BorrowedFd<'_>, events: PollFlags, until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
        ready_or_watched(fd, None, events, until, wake).map(|(step, _)| step)
    }

    /// [`ready`], also ending once `watched` is readable; reports whether it
    /// was.
    fn ready_or_watched(
        fd: BorrowedFd<'_>,
        watched: Option<BorrowedFd<'_>>,
        events: PollFlags,
        until: Option<Instant>,
        wake: &Wake,
    ) -> io::Result<(Step, bool)> {
        loop {
            if wake.stopped() {
                return Ok((Step::Woken, false));
            }
            let timeout = match until {
                None => None,
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Ok((Step::TimedOut, false));
                    }
                    Some(Timespec {
                        tv_sec: i64::try_from(left.as_secs()).unwrap_or(i64::MAX),
                        tv_nsec: i64::from(left.subsec_nanos()),
                    })
                }
            };
            let mut fds = [
                PollFd::from_borrowed_fd(fd, events),
                PollFd::from_borrowed_fd(fd, PollFlags::empty()),
                PollFd::from_borrowed_fd(fd, PollFlags::empty()),
            ];
            let mut count = 1;
            let event = wake.event.as_ref().map(|event| {
                fds[count] = PollFd::new(event, PollFlags::IN);
                count += 1;
                count - 1
            });
            let watching = watched.map(|watched| {
                fds[count] = PollFd::from_borrowed_fd(watched, PollFlags::IN);
                count += 1;
                count - 1
            });
            match poll(&mut fds[..count], timeout.as_ref()) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            }
            if let Some(at) = event
                && !fds[at].revents().is_empty()
            {
                wake.drain();
                return Ok((Step::Woken, false));
            }
            let fired = watching.is_some_and(|at| !fds[at].revents().is_empty());
            // Readiness, hang-up and errors all end the wait: the call that
            // follows reports which.
            if fired || !fds[0].revents().is_empty() {
                return Ok((Step::Done(0), fired));
            }
        }
    }

    /// The input end of the launched frontend's channel
    /// (`installation_ownership::frontend`), which also ends once the
    /// frontend process has exited (`watched`, its pidfd, is readable) even
    /// while a descendant still holds the frontend's end of the channel.
    /// What the channel already holds is still read first, so the input must
    /// be non-blocking (its output end, [`FdOutput`], makes the shared
    /// description so).
    pub struct WatchedInput<F: AsFd, G: AsFd> {
        pub input: F,
        pub watched: G,
    }

    impl<F: AsFd, G: AsFd> Input for WatchedInput<F, G> {
        fn read_some(&mut self, buf: &mut [u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
            loop {
                let exited = match ready_or_watched(self.input.as_fd(), Some(self.watched.as_fd()), PollFlags::IN, until, wake)? {
                    (Step::Done(_), exited) => exited,
                    (other, _) => return Ok(other),
                };
                match rustix::io::read(self.input.as_fd(), &mut *buf) {
                    Ok(n) => return Ok(Step::Done(n)),
                    Err(Errno::INTR) => {}
                    // Nothing left of what the exited frontend sent: its end.
                    Err(Errno::AGAIN) if exited => return Ok(Step::Done(0)),
                    Err(Errno::AGAIN) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }

        fn waits(&self) -> bool {
            true
        }
    }

    /// A readable descriptor: the worker's stdin ([`Stdin`]) or, in tests, a
    /// pipe.
    pub struct FdInput<F: AsFd>(pub F);

    pub type Stdin = FdInput<io::Stdin>;

    impl Stdin {
        pub fn new() -> Stdin {
            FdInput(io::stdin())
        }
    }

    impl<F: AsFd> Input for FdInput<F> {
        fn read_some(&mut self, buf: &mut [u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
            loop {
                match ready(self.0.as_fd(), PollFlags::IN, until, wake)? {
                    Step::Done(_) => {}
                    other => return Ok(other),
                }
                match rustix::io::read(self.0.as_fd(), &mut *buf) {
                    Ok(n) => return Ok(Step::Done(n)),
                    Err(Errno::INTR | Errno::AGAIN) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }

        fn waits(&self) -> bool {
            true
        }
    }

    /// A writable descriptor, non-blocking for the session and restored
    /// afterwards: the worker's stdout ([`Stdout`]) or, in tests, a pipe.
    /// Frames are written to the descriptor directly: nothing else writes
    /// to stdout, so its standard buffer stays empty.
    pub struct FdOutput<F: AsFd + Send> {
        out: F,
        restore: Option<OFlags>,
    }

    pub type Stdout = FdOutput<io::Stdout>;

    impl Stdout {
        pub fn new() -> io::Result<Stdout> {
            FdOutput::over(io::stdout())
        }
    }

    impl<F: AsFd + Send> FdOutput<F> {
        pub fn over(out: F) -> io::Result<FdOutput<F>> {
            let flags = fcntl_getfl(out.as_fd())?;
            let restore = if flags.contains(OFlags::NONBLOCK) {
                None
            } else {
                fcntl_setfl(out.as_fd(), flags | OFlags::NONBLOCK)?;
                Some(flags)
            };
            Ok(FdOutput { out, restore })
        }
    }

    impl<F: AsFd + Send> Drop for FdOutput<F> {
        fn drop(&mut self) {
            if let Some(flags) = self.restore {
                let _ = fcntl_setfl(self.out.as_fd(), flags);
            }
        }
    }

    impl<F: AsFd + Send> Output for FdOutput<F> {
        fn write_some(&mut self, buf: &[u8], until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
            loop {
                match rustix::io::write(self.out.as_fd(), buf) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => return Ok(Step::Done(n)),
                    Err(Errno::INTR) => continue,
                    Err(Errno::AGAIN) => {}
                    Err(e) => return Err(e.into()),
                }
                match ready(self.out.as_fd(), PollFlags::OUT, until, wake)? {
                    Step::Done(_) => {}
                    other => return Ok(other),
                }
            }
        }

        fn write_now(&mut self, buf: &[u8]) -> io::Result<Option<usize>> {
            loop {
                match rustix::io::write(self.out.as_fd(), buf) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => return Ok(Some(n)),
                    // Interrupted before anything was written; a
                    // non-blocking write never waits, so this ends.
                    Err(Errno::INTR) => {}
                    Err(Errno::AGAIN) => return Ok(None),
                    Err(e) => return Err(e.into()),
                }
            }
        }

        fn writable(&mut self, until: Option<Instant>, wake: &Wake) -> io::Result<Step> {
            ready(self.out.as_fd(), PollFlags::OUT, until, wake)
        }

        fn frame_written(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn waits(&self) -> bool {
            true
        }
    }

    /// The longest diagnostic line written with one `write`: `PIPE_BUF` on
    /// Linux, the most a pipe takes whole or not at all, so such a line is
    /// never torn or interleaved with another writer's.
    const LINE_BYTES: usize = 4096;

    /// A protocol invocation's diagnostic stream: the worker's stderr or, in
    /// tests, a pipe, made non-blocking for the invocation's whole lifetime,
    /// its retirement included, and its flags restored when dropped.
    /// Diagnostics are advisory: a line the destination cannot take at once
    /// is dropped and counted ([`Drop`] reports the count, once, as any other
    /// line), never waited for, retried or queued, so no thread writing one
    /// waits for the reader of stderr. Authoritative information (replies,
    /// exit status, durable records) never passes through it. The flag is the
    /// open file description's, so every other writer of stderr in the
    /// process (job, read and write-owner threads) does not wait either;
    /// those write it unbuffered and ignore its errors.
    pub struct Diagnostics<F: AsFd> {
        out: F,
        name: &'static str,
        restore: Option<OFlags>,
        /// The descriptor could not be made non-blocking: nothing is written
        /// to it, since a write might wait.
        refused: bool,
        dropped: u64,
    }

    impl<F: AsFd> Diagnostics<F> {
        /// `name` prefixes the report of dropped lines.
        pub fn over(out: F, name: &'static str) -> Diagnostics<F> {
            let (restore, refused) = match fcntl_getfl(out.as_fd()) {
                Ok(flags) if flags.contains(OFlags::NONBLOCK) => (None, false),
                Ok(flags) => match fcntl_setfl(out.as_fd(), flags | OFlags::NONBLOCK) {
                    Ok(()) => (Some(flags), false),
                    Err(_) => (None, true),
                },
                Err(_) => (None, true),
            };
            Diagnostics {
                out,
                name,
                restore,
                refused,
                dropped: 0,
            }
        }
    }

    impl<F: AsFd> io::Write for Diagnostics<F> {
        /// One non-blocking `write`: `WouldBlock` once the destination is
        /// full, a broken pipe once it is gone.
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.refused {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            loop {
                match rustix::io::write(self.out.as_fd(), buf) {
                    Ok(n) => return Ok(n),
                    // Interrupted before anything was written; a
                    // non-blocking write never waits, so this ends.
                    Err(Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }

        /// Formats one diagnostic into a [`LINE_BYTES`] buffer on the
        /// caller's stack and writes it with one call per buffer, so a line
        /// of up to that length reaches a pipe whole or not at all. At the
        /// first write the destination does not take, the rest of the line
        /// is dropped and counted.
        fn write_fmt(&mut self, args: std::fmt::Arguments<'_>) -> io::Result<()> {
            let mut line = Line {
                to: &mut *self,
                buf: [0; LINE_BYTES],
                len: 0,
                error: None,
            };
            let formatted = std::fmt::write(&mut line, args);
            if line.error.is_none() {
                line.send();
            }
            match (line.error.take(), formatted) {
                (Some(error), _) => {
                    self.dropped += 1;
                    Err(error)
                }
                (None, Err(_)) => Err(io::Error::other("a diagnostic could not be formatted")),
                (None, Ok(())) => Ok(()),
            }
        }
    }

    impl<F: AsFd> Drop for Diagnostics<F> {
        fn drop(&mut self) {
            if self.dropped > 0 {
                let (name, dropped) = (self.name, self.dropped);
                let _ = io::Write::write_fmt(
                    self,
                    format_args!("{name}: {dropped} diagnostic line(s) not written: stderr took no more\n"),
                );
            }
            if let Some(flags) = self.restore {
                let _ = fcntl_setfl(self.out.as_fd(), flags);
            }
        }
    }

    /// One diagnostic line being formatted ([`Diagnostics::write_fmt`]).
    struct Line<'d, F: AsFd> {
        to: &'d mut Diagnostics<F>,
        buf: [u8; LINE_BYTES],
        len: usize,
        error: Option<io::Error>,
    }

    impl<F: AsFd> Line<'_, F> {
        /// Writes what is buffered; each `write` either progresses or ends
        /// the line.
        fn send(&mut self) {
            let mut sent = 0;
            while sent < self.len {
                match io::Write::write(self.to, &self.buf[sent..self.len]) {
                    Ok(0) => {
                        self.error = Some(io::ErrorKind::WriteZero.into());
                        break;
                    }
                    Ok(n) => sent += n,
                    Err(error) => {
                        self.error = Some(error);
                        break;
                    }
                }
            }
            self.len = 0;
        }
    }

    impl<F: AsFd> std::fmt::Write for Line<'_, F> {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            let mut bytes = text.as_bytes();
            while !bytes.is_empty() {
                if self.error.is_some() {
                    return Err(std::fmt::Error);
                }
                if self.len == LINE_BYTES {
                    self.send();
                    continue;
                }
                let n = (LINE_BYTES - self.len).min(bytes.len());
                self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
                self.len += n;
                bytes = &bytes[n..];
            }
            Ok(())
        }
    }
}

#[cfg(target_os = "linux")]
pub use stdio::{Diagnostics, FdOutput, Stdin, Stdout, WatchedInput};
#[cfg(all(test, target_os = "linux"))]
pub use stdio::FdInput;
