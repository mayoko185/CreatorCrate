//! The process launch boundary of credential computation (NAA-WP3-C1-D02,
//! C1-G3-D01, C1-G3-R01): one-shot child processes of the native
//! executable, in custody from the moment they exist until they are reaped.
//!
//! **Creation.** Everything the child needs is prepared before the process
//! exists: the program path and arguments as C strings and their pointer
//! arrays, an empty environment, the two pipes (close-on-exec, the parent's
//! ends already nonblocking), `/dev/null` and the parent's process
//! identifier. All signals are blocked on
//! the launching thread around `fork`, so no handler of the parent runs in
//! the child. Between `fork` and `execve` the child makes only
//! async-signal-safe system calls on that prepared material (no allocation,
//! locking, formatting or logging, which may deadlock on state another
//! thread of the parent held at `fork`): it resets every signal disposition,
//! requests `SIGKILL` on the death of the launching thread, confirms that its
//! parent is still the launching process (a parent that died before the
//! request would never signal it), installs exactly the allowlisted
//! descriptors (0: request, 1 and 2: `/dev/null`, 3: response), closes every
//! other descriptor (`close_range`, or, where the kernel or its seccomp
//! profile refuses that call, each descriptor `/proc/self/fd` lists, until a
//! complete listing confirms that none remains), clears its signal mask and
//! executes. A child that cannot confirm the removal never computes. Any
//! failure there ends it with a distinct status ([`EXIT_SETUP`] and the
//! following values).
//!
//! **Custody.** `fork` returns the child's process identifier to the parent
//! before the child has executed anything: nothing fallible remains between
//! that return and the [`Child`] that holds it, so custody is never lost and
//! does not depend on the child reaching `execve`. The identifier names the
//! child until the parent reaps it (an unreaped child, running or a zombie,
//! keeps its identifier), and only [`Child::try_reap`] reaps it, with
//! `wait4` on that identifier alone and never blocking; so signaling by
//! identifier is reliable for exactly as long as the child is in custody.
//! The death signal is tied to the launching thread: launching happens on the
//! thread of the authentication authority, which outlives its children.
//!
//! **Settlement.** A child is settled only when it has been reaped: a sent
//! signal, a closed pipe or a missing response proves nothing about its
//! exit. A [`Child`] dropped unreaped is killed and, if it cannot be reaped
//! at once, left as a zombie whose identifier no other process can take;
//! that is a residual, never a settlement: the authority keeps its children
//! until each is reaped.

use std::ffi::{CString, OsStr, c_char};
use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;
use std::time::Duration;

/// The child's request descriptor.
pub(crate) const REQUEST_FD: RawFd = 0;
/// The child's response descriptor.
pub(crate) const RESPONSE_FD: RawFd = 3;
/// The first descriptor the child closes.
const FIRST_CLOSED: RawFd = 4;

/// Resetting signal dispositions failed.
pub(crate) const EXIT_SETUP: i32 = 121;
/// The death signal could not be requested, or the launching process was no
/// longer the parent.
pub(crate) const EXIT_PARENT: i32 = 122;
/// The descriptor allowlist could not be installed.
pub(crate) const EXIT_DESCRIPTORS: i32 = 123;
/// `execve` failed.
pub(crate) const EXIT_EXEC: i32 = 124;

/// The program a computation runs, prepared once: path and arguments that
/// contain no NUL byte.
pub(crate) struct Program {
    path: CString,
    args: Vec<CString>,
}

impl Program {
    /// `path` run with `args` (its own name first). `None` if either holds a
    /// NUL byte.
    pub(crate) fn new(path: &Path, args: &[&OsStr]) -> Option<Program> {
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let args = args.iter().map(|arg| CString::new(arg.as_bytes()).ok()).collect::<Option<Vec<_>>>()?;
        Some(Program { path, args })
    }
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program").field("arguments", &self.args.len()).finish_non_exhaustive()
    }
}

