//! Exclusive ownership of one installation's state directory (`APP_DATA_ROOT`).
//!
//! Ownership is an exclusive nonblocking `flock` on a read-only directory
//! descriptor opened on the installation root. The lock belongs to the open
//! file description, not to the acquiring process or thread: it is held for
//! as long as any reference to that description survives and is released only
//! when the kernel closes the last one. A process that terminates in any way
//! closes its references, so no persistent lock object can be left behind and
//! nothing here ever takes over a lock another holder still has.
//!
//! The abstraction is deliberately acquisition-only. It offers no explicit
//! unlock, no consuming release, no descriptor access, duplication or adoption
//! and no transfer to a running process: release happens through ordinary
//! destruction of the last Rust owner, so the only way to keep exclusion is to
//! keep the owner alive. Its one extension (MS-R11-02-R2) is
//! [`InstallationOwnership::launch_frontend`]: the deployment's frontend
//! process is created with the locked description already installed, so the
//! lock lasts while either this process or that frontend (or a descendant it
//! passed the description to) survives ([`frontend`]). Nothing can adopt the
//! description later, and nothing else receives it. Consumers that need independently owned lifetimes in
//! one process share a single owner through `Arc`; fallible work borrows the
//! enclosing owner (or a clone of its `Arc`) rather than carrying the only
//! reference inside its result, so discarding an error or returning early
//! cannot end exclusion. Deciding when release is legitimate (that every
//! authority holder covered by the ownership has retired) belongs to the
//! consumer that holds the last reference; this type cannot establish it.
//!
//! The descriptor is opened close-on-exec, so an unrelated child process never
//! inherits a reference that would outlive the owner. Between a concurrent
//! fork and its exec, the new process briefly holds copies of every
//! descriptor, close-on-exec ones included: a release in that window takes
//! effect when the child execs or exits. Such a window can only delay
//! release, never end exclusion early.
//!
//! Exclusion is advisory and applies to the opened directory object within a
//! qualified locking environment. It does not establish which logical
//! installation the directory is, does not exclude executables that never
//! take the lock, and does not survive the root (or a directory containing
//! it) being renamed, moved, replaced or deleted while owned: an independent
//! acquisition through the path would then lock a different object. The
//! installation state must stay in place while any owner may be active.
//! Acquisition never creates, repairs or adopts storage: a missing root is an
//! error, not a new installation.

use std::fmt;
use std::os::fd::{AsFd as _, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::fs::{FlockOperation, Mode, OFlags, flock, open};
use rustix::io::Errno;

/// Held exclusive ownership of one installation root. Dropping the last owner
/// closes its descriptor, which is what releases the installation.
pub(crate) struct InstallationOwnership {
    fd: OwnedFd,
}

impl InstallationOwnership {
    /// Opens `root` (an existing directory; ordinary path resolution and
    /// aliases apply) and takes its exclusive lock without waiting.
    ///
    /// Any error leaves ownership unestablished, and the descriptor opened for
    /// the attempt is closed before returning. Contention is refused at once:
    /// waiting, retrying or taking over is the caller's policy, never this
    /// primitive's.
    pub(crate) fn acquire(root: &Path) -> Result<Self, OwnershipError> {
        let fd = open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(opening)?;
        flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(locking)?;
        Ok(InstallationOwnership { fd })
    }

    /// Launches the deployment's frontend `program` as a child process whose
    /// descriptor [`frontend::OWNERSHIP_FD`] is this ownership's locked
    /// description and [`frontend::CHANNEL_FD`] is `channel` (the frontend's
    /// end of the protocol channel). Exclusion then lasts until this owner and
    /// every process holding that description have ended. Called only on the
    /// main thread, whose life the frontend's death signal is tied to.
    pub(crate) fn launch_frontend(
        &self,
        program: &frontend::Program,
        channel: BorrowedFd<'_>,
    ) -> Result<frontend::Frontend, frontend::LaunchError> {
        frontend::launch(program, self.fd.as_fd(), channel)
    }
}

/// Why installation ownership was not established. Each kind is specific to
/// the stage that failed: a failure to open the root is never reported as
/// contention, because it is no evidence that another owner exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnershipError {
    /// The root, or a directory on its path, does not exist.
    Missing,
    /// The root, or a component of its path, is not a directory.
    NotDirectory,
    /// Opening the root was refused by its permissions or a security policy.
    PermissionDenied(Errno),
    /// Another open file description holds the installation's lock.
    Contended,
    /// The root's filesystem reported the lock operation itself as
    /// unsupported. This is that filesystem's answer for this root, not a
    /// qualification of any deployment environment.
    Unsupported(Errno),
    /// Any other failure to open the root.
    Open(Errno),
    /// Any other failure of the lock request, including interruption.
    Lock(Errno),
}

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OwnershipError::Missing => f.write_str("the installation directory does not exist"),
            OwnershipError::NotDirectory => {
                f.write_str("the installation path, or a component of it, is not a directory")
            }
            OwnershipError::PermissionDenied(e) => {
                write!(f, "permission to open the installation directory was refused: {e}")
            }
            OwnershipError::Contended => f.write_str("the installation is owned by another holder"),
            OwnershipError::Unsupported(e) => write!(
                f,
                "the installation directory's filesystem does not support the ownership lock: {e}"
            ),
            OwnershipError::Open(e) => write!(f, "the installation directory could not be opened: {e}"),
            OwnershipError::Lock(e) => write!(f, "the installation lock could not be requested: {e}"),
        }
    }
}

impl std::error::Error for OwnershipError {}

/// Classifies a failure to open the root.
fn opening(e: Errno) -> OwnershipError {
    if e == Errno::NOENT {
        OwnershipError::Missing
    } else if e == Errno::NOTDIR {
        OwnershipError::NotDirectory
    } else if e == Errno::ACCESS || e == Errno::PERM {
        OwnershipError::PermissionDenied(e)
    } else {
        OwnershipError::Open(e)
    }
}

/// Classifies a failure of the lock request on an opened root. Linux defines
/// `EWOULDBLOCK` as `EAGAIN` and `ENOTSUP` as `EOPNOTSUPP`; both names are
/// compared so the classification does not rest on that aliasing. `EINVAL`
/// and `ENOLCK` stay generic lock failures: neither proves the filesystem
/// incapable of locking.
fn locking(e: Errno) -> OwnershipError {
    if e == Errno::WOULDBLOCK || e == Errno::AGAIN {
        OwnershipError::Contended
    } else if e == Errno::OPNOTSUPP || e == Errno::NOTSUP {
        OwnershipError::Unsupported(e)
    } else {
        OwnershipError::Lock(e)
    }
}

pub(crate) mod frontend;

#[cfg(test)]
mod tests;
