//! The supplementary foreign-holder probe of the application database
//! (NAA-WP4-R1): `F_GETLK` asks whether another process holds a lock that
//! conflicts with a write lock over SQLite's lock bytes of the database
//! file (the pending, reserved and shared bytes from offset `0x40000000`)
//! and of its WAL shared memory (the WAL lock slots and the dead-man switch,
//! bytes 120 to 128). A connection of an outgoing process holds the shared
//! bytes while it reads, and in WAL mode the dead-man switch for as long as
//! it is open.
//!
//! What it establishes is momentary and partial: no conflicting lock at the
//! instant asked. An absent lock proves neither that every outgoing process
//! has ended nor that none will start; a process that holds the database
//! without a lock (an idle rollback-journal connection) is not seen. The
//! probe never replaces SQLite's own locking or the handoff authority.
//!
//! **Descriptor ownership.** POSIX record locks belong to the process (its
//! descriptor table) and the file: closing any descriptor of a file
//! releases every lock the table holds on it, SQLite's included. A lock of
//! the table on a file can exist only while some descriptor of that table
//! refers to the file, so a descriptor may be closed without releasing
//! anything exactly when it is the table's only descriptor of its file and
//! took no lock itself. Nothing is retained between ordinary probes,
//! whatever the object's identity (SQLite unlinks and recreates the WAL
//! shared memory across connection lifetimes).
//!
//! What makes closing safe is the handoff's in-process exclusion: the
//! conversion closes its own application database connections before every
//! probe, and the handoff authority affirms that no other component of the
//! process opens the application database or its WAL shared memory during
//! the attempt ([`super::LegacyHandoff`]). The descriptor table
//! (`/proc/thread-self/fd`) is supplementary verification of that
//! affirmation, not synchronization: the probe opens a descriptor only when
//! the table refers to the object in no other, and closes it only when the
//! table is confirmed again to hold no other descriptor of the object
//! actually opened, but nothing stops another thread from opening the file
//! between that confirmation and the close. An object this process holds
//! open is never probed (`Unprobeable`, `EBUSY`).
//!
//! **Exceptional custody.** When a probe cannot identify the object its
//! descriptor reached, or cannot confirm that closing it is safe (the
//! affirmation found broken, or the table unreadable), closing could release
//! another component's lock, so the descriptor is not closed: it moves, as
//! an owned descriptor, into the custody of the enclosing installation owner
//! that the attempt borrows ([`Custody`], held by
//! [`super::super::Installation`]), and the process's probe fence is
//! established in the same critical section. From then on no probe runs in
//! the process: every later conversion attempt refuses (`ProbeFenced`)
//! before opening anything, so at most one exceptional descriptor exists in
//! the process, whatever the number of installations, threads or attempts.
//! The fence owns nothing; the descriptor's only owner is that custody.
//!
//! **Settlement.** The custody is settled by checked, non-consuming
//! settlement ([`Custody::settle`]), part of the installation owner's
//! closure settlement that the enclosing lifecycle requires before it
//! releases the installation: the descriptor is closed only when its object
//! is identified and the table is confirmed to hold no other descriptor of
//! it. Otherwise the descriptor stays in custody, the settlement reports why,
//! the installation stays owned (its exclusion held) and a later settlement
//! may succeed. The fence stays either way: conversion needs a new process.
//! Destruction of the owner with the custody unsettled is an invariant
//! violation the lifecycle prevents, not a settlement outcome: the owner's
//! drop then keeps both the descriptor and the installation exclusion for
//! the rest of the process ([`Custody::abandon`], fence `Abandoned`).

use std::cell::RefCell;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use rustix::process::{Flock, FlockOffsetType, FlockType, Pid};

use super::super::layout::FileId;
use super::{ConversionError, Held};

/// SQLite's `PENDING_BYTE`, then the reserved byte and the 510 shared bytes.
const DATABASE_LOCKS: (u64, u64) = (0x4000_0000, 2 + 510);
/// The WAL index's eight lock slots and its dead-man switch.
const SHARED_MEMORY_LOCKS: (u64, u64) = (120, 9);

/// The process's probe fence. Every probe and every custody disposition
/// runs under it, so establishing the fence and moving a descriptor into
/// custody are one step, and no probe can observe the fence open while an
/// exceptional descriptor exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeFence {
    /// No exceptional descriptor has existed in this process.
    Open,
    /// An installation owner's custody holds the exceptional descriptor.
    Custody,
    /// Its custody's checked settlement closed it.
    Closed,
    /// Defensive backstop only: its owner was destroyed with the custody
    /// unsettled, contrary to the lifecycle's release eligibility; the
    /// descriptor and the installation exclusion are kept for the rest of
    /// the process.
    Abandoned,
}

static FENCE: Mutex<ProbeFence> = Mutex::new(ProbeFence::Open);

fn fence() -> MutexGuard<'static, ProbeFence> {
    // Nothing under the fence leaves it inconsistent when it unwinds: its
    // state changes only together with a completed custody transfer.
    FENCE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The state of the process's probe fence.
