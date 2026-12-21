//! The covered frontend process (NAA-R11-02-DEP-01 Option T2,
//! MS-R11-02-R1 and R2): the one process this executable launches with the
//! installation's locked open file description inherited, so that exclusion
//! lasts while the frontend, or any descendant it passes the description
//! to, survives, whatever happens to this process.
//!
//! The locked description is installed as descriptor [`OWNERSHIP_FD`] of the
//! frontend at its `execve`, and nowhere else: the owner's own descriptor
//! stays close-on-exec, no descriptor is handed out, adopted or transferred
//! after launch, and nothing here unlocks. The frontend never needs to use
//! the descriptor; keeping it open is what covers it. A descendant the
//! frontend starts inherits it unless the frontend closes it, which only ever
//! delays release, never ends exclusion early.
//!
//! Launch follows the credential computation's launch boundary
//! (`authentication::launch`): everything is prepared before `fork`, signals
//! are blocked around it, and the child makes only async-signal-safe calls:
//! it resets every disposition, requests `SIGKILL` on the death of the
//! launching thread (the main thread, which lives as long as this process),
//! confirms its parent, becomes the leader of its own process group, installs
//! exactly descriptors 0 (`/dev/null`), 1 and 2 (this process's), the locked
//! description and the protocol channel ([`CHANNEL_FD`]), closes every other
//! descriptor, clears its signal mask and executes the program with the
//! prepared environment.
//!
//! **Custody.** The frontend is held from `fork` until it is reaped: once a
//! child exists, every outcome of the launch hands it over in custody, never
//! reaps or abandons it here. Its exit is observed through a pidfd, which does
//! not reap it; a child whose pidfd cannot be opened is still in custody, its
//! exit unwatchable ([`Frontend::exited`] fails), and its caller ends it as a
//! failed launch. It is reaped only by [`Frontend::observe`], which never
//! waits. Its process group is signalled only while the
//! group can still exist under its number: before the leader is reaped, or
//! while the group is not yet confirmed empty. Members of the group that this
//! process inherits as orphans (it is their reaper as PID 1 of a container)
//! are reaped by group, which never reaps another child of this process.

use std::ffi::{CString, OsStr, OsString, c_char};
use std::io;
use std::os::fd::{AsFd as _, AsRawFd as _, BorrowedFd, FromRawFd as _, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

/// The frontend's descriptor holding the installation's locked description.
pub(crate) const OWNERSHIP_FD: RawFd = 3;
/// The frontend's end of the protocol channel.
pub(crate) const CHANNEL_FD: RawFd = 4;
/// The first descriptor the child closes.
const FIRST_CLOSED: RawFd = 5;

/// Resetting signal dispositions or the mask failed.
pub(crate) const EXIT_SETUP: i32 = 121;
/// The death signal could not be requested, or the launching process was no
/// longer the parent.
pub(crate) const EXIT_PARENT: i32 = 122;
/// The descriptors could not be installed or the rest not closed.
pub(crate) const EXIT_DESCRIPTORS: i32 = 123;
/// `execve` failed.
pub(crate) const EXIT_EXEC: i32 = 124;
/// The process group could not be established.
pub(crate) const EXIT_GROUP: i32 = 125;

/// The frontend program, prepared once: path, arguments (its own name first)
/// and environment, none holding a NUL byte.
pub(crate) struct Program {
    path: CString,
    args: Vec<CString>,
    environment: Vec<CString>,
}

impl Program {
    /// `path` run with `args` and the `environment` pairs. `None` if any
    /// holds a NUL byte, or a name holds `=`.
    pub(crate) fn new(
        path: &Path,
        args: &[&OsStr],
        environment: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Option<Program> {
        let c = |bytes: &[u8]| CString::new(bytes).ok();
        let mut entries = Vec::new();
        for (name, value) in environment {
            if name.is_empty() || name.as_bytes().contains(&b'=') {
                return None;
            }
            let mut entry = name.as_bytes().to_vec();
            entry.push(b'=');
            entry.extend_from_slice(value.as_bytes());
            entries.push(c(&entry)?);
        }
        Some(Program {
            path: c(path.as_os_str().as_bytes())?,
            args: args.iter().map(|arg| c(arg.as_bytes())).collect::<Option<_>>()?,
            environment: entries,
        })
    }
}

impl std::fmt::Debug for Program {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Program").field("arguments", &self.args.len()).finish_non_exhaustive()
    }
}

/// How the frontend's leader ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Code(i32),
    Signal(i32),
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Exit::Code(code) => write!(f, "exit status {code}"),
            Exit::Signal(signal) => write!(f, "signal {signal}"),
        }
    }
}