/// How a reaped child ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Code(i32),
    Signal(i32),
}

/// A reaped child: its end and its resource usage as `wait4` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Reaped {
    pub(crate) exit: Exit,
    /// The child's peak resident set, in KiB (`ru_maxrss`).
    pub(crate) max_rss_kib: i64,
}

/// Why no child was created. Nothing is in custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchError {
    /// Preparing pipes, `/dev/null` or limits failed (`errno`).
    Prepare(i32),
    /// `fork` failed (`errno`).
    Fork(i32),
}

/// What a nonblocking read found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Received {
    /// Bytes were appended.
    Data,
    /// Nothing available now.
    Pending,
    /// The child closed its response descriptor (or exited).
    End,
    /// More arrived than the response may hold.
    Overflow,
}

/// One child process in custody.
pub(crate) struct Child {
    pid: libc::pid_t,
    request: Option<File>,
    response: Option<File>,
    reaped: Option<Reaped>,
    signaled: bool,
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// A close-on-exec pipe: (read end, write end).
fn pipe() -> Result<(OwnedFd, OwnedFd), i32> {
    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid array of two descriptors for pipe2 to fill.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(errno());
    }
    // SAFETY: pipe2 succeeded, so both are new descriptors owned here alone.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn set_nonblocking(fd: &OwnedFd) -> Result<(), i32> {
    // SAFETY: fcntl on a descriptor this function borrows.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
        return Err(errno());
    }
    Ok(())
}

/// The descriptors the child installs, as the parent holds them.
struct ChildEnds {
    request: RawFd,
    response: RawFd,
    null: RawFd,
}

/// Test variants of the child's setup, exercising paths the test
/// environment does not otherwise reach: the enumerated close fallback
/// where `close_range` is refused ([`close_listed`]), and a launching
/// process that is no longer the parent. Production launches use none.
pub(crate) const FORCE_CLOSE_LOOP: u8 = 1;
pub(crate) const WRONG_PARENT: u8 = 2;

/// Launches `program` as a new child process in custody. Every resource the
/// child needs is prepared first; on any error before `fork`, nothing exists.
pub(crate) fn launch(program: &Program) -> Result<Child, LaunchError> {
    launch_variant(program, 0)
}

/// [`launch`] with test `variant` flags.
#[cfg(test)]
pub(crate) fn launch_with(program: &Program, variant: u8) -> Result<Child, LaunchError> {
    launch_variant(program, variant)
}

fn launch_variant(program: &Program, variant: u8) -> Result<Child, LaunchError> {
    let (request_read, request_write) = pipe().map_err(LaunchError::Prepare)?;
    let (response_read, response_write) = pipe().map_err(LaunchError::Prepare)?;
    // Only the parent's ends are nonblocking: each end of a pipe is its own
    // open file description, so the child's ends stay blocking.
    set_nonblocking(&request_write).map_err(LaunchError::Prepare)?;
    set_nonblocking(&response_read).map_err(LaunchError::Prepare)?;
    // SAFETY: a NUL-terminated literal path; the result is checked.
    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        return Err(LaunchError::Prepare(errno()));
    }
    // SAFETY: open succeeded; the descriptor is owned here alone.
    let null = unsafe { OwnedFd::from_raw_fd(null) };
    let mut argv: Vec<*const c_char> = program.args.iter().map(|arg| arg.as_ptr()).collect();
    argv.push(std::ptr::null());
    let envp: [*const c_char; 1] = [std::ptr::null()];
    let ends = ChildEnds { request: request_read.as_raw_fd(), response: response_write.as_raw_fd(), null: null.as_raw_fd() };
    // SAFETY: getpid has no preconditions.
    let parent = unsafe { libc::getpid() };
    // No process has identifier -1, so the child sees another parent.
    let parent = if variant & WRONG_PARENT != 0 { -1 } else { parent };
    // SAFETY: zeroed sigset_t values are valid storage for the calls below,
    // which initialize them.
    let (mut all, mut empty, mut previous): (libc::sigset_t, libc::sigset_t, libc::sigset_t) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: initializing and applying signal sets this function owns.
    unsafe {
        libc::sigfillset(&mut all);
        libc::sigemptyset(&mut empty);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut previous);
    }
    // SAFETY: the child branch below makes only async-signal-safe calls on
    // memory prepared above and never returns.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: in the new child, before exec; see `exec_child`.
        unsafe { exec_child(program.path.as_ptr(), argv.as_ptr(), envp.as_ptr(), parent, &ends, &empty, variant & FORCE_CLOSE_LOOP != 0) }
    }
    let fork_errno = if pid < 0 { errno() } else { 0 };
    // SAFETY: restoring this thread's own previous mask.
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
    }
    if pid < 0 {
        return Err(LaunchError::Fork(fork_errno));
    }
    // From here the child exists: nothing fallible stands between `fork`
    // and the value that holds it in custody. The child's ends close here.
    drop((request_read, response_write, null));
    Ok(Child {
        pid,
        request: Some(File::from(request_write)),
        response: Some(File::from(response_read)),
        reaped: None,
        signaled: false,
    })
}