#[cfg(test)]
pub(crate) fn fence_state() -> ProbeFence {
    *fence()
}

/// A descriptor a probe could not close safely.
struct Withheld {
    fd: OwnedFd,
    /// The object it is known to refer to (`None`: unidentified).
    opened: Option<FileId>,
}

/// The installation owner's custody of an exceptional probe descriptor.
#[derive(Default)]
pub(crate) struct Custody {
    withheld: RefCell<Option<Withheld>>,
}

impl Custody {
    /// Checked settlement: closes the descriptor in custody once its object
    /// is identified and the table holds no other descriptor of it. When that
    /// cannot be established (`BUSY`: another descriptor of the object is
    /// open; otherwise the identification's or the table's errno) the
    /// descriptor stays in custody and the error is returned; nothing is
    /// consumed, so a later settlement may succeed. Empty custody is settled.
    pub(crate) fn settle(&self) -> Result<(), Errno> {
        let mut withheld = self.withheld.borrow_mut();
        let Some(held) = withheld.as_mut() else { return Ok(()) };
        let mut fence = fence();
        let opened = match held.opened {
            Some(opened) => opened,
            None => *held.opened.insert(identify(&held.fd)?),
        };
        confirm_release(opened)?;
        drop(withheld.take());
        *fence = ProbeFence::Closed;
        Ok(())
    }

    /// The defensive backstop of an owner destroyed with this custody
    /// unsettled: the descriptor is never closed unchecked, so it stays open
    /// for the rest of the process. Only the owner's drop calls this, and it
    /// keeps the installation exclusion with it; it is not settlement.
    pub(crate) fn abandon(&self) {
        let Some(Withheld { fd, .. }) = self.withheld.borrow_mut().take() else { return };
        let mut fence = fence();
        std::mem::forget(fd);
        *fence = ProbeFence::Abandoned;
    }

    #[cfg(test)]
    pub(crate) fn holds(&self) -> bool {
        self.withheld.borrow().is_some()
    }
}

impl Drop for Custody {
    /// A descriptor in custody is never closed by mere destruction. The
    /// owner's drop settles or abandons the custody before its fields are
    /// dropped, so this acts only if that drop unwound first.
    fn drop(&mut self) {
        self.abandon();
    }
}

/// What ended a probe.
enum Refusal {
    Refused(ConversionError),
    /// Its descriptor cannot be closed safely.
    Exceptional { fd: OwnedFd, opened: Option<FileId>, errno: Errno },
}

/// Refuses when another process holds a conflicting lock of the application
/// database `database` or of its WAL shared memory. Nothing there is no
/// holder: the outgoing implementation always creates the database before it
/// reads authentication state. A descriptor that cannot be closed safely
/// moves into `custody` and fences every later probe of the process.
pub(super) fn refuse_foreign_holders(custody: &Custody, database: &Path) -> Result<(), ConversionError> {
    let mut shared = database.as_os_str().to_owned();
    shared.push("-shm");
    let probes = [
        (database.to_path_buf(), Held::Database, DATABASE_LOCKS),
        (PathBuf::from(shared), Held::SharedMemory, SHARED_MEMORY_LOCKS),
    ];
    probe_all(custody, &probes)
}

fn probe_all(custody: &Custody, probes: &[(PathBuf, Held, (u64, u64))]) -> Result<(), ConversionError> {
    let mut fence = fence();
    if *fence != ProbeFence::Open {
        return Err(ConversionError::ProbeFenced);
    }
    for (path, object, locks) in probes {
        match probe(path, *object, *locks) {
            Ok(()) => {}
            Err(Refusal::Refused(error)) => return Err(error),
            Err(Refusal::Exceptional { fd, opened, errno }) => {
                // The fence was open, so no custody holds a descriptor yet.
                *custody.withheld.borrow_mut() = Some(Withheld { fd, opened });
                *fence = ProbeFence::Custody;
                return Err(ConversionError::ProbeWithheld { object: *object, errno });
            }
        }
    }
    Ok(())
}