/// Why no frontend was launched: no child was created, so nothing is in
/// custody.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchError {
    /// Preparing `/dev/null` failed (`errno`).
    Prepare(i32),
    /// `fork` failed (`errno`).
    Fork(i32),
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchError::Prepare(errno) => write!(f, "preparing the launch failed (errno {errno})"),
            LaunchError::Fork(errno) => write!(f, "fork failed (errno {errno})"),
        }
    }
}

/// What [`Frontend::observe`] established.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Observed {
    /// The leader's end, once it has been reaped.
    pub(crate) exit: Option<Exit>,
    /// No process of the frontend's group remains: the leader is reaped and
    /// a signal to the group finds no member.
    pub(crate) group_ended: bool,
}

/// The launched frontend in custody.
pub(crate) struct Frontend {
    pid: libc::pid_t,
    /// Readable once the leader has exited; `Err` holds why its pidfd could
    /// not be opened (`errno`).
    pidfd: Result<OwnedFd, i32>,
    exit: Option<Exit>,
    group_ended: bool,
}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

/// The descriptors the child installs, as the parent holds them.
struct ChildEnds {
    ownership: RawFd,
    channel: RawFd,
    null: RawFd,
}

/// Launches `program` with `ownership` (the installation's locked
/// description) and `channel` installed. The caller keeps both; the child's
/// copies are its own.
pub(super) fn launch(program: &Program, ownership: BorrowedFd<'_>, channel: BorrowedFd<'_>) -> Result<Frontend, LaunchError> {
    // SAFETY: a NUL-terminated literal path; the result is checked.
    let null = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
    if null < 0 {
        return Err(LaunchError::Prepare(errno()));
    }
    // SAFETY: open succeeded; the descriptor is owned here alone.
    let null = unsafe { OwnedFd::from_raw_fd(null) };
    let mut argv: Vec<*const c_char> = program.args.iter().map(|arg| arg.as_ptr()).collect();
    argv.push(std::ptr::null());
    let mut envp: Vec<*const c_char> = program.environment.iter().map(|entry| entry.as_ptr()).collect();
    envp.push(std::ptr::null());
    let ends = ChildEnds { ownership: ownership.as_raw_fd(), channel: channel.as_raw_fd(), null: null.as_raw_fd() };
    // SAFETY: getpid has no preconditions.
    let parent = unsafe { libc::getpid() };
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
    // SAFETY: the child branch makes only async-signal-safe calls on memory
    // prepared above and never returns.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: in the new child, before exec; see `exec_child`.
        unsafe { exec_child(program.path.as_ptr(), argv.as_ptr(), envp.as_ptr(), parent, &ends, &empty) }
    }
    let fork_errno = if pid < 0 { errno() } else { 0 };
    // SAFETY: restoring this thread's own previous mask.
    unsafe {
        libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
    }
    if pid < 0 {
        return Err(LaunchError::Fork(fork_errno));
    }
    drop(null);
    // The child makes itself its group's leader too; whichever runs first
    // establishes it, so the group exists before anything signals it. A
    // child that has already executed refuses (EACCES), having done so.
    // SAFETY: setpgid on the child just created.
    unsafe {
        libc::setpgid(pid, pid);
    }
    // A child exists from here on, so it is handed over in custody whatever
    // follows: reaping it here would need a wait no deadline bounds, and
    // killing only its leader could leave members of its group holding the
    // locked description unconfirmed.
    // SAFETY: pidfd_open on the unreaped child; the result is checked.
    let opened = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    let pidfd = if opened < 0 {
        Err(errno())
    } else {
        // SAFETY: pidfd_open returned a new descriptor owned here alone; it
        // is close-on-exec by definition.
        Ok(unsafe { OwnedFd::from_raw_fd(opened as RawFd) })
    };
    Ok(Frontend { pid, pidfd, exit: None, group_ended: false })
}

