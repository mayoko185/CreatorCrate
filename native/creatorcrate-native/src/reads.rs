//! The session's bounded read service (AR-02, AP-03): database reads that may
//! wait for storage or the database run here, never on the protocol thread
//! and never on the write owner, so status, control, result retrieval and
//! release stay serviceable while a read is slow.
//!
//! **Acceptance and completion.** A read is accepted at once, or refused at
//! once when the session holds as many reads as its capacity allows or has
//! retired ([`Refused`]); acceptance reserves one unit and the bytes of one
//! maximal result in the engine's resource ledger
//! (`crate::jobs::Resource::Reads`), so nothing is allocated for a read the
//! session has no room for. A fixed set of read threads serves accepted
//! reads oldest first. Its client then asks for the read by its number
//! ([`Reads::query_with`]), which reports it pending, or its result once
//! complete, borrowed under the service's lock for encoding rather than
//! copied, and releases it ([`Reads::release`]), which returns its
//! reservation. A completed result nobody releases expires after
//! [`READ_RETENTION`]: a read establishes nothing, so it can always be asked
//! for again.
//!
//! **Connections.** Each read thread owns at most one connection of its own,
//! opened on its first read and made read-only (`Store::open_reader`). Every
//! read runs inside one read transaction that first confirms the database is
//! still the session's generation (`Store::read`), so a read never reports
//! another database and its result is one consistent snapshot. A connection
//! whose read failed for the database's sake, or whose read panicked, is
//! closed and opened again for the next read. A read answers only what the
//! database held when it ran: it is never authority for a later decision.
//!
//! **Retirement.** Once retired, nothing more is accepted, reads not yet
//! started end unserved, and each thread finishes the read it is serving (a
//! Backup read stops at its next observation of the retirement), closes its
//! connection and ends. [`Reads::join_by`] waits for that until
//! the retirement's deadline at the latest and reports whether every thread
//! ended; [`Reads::closed_cleanly`] holds only once every thread ended and
//! every connection any of them closed, during the session or at its end,
//! closed without failure, so a failed or unverified close is never
//! reported as a clean one (WP3A-R1 F5).
//!
//! **Suspension (managed Restore).** A managed Restore that replaces the
//! application database suspends the service ([`Reads::suspend`]): from then
//! on nothing is accepted (refused as [`Refused::Replacing`]), reads not yet
//! started end unserved, and each thread finishes its read, closes its
//! connection and ends, exactly as at retirement. Once every thread has ended
//! with its connections closed cleanly ([`Reads::suspension_settled_by`]), the
//! service is restarted for the installed (or recovered) database's
//! generation with a fresh set of threads ([`Reads::resume`]), which keep
//! refusing new reads as [`Refused::Replacing`] until the Restore's client
//! has settled its adoption ([`Reads::admit`]). The session's
//! retirement is final: a retired service is never resumed.
//!
//! **Result size.** A completed result is delivered inside a version-3
//! `read` reply, so the bytes reserved for it ([`READ_RESULT_BYTES`]) leave
//! that reply's envelope room within the protocol frame, and a failure's
//! message is bounded ([`MAX_ERROR_BYTES`]) so every answer is deliverable.
//!
//! **Backup reads.** A Backup read ([`BackupRead`], `crate::backup::READS`)
//! inspects only the managed Backup files, so it is given no connection and
//! no read transaction of the application database: it never opens or holds
//! a live reader, and a validation never pins the live database's WAL
//! checkpointing. It may take as long as one Backup's integrity check, so
//! it is bounded within the service's own capacity rather than given any of
//! its own: at most [`BACKUP_READ_THREADS`] are served at once, fewer than
//! the read threads, and at most [`BACKUP_READS`] are held at once, fewer
//! than the read capacity, each counted from its acceptance until its entry
//! is gone (released, expired or discarded), so a completed result awaiting
//! release counts as much as one queued or served. A read thread serves the
//! oldest queued read it may serve, so an ordinary read never waits behind a
//! Backup read that may not be served yet, and Backup reads are served
//! oldest first among themselves. Its retirement is observed while it runs
//! ([`Serving::retirement`]): a Backup read interrupts its integrity check
//! or its listing once the service retires, and is answered as unserved,
//! never as an invalid Backup. Backup reads hold no capacity ordinary reads
//! cannot use while none is held.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::jobs::resources::{READ_RESULT_BYTES, READS};
use crate::jobs::{Class, Ledger, Need, Reservation, Resource};
use crate::persistence::{StopSignal, Store};