/// The child between `fork` and `execve`: async-signal-safe calls only, no
/// allocation, no locks, no formatting; every failure exits at once.
///
/// # Safety
/// Called only in the child of `fork`, with pointers into memory the parent
/// prepared before it and that the child never writes.
unsafe fn exec_child(
    path: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
    parent: libc::pid_t,
    ends: &ChildEnds,
    empty: *const libc::sigset_t,
    force_close_loop: bool,
) -> ! {
    // SAFETY: every call below is async-signal-safe and uses only prepared
    // memory; `_exit` never returns.
    unsafe {
        let mut default: libc::sigaction = std::mem::zeroed();
        default.sa_sigaction = libc::SIG_DFL;
        if libc::sigemptyset(&mut default.sa_mask) != 0 {
            libc::_exit(EXIT_SETUP);
        }
        for signal in 1..65 {
            if signal != libc::SIGKILL && signal != libc::SIGSTOP {
                // Numbers the C library reserves refuse with EINVAL; every
                // valid one is reset.
                libc::sigaction(signal, &default, std::ptr::null_mut());
            }
        }
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
            libc::_exit(EXIT_PARENT);
        }
        if libc::getppid() != parent {
            libc::_exit(EXIT_PARENT);
        }
        // Above every target, so no installation overwrites a source.
        let request = libc::fcntl(ends.request, libc::F_DUPFD, FIRST_CLOSED);
        let response = libc::fcntl(ends.response, libc::F_DUPFD, FIRST_CLOSED);
        let null = libc::fcntl(ends.null, libc::F_DUPFD, FIRST_CLOSED);
        if request < 0 || response < 0 || null < 0 {
            libc::_exit(EXIT_DESCRIPTORS);
        }
        // dup2 clears close-on-exec on each target.
        if libc::dup2(request, REQUEST_FD) < 0
            || libc::dup2(null, 1) < 0
            || libc::dup2(null, 2) < 0
            || libc::dup2(response, RESPONSE_FD) < 0
        {
            libc::_exit(EXIT_DESCRIPTORS);
        }
        let first = FIRST_CLOSED as libc::c_uint;
        if (force_close_loop || libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, 0 as libc::c_uint) != 0)
            && !close_listed()
        {
            // Neither close_range nor a confirmed enumeration: inherited
            // descriptors may remain, so nothing is computed.
            libc::_exit(EXIT_DESCRIPTORS);
        }
        if libc::pthread_sigmask(libc::SIG_SETMASK, empty, std::ptr::null_mut()) != 0 {
            libc::_exit(EXIT_SETUP);
        }
        libc::execve(path, argv, envp);
        libc::_exit(EXIT_EXEC)
    }
}

/// The most enumeration passes [`close_listed`] makes: each pass that is not
/// the confirming one closes at least one descriptor, so only a descriptor
/// that never closes reaches it.
const CLOSE_PASSES: usize = 64;