fn probe(path: &Path, object: Held, (start, length): (u64, u64)) -> Result<(), Refusal> {
    let unprobeable = |errno| Refusal::Refused(ConversionError::Unprobeable { object, errno });
    let found = match rustix::fs::lstat(path) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(()),
        Err(errno) => return Err(unprobeable(errno)),
    };
    if FileType::from_raw_mode(found.st_mode) != FileType::RegularFile {
        return Err(unprobeable(Errno::INVAL));
    }
    let id = FileId::of(&found);
    if descriptors_of(id).map_err(unprobeable)? != 0 {
        return Err(unprobeable(Errno::BUSY));
    }
    #[cfg(test)]
    hooks::before_opening();
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC;
    let fd = rustix::fs::open(path, flags, Mode::empty()).map_err(unprobeable)?;
    let opened = match identify(&fd) {
        Ok(opened) => opened,
        // Unidentified: it may be an object another descriptor holds.
        Err(errno) => return Err(Refusal::Exceptional { fd, opened: None, errno }),
    };
    let query = Flock { start, length, pid: None, typ: FlockType::WriteLock, offset_type: FlockOffsetType::Set };
    let found = if opened == id { Some(rustix::process::fcntl_getlk(&fd, &query)) } else { None };
    match confirm_release(opened) {
        Ok(()) => drop(fd),
        Err(errno) => return Err(Refusal::Exceptional { fd, opened: Some(opened), errno }),
    }
    match found {
        // Replaced between its lookup and its opening: not what was asked about.
        None => Err(unprobeable(Errno::AGAIN)),
        Some(Ok(None)) => Ok(()),
        Some(Ok(Some(lock))) => Err(Refusal::Refused(ConversionError::ForeignHolder { object, pid: Pid::as_raw(lock.pid) })),
        Some(Err(errno)) => Err(unprobeable(errno)),
    }
}

fn identify(fd: &OwnedFd) -> Result<FileId, Errno> {
    #[cfg(test)]
    if let Some(errno) = hooks::identification() {
        return Err(errno);
    }
    rustix::fs::fstat(fd).map(|stat| FileId::of(&stat))
}

/// Whether the probe's descriptor of `opened` is the table's only one.
fn confirm_release(opened: FileId) -> Result<(), Errno> {
    #[cfg(test)]
    if let Some(errno) = hooks::release() {
        return Err(errno);
    }
    match descriptors_of(opened)? {
        1 => Ok(()),
        _ => Err(Errno::BUSY),
    }
}

/// How many descriptors of the process's table refer to the object of
/// device `dev` and inode `ino` (the file-identity continuity check of an
/// application database connection just opened).
pub(super) fn descriptors_of_object(dev: u64, ino: u64) -> Result<usize, Errno> {
    descriptors_of(FileId::from_parts(dev, ino))
}

/// How many descriptors of this thread's descriptor table refer to `id`.
/// The table is read through `/proc/thread-self/fd`, each entry examined
/// through its link to the open file; a descriptor closed meanwhile is gone.
fn descriptors_of(id: FileId) -> Result<usize, Errno> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let table = rustix::fs::open("/proc/thread-self/fd", flags, Mode::empty())?;
    let mut count = 0;
    for entry in rustix::fs::Dir::read_from(&table)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        match rustix::fs::statat(&table, name, AtFlags::empty()) {
            Ok(stat) if FileId::of(&stat) == id => count += 1,
            Ok(_) | Err(Errno::NOENT) => {}
            Err(errno) => return Err(errno),
        }
    }
    Ok(count)
}

/// Test-only interposition in this thread's next probe.
#[cfg(test)]
pub(super) mod hooks {
    use std::cell::{Cell, RefCell};

    use rustix::io::Errno;

    thread_local! {
        static BEFORE_OPENING: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
        static IDENTIFICATION: Cell<Option<Errno>> = const { Cell::new(None) };
        static RELEASE: Cell<Option<Errno>> = const { Cell::new(None) };
    }

    /// Runs `change` once, after the object was looked up and before it is
    /// opened.
    pub(crate) fn before_opening_once(change: impl FnOnce() + 'static) {
        BEFORE_OPENING.with(|hook| *hook.borrow_mut() = Some(Box::new(change)));
    }

    /// Fails the identification of the next opened descriptor with `errno`.
    pub(crate) fn fail_identification_once(errno: Errno) {
        IDENTIFICATION.with(|hook| hook.set(Some(errno)));
    }

    /// Fails the next confirmation of a safe release with `errno`.
    pub(crate) fn fail_release_once(errno: Errno) {
        RELEASE.with(|hook| hook.set(Some(errno)));
    }

    pub(super) fn before_opening() {
        if let Some(change) = BEFORE_OPENING.with(|hook| hook.borrow_mut().take()) {
            change();
        }
    }

    pub(super) fn identification() -> Option<Errno> {
        IDENTIFICATION.with(Cell::take)
    }

    pub(super) fn release() -> Option<Errno> {
        RELEASE.with(Cell::take)
    }
}

/// The shared-memory probe alone (the database probe may refuse first).
#[cfg(test)]
pub(super) fn refuse_foreign_shared_memory_holders(custody: &Custody, database: &Path) -> Result<(), ConversionError> {
    let mut shared = database.as_os_str().to_owned();
    shared.push("-shm");
    probe_all(custody, &[(PathBuf::from(shared), Held::SharedMemory, SHARED_MEMORY_LOCKS)])
}

/// How many descriptors of this thread's table refer to the object at
/// `path` now (none when it does not exist).
#[cfg(test)]
pub(super) fn descriptors_of_path(path: &Path) -> usize {
    match rustix::fs::lstat(path) {
        Ok(stat) => descriptors_of(FileId::of(&stat)).unwrap(),
        Err(_) => 0,
    }
}