/// Read threads of one session. A provisional implementation value (RS-01).
pub const READ_THREADS: usize = 2;
/// Backup reads served at once: every read thread but one, so an ordinary
/// read always has a thread no Backup read can take.
pub const BACKUP_READ_THREADS: usize = READ_THREADS - 1;
/// Backup reads held at once, from acceptance until their entry is gone: the
/// share of the read capacity that [`BACKUP_READ_THREADS`] is of the read
/// threads, so ordinary reads always keep the rest. Derived from the
/// provisional values above (RS-01), not a capacity of its own.
pub const BACKUP_READS: usize = READS * BACKUP_READ_THREADS / READ_THREADS;
const _: () = assert!(BACKUP_READ_THREADS >= 1 && BACKUP_READ_THREADS < READ_THREADS);
const _: () = assert!(BACKUP_READS >= 1 && BACKUP_READS < READS);
/// How long a completed result is kept unreleased. Provisional (RS-01).
pub const READ_RETENTION: Duration = Duration::from_secs(60);
/// The longest message of a failed read, before JSON escaping; a failure
/// reply with it stays far below the protocol frame.
pub const MAX_ERROR_BYTES: usize = 1024;

/// A read's answer: its result, or the error code and message its client
/// receives.
pub type Answer = Result<Value, (&'static str, String)>;
/// One read: given the read thread's connection, inside one read
/// transaction.
pub type Read = Box<dyn FnOnce(&Store) -> Answer + Send>;
/// One Backup read: given no database connection, only what it observes of
/// the service ([`Serving`]).
pub type BackupRead = Box<dyn FnOnce(&Serving<'_>) -> Answer + Send>;

/// What a Backup read is given while a read thread serves it.
pub struct Serving<'a> {
    shared: &'a Shared,
}

impl Serving<'_> {
    /// The service's retirement, to observe while the read runs: set once,
    /// by [`Reads::retire`], never through this handle.
    pub fn retirement(&self) -> StopSignal {
        StopSignal::new(Arc::clone(&self.shared.retiring))
    }

    /// Reports that a connection the read opened did not close, so the
    /// service is never reported closed cleanly after it.
    pub fn close_failed(&self) {
        let _ = writeln!(io::stderr(), "creatorcrate-native-worker: a Backup read's connection did not close");
        self.shared.lock().close_failed = true;
    }
}

/// What an accepted read runs.
enum Work {
    Database(Read),
    Backup(BackupRead),
}

/// Why a read was not accepted. Nothing was reserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The session holds as many reads as it has capacity for.
    Capacity,
    Retired,
    /// The application database is being replaced (a managed Restore).
    Replacing,
}

/// What a read is known to be, borrowed from the service while its lock is
/// held ([`Reads::query_with`]).
#[derive(Clone, Copy, Debug)]
pub enum Viewed<'a> {
    /// Accepted, not yet complete.
    Pending,
    Completed(&'a Value),
    Failed(&'static str, &'a str),
}

/// What a read is known to be, as an owned copy.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
pub enum View {
    /// Accepted, not yet complete.
    Pending,
    Completed(Value),
    Failed(&'static str, String),
}

/// The read number was never issued in this session, or (`expired`) its
/// read is no longer retained: released, expired or ended unserved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unknown {
    pub expired: bool,
}