/// The close fallback where `close_range` is refused: closes every
/// descriptor from [`FIRST_CLOSED`] on that the kernel lists in
/// `/proc/self/fd`, whatever the descriptor limit (one opened above a soft
/// limit lowered since stays open, so no limit bounds the open
/// descriptors), and passes again until a complete listing shows none but
/// the listing's own. True only once such a listing confirms it: Linux
/// releases a descriptor even when `close` reports an error, and the
/// confirming listing, not `close`'s result, establishes the removal.
/// Without procfs, or without confirmation, it is false.
///
/// # Safety
/// Called only in the child between `fork` and `execve`: raw system calls
/// on stack memory only, no allocation.
unsafe fn close_listed() -> bool {
    // SAFETY: async-signal-safe system calls; the buffer is this frame's,
    // and every record is read within the length getdents64 returned.
    unsafe {
        for _ in 0..CLOSE_PASSES {
            let dir = libc::open(c"/proc/self/fd".as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC);
            if dir < 0 {
                return false;
            }
            let mut buffer = [0u64; 512];
            let (mut found, mut complete) = (false, false);
            loop {
                let read = libc::syscall(libc::SYS_getdents64, dir, buffer.as_mut_ptr(), std::mem::size_of_val(&buffer));
                if read < 0 {
                    break;
                }
                if read == 0 {
                    complete = true;
                    break;
                }
                let bytes = buffer.as_ptr().cast::<u8>();
                let mut offset = 0usize;
                // linux_dirent64: d_ino (8), d_off (8), d_reclen (2),
                // d_type (1), then the NUL-terminated name.
                while offset + 19 < read as usize {
                    let length = usize::from(bytes.add(offset + 16).cast::<u16>().read_unaligned());
                    if length <= 19 || offset + length > read as usize {
                        break;
                    }
                    if let Some(fd) = listed_descriptor(bytes.add(offset + 19), length - 19)
                        && fd >= FIRST_CLOSED
                        && fd != dir
                    {
                        found = true;
                        libc::close(fd);
                    }
                    offset += length;
                }
            }
            libc::close(dir);
            if !complete {
                return false;
            }
            if !found {
                return true;
            }
        }
        false
    }
}

/// The descriptor a `/proc/self/fd` entry names: its decimal name, up to its
/// NUL within `length` bytes; `None` for `.` and `..`.
///
/// # Safety
/// `name` must be readable for `length` bytes.
unsafe fn listed_descriptor(name: *const u8, length: usize) -> Option<libc::c_int> {
    let mut fd: libc::c_int = 0;
    let mut digits = 0;
    for index in 0..length {
        // SAFETY: within the record, as the caller guarantees.
        let byte = unsafe { *name.add(index) };
        match byte {
            0 => break,
            b'0'..=b'9' => {
                fd = fd.checked_mul(10)?.checked_add(libc::c_int::from(byte - b'0'))?;
                digits += 1;
            }
            _ => return None,
        }
    }
    (digits > 0).then_some(fd)
}

impl Child {
    pub(crate) fn pid(&self) -> libc::pid_t {
        self.pid
    }