/// The child between `fork` and `execve`: async-signal-safe calls only;
/// every failure exits at once with its status.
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
                libc::sigaction(signal, &default, std::ptr::null_mut());
            }
        }
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 || libc::getppid() != parent {
            libc::_exit(EXIT_PARENT);
        }
        if libc::setpgid(0, 0) != 0 {
            libc::_exit(EXIT_GROUP);
        }
        // Above every target, so no installation overwrites a source.
        let ownership = libc::fcntl(ends.ownership, libc::F_DUPFD, FIRST_CLOSED);
        let channel = libc::fcntl(ends.channel, libc::F_DUPFD, FIRST_CLOSED);
        let null = libc::fcntl(ends.null, libc::F_DUPFD, FIRST_CLOSED);
        if ownership < 0 || channel < 0 || null < 0 {
            libc::_exit(EXIT_DESCRIPTORS);
        }
        // dup2 clears close-on-exec on each target; 1 and 2 stay this
        // process's own.
        if libc::dup2(null, 0) < 0 || libc::dup2(ownership, OWNERSHIP_FD) < 0 || libc::dup2(channel, CHANNEL_FD) < 0 {
            libc::_exit(EXIT_DESCRIPTORS);
        }
        if libc::syscall(libc::SYS_close_range, FIRST_CLOSED as libc::c_uint, libc::c_uint::MAX, 0 as libc::c_uint) != 0 {
            // Without close_range the remaining descriptors are this
            // process's close-on-exec ones; any other would be inherited, so
            // nothing is executed.
            libc::_exit(EXIT_DESCRIPTORS);
        }
        if libc::pthread_sigmask(libc::SIG_SETMASK, empty, std::ptr::null_mut()) != 0 {
            libc::_exit(EXIT_SETUP);
        }
        libc::execve(path, argv, envp);
        libc::_exit(EXIT_EXEC)
    }
}

impl Frontend {
    /// The leader's process ID, which is also its process group's.
    pub(crate) fn group(&self) -> libc::pid_t {
        self.pid
    }

    /// Readable once the leader has exited (reaped or not); fails when the
    /// leader's pidfd could not be opened at launch.
    pub(crate) fn exited(&self) -> io::Result<BorrowedFd<'_>> {
        match &self.pidfd {
            Ok(pidfd) => Ok(pidfd.as_fd()),
            Err(errno) => Err(io::Error::from_raw_os_error(*errno)),
        }
    }

    /// A launch whose exit cannot be watched, as when `pidfd_open` fails: the
    /// child is in custody without its pidfd.
    #[cfg(test)]
    pub(crate) fn lose_watch(&mut self) {
        self.pidfd = Err(libc::EMFILE);
    }

    /// Reaps the leader once it has exited, then every member of its group
    /// that is this process's child, and establishes whether the group has
    /// ended. Never waits.
    pub(crate) fn observe(&mut self) -> Observed {
        if self.exit.is_none() {
            let mut status = 0;
            // SAFETY: wait4 on the identifier this value holds in custody.
            let reaped = unsafe { libc::waitpid(self.pid, &mut status, libc::WNOHANG) };
            if reaped == self.pid {
                self.exit = Some(if libc::WIFSIGNALED(status) {
                    Exit::Signal(libc::WTERMSIG(status))
                } else {
                    Exit::Code(libc::WEXITSTATUS(status))
                });
            }
        }
        if self.exit.is_some() && !self.group_ended {
            loop {
                let mut status = 0;
                // SAFETY: waits only for children in the frontend's group,
                // whose leader is already reaped: never another child.
                let reaped = unsafe { libc::waitpid(-self.pid, &mut status, libc::WNOHANG) };
                if reaped <= 0 {
                    break;
                }
            }
            // SAFETY: signal 0 only tests whether the group has a member.
            self.group_ended = unsafe { libc::kill(-self.pid, 0) } != 0 && errno() == libc::ESRCH;
        }
        Observed { exit: self.exit, group_ended: self.group_ended }
    }

    /// Sends `signal` to every process of the frontend's group that remains.
    /// A group confirmed ended is never signalled again, so its number is
    /// never used once another group could take it.
    pub(crate) fn signal(&self, signal: libc::c_int) {
        if !self.group_ended {
            // SAFETY: the group exists under this number: its leader is
            // unreaped, or it was not yet found empty.
            unsafe {
                libc::kill(-self.pid, signal);
            }
        }
    }
}

impl Drop for Frontend {
    /// A frontend dropped before its group ended is killed; whatever cannot
    /// be reaped at once is left as a zombie or to its reaper. That is a
    /// residual of an abandoned composition, never a settlement: its
    /// descriptors, the locked description among them, close only as each
    /// process ends.
    fn drop(&mut self) {
        if !self.group_ended {
            self.signal(libc::SIGKILL);
            self.observe();
        }
    }
}