enum State {
    /// With the code a failure of the read itself is answered with.
    Queued(Work, &'static str),
    Running,
    Done(Answer, Instant),
}

struct Entry {
    state: State,
    /// Released by its client while its thread still serves it: unknown to
    /// clients, and removed, with its reservation, once served.
    released: bool,
    /// A Backup read, counted against [`BACKUP_READS`] for as long as the
    /// entry exists.
    backup: bool,
    /// Released with the entry.
    _reservation: Reservation,
}

struct Inner {
    next: u64,
    queue: VecDeque<u64>,
    entries: HashMap<u64, Entry>,
    /// Reads being served now.
    serving: usize,
    /// Backup reads being served now, at most [`BACKUP_READ_THREADS`].
    serving_backups: usize,
    retired: bool,
    /// Suspended for a managed Restore: threads end as at retirement, but
    /// the service may be resumed.
    suspended: bool,
    /// Excluded by a managed Restore from the moment it excludes new work
    /// until it settles (or its refusal before any service closed): the
    /// threads serve what they accepted, but nothing new is accepted.
    excluding: bool,
    /// The generation every read confirms; replaced only by a resumption.
    generation: String,
    /// Read threads that have not ended.
    live: usize,
    /// Set if any read connection's close failed.
    close_failed: bool,
}

struct Shared {
    database: PathBuf,
    ledger: Arc<Ledger>,
    retention: Duration,
    /// Set, under the lock, with `Inner::retired`: what a Backup read
    /// observes while it runs, without the lock.
    retiring: Arc<AtomicBool>,
    inner: Mutex<Inner>,
    /// Signalled when a read is queued or the service retires.
    work: Condvar,
    /// Signalled when a read completes.
    done: Condvar,
}

pub struct Reads {
    shared: Arc<Shared>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl Reads {
    /// Starts the read service of the database at `database`, for its
    /// `generation`, reserving from `ledger`. No connection is opened yet.
    pub fn start(database: &Path, generation: &str, ledger: Arc<Ledger>) -> io::Result<Reads> {
        Reads::with_retention(database, generation, ledger, READ_RETENTION)
    }

    fn with_retention(
        database: &Path,
        generation: &str,
        ledger: Arc<Ledger>,
        retention: Duration,
    ) -> io::Result<Reads> {
        let shared = Arc::new(Shared {
            database: database.to_owned(),
            ledger,
            retention,
            retiring: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(Inner {
                next: 1,
                queue: VecDeque::with_capacity(READS),
                entries: HashMap::with_capacity(READS),
                serving: 0,
                serving_backups: 0,
                retired: false,
                suspended: false,
                excluding: false,
                generation: generation.to_owned(),
                live: 0,
                close_failed: false,
            }),
            work: Condvar::new(),
            done: Condvar::new(),
        });
        let reads = Reads {
            shared,
            threads: Mutex::new(Vec::with_capacity(READ_THREADS)),
        };
        reads.spawn()?;
        Ok(reads)
    }

    /// Starts the service's read threads.
    fn spawn(&self) -> io::Result<()> {
        let reads = self;
        for index in 0..READ_THREADS {
            let shared = Arc::clone(&reads.shared);
            reads.shared.lock().live += 1;
            let started = thread::Builder::new()
                .name(format!("creatorcrate-read-{}", index + 1))
                .spawn(move || {
                    // A read thread lost outside a read would leave its read
                    // pending forever, so that is fatal, as it is for the
                    // engine's threads.
                    if panic::catch_unwind(AssertUnwindSafe(|| serve(&shared))).is_err() {
                        let _ = writeln!(
                            io::stderr(),
                            "creatorcrate-native-worker: a read thread failed outside a read; aborting"
                        );
                        std::process::abort();
                    }
                });
            match started {
                Ok(handle) => reads.handles().push(handle),
                Err(error) => {
                    reads.shared.lock().live -= 1;
                    reads.join();
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    fn handles(&self) -> MutexGuard<'_, Vec<JoinHandle<()>>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Accepts `read`, answered with `unavailable` and the reason if the
    /// database cannot be read, and returns its number.
    pub fn submit(&self, unavailable: &'static str, read: Read) -> Result<u64, Refused> {
        self.accept(unavailable, Work::Database(read))
    }

    /// Accepts the Backup read `read`, answered with `unavailable` and the
    /// reason if it fails unexpectedly, and returns its number. Refused for
    /// capacity also while the session holds [`BACKUP_READS`] Backup reads.
    pub fn submit_backup(&self, unavailable: &'static str, read: BackupRead) -> Result<u64, Refused> {
        self.accept(unavailable, Work::Backup(read))
    }

    fn accept(&self, unavailable: &'static str, work: Work) -> Result<u64, Refused> {
        let mut inner = self.shared.lock_pruned();
        if inner.retired {
            return Err(Refused::Retired);
        }
        if inner.suspended || inner.excluding {
            return Err(Refused::Replacing);
        }
        let backup = matches!(work, Work::Backup(_));
        // Every Backup entry still held counts, a completed result awaiting
        // its release as much as a queued or served one.
        if backup && inner.entries.values().filter(|entry| entry.backup).count() >= BACKUP_READS {
            return Err(Refused::Capacity);
        }
        let reservation = self
            .shared
            .ledger
            .reserve(Class::Ordinary, &[(Resource::Reads, Need::new(1, READ_RESULT_BYTES))])
            .map_err(|_| Refused::Capacity)?;
        let id = inner.next;
        inner.next += 1;
        inner.entries.insert(
            id,
            Entry {
                state: State::Queued(work, unavailable),
                released: false,
                backup,
                _reservation: reservation,
            },
        );
        inner.queue.push_back(id);
        drop(inner);
        self.shared.work.notify_one();
        Ok(id)
    }

    #[cfg(test)]
    pub fn query(&self, id: u64) -> Result<View, Unknown> {
        self.query_with(id, |viewed| match viewed {
            Viewed::Pending => View::Pending,
            Viewed::Completed(value) => View::Completed(value.clone()),
            Viewed::Failed(code, message) => View::Failed(code, message.to_owned()),
        })
    }

    /// Gives `consume` what read `id` is known to be, borrowed from the
    /// service while its lock is held, so a completed result is delivered
    /// without a copy of its tree. `consume` must only encode into storage it
    /// already owns: it must not wait for output, for another thread or for
    /// any other lock, because every query, submission, release and read
    /// thread of the session waits for this lock while it runs.
    pub fn query_with<R>(&self, id: u64, consume: impl FnOnce(Viewed<'_>) -> R) -> Result<R, Unknown> {
        let inner = self.shared.lock_pruned();
        let entry = inner
            .entries
            .get(&id)
            .filter(|entry| !entry.released)
            .ok_or_else(|| inner.unknown(id))?;
        Ok(consume(match &entry.state {
            State::Queued(..) | State::Running => Viewed::Pending,
            State::Done(Ok(value), _) => Viewed::Completed(value),
            State::Done(Err((code, message)), _) => Viewed::Failed(code, message),
        }))
    }

    /// Ends the read `id`; its reservation is returned once nothing of it
    /// is retained. A read still queued never runs; one being served is
    /// discarded, with its reservation, once its thread has finished it.
    pub fn release(&self, id: u64) -> Result<(), Unknown> {
        let mut inner = self.shared.lock_pruned();
        let unknown = inner.unknown(id);
        let entry = inner
            .entries
            .get_mut(&id)
            .filter(|entry| !entry.released)
            .ok_or(unknown)?;
        if matches!(entry.state, State::Running) {
            entry.released = true;
            return Ok(());
        }
        let entry = inner.entries.remove(&id);
        inner.queue.retain(|queued| *queued != id);
        drop(inner);
        drop(entry);
        Ok(())
    }

    /// Accepts nothing more, ends every read not yet started and asks the
    /// Backup reads being served to stop.
    pub fn retire(&self) {
        let mut inner = self.shared.lock();
        if inner.retired {
            return;
        }
        inner.retired = true;
        self.shared.retiring.store(true, Ordering::Release);
        let queued: Vec<u64> = inner.queue.drain(..).collect();
        let now = Instant::now();
        for id in queued {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.state = State::Done(
                    Err((
                        "read_unavailable",
                        "the session ended before the read was served".to_owned(),
                    )),
                    now,
                );
            }
        }
        drop(inner);
        self.shared.work.notify_all();
        self.shared.done.notify_all();
    }

    /// Suspends the service for a managed Restore: nothing more is accepted,
    /// reads not yet started end unserved, Backup reads being served are
    /// asked to stop, and every thread ends once its read is done, closing
    /// its connection. Never waits.
    pub fn suspend(&self) {
        let mut inner = self.shared.lock();
        if inner.retired || inner.suspended {
            return;
        }
        inner.suspended = true;
        self.shared.retiring.store(true, Ordering::Release);
        let queued: Vec<u64> = inner.queue.drain(..).collect();
        let now = Instant::now();
        for id in queued {
            if let Some(entry) = inner.entries.get_mut(&id) {
                entry.state = State::Done(
                    Err(("read_unavailable", "the application database is being replaced".to_owned())),
                    now,
                );
            }
        }
        drop(inner);
        self.shared.work.notify_all();
        self.shared.done.notify_all();
    }

    /// `None` while a suspended thread has not ended by `deadline`, waiting
    /// until then at the latest; once every one has, joins them and returns
    /// whether every connection closed without failure.
    pub fn suspension_settled_by(&self, deadline: Instant) -> Option<bool> {
        let mut inner = self.shared.lock();
        while inner.live > 0 {
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            inner = self.shared.done.wait_timeout(inner, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
        if !inner.suspended {
            return Some(false);
        }
        let clean = !inner.close_failed;
        drop(inner);
        for handle in std::mem::take(&mut *self.handles()) {
            if handle.join().is_err() {
                let _ = writeln!(io::stderr(), "creatorcrate-native-worker: a read thread terminated abnormally");
                std::process::abort();
            }
        }
        Some(clean)
    }

    /// Refuses new reads for a managed Restore that excludes new work,
    /// without ending any thread ([`Reads::admit`] ends it).
    pub fn exclude(&self) {
        self.shared.lock().excluding = true;
    }

    /// Accepts reads again once a managed Restore's client has settled its
    /// adoption, or its installation was refused before any service closed.
    pub fn admit(&self) {
        self.shared.lock().excluding = false;
    }

    /// Resumes a suspended service for `generation` with fresh threads,
    /// once every suspended thread ended with its connections closed
    /// cleanly, still refusing new reads until [`Reads::admit`]. Refused
    /// once retired.
    pub fn resume(&self, generation: &str) -> io::Result<()> {
        {
            let mut inner = self.shared.lock();
            if inner.retired {
                return Err(io::Error::other("the read service has retired"));
            }
            if !inner.suspended || inner.live > 0 || inner.close_failed {
                return Err(io::Error::other("the read service's suspension has not settled cleanly"));
            }
            inner.suspended = false;
            inner.excluding = true;
            generation.clone_into(&mut inner.generation);
            self.shared.retiring.store(false, Ordering::Release);
        }
        self.spawn()
    }

    /// Retires the service and waits for every read thread to finish its
    /// read and close its connection, however long that takes.
    pub fn join(&self) {
        self.retire();
        let handles = std::mem::take(&mut *self.handles());
        for handle in handles {
            if handle.join().is_err() {
                let _ = writeln!(io::stderr(), "creatorcrate-native-worker: a read thread terminated abnormally");
                std::process::abort();
            }
        }
    }

    /// Retires the service and waits until `deadline` at the latest for every
    /// read thread to finish its read and close its connection; joins the
    /// threads that ended and returns whether all of them did. A thread
    /// still in a read at the deadline is not joined: the process's exit
    /// ends it, and its connection's close is then not confirmed.
    pub fn join_by(&self, deadline: Instant) -> bool {
        self.retire();
        let mut inner = self.shared.lock();
        while inner.live > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            inner = self
                .shared
                .done
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let all = inner.live == 0;
        drop(inner);
        let handles = std::mem::take(&mut *self.handles());
        let mut running = Vec::new();
        for handle in handles {
            if all || handle.is_finished() {
                if handle.join().is_err() {
                    let _ = writeln!(io::stderr(), "creatorcrate-native-worker: a read thread terminated abnormally");
                    std::process::abort();
                }
            } else {
                running.push(handle);
            }
        }
        *self.handles() = running;
        all
    }

    /// Once retired: whether every read thread has ended and every read
    /// connection closed, during the session or at its end, without
    /// failure. False while any thread has not ended, so an unverified close
    /// is never reported as a clean one.
    pub fn closed_cleanly(&self) -> bool {
        let inner = self.shared.lock();
        (inner.retired || inner.suspended) && inner.live == 0 && !inner.close_failed
    }

    /// Reads being served now, and how many of them are Backup reads.
    #[cfg(test)]
    pub fn serving(&self) -> (usize, usize) {
        let inner = self.shared.lock();
        (inner.serving, inner.serving_backups)
    }

    /// Waits up to `timeout` until no read is queued or being served.
    #[cfg(test)]
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut inner = self.shared.lock();
        while !inner.queue.is_empty() || inner.serving > 0 {
            let now = Instant::now();
            if now >= deadline {
                return false;
            }
            inner = self
                .shared
                .done
                .wait_timeout(inner, deadline - now)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    #[cfg(test)]
    fn with_test_retention(
        database: &Path,
        generation: &str,
        ledger: Arc<Ledger>,
        retention: Duration,
    ) -> Reads {
        Reads::with_retention(database, generation, ledger, retention).unwrap()
    }
}

impl Drop for Reads {
    // Retires and joins only threads that have already ended: blocking here
    // could hold up the process's exit on a read that never returns, after
    // `join_by` gave up on it at the retirement's deadline.
    fn drop(&mut self) {
        self.join_by(Instant::now());
    }
}

impl Inner {
    fn unknown(&self, id: u64) -> Unknown {
        Unknown {
            expired: id > 0 && id < self.next,
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the service with expired results already removed.
    fn lock_pruned(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.lock();
        let now = Instant::now();
        let retention = self.retention;
        inner.entries.retain(|_, entry| match entry.state {
            State::Done(_, at) => now.saturating_duration_since(at) < retention,
            _ => true,
        });
        inner
    }
}

impl Inner {
    /// Takes the oldest queued read this thread may serve now: a Backup read
    /// only while fewer than [`BACKUP_READ_THREADS`] are served. Reads it may
    /// not serve yet keep their place.
    fn take(&mut self) -> Option<(u64, Work, &'static str, bool)> {
        loop {
            let backups_full = self.serving_backups >= BACKUP_READ_THREADS;
            let position = self
                .queue
                .iter()
                .position(|id| !backups_full || self.entries.get(id).is_none_or(|entry| !entry.backup))?;
            let id = self.queue.remove(position).expect("found above");
            let Some(entry) = self.entries.get_mut(&id) else {
                continue;
            };
            match std::mem::replace(&mut entry.state, State::Running) {
                State::Queued(work, unavailable) => return Some((id, work, unavailable, entry.backup)),
                other => entry.state = other,
            }
        }
    }
}

/// One read thread: serves the oldest queued read it may serve until the
/// service retires.
fn serve(shared: &Shared) {
    let mut store: Option<Store> = None;
    loop {
        let mut inner = shared.lock();
        let (id, work, unavailable, backup) = loop {
            if let Some(taken) = inner.take() {
                break taken;
            }
            if inner.retired || inner.suspended {
                drop(inner);
                close(shared, &mut store);
                let mut inner = shared.lock();
                inner.live -= 1;
                drop(inner);
                shared.done.notify_all();
                return;
            }
            inner = shared
                .work
                .wait(inner)
                .unwrap_or_else(PoisonError::into_inner);
        };
        inner.serving += 1;
        inner.serving_backups += usize::from(backup);
        drop(inner);
        let answer = run(shared, &mut store, work, unavailable)
            .map_err(|(code, message)| (code, bounded(message)));
        let mut inner = shared.lock();
        inner.serving -= 1;
        inner.serving_backups -= usize::from(backup);
        // The answer of a read released meanwhile is discarded with it.
        let discarded = match inner.entries.get(&id).map(|entry| entry.released) {
            Some(true) => inner.entries.remove(&id),
            Some(false) => {
                if let Some(entry) = inner.entries.get_mut(&id) {
                    entry.state = State::Done(answer, Instant::now());
                }
                None
            }
            None => None,
        };
        drop(inner);
        drop(discarded);
        shared.done.notify_all();
        // A Backup read queued behind this one may be served now, by any
        // thread.
        if backup {
            shared.work.notify_all();
        }
    }
}

fn run(shared: &Shared, store: &mut Option<Store>, work: Work, unavailable: &'static str) -> Answer {
    let read = match work {
        Work::Database(read) => read,
        Work::Backup(read) => {
            // No connection of the application database is opened or used.
            return match panic::catch_unwind(AssertUnwindSafe(|| read(&Serving { shared }))) {
                Ok(answer) => within(answer, unavailable),
                Err(_payload) => Err((unavailable, "the read failed unexpectedly".to_owned())),
            };
        }
    };
    let unreadable = |detail: String| (unavailable, format!("the database cannot be read: {detail}"));
    if store.is_none() {
        let generation = shared.lock().generation.clone();
        *store = Some(
            Store::open_reader(&shared.database, &generation)
                .map_err(|error| unreadable(error.to_string()))?,
        );
    }
    let connection = store.as_ref().expect("opened above");
    let answer = match panic::catch_unwind(AssertUnwindSafe(|| connection.read(read))) {
        Ok(Ok(answer)) => answer,
        Ok(Err(error)) => {
            close(shared, store);
            return Err(unreadable(error.to_string()));
        }
        Err(_payload) => {
            close(shared, store);
            return Err((unavailable, "the read failed unexpectedly".to_owned()));
        }
    };
    within(answer, unavailable)
}

/// `answer` if its result fits what its acceptance reserved.
fn within(answer: Answer, unavailable: &'static str) -> Answer {
    match answer {
        Ok(value) if serialized_within(&value) => Ok(value),
        Ok(_) => Err((unavailable, "the read's result exceeds its reserved size".to_owned())),
        Err(refusal) => Err(refusal),
    }
}

/// Closes the thread's connection, if it has one; a failed close is
/// reported and remembered, so the service is never reported closed cleanly
/// after it.
fn close(shared: &Shared, store: &mut Option<Store>) {
    if let Some(store) = store.take()
        && let Err(error) = store.close()
    {
        let _ = writeln!(io::stderr(), "creatorcrate-native-worker: a read connection did not close: {error}");
        shared.lock().close_failed = true;
    }
}

/// `message`, at most [`MAX_ERROR_BYTES`] long.
fn bounded(mut message: String) -> String {
    if message.len() > MAX_ERROR_BYTES {
        let mut end = MAX_ERROR_BYTES - 3;
        while !message.is_char_boundary(end) {
            end -= 1;
        }
        message.truncate(end);
        message.push_str("...");
    }
    message
}

fn serialized_within(value: &Value) -> bool {
    serde_json::to_vec(value).is_ok_and(|bytes| bytes.len() as u64 <= READ_RESULT_BYTES)
}

#[cfg(test)]
mod tests;
