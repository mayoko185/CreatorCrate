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
//! Backup listing stops at its next observation of the retirement), closes its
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
//! looks only at the managed Backup directory, so it is given no connection
//! and no read transaction of the application database: it never opens or
//! holds a live reader and never pins the live database's WAL checkpointing.
//! It opens and validates no Backup, but a listing passes every entry of the
//! directory, whose storage may be slow, so it is bounded within the service's own capacity rather than given any of
//! its own: at most [`BACKUP_READ_THREADS`] are served at once, fewer than
//! the read threads, and at most [`BACKUP_READS`] are held at once, fewer
//! than the read capacity, each counted from its acceptance until its entry
//! is gone (released, expired or discarded), so a completed result awaiting
//! release counts as much as one queued or served. A read thread serves the
//! oldest queued read it may serve, so an ordinary read never waits behind a
//! Backup read that may not be served yet, and Backup reads are served
//! oldest first among themselves. Its retirement is observed while it runs
//! ([`Serving::retirement`]): a listing ends once the service retires, and
//! is answered as unserved, never as a partial one. The look at a project
//! directory's ownership (`crate::ownership::recovery`) is one of these reads
//! for the same reason: it waits for the projects' storage, and reads the
//! database only in short snapshots of its own. Backup reads hold no capacity ordinary reads
//! cannot use while none is held.
//!
//! **Paged reads.** A read whose complete result may exceed one reply
//! ([`PagedRead`]) writes it into one storage of fixed capacity
//! ([`snapshot`]) inside its one read transaction, which closes before any
//! of it is delivered: what is delivered is one snapshot, however long its
//! delivery takes and whatever commits meanwhile. Its acceptance reserves
//! that complete storage, and at most [`PAGED_READS`] hold one at once,
//! half the read capacity. Its result is reported as `{ "delivery": "paged",
//! "bytes", "format" }` and then taken page by page, in order
//! ([`Reads::page_with`]), until it is released or expires, [`READ_RETENTION`]
//! after its completion, which taking a page never extends. The thread that
//! wrote it is free from its completion on, and the service's lock is never
//! held while a result is written.
//!
//! A paged read that fails returns its reservation at once and keeps only its
//! failure, which its client is told like any other
//! (`read_snapshot_too_large` for a result beyond the ceiling: it is never
//! shortened). Retirement and suspension end a paged read between two of its
//! records and discard every retained result, so none outlives the database
//! generation it was read from.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::jobs::resources::{PAGED_READ_BYTES, PAGED_READS, READ_RESULT_BYTES, READS, SNAPSHOT_TABLE_BYTES};
use crate::jobs::{Class, Ledger, Need, Reservation, Resource};
use crate::persistence::{StopSignal, Store};

pub mod snapshot;

use snapshot::{Halt, Snapshot};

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
/// The version of the retained records' format ([`snapshot`]).
pub const SNAPSHOT_FORMAT: u64 = 1;
/// A result beyond the ceiling of a retained one.
pub const SNAPSHOT_TOO_LARGE: &str = "read_snapshot_too_large";
/// The storage of a result could not be allocated.
pub const SNAPSHOT_ALLOCATION_FAILED: &str = "read_snapshot_allocation_failed";