    /// Writes what the request descriptor accepts now: the bytes written,
    /// zero when it accepts nothing yet. An error (a child that closed its
    /// end) is reported, and proves nothing about the child's exit.
    pub(crate) fn write_some(&mut self, data: &[u8]) -> io::Result<usize> {
        let Some(request) = self.request.as_mut() else { return Err(io::ErrorKind::BrokenPipe.into()) };
        loop {
            match request.write(data) {
                Ok(written) => return Ok(written),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(0),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Closes the request descriptor: the child reads its end.
    pub(crate) fn close_request(&mut self) {
        self.request = None;
    }

    /// Appends what the response descriptor holds now to `into`, never past
    /// `limit` bytes in all, through a fixed buffer cleared after use.
    pub(crate) fn read_some(&mut self, into: &mut Vec<u8>, limit: usize) -> io::Result<Received> {
        let Some(response) = self.response.as_mut() else { return Ok(Received::End) };
        let mut buffer = [0u8; 256];
        let received = loop {
            match response.read(&mut buffer) {
                Ok(0) => break Ok(Received::End),
                Ok(read) if into.len() + read > limit => break Ok(Received::Overflow),
                Ok(read) => {
                    into.extend_from_slice(&buffer[..read]);
                    break Ok(Received::Data);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break Ok(Received::Pending),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        zeroize::Zeroize::zeroize(&mut buffer);
        if matches!(received, Ok(Received::End)) {
            self.response = None;
        }
        received
    }

    /// Waits at most `timeout` for either descriptor of the child to become
    /// ready; never blocks beyond it.
    pub(crate) fn wait_ready(&self, timeout: Duration) {
        let mut fds = Vec::with_capacity(2);
        if let Some(request) = &self.request {
            fds.push(libc::pollfd { fd: request.as_raw_fd(), events: libc::POLLOUT, revents: 0 });
        }
        if let Some(response) = &self.response {
            fds.push(libc::pollfd { fd: response.as_raw_fd(), events: libc::POLLIN, revents: 0 });
        }
        let millis = libc::c_int::try_from(timeout.as_millis()).unwrap_or(libc::c_int::MAX);
        if fds.is_empty() {
            std::thread::sleep(timeout);
            return;
        }
        // SAFETY: `fds` is a valid array of pollfd of the given length.
        unsafe {
            libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis);
        }
    }

    /// Sends `SIGKILL`, only while the child is in custody (unreaped). Not
    /// proof of exit: settlement waits for [`Child::try_reap`].
    pub(crate) fn kill(&mut self) {
        if self.reaped.is_none() {
            // SAFETY: the identifier names this unreaped child of ours; an
            // unreaped child (even a zombie) accepts the signal.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
            }
            self.signaled = true;
        }
    }

    pub(crate) fn signaled(&self) -> bool {
        self.signaled
    }

    /// Reaps the child if it has exited, without blocking: `Some` once it is
    /// reaped (then and only then is it settled), `None` while it runs.
    pub(crate) fn try_reap(&mut self) -> io::Result<Option<Reaped>> {
        if let Some(reaped) = self.reaped {
            return Ok(Some(reaped));
        }
        let mut status: libc::c_int = 0;
        // SAFETY: a zeroed rusage is valid storage for wait4 to fill.
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        loop {
            // SAFETY: wait4 on this child's identifier alone, nonblocking,
            // into storage owned here.
            let result = unsafe { libc::wait4(self.pid, &mut status, libc::WNOHANG, &mut usage) };
            if result == 0 {
                return Ok(None);
            }
            if result < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            let exit = if libc::WIFEXITED(status) {
                Exit::Code(libc::WEXITSTATUS(status))
            } else if libc::WIFSIGNALED(status) {
                Exit::Signal(libc::WTERMSIG(status))
            } else {
                // Stopped or continued are not reported without WUNTRACED
                // or WCONTINUED; treat any other report as still running.
                return Ok(None);
            };
            let reaped = Reaped { exit, max_rss_kib: usage.ru_maxrss };
            self.reaped = Some(reaped);
            // The response stays open: what the child wrote before it ended
            // is still read to its end.
            self.request = None;
            return Ok(Some(reaped));
        }
    }

}

impl Drop for Child {
    /// A residual, never a settlement: kills an unreaped child and reaps it
    /// if it has already gone; otherwise it stays a zombie, its identifier
    /// still reserved, until this process ends.
    fn drop(&mut self) {
        if self.reaped.is_none() {
            self.kill();
            let _ = self.try_reap();
        }
    }
}

impl std::fmt::Debug for Child {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Child").field("pid", &self.pid).field("reaped", &self.reaped).finish_non_exhaustive()
    }
}