/// A read's answer: its result, or the error code and message its client
/// receives.
pub type Answer = Result<Value, (&'static str, String)>;
/// One read: given the read thread's connection, inside one read
/// transaction.
pub type Read = Box<dyn FnOnce(&Store) -> Answer + Send>;
/// One Backup read: given no database connection, only what it observes of
/// the service ([`Serving`]).
pub type BackupRead = Box<dyn FnOnce(&Serving<'_>) -> Answer + Send>;
/// One read whose complete result is retained and delivered in pages: given
/// the read thread's connection, inside one read transaction, and the
/// storage it writes to.
pub type PagedRead = Box<dyn FnOnce(&Store, &mut Snapshot<'_>) -> Result<(), Halt> + Send>;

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
}

/// What an accepted read runs.
enum Work {
    Database(Read),
    Backup(BackupRead),
    Paged(PagedRead),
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

/// One page of a retained result: its records as they are stored, each ended
/// by a line feed, and where the next page starts.
#[derive(Clone, Copy, Debug)]
pub struct Page<'a> {
    pub records: &'a [u8],
    pub next: u64,
}

/// Why no page was delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRefused {
    Unknown(Unknown),
    /// The read retains no paged result, or the page is not its next one.
    Invalid,
}

/// One retained result: complete, never written again, and delivered from
/// `next` on.
struct SnapshotSlot {
    read: u64,
    completed: Instant,
    next: usize,
    bytes: Vec<u8>,
}

/// The service's retained results, inline, with the reservation that holds
/// the table itself for the service's lifetime. A paged read occupies a slot
/// only while it holds its own reservation, so one is always free for it.
struct SnapshotTable {
    slots: [Option<SnapshotSlot>; PAGED_READS],
    _reservation: Reservation,
}

#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
const _: () = {
    assert!(size_of::<Instant>() == 16 && size_of::<Vec<u8>>() == 24);
    assert!(size_of::<SnapshotSlot>() == 56 && size_of::<Option<SnapshotSlot>>() == 56);
    assert!(size_of::<SnapshotTable>() as u64 == SNAPSHOT_TABLE_BYTES);
};

impl SnapshotTable {
    fn of(&mut self, read: u64) -> Option<&mut Option<SnapshotSlot>> {
        self.slots.iter_mut().find(|slot| slot.as_ref().is_some_and(|slot| slot.read == read))
    }

    fn take(&mut self, read: u64) -> Option<SnapshotSlot> {
        self.of(read).and_then(Option::take)
    }

    fn put(&mut self, slot: SnapshotSlot) {
        let free = self.slots.iter_mut().find(|slot| slot.is_none());
        *free.expect("a paged read's reservation leaves it a slot") = Some(slot);
    }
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
    /// A read whose result is retained in pages, counted against
    /// [`PAGED_READS`] while it holds its reservation.
    paged: bool,
    /// Released with the entry, or, for a paged read that failed, with its
    /// storage: only its failure is kept then.
    reservation: Option<Reservation>,
}

impl Entry {
    /// Returns the reservation of a paged read that will never write its
    /// result: only its failure is kept.
    fn release_unwritten(&mut self) {
        if self.paged {
            self.reservation = None;
        }
    }
}

/// What a completed read thread's work leaves: an answer, with the storage
/// of a paged read's result.
type Served = Result<(Value, Option<Vec<u8>>), (&'static str, String)>;

struct Inner {
    next: u64,
    queue: VecDeque<u64>,
    entries: HashMap<u64, Entry>,
    snapshots: SnapshotTable,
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
        let table = ledger
            .reserve(Class::Ordinary, &[(Resource::Reads, Need::new(0, SNAPSHOT_TABLE_BYTES))])
            .map_err(|_| io::Error::other("the read service's fixed capacity is not available"))?;
        let shared = Arc::new(Shared {
            database: database.to_owned(),
            ledger,
            retention,
            retiring: Arc::new(AtomicBool::new(false)),
            inner: Mutex::new(Inner {
                next: 1,
                queue: VecDeque::with_capacity(READS),
                entries: HashMap::with_capacity(READS),
                snapshots: SnapshotTable { slots: [const { None }; PAGED_READS], _reservation: table },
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

    /// Accepts the paged read `read`, answered with `unavailable` and the
    /// reason if the database cannot be read, and returns its number. Refused
    /// for capacity also while [`PAGED_READS`] hold a result or are to write
    /// one.
    pub fn submit_paged(&self, unavailable: &'static str, read: PagedRead) -> Result<u64, Refused> {
        self.accept(unavailable, Work::Paged(read))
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
        // A failed paged read has returned its reservation, but its failure
        // still takes one of the places the service keeps its entries in.
        if inner.entries.len() >= READS {
            return Err(Refused::Capacity);
        }
        let paged = matches!(work, Work::Paged(_));
        let storing = |entry: &&Entry| entry.paged && entry.reservation.is_some();
        if paged && inner.entries.values().filter(storing).count() >= PAGED_READS {
            return Err(Refused::Capacity);
        }
        let bytes = if paged { PAGED_READ_BYTES } else { READ_RESULT_BYTES };
        let reservation = self
            .shared
            .ledger
            .reserve(Class::Ordinary, &[(Resource::Reads, Need::new(1, bytes))])
            .map_err(|_| Refused::Capacity)?;
        let id = inner.next;
        inner.next += 1;
        inner.entries.insert(
            id,
            Entry {
                state: State::Queued(work, unavailable),
                released: false,
                backup,
                paged,
                reservation: Some(reservation),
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

    /// Gives `consume` the page of read `id`'s retained result at `offset`,
    /// which must be where the last page ended (0 for the first), borrowed
    /// while the service's lock is held under the rules of
    /// [`Reads::query_with`]. A page is delivered once; the retention runs
    /// from the completion, whenever pages are taken.
    pub fn page_with<R>(&self, id: u64, offset: u64, consume: impl FnOnce(Page<'_>) -> R) -> Result<R, PageRefused> {
        let mut inner = self.shared.lock_pruned();
        if inner.entries.get(&id).is_none_or(|entry| entry.released) {
            return Err(PageRefused::Unknown(inner.unknown(id)));
        }
        let slot = inner.snapshots.of(id).and_then(Option::as_mut).ok_or(PageRefused::Invalid)?;
        if offset != slot.next as u64 || slot.next >= slot.bytes.len() {
            return Err(PageRefused::Invalid);
        }
        let records = snapshot::page(&slot.bytes, slot.next);
        let next = slot.next + records.len();
        let consumed = consume(Page { records, next: next as u64 });
        slot.next = next;
        Ok(consumed)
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
        let retained = inner.snapshots.take(id);
        inner.queue.retain(|queued| *queued != id);
        drop(inner);
        drop((retained, entry));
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
                entry.release_unwritten();
                entry.state = State::Done(
                    Err((
                        "read_unavailable",
                        "the session ended before the read was served".to_owned(),
                    )),
                    now,
                );
            }
        }
        let discarded = inner.discard_retained("the session ended before the result was delivered");
        drop(inner);
        drop(discarded);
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
                entry.release_unwritten();
                entry.state = State::Done(
                    Err(("read_unavailable", "the application database is being replaced".to_owned())),
                    now,
                );
            }
        }
        let discarded = inner.discard_retained("the application database is being replaced");
        drop(inner);
        drop(discarded);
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

    /// Takes every retained result, answering its read as unavailable with
    /// `reason`, for the caller to drop once it holds no lock.
    fn discard_retained(&mut self, reason: &str) -> [Option<(SnapshotSlot, Option<Reservation>)>; PAGED_READS] {
        let now = Instant::now();
        std::array::from_fn(|index| {
            let slot = self.snapshots.slots[index].take()?;
            let reservation = self.entries.get_mut(&slot.read).and_then(|entry| {
                entry.state = State::Done(Err(("read_unavailable", reason.to_owned())), now);
                entry.reservation.take()
            });
            Some((slot, reservation))
        })
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Locks the service with expired results already removed. The storage
    /// of an expired paged result is released without the lock.
    fn lock_pruned(&self) -> MutexGuard<'_, Inner> {
        let mut inner = self.lock();
        let now = Instant::now();
        let retention = self.retention;
        let expired: [Option<SnapshotSlot>; PAGED_READS] = std::array::from_fn(|index| {
            inner.snapshots.slots[index]
                .take_if(|slot| now.saturating_duration_since(slot.completed) >= retention)
        });
        if expired.iter().any(Option::is_some) {
            let entries = expired.each_ref().map(|slot| slot.as_ref().and_then(|slot| inner.entries.remove(&slot.read)));
            drop(inner);
            drop((expired, entries));
            inner = self.lock();
        }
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
        let completed = Instant::now();
        let mut inner = shared.lock();
        inner.serving -= 1;
        inner.serving_backups -= usize::from(backup);
        let ending = inner.retired || inner.suspended;
        // The answer of a read released meanwhile is discarded with it, and
        // the storage and reservation of a paged read that retains no result
        // are released: all of it once the lock is.
        let mut unused = (None, None);
        let discarded = match inner.entries.get(&id).map(|entry| entry.released) {
            Some(true) => {
                unused.0 = answer.ok().and_then(|(_, bytes)| bytes);
                inner.entries.remove(&id)
            }
            Some(false) => {
                let (answer, retained) = match answer {
                    Ok((_, Some(bytes))) if ending => {
                        unused.0 = Some(bytes);
                        (Err(("read_unavailable", "the session ended before the result was delivered".to_owned())), None)
                    }
                    Ok((value, bytes)) => (Ok(value), bytes),
                    Err(failure) => (Err(failure), None),
                };
                if let Some(entry) = inner.entries.get_mut(&id) {
                    if entry.paged && retained.is_none() {
                        unused.1 = entry.reservation.take();
                    }
                    entry.state = State::Done(answer, completed);
                }
                if let Some(bytes) = retained {
                    inner.snapshots.put(SnapshotSlot { read: id, completed, next: 0, bytes });
                }
                None
            }
            None => None,
        };
        drop(inner);
        drop((unused, discarded));
        shared.done.notify_all();
        // A Backup read queued behind this one may be served now, by any
        // thread.
        if backup {
            shared.work.notify_all();
        }
    }
}

fn run(shared: &Shared, store: &mut Option<Store>, work: Work, unavailable: &'static str) -> Served {
    match work {
        Work::Database(read) => {
            let answer = transacted(shared, store, unavailable, read)?;
            within(answer, unavailable).map(|value| (value, None))
        }
        Work::Backup(read) => {
            // No connection of the application database is opened or used.
            match panic::catch_unwind(AssertUnwindSafe(|| read(&Serving { shared }))) {
                Ok(answer) => within(answer, unavailable).map(|value| (value, None)),
                Err(_payload) => Err((unavailable, "the read failed unexpectedly".to_owned())),
            }
        }
        Work::Paged(read) => {
            // The storage first: nothing waits for memory inside a transaction.
            let mut snapshot = reserve_snapshot(shared).ok_or_else(|| {
                (SNAPSHOT_ALLOCATION_FAILED, "the memory of a complete result is not available; try again shortly".to_owned())
            })?;
            let written = transacted(shared, store, unavailable, |connection: &Store| read(connection, &mut snapshot))?;
            match written {
                Ok(()) => {
                    let bytes = snapshot.into_bytes();
                    let value = json!({ "delivery": "paged", "bytes": bytes.len(), "format": SNAPSHOT_FORMAT });
                    Ok((value, Some(bytes)))
                }
                Err(Halt::TooLarge) => Err((
                    SNAPSHOT_TOO_LARGE,
                    format!("the complete result exceeds {} bytes", snapshot::CEILING_BYTES),
                )),
                Err(Halt::Busy) => {
                    Err((SNAPSHOT_ALLOCATION_FAILED, "what the read holds beside its result is not available; try again shortly".to_owned()))
                }
                Err(Halt::Stopped) => {
                    Err(("read_unavailable", "the session ended before the read was complete".to_owned()))
                }
                Err(Halt::Refused(code, message)) => Err((code, message.to_owned())),
                Err(Halt::Database(error)) => {
                    close(shared, store);
                    Err((unavailable, format!("the database cannot be read: {error}")))
                }
            }
        }
    }
}

fn reserve_snapshot(shared: &Shared) -> Option<Snapshot<'_>> {
    #[cfg(test)]
    if tests::paged::refuse_allocation(&shared.database) {
        return None;
    }
    Snapshot::reserve(&shared.retiring).map(|snapshot| snapshot.charging(&shared.ledger))
}

/// Runs `read` in one read transaction of the thread's connection, opened if
/// it has none. The transaction has ended when this returns.
fn transacted<T>(
    shared: &Shared,
    store: &mut Option<Store>,
    unavailable: &'static str,
    read: impl FnOnce(&Store) -> T,
) -> Result<T, (&'static str, String)> {
    let unreadable = |detail: String| (unavailable, format!("the database cannot be read: {detail}"));
    if store.is_none() {
        let generation = shared.lock().generation.clone();
        *store = Some(
            Store::open_reader(&shared.database, &generation)
                .map_err(|error| unreadable(error.to_string()))?,
        );
    }
    let connection = store.as_ref().expect("opened above");
    match panic::catch_unwind(AssertUnwindSafe(|| connection.read(read))) {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(error)) => {
            close(shared, store);
            Err(unreadable(error.to_string()))
        }
        Err(_payload) => {
            close(shared, store);
            Err((unavailable, "the read failed unexpectedly".to_owned()))
        }
    }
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
