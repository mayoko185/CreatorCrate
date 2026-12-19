//! The session's native database write owner: one per worker session and
//! database generation, independent of the execution workers, holding the
//! only writable store it uses ([`Source`]). It attempts the database writes
//! of waiting continuations (`Wait::Write`), each in one `Store::attempt`
//! transaction, and delivers each continuation back to its job with a typed
//! completion ([`Written`]).
//!
//! **Prompt contention.** Every store the owner uses reports contention at
//! once (`Store::make_prompt`), whether it opened the store itself
//! (`Store::open_writer`), was handed one already open by the session's
//! exclusive startup, or reopened one after a recoverable failure; the
//! policy is set before the store's first attempt. A database another
//! connection holds therefore answers at once, from opening and configuration
//! on, and the owner serves other eligible requests meanwhile; no worker and
//! no other request waits for it.
//!
//! **Typed decisions.** An attempt returns its decision as a typed value
//! ([`Decision`]) and changes nothing of its continuation
//! (`Continuation::write` takes it shared), so only the decision of the
//! attempt that committed reaches the continuation ([`WriteOutcome::Committed`]):
//! a rolled-back attempt leaves nothing behind. An attempt is made again only
//! when its failure is recoverable, and must then recognize its own committed
//! effect from the authoritative records, so a commit whose confirmation was
//! lost is reconciled by the next attempt; a write that cannot is never
//! attempted again after such a commit ("Uncertain commits of writes without
//! a record of their own").
//!
//! **Infrastructure failures** (AP-09) are classified (`Failure`). Contention
//! is attempted again after a pause that doubles up to [`PAUSE_MAX`]. A
//! recoverable storage, write-ahead log, capacity or interruption failure
//! also closes the store, which is reopened, promptly and after the same
//! kind of pause, before the request is attempted again (until a
//! retirement's drain ends: "No opening after the drain"): such a failure is
//! never latched as the session's. Any number of such attempts establishes
//! nothing and is no failure; the request waits for them until it settles
//! or the session retires. A failure that attempting again does not address
//! is never attempted again: the request's own (a conflicting authoritative
//! record, another persistent failure such as a constraint, a panicking
//! attempt, whose transaction was rolled back as it unwound) is its alone,
//! delivered at once, and the owner goes on serving every other request. A
//! failure at the commit itself says so, as the commit may have taken
//! effect.
//!
//! **`SQLITE_LOCKED`** (SET-02) is a lock within the owner's connection,
//! never the database's: the store is closed and reopened, as after a
//! recoverable failure, and the request that met it is attempted again on
//! the reopened connection, reconciling its own effect from the records as
//! every attempt does. A reopened connection holds nothing of the old one's
//! state, so the same failure met there is reproducible: it is that
//! request's own failure, delivered as such, and the owner goes on. No count
//! of attempts decides this, and nothing latches.
//!
//! **Invalid authority.** A failure that invalidates the database authority
//! itself (`Failure::invalidates_authority`: a retired or invalid
//! generation, corruption, a database that cannot be written, a
//! configuration or schema native writes cannot use), met by an attempt, or
//! a store that cannot be opened for a reason that persists, latches the
//! owner. First the engine closes physical issue under that generation
//! (`Shared::invalidate_authority`, as retirement closes it), so no
//! consequential call starts afterwards whose outcome would have to be
//! recorded under it; a call already issued keeps its permit and returns
//! its outcome. Then the store is closed and no further attempt is made
//! through it or through any store it would open again, so nothing more is
//! written under that authority, and every request it holds and every later
//! one is delivered at once: one attempted with its last failure, any other
//! refused unattempted ([`Refusal`]). Only this owner's authority is
//! latched: another generation's work and every unrelated job go on.
//!
//! **Known physical outcomes** (AP-09, AR-04, SET-01). A request whose
//! continuation records the outcome of a physical call already issued or
//! withheld (`Continuation::records_outcome`) is held through every
//! recoverable failure, its uncertainty sticky, and attempted again
//! automatically until it commits or the retirement's drain ends it; the
//! physical call is never issued again, and nothing but the owner's own
//! pacing is needed for it: no admission, polling or worker. A failure that
//! attempting again does not address, or invalid authority, delivers it at
//! once like any other request, with its failure's class and whether a
//! commit may have applied ([`Written::disposition`], [`Unrecorded`]): its
//! continuation then ends its job with a typed unresolved result carrying
//! the actual physical outcome, never presenting it as a failed effect, and
//! the job's ownership, grants and reservations are released with it. The
//! durable records stay as the admission left them, the call pending and
//! protected, and recovery can acquire the operation again within the same
//! session wherever the authority is still valid. Nothing is kept
//! unattempted: the in-memory outcome survives only as that job's retained
//! result, never the process.
//!
//! **Uncertain commits of writes without a record of their own.** A write
//! whose continuation cannot recognize its own committed effect from the
//! records (`Continuation::retries_uncertain` is `false`: an unkeyed
//! relative or overwriting change, such as a category rename or move) is
//! attempted again only after a failure known to precede its commit. Once
//! an attempt's commit itself fails, so that it may have taken effect, the
//! request is delivered at once ([`WriteOutcome::Failed`], disposition
//! [`Disposition::Uncertain`]) and never attempted again: a repetition could
//! apply it twice or overwrite a later change, and no later read can tell
//! its own effect from another request's. The store is closed and reopened
//! as after any such failure, so the owner keeps serving every other
//! request; nothing waits for the uncertainty to be resolved. Every other
//! write keeps the default and is reconciled by its next attempt as above.
//!
//! **Order and fairness.** Pending requests are served oldest eligible first
//! within their class ([`WriteClass`]); while both classes have an eligible
//! request, settlement and other writes take turns.
//!
//! **Authority.** Before every attempt the owner confirms with the job table
//! that the job still waits for this request, and that the generation and
//! operation the continuation names are the owner's generation and the
//! job's own operation ([`Refusal`]); `Store::attempt` checks the generation
//! again in the transaction itself.
//!
//! **Bounds.** A request is accepted only with a database request unit
//! (`Resource::DatabaseRequests`), and the pending storage is allocated once,
//! for every unit there is, so accepting or deferring a request never
//! allocates.
//!
//! **Failure containment.** A failure of the owner's thread outside an
//! attempt stops the process, as a failure of an execution thread outside a
//! job body does (`fail_stop`): its requests would otherwise wait forever.
//! The durable records are what recovery relies on afterwards.
//!
//! **Status.** While a request waits, its job reports it as accepted and not
//! yet attempted, or as deferred after a recoverable failure of a named
//! class (it is always attempted again automatically), noting whether the
//! store was closed to be reopened and whether an attempt's commit may
//! already have taken effect (`crate::jobs::WriteView`). A request that will
//! never be attempted again is never reported waiting: it was delivered.
//! Its completion carries the same knowledge
//! ([`Written::uncertain`]), from which [`Written::disposition`] tells a
//! commit, a refusal before any attempt, a request known not to have
//! committed, an uncertain commit awaiting reconciliation from the records,
//! a persistent infrastructure failure and invalid or retired authority
//! apart. A business refusal is never among them: it is a committed attempt's
//! typed decision.
//!
//! **Retirement (AP-10, AR-04).** Retirement is not a cancellation of
//! settlement. Once the session's retirement begins ([`Writer::retire`]) and
//! until its drain deadline, the owner goes on attempting every request it
//! holds, at the same pace and with the same reopening of the store as
//! before, and accepts settlement requests ([`WriteClass::Settlement`]):
//! recording a returned physical outcome or completing an owned operation
//! needs no ordinary admission. Only an ordinary request submitted after the
//! retirement began is refused unattempted ([`Refusal::Retired`]): it is new
//! work that never started, so it is known not applied. A held request whose
//! attempt may have committed keeps its uncertainty and is reconciled by its
//! next attempt from the records, exactly as before. At the drain deadline
//! every request still held is delivered unsettled ([`WriteOutcome::Unsettled`]
//! with its last failure, or [`WriteOutcome::NotAttempted`]) and recorded as
//! abandoned ([`Abandoned`]) for the session's retirement report, and every
//! later submission is refused. The owner ends once the engine says nothing
//! more can come ([`Writer::close`]) and it holds nothing, closing its store;
//! its client waits for that no longer than the retirement's deadline
//! ([`Writer::join_by`]).
//!
//! **Interruption at the drain's end.** An attempt under way is not
//! interrupted because retirement began: ordinary and settlement attempts
//! alike go on through the drain. When the retirement begins, its drain's
//! end, the same instant the owner's state holds, is recorded in the
//! attempts' interruption ([`Writer::retire`]), so the attempt under way,
//! and every later one, observes that end itself: in its own loops and,
//! through SQLite's progress handler, inside the statements it executes
//! (`crate::persistence`, "Interruption"). This needs no waiting client and
//! no thread of its own, so it holds while the client stays connected
//! through a graceful shutdown (`Engine::shutdown_within`) as when it has
//! gone. Once the drain has ended, the retirement's client, at its
//! beginning if it begins already expired (`Engine::begin_retirement`),
//! through the engine's drain-expiry transition (`Engine::join_by`) or in
//! its own wait for the owner ([`Writer::join_by`]), even one that begins at
//! or after the deadline, also asks the attempt under way to stop
//! explicitly ([`Writer::interrupt_drained`]); an attempt that begins after
//! that is asked to stop before it begins. The owner publishes each attempt,
//! with its connection's SQLite interruption handle, in its state before the
//! attempt begins and withdraws it in the same lock once the attempt
//! returns, so an explicit request is never lost between publication and
//! the first statement, and never reaches a later attempt or another
//! connection. As SQLite discards an interruption that arrives while no
//! statement runs, the waiting client renews it every [`INTERRUPT_AGAIN`]
//! until the attempt returns. An interrupted attempt failed before its
//! commit, so its transaction was rolled back: it is ended as every request
//! the drain ends is, unsettled with its failure, never attempted again. An
//! attempt whose commit was already issued keeps its committed or uncertain
//! outcome. None of this stops storage I/O already under way, so an attempt
//! may still be running at the deadline, and is reported so.
//!
//! **No opening after the drain.** Once the drain has ended nothing more is
//! attempted, so the owner opens no store any more: a failure met then,
//! the drain's own interruption included, keeps the store for the owner's
//! final close instead of closing it to reopen, and an opening scheduled
//! before the drain ended does not begin after it. A store's close that
//! fails, at the end, to reopen, after a handed-over store could not be made
//! prompt, or once the store's authority was found invalid, is reported
//! ([`Writer::closed_cleanly`]), never discarded.

use std::any::Any;
use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rusqlite::InterruptHandle;

use super::resources::Reservation;
use super::{Continuation, Identity, Shared};
use crate::persistence::{Attempted, Failure, Interruption, PersistenceError, Store};

/// The first pause of a deferred attempt or opening; each further pause
/// doubles, up to [`PAUSE_MAX`]. Provisional implementation values.
const PAUSE_FIRST: Duration = Duration::from_millis(50);
const PAUSE_MAX: Duration = Duration::from_secs(1);
/// How often the retirement's client renews SQLite's interruption of an
/// attempt still under way after the drain ended, since SQLite discards one
/// that arrives between statements. An internal observation interval within
/// the existing deadline, not a limit: it ends and extends nothing.
pub(super) const INTERRUPT_AGAIN: Duration = PAUSE_FIRST;
/// The most text a failed attempt's [`Fault::detail`] keeps.
pub(crate) const FAULT_DETAIL_BYTES: usize = 1024;

/// The service class of a write request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteClass {
    /// Settlement of what is already under way: recording a physical
    /// outcome, completing or settling an owned operation.
    Settlement,
    /// Every other write.
    Ordinary,
}

/// The identity of one write request: the session that accepted it and its
/// sequence within that session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RequestId {
    pub session: u64,
    pub sequence: u64,
}

/// The typed decision of one committed write attempt, which only the domain
/// that made the attempt interprets.
pub struct Decision(Option<Box<dyn Any + Send>>);

impl Decision {
    /// An attempt whose commit is all it establishes.
    pub fn none() -> Decision {
        Decision(None)
    }

    pub fn new<T: Any + Send>(value: T) -> Decision {
        Decision(Some(Box::new(value)))
    }

    /// The decision as a `T`, or `None` if it is not one.
    pub fn take<T: Any>(self) -> Option<T> {
        self.0?.downcast::<T>().ok().map(|value| *value)
    }
}

impl fmt::Debug for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Decision(..)" } else { "Decision(none)" })
    }
}

/// The completion of a `Wait::Write`.
#[derive(Debug)]
pub struct Written {
    /// `None` when the request was refused before it was accepted.
    #[cfg_attr(not(test), expect(dead_code, reason = "identifies the request to tests and diagnostics only"))]
    pub request: Option<RequestId>,
    pub outcome: WriteOutcome,
    /// Whether an attempt of the request before this outcome failed at its
    /// commit, so that it may have taken effect: a committed outcome then
    /// rests on the committed attempt having recognized it from the records,
    /// and any other outcome is uncertain.
    pub uncertain: bool,
    /// The reservation the request carried, given back.
    pub reservation: Reservation,
}

/// What a completed write request established, as its client may be told
/// it (WP2-R1 F7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disposition {
    /// The transaction committed.
    Committed,
    /// It certainly did not commit: never attempted, or every attempt failed
    /// before its commit, for a failure that persists (`class`).
    NotApplied(Option<Failure>),
    /// It may have committed: only the authoritative records establish
    /// whether it did.
    Uncertain,
    /// The authority it names is invalid: a generation that is not the
    /// owner's, or an operation its job does not own.
    Unauthorized,
}

impl Disposition {
    pub fn name(self) -> &'static str {
        match self {
            Disposition::Committed => "committed",
            Disposition::NotApplied(_) => "not_applied",
            Disposition::Uncertain => "uncertain",
            Disposition::Unauthorized => "unauthorized",
        }
    }
}

impl Written {
    pub fn disposition(&self) -> Disposition {
        match &self.outcome {
            WriteOutcome::Committed(_) => Disposition::Committed,
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault)
                if fault.uncertain || self.uncertain =>
            {
                Disposition::Uncertain
            }
            _ if self.uncertain => Disposition::Uncertain,
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault)
                if fault.class == Failure::Generation =>
            {
                Disposition::Unauthorized
            }
            WriteOutcome::Failed(fault) | WriteOutcome::Unsettled(fault) => {
                Disposition::NotApplied(Some(fault.class))
            }
            WriteOutcome::NotAttempted(Refusal::Unauthorized | Refusal::GenerationMismatch) => {
                Disposition::Unauthorized
            }
            WriteOutcome::NotAttempted(Refusal::Invalid(class)) => Disposition::NotApplied(Some(*class)),
            // Never attempted, so certainly not applied: retirement refused
            // new work, or ended the request at the drain deadline unattempted.
            WriteOutcome::NotAttempted(_) => Disposition::NotApplied(None),
        }
    }
}

/// Why the owner handed back a write without committing it, as the typed
/// unresolved result of a known physical outcome reports it (SET-01).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unresolved {
    /// A failure of the request's own that attempting again does not
    /// address: a contradicting authoritative record, a constraint, a
    /// panicking attempt, `SQLITE_LOCKED` met again on a reopened connection.
    Request,
    /// The authority it records under is permanently invalid: a retired or
    /// invalid generation, corruption, a database that cannot be written or
    /// is configured as native writes cannot use, or a store that cannot be
    /// opened for a reason that persists.
    Authority,
    /// Retirement ended it: refused once the drain began or ended, or held
    /// after a recoverable failure when the drain ended.
    Retired,
    /// Refused before any attempt for another reason: an operation its job
    /// does not own, no write owner, no request unit.
    Refused,
}

impl Unresolved {
    pub fn name(self) -> &'static str {
        match self {
            Unresolved::Request => "request",
            Unresolved::Authority => "authority",
            Unresolved::Retired => "retired",
            Unresolved::Refused => "refused",
        }
    }
}

/// The database settlement of a write that did not commit, kept apart from
/// the physical outcome it was to record: how far it is known
/// (`disposition`), why it ended (`unresolved`), the class of its last
/// failure, whether an attempt's commit may have taken effect, and the
/// bounded detail of its last failure or refusal. Only the authoritative
/// records establish what an uncertain one did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unrecorded {
    pub disposition: Disposition,
    pub unresolved: Unresolved,
    pub failure: Option<Failure>,
    /// The request's own earlier failure, where the owner's invalid
    /// authority then ended it (`Fault::earlier`).
    pub earlier: Option<Failure>,
    pub uncertain: bool,
    pub detail: String,
}

impl Unrecorded {
    /// What `outcome`, a write completed with `disposition` after earlier
    /// attempts that were `uncertain`, established short of a commit; `None`
    /// for a committed one. The last failure's detail is moved, not copied.
    pub fn new(outcome: WriteOutcome, disposition: Disposition, uncertain: bool) -> Option<Unrecorded> {
        let earlier = match &outcome {
            WriteOutcome::Failed(fault) => fault.earlier,
            _ => None,
        };
        let (unresolved, failure, uncertain, detail) = match outcome {
            WriteOutcome::Committed(_) => return None,
            // A request the owner's latch ended is the authority's, whatever
            // failed before it; a recoverable class is delivered as failed
            // only in that way for a known outcome's recording, which is
            // always attempted again after an uncertain commit
            // (`Continuation::retries_uncertain`).
            WriteOutcome::Failed(fault) => (
                if fault.earlier.is_some() || fault.class.invalidates_authority() || fault.class.recoverable() {
                    Unresolved::Authority
                } else {
                    Unresolved::Request
                },
                Some(fault.class),
                uncertain || fault.uncertain,
                fault.detail,
            ),
            WriteOutcome::Unsettled(fault) => {
                (Unresolved::Retired, Some(fault.class), uncertain || fault.uncertain, fault.detail)
            }
            WriteOutcome::NotAttempted(refusal) => {
                let (unresolved, failure) = match &refusal {
                    Refusal::Invalid(class) => (Unresolved::Authority, Some(*class)),
                    Refusal::GenerationMismatch => (Unresolved::Authority, Some(Failure::Generation)),
                    Refusal::Unavailable(_) => (Unresolved::Authority, None),
                    Refusal::Retired => (Unresolved::Retired, None),
                    Refusal::Unauthorized | Refusal::NoWriter | Refusal::Unreserved => (Unresolved::Refused, None),
                };
                let detail = match refusal {
                    Refusal::Unavailable(why) => why,
                    refusal => format!("not attempted: {refusal:?}"),
                };
                (unresolved, failure, uncertain, detail)
            }
        };
        Some(Unrecorded {
            disposition,
            unresolved,
            failure,
            earlier,
            uncertain,
            detail,
        })
    }
}

/// Why an attempt, or the last attempt of a request, did not commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fault {
    pub class: Failure,
    /// The failure was the commit's own, so the transaction may have taken
    /// effect: only the authoritative records establish whether it did.
    pub uncertain: bool,
    pub detail: String,
    /// Set where the owner's invalid authority ended a request it held after
    /// failures of the request's own: the class of the last of them, while
    /// `class` is the latch's, the actual terminal cause, so the request is
    /// never reported as ended by its own earlier failure.
    pub earlier: Option<Failure>,
}

#[derive(Debug)]
pub enum WriteOutcome {
    /// The transaction committed, with the decision of the attempt that
    /// committed it.
    Committed(Decision),
    /// The last attempt failed for a reason attempting again does not
    /// address.
    Failed(Fault),
    /// The retirement's drain ended before a recoverable failure passed:
    /// nothing was established, unless the fault, or an earlier attempt
    /// ([`Written::uncertain`]), is uncertain.
    Unsettled(Fault),
    /// Nothing was attempted.
    NotAttempted(Refusal),
}

/// Why a write request was not attempted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The request carried no database request unit of this engine.
    Unreserved,
    /// The continuation names an operation its job does not own.
    Unauthorized,
    /// The continuation names another generation than the owner's, or the
    /// database is no longer the owner's generation.
    GenerationMismatch,
    /// The session has no write owner.
    NoWriter,
    /// The owner's store cannot be opened for a reason that persists.
    Unavailable(String),
    /// An attempt or an opening found the owner's authority invalid, for
    /// this class (`Failure::invalidates_authority`): nothing is attempted
    /// through its store any more. A retired generation is
    /// [`Refusal::GenerationMismatch`].
    Invalid(Failure),
    /// Retirement refused it: an ordinary request submitted once retirement
    /// began, any request submitted after its drain, or one held unattempted
    /// when the drain ended.
    Retired,
}

/// A request the owner ended unsettled when the retirement's drain ended,
/// as the session's retirement report names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Abandoned {
    pub job: u64,
    pub sequence: u64,
    pub class: WriteClass,
    pub operation: Option<Arc<str>>,
    pub phase: &'static str,
    /// The class of its last failed attempt, if it was attempted.
    pub last: Option<Failure>,
    /// Whether an attempt's commit may have taken effect.
    pub uncertain: bool,
    /// Whether it recorded the outcome of a physical call already issued
    /// or withheld (`Continuation::records_outcome`), which its continuation
    /// hands back unrecorded.
    pub outcome: bool,
}

/// Where the owner's store comes from.
pub(super) enum Source {
    /// Opened by the owner itself, promptly ([`Store::open_writer`]).
    Open(PathBuf),
    /// Handed over, already open; the owner makes it prompt before its first
    /// attempt.
    Store(Store),
}

/// What the owner has done, for verification.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub attempts: u64,
    pub deferred: u64,
    pub committed: u64,
    pub failed: u64,
    pub open_attempts: u64,
    pub open_deferred: u64,
    /// Stores closed after a recoverable failure or `SQLITE_LOCKED`, to be
    /// opened again.
    pub reopens: u64,
    /// Openings that met `SQLITE_LOCKED` and were deferred to a fresh
    /// connection.
    pub open_locked: u64,
    /// Attempts asked to stop because the retirement's drain ended, before
    /// they began or while they ran.
    pub interrupted: u64,
    /// SQLite interruptions requested of attempts under way, renewals
    /// included.
    pub interrupts: u64,
}

struct Pending {
    request: RequestId,
    job: u64,
    identity: Identity,
    class: WriteClass,
    continuation: Box<dyn Continuation>,
    reservation: Reservation,
    /// When it may be attempted next.
    eligible: Instant,
    pause: Duration,
    /// The last recoverable failure of an attempt, if any was made.
    last: Option<Fault>,
    /// Whether any attempt failed at its commit ([`Written::uncertain`]).
    uncertain: bool,
    /// Set once an attempt met `SQLITE_LOCKED` and the store was closed to
    /// be reopened: the same failure on a reopened connection is the
    /// request's own.
    locked: bool,
}

struct State {
    /// Allocated once for `capacity` requests.
    pending: VecDeque<Pending>,
    next: u64,
    /// Set once the session's retirement began: when its drain ends.
    drain: Option<Instant>,
    /// Set once the drain has ended and what was held was ended.
    expired: bool,
    /// Set once the retirement's client found the drain ended
    /// ([`Writer::interrupt_drained`]): every attempt from then on is asked
    /// to stop.
    interrupting: bool,
    /// The SQLite interruption handle of the connection of the attempt under
    /// way, published before it begins and withdrawn once it returns, both
    /// in this lock; `None` while no attempt runs.
    active: Option<InterruptHandle>,
    /// Set once nothing more can be submitted ([`Writer::close`]).
    closing: bool,
    /// Set once the owner's thread has left its loop and dealt with its store.
    ended: bool,
    /// Set once the store cannot be opened for a reason that persists.
    unavailable: Option<Refusal>,
    settlement_turn: bool,
    /// Set if a store of the owner did not close, when the owner ended or
    /// when it was closed to be reopened.
    close_failed: bool,
    /// Allocated once for `capacity` requests: only requests held when the
    /// drain ended, or attempted then, are abandoned, each once, and nothing
    /// is accepted afterwards.
    abandoned: Vec<Abandoned>,
    stats: Stats,
    #[cfg(test)]
    fail_outside_attempt: bool,
}

impl State {
    /// Whether the retirement's drain has ended by `now`.
    fn drained(&self, now: Instant) -> bool {
        self.expired || self.drain.is_some_and(|drain| now >= drain)
    }
}

/// What the owner does next ([`Writer::next`]).
enum Step {
    Attempt(Pending),
    /// Open the store first.
    Open,
    /// The drain ended: end what is held.
    Expire,
    End,
}

pub(super) struct Writer {
    session: u64,
    generation: String,
    capacity: usize,
    state: Mutex<State>,
    wake: Condvar,
    handle: Mutex<Option<JoinHandle<()>>>,
    /// Whether the attempt under way is to stop: asked explicitly, set for
    /// each attempt, in the state's lock, as it is published
    /// (`State::active`), or because the drain recorded in it at the
    /// retirement's beginning ([`Writer::retire`]) has ended.
    interruption: Interruption,
}

/// The owner's store and how to open it again.
struct Connection {
    store: Option<Store>,
    path: Option<PathBuf>,
    open_at: Instant,
    open_pause: Duration,
    /// Set while the last opening, or making a handed-over store prompt,
    /// met `SQLITE_LOCKED`: met again by a fresh connection's opening, it is
    /// reproducible, a reason that persists.
    locked: bool,
}

impl Writer {
    pub(super) fn start(
        engine: Weak<Shared>,
        session: u64,
        generation: String,
        capacity: usize,
        source: Source,
    ) -> io::Result<Arc<Writer>> {
        let mut pending = VecDeque::new();
        pending
            .try_reserve_exact(capacity)
            .map_err(|_| io::Error::other("the write owner's pending storage cannot be allocated"))?;
        let mut abandoned = Vec::new();
        abandoned
            .try_reserve_exact(capacity)
            .map_err(|_| io::Error::other("the write owner's retirement storage cannot be allocated"))?;
        let writer = Arc::new(Writer {
            session,
            generation,
            capacity,
            state: Mutex::new(State {
                pending,
                next: 1,
                drain: None,
                expired: false,
                interrupting: false,
                active: None,
                closing: false,
                ended: false,
                unavailable: None,
                settlement_turn: true,
                close_failed: false,
                abandoned,
                stats: Stats::default(),
                #[cfg(test)]
                fail_outside_attempt: false,
            }),
            wake: Condvar::new(),
            handle: Mutex::new(None),
            interruption: Interruption::new(),
        });
        let owner = Arc::clone(&writer);
        let handle = thread::Builder::new()
            .name("creatorcrate-writer".to_owned())
            .spawn(move || {
                // Every request the owner holds would wait forever once its
                // thread is gone, so a failure outside an attempt is fatal.
                // The payload is kept alive so its destructor cannot run.
                if let Err(_payload) = panic::catch_unwind(AssertUnwindSafe(|| owner.serve(&engine, source))) {
                    super::fail_stop("the database write owner failed outside a write attempt");
                }
            })?;
        *writer.handle.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
        Ok(writer)
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> Stats {
        self.state().stats
    }

    /// Whether the owner has ended and closed its store, if it had one open,
    /// without failure, and every store it closed to reopen closed too.
    pub(super) fn closed_cleanly(&self) -> bool {
        let state = self.state();
        state.ended && !state.close_failed
    }

    /// The requests ended unsettled when the retirement's drain ended.
    pub(super) fn abandoned(&self) -> Vec<Abandoned> {
        self.state().abandoned.clone()
    }

    /// Makes the owner's thread fail at its next turn outside an attempt.
    #[cfg(test)]
    pub(super) fn fail_outside_attempt(&self) {
        self.state().fail_outside_attempt = true;
        self.wake.notify_all();
    }

    /// Accepts the write of job `id`'s continuation, or gives everything
    /// back with the reason. The caller has checked the request unit.
    pub(super) fn submit(
        &self,
        job: u64,
        identity: Identity,
        class: WriteClass,
        continuation: Box<dyn Continuation>,
        reservation: Reservation,
    ) -> Result<RequestId, (Refusal, Box<dyn Continuation>, Reservation)> {
        let mut state = self.state();
        // Retirement refuses new ordinary work at once, and everything once
        // its drain has ended; settlement of work under way is accepted.
        let retiring = state.drain.is_some();
        if state.drained(Instant::now()) || (retiring && class == WriteClass::Ordinary) {
            return Err((Refusal::Retired, continuation, reservation));
        }
        // Invalid authority refuses everything at once, a known outcome's
        // recording included: its continuation hands the outcome back.
        if let Some(refusal) = &state.unavailable {
            return Err((refusal.clone(), continuation, reservation));
        }
        // Every pending request holds a unit, and there are no more units
        // than this, so this refuses nothing the ledger allowed.
        if state.pending.len() >= self.capacity {
            return Err((Refusal::Unreserved, continuation, reservation));
        }
        let request = RequestId {
            session: self.session,
            sequence: state.next,
        };
        state.next += 1;
        state.pending.push_back(Pending {
            request,
            job,
            identity,
            class,
            continuation,
            reservation,
            eligible: Instant::now(),
            pause: PAUSE_FIRST,
            last: None,
            uncertain: false,
            locked: false,
        });
        drop(state);
        self.wake.notify_all();
        Ok(request)
    }

    /// The session's retirement began: until `drain` (or an earlier drain
    /// already in force) the owner goes on attempting what it holds and
    /// accepts settlement, then ends what it still holds (see the module
    /// documentation). The same instant is recorded in the attempts'
    /// interruption, so an attempt under way, or any later one, observes the
    /// drain's end itself.
    pub(super) fn retire(&self, drain: Instant) {
        let mut state = self.state();
        let drain = state.drain.map_or(drain, |current| current.min(drain));
        state.drain = Some(drain);
        self.interruption.drain_ends(drain);
        drop(state);
        self.wake.notify_all();
    }

    /// Nothing more can be submitted: the owner ends as soon as it holds
    /// nothing, closing its store.
    pub(super) fn close(&self) {
        self.state().closing = true;
        self.wake.notify_all();
    }

    /// Once the retirement's drain has ended: asks the attempt under way, if
    /// any, to stop, and every later attempt before it begins (see
    /// "Interruption at the drain's end" in the module documentation).
    /// Returns whether an attempt under way was asked, so its caller renews
    /// the request after [`INTERRUPT_AGAIN`] while it waits. Before the
    /// drain's end it does nothing: retirement alone stops no attempt.
    pub(super) fn interrupt_drained(&self) -> bool {
        let mut state = self.state();
        self.interrupt_locked(&mut state, Instant::now())
    }

    fn interrupt_locked(&self, state: &mut State, now: Instant) -> bool {
        if !state.drained(now) {
            return false;
        }
        state.interrupting = true;
        let Some(handle) = &state.active else {
            return false;
        };
        if !self.interruption.requested() {
            self.interruption.request();
            state.stats.interrupted += 1;
        }
        handle.interrupt();
        state.stats.interrupts += 1;
        true
    }

    /// Waits until `deadline` at the latest for the owner to end, and joins
    /// its thread if it did; returns whether it did. Once the drain has
    /// ended, the attempt under way is asked to stop
    /// ([`Writer::interrupt_drained`]), also when this wait begins at or
    /// after the deadline, without waiting any longer for it. An owner still
    /// running at the deadline (an attempt that has not returned) is not
    /// joined.
    pub(super) fn join_by(&self, deadline: Instant) -> bool {
        let mut state = self.state();
        while !state.ended {
            let now = Instant::now();
            let asked = self.interrupt_locked(&mut state, now);
            if now >= deadline {
                return false;
            }
            let wake = if asked {
                now + INTERRUPT_AGAIN
            } else {
                state.drain.filter(|drain| now < *drain).unwrap_or(deadline)
            };
            state = unpoisoned(self.wake.wait_timeout(state, wake.min(deadline) - now)).0;
        }
        drop(state);
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(handle) = handle
            && handle.join().is_err()
        {
            super::fail_stop("the database write owner terminated abnormally");
        }
        true
    }

    fn serve(&self, engine: &Weak<Shared>, source: Source) {
        let mut connection = Connection {
            store: None,
            path: None,
            open_at: Instant::now(),
            open_pause: PAUSE_FIRST,
            locked: false,
        };
        match source {
            Source::Open(path) => connection.path = Some(path),
            Source::Store(store) => {
                connection.path = store.path();
                // Before the store's first attempt: a store handed over keeps
                // the busy timeout it was opened with otherwise.
                match store.make_prompt() {
                    Ok(()) => connection.store = Some(store),
                    Err(error) => {
                        self.close_reporting(store, "once it could not be made prompt at its handover");
                        let class = error.class();
                        connection.locked = class == Failure::Locked;
                        if !(class.recoverable() || connection.locked) || connection.path.is_none() {
                            self.latch(engine, &error);
                        }
                    }
                }
            }
        }
        loop {
            match self.next(&connection) {
                Step::Attempt(entry) => self.attempt(engine, &mut connection, entry),
                Step::Open => self.open(engine, &mut connection),
                Step::Expire => self.end_all(engine, &Ending::Drained),
                Step::End => break,
            }
        }
        if let Some(store) = connection.store {
            self.close_reporting(store, "at its end");
        }
        self.state().ended = true;
        self.wake.notify_all();
    }

    /// Closes `store`, which the owner gives up `when`, reporting a failure
    /// ([`Writer::closed_cleanly`]): the connection may still be open, so its
    /// closure is never confirmed. A failed close is never discarded,
    /// whichever path gives the store up.
    fn close_reporting(&self, store: Store, when: &str) {
        if let Err(error) = store.close() {
            // Advisory: a protocol session's stderr is non-blocking and may
            // take nothing (`protocol::wire::Diagnostics`), which must not
            // panic this thread before the close failure is recorded.
            use std::io::Write as _;
            let _ = writeln!(io::stderr(), "creatorcrate-native-worker: the write owner's store did not close {when}: {error}");
            self.state().close_failed = true;
        }
    }

    /// Opens the store when it is due: a recoverable failure defers the next
    /// opening, during the retirement's drain as before it, and a failure
    /// that persists makes the owner refuse what it holds and what comes.
    /// Once the drain has ended no opening begins, whenever it was
    /// scheduled: nothing more will be attempted. An opening that began
    /// before is not stopped.
    fn open(&self, engine: &Weak<Shared>, connection: &mut Connection) {
        let mut state = self.state();
        let now = Instant::now();
        if state.unavailable.is_some() || state.drained(now) || now < connection.open_at {
            return;
        }
        let Some(path) = connection.path.clone() else {
            // A store without a file that is gone cannot be opened again.
            drop(state);
            let refusal =
                Refusal::Unavailable("the write owner's database has no file to reopen".to_owned());
            self.latched(engine, refusal, Failure::Persistent);
            return;
        };
        state.stats.open_attempts += 1;
        drop(state);
        // A lock within a connection being opened is that connection's:
        // a fresh one is opened after the same pause. Met again by the fresh
        // one, it is reproducible and persists.
        let fresh = !connection.locked;
        let locked = |error: &PersistenceError| error.class() == Failure::Locked && fresh;
        match Store::open_writer(&path, &self.generation) {
            Ok(opened) => {
                connection.store = Some(opened);
                connection.open_pause = PAUSE_FIRST;
                connection.locked = false;
            }
            Err(error) if error.class().recoverable() || locked(&error) => {
                let mut state = self.state();
                state.stats.open_deferred += 1;
                if error.class() == Failure::Locked {
                    state.stats.open_locked += 1;
                    connection.locked = true;
                }
                drop(state);
                connection.open_at = Instant::now() + connection.open_pause;
                connection.open_pause = (connection.open_pause * 2).min(PAUSE_MAX);
            }
            Err(error) => self.latch(engine, &error),
        }
    }

    /// The store cannot be opened for a reason that persists: nothing can be
    /// recorded under the owner's authority, so it is latched as
    /// [`Writer::invalidate`] latches it, with the same typed refusal where
    /// the class invalidates the authority, so a request refused at opening
    /// is typed as one refused after it, and the opening's error otherwise.
    fn latch(&self, engine: &Weak<Shared>, error: &PersistenceError) {
        let class = error.class();
        let refusal = match class {
            Failure::Generation => Refusal::GenerationMismatch,
            class if class.invalidates_authority() => Refusal::Invalid(class),
            _ => Refusal::Unavailable(diagnostic(format_args!("{error}"))),
        };
        self.latched(engine, refusal, class);
    }

    /// An attempt found the owner's authority invalid
    /// (`Failure::invalidates_authority`, `class`): the store is closed and
    /// never opened again, so nothing more is attempted under that
    /// authority, and the owner latches.
    fn invalidate(&self, engine: &Weak<Shared>, connection: &mut Connection, class: Failure) {
        if let Some(store) = connection.store.take() {
            self.close_reporting(store, "once its authority was found invalid");
        }
        let refusal = match class {
            Failure::Generation => Refusal::GenerationMismatch,
            class => Refusal::Invalid(class),
        };
        self.latched(engine, refusal, class);
    }

    /// Latches the owner with `refusal`, for a failure of class `cause`:
    /// physical issue under its generation closes first, then every request
    /// held is delivered and every later one refused (see "Invalid
    /// authority" in the module documentation). The engine's table is locked
    /// before, never while, the owner's state is.
    fn latched(&self, engine: &Weak<Shared>, refusal: Refusal, cause: Failure) {
        if let Some(shared) = engine.upgrade() {
            shared.invalidate_authority(&self.generation);
        }
        self.state().unavailable = Some(refusal.clone());
        self.end_all(engine, &Ending::Unavailable(refusal, cause));
    }

    /// Waits for what to do next: attempt the oldest eligible request, open
    /// the store when it is due (at once at the start, so contention is met
    /// from the first opening), end what is held once the drain has ended,
    /// or end once closed with nothing held.
    fn next(&self, connection: &Connection) -> Step {
        let mut state = self.state();
        loop {
            #[cfg(test)]
            if state.fail_outside_attempt {
                panic!("injected failure of the write owner outside an attempt");
            }
            let now = Instant::now();
            if !state.expired && state.drained(now) {
                return Step::Expire;
            }
            if state.closing && state.pending.is_empty() {
                return Step::End;
            }
            let drain = state.drain.filter(|_| !state.expired);
            let wake_at = if connection.store.is_none() {
                if state.unavailable.is_some() || state.drained(now) {
                    // Everything held was refused, or ended by the drain,
                    // and nothing more is attempted, so no store is opened;
                    // only the drain or the close ends this.
                    None
                } else if now >= connection.open_at {
                    return Step::Open;
                } else {
                    Some(connection.open_at)
                }
            } else {
                let mut turn = state.settlement_turn;
                let chosen = select(
                    state
                        .pending
                        .iter()
                        .map(|pending| (pending.class, pending.request.sequence, pending.eligible)),
                    now,
                    &mut turn,
                );
                state.settlement_turn = turn;
                if let Some(index) = chosen
                    && let Some(entry) = state.pending.remove(index)
                {
                    return Step::Attempt(entry);
                }
                state.pending.iter().map(|pending| pending.eligible).min()
            };
            let wake_at = match (wake_at, drain) {
                (Some(at), Some(drain)) => Some(at.min(drain)),
                (at, drain) => at.or(drain),
            };
            state = match wake_at {
                Some(at) => unpoisoned(self.wake.wait_timeout(state, at.saturating_duration_since(now))).0,
                None => unpoisoned(self.wake.wait(state)),
            };
        }
    }

    fn attempt(&self, engine: &Weak<Shared>, connection: &mut Connection, mut entry: Pending) {
        let Some(shared) = engine.upgrade() else {
            return;
        };
        if let Err(refusal) = shared.authorize(
            entry.job,
            entry.request,
            &entry.identity,
            &self.generation,
        ) {
            let written = Written {
                request: Some(entry.request),
                outcome: WriteOutcome::NotAttempted(refusal),
                uncertain: entry.uncertain,
                reservation: entry.reservation,
            };
            shared.deliver(entry.job, entry.request, entry.continuation, written);
            return;
        }
        let Some(store) = connection.store.as_mut() else {
            // Taken only while a store is open.
            self.state().pending.push_front(entry);
            return;
        };
        {
            // Published with whether it is already asked to stop, in the lock
            // the retirement's client asks in: a request that finds no
            // attempt published reaches this one through `interrupting`.
            let mut state = self.state();
            state.stats.attempts += 1;
            let stop = state.interrupting || state.drained(Instant::now());
            if stop {
                state.stats.interrupted += 1;
            }
            self.interruption.set(stop);
            state.active = Some(store.interrupt_handle());
        }
        // A failure of this attempt writes its detail into the storage of
        // the previous one's, so a request held again and again keeps one.
        let spare = entry.last.take().map(|last| last.detail);
        let continuation = &entry.continuation;
        let interruption = &self.interruption;
        let attempted = panic::catch_unwind(AssertUnwindSafe(|| {
            store.attempt_interruptible(interruption, |write| continuation.write(write))
        }));
        // Withdrawn before the store can be closed or the next attempt
        // published, so no request reaches either.
        let withdrawn = self.state().active.take();
        drop(withdrawn);
        let fault = match attempted {
            // The transaction was rolled back as it unwound, and the attempt
            // changed nothing of its continuation.
            Err(_payload) => fault_of(
                Failure::Panicked,
                false,
                spare,
                format_args!("the database write attempt panicked and was rolled back"),
            ),
            Ok(Attempted::Committed(decision)) => {
                self.state().stats.committed += 1;
                let written = Written {
                    request: Some(entry.request),
                    outcome: WriteOutcome::Committed(decision),
                    uncertain: entry.uncertain,
                    reservation: entry.reservation,
                };
                shared.deliver(entry.job, entry.request, entry.continuation, written);
                return;
            }
            Ok(Attempted::NotCommitted(error)) => fault(&error, false, spare),
            Ok(Attempted::Uncertain(error)) => fault(&error, true, spare),
        };
        self.failed(engine, &shared, connection, entry, fault);
    }

    /// What a failed attempt establishes for `entry`: a recoverable failure
    /// holds it again, during a retirement's drain as before it, and may close
    /// the store for reopening, as the first `SQLITE_LOCKED` of the request
    /// does; any other failure is delivered, whatever the request records.
    /// A failure that invalidates the authority closes physical issue before
    /// the delivery, then ends every use of the store
    /// ([`Writer::invalidate`]).
    fn failed(&self, engine: &Weak<Shared>, shared: &Shared, connection: &mut Connection, mut entry: Pending, fault: Fault) {
        if fault.uncertain && !entry.continuation.retries_uncertain() {
            // A write that cannot recognize its own committed effect is never
            // attempted again once its commit may have applied: it is
            // delivered below, uncertain. The store is still closed to be
            // reopened where the failure calls for it, so the owner stays
            // usable for every other request.
            if (fault.class.recoverable() && fault.class.reopens()) || fault.class == Failure::Locked {
                self.close_for_reopening(connection);
            }
        } else if fault.class.recoverable() {
            let reopening = fault.class.reopens() && self.close_for_reopening(connection);
            return self.hold_again(shared, entry, fault, reopening);
        } else if fault.class == Failure::Locked && !entry.locked {
            // The connection's lock, not the database's: attempted again on
            // a reopened connection, where the same failure is the request's.
            entry.locked = true;
            let reopening = self.close_for_reopening(connection);
            return self.hold_again(shared, entry, fault, reopening);
        }
        let class = fault.class;
        let invalid = class.invalidates_authority();
        if invalid {
            shared.invalidate_authority(&self.generation);
        }
        self.state().stats.failed += 1;
        let written = Written {
            request: Some(entry.request),
            outcome: WriteOutcome::Failed(fault),
            uncertain: entry.uncertain,
            reservation: entry.reservation,
        };
        shared.deliver(entry.job, entry.request, entry.continuation, written);
        if invalid {
            self.invalidate(engine, connection, class);
        }
    }

    /// Closes the store after a recoverable failure, or a request's first
    /// `SQLITE_LOCKED`, to open it again after a pause; returns whether it
    /// did. Once the retirement's drain has ended nothing more is attempted,
    /// so no store is opened again: the store is kept as it is, for the
    /// owner's final close, which reports a failure to close. A store without
    /// a file stays as it is too. A close that fails here is reported as the
    /// final one is ([`Writer::closed_cleanly`]): the connection may still be
    /// open.
    fn close_for_reopening(&self, connection: &mut Connection) -> bool {
        if connection.path.is_none() || self.state().drained(Instant::now()) {
            return false;
        }
        let closed = connection.store.take().map(Store::close);
        connection.open_at = Instant::now() + connection.open_pause;
        connection.open_pause = (connection.open_pause * 2).min(PAUSE_MAX);
        let mut state = self.state();
        state.stats.reopens += 1;
        if let Some(Err(error)) = closed {
            // Advisory, as at the owner's end.
            use std::io::Write as _;
            let _ = writeln!(
                io::stderr(),
                "creatorcrate-native-worker: the write owner's store did not close to be reopened: {error}"
            );
            state.close_failed = true;
        }
        true
    }

    /// Holds `entry` again, eligible after its pause, which doubles, and
    /// lets its job report the request deferred, `reopening` when the store
    /// was closed to be opened again.
    fn hold_again(&self, shared: &Shared, mut entry: Pending, fault: Fault, reopening: bool) {
        entry.eligible = Instant::now() + entry.pause;
        entry.pause = (entry.pause * 2).min(PAUSE_MAX);
        entry.uncertain |= fault.uncertain;
        if self.state().drained(Instant::now()) {
            // The drain ended while this attempt ran.
            entry.last = Some(fault);
            self.abandon(shared, entry);
            return;
        }
        // Before the owner's state is locked: the job table is never locked
        // while it is held.
        shared.deferred(entry.job, entry.request, fault.class, entry.uncertain, reopening);
        entry.last = Some(fault);
        let mut state = self.state();
        state.stats.deferred += 1;
        // The slot it was taken from is free, so this never allocates.
        state.pending.push_back(entry);
    }

    /// Ends every request held without a further attempt: one never
    /// attempted is refused, one whose attempts all failed recoverably
    /// reports its last failure. Once the drain ended, each is recorded as
    /// abandoned, and every later submission is refused. A known outcome's
    /// recording is ended like every other request: its continuation hands
    /// the outcome back.
    fn end_all(&self, engine: &Weak<Shared>, ending: &Ending) {
        if matches!(ending, Ending::Drained) {
            self.state().expired = true;
        }
        let shared = engine.upgrade();
        // One at a time from the preallocated pending storage, never copied
        // into new storage, each request held when this began exactly once;
        // once expired or unavailable nothing more is accepted.
        let held = self.state().pending.len();
        for _ in 0..held {
            let Some(entry) = self.state().pending.pop_front() else {
                break;
            };
            match ending {
                Ending::Drained => {
                    if let Some(shared) = &shared {
                        self.abandon(shared, entry);
                    }
                }
                // The latch, not the request's own earlier failure, is what
                // ended it: its class is the terminal cause, and the earlier
                // failure's class, text and uncertainty are kept beside it
                // (`Fault::earlier`, `Unrecorded::new`).
                Ending::Unavailable(refusal, cause) => {
                    let outcome = match entry.last {
                        Some(last) => {
                            let Fault {
                                class: earlier,
                                uncertain,
                                detail,
                                ..
                            } = last;
                            // Within the fault's bound, as every fault's
                            // detail is: a refusal's text is not bounded.
                            let mut fault = fault_of(
                                *cause,
                                uncertain,
                                None,
                                format_args!(
                                    "{}: {detail}; the store cannot be opened again: {refusal:?}",
                                    earlier.name()
                                ),
                            );
                            fault.earlier = Some(earlier);
                            WriteOutcome::Failed(fault)
                        }
                        None => WriteOutcome::NotAttempted(refusal.clone()),
                    };
                    let written = Written {
                        request: Some(entry.request),
                        outcome,
                        uncertain: entry.uncertain,
                        reservation: entry.reservation,
                    };
                    if let Some(shared) = &shared {
                        shared.deliver(entry.job, entry.request, entry.continuation, written);
                    }
                }
            }
        }
    }

    /// Ends `entry` unsettled because the retirement's drain ended, records
    /// it for the retirement report and delivers it.
    fn abandon(&self, shared: &Shared, entry: Pending) {
        let mut state = self.state();
        debug_assert!(state.abandoned.len() < state.abandoned.capacity(), "the abandoned requests would grow");
        state.abandoned.push(Abandoned {
            job: entry.job,
            sequence: entry.request.sequence,
            class: entry.class,
            operation: entry.identity.operation.clone(),
            phase: entry.identity.phase,
            last: entry.last.as_ref().map(|last| last.class),
            uncertain: entry.uncertain,
            outcome: entry.continuation.records_outcome(),
        });
        drop(state);
        let outcome = match entry.last {
            Some(last) => WriteOutcome::Unsettled(last),
            None => WriteOutcome::NotAttempted(Refusal::Retired),
        };
        let written = Written {
            request: Some(entry.request),
            outcome,
            uncertain: entry.uncertain,
            reservation: entry.reservation,
        };
        shared.deliver(entry.job, entry.request, entry.continuation, written);
    }
}

/// How [`Writer::end_all`] ends what is held.
enum Ending {
    /// The retirement's drain ended; a request never attempted reports that
    /// it was not, one attempted before reports its own last failure.
    Drained,
    /// The owner latched with this refusal, for a failure of this class.
    Unavailable(Refusal, Failure),
}

/// The fault of a failed attempt. Its detail is written, within
/// [`FAULT_DETAIL_BYTES`], into `spare`, the storage of the request's
/// previous fault, or else into storage obtained fallibly: the class and
/// whether the commit may have applied decide what the request becomes, so
/// a detail that cannot be stored loses only text, never the request or the
/// outcome its continuation holds (AP-09).
fn fault(error: &PersistenceError, uncertain: bool, spare: Option<String>) -> Fault {
    fault_of(error.class(), uncertain, spare, format_args!("{error}"))
}

/// `text` as a diagnostic within [`FAULT_DETAIL_BYTES`], written as a
/// fault's detail is: a database or durable error's text quoted into a
/// refusal or a generated result is kept within the same bound, so every
/// result that keeps one has a source-derived bound for it.
pub(crate) fn diagnostic(text: fmt::Arguments<'_>) -> String {
    fault_of(Failure::Persistent, false, None, text).detail
}

/// A fault of `class` whose detail is `text`, written as [`fault`] writes it.
fn fault_of(class: Failure, uncertain: bool, spare: Option<String>, text: fmt::Arguments<'_>) -> Fault {
    let mut detail = spare.unwrap_or_default();
    detail.clear();
    let _ = detail.try_reserve_exact(FAULT_DETAIL_BYTES);
    let _ = fmt::Write::write_fmt(&mut Within(&mut detail), text);
    Fault {
        class,
        uncertain,
        detail,
        earlier: None,
    }
}

/// Writes into a string only within its existing capacity, so it never
/// reallocates; text past it is cut at a character boundary and the cut
/// marked where the marker fits.
struct Within<'s>(&'s mut String);

impl fmt::Write for Within<'_> {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        const CUT: &str = "...";
        let room = self.0.capacity() - self.0.len();
        if part.len() <= room {
            self.0.push_str(part);
            return Ok(());
        }
        let mut end = room.saturating_sub(CUT.len()).min(part.len());
        while !part.is_char_boundary(end) {
            end -= 1;
        }
        self.0.push_str(&part[..end]);
        if room >= CUT.len() {
            self.0.push_str(CUT);
        }
        Err(fmt::Error)
    }
}

fn unpoisoned<T>(result: Result<T, PoisonError<T>>) -> T {
    result.unwrap_or_else(PoisonError::into_inner)
}

/// The index of the request to attempt next among `pending` (class,
/// sequence, eligible from), if any is eligible at `now`: the oldest
/// eligible of its class, settlement and other writes taking turns while
/// both have one, `turn` saying whose it is.
fn select(
    pending: impl Iterator<Item = (WriteClass, u64, Instant)>,
    now: Instant,
    turn: &mut bool,
) -> Option<usize> {
    let mut oldest: [Option<(u64, usize)>; 2] = [None, None];
    for (index, (class, sequence, eligible)) in pending.enumerate() {
        if eligible > now {
            continue;
        }
        let slot = &mut oldest[usize::from(class == WriteClass::Ordinary)];
        if slot.is_none_or(|(oldest, _)| sequence < oldest) {
            *slot = Some((sequence, index));
        }
    }
    match oldest {
        [Some((_, settlement)), Some((_, ordinary))] => {
            let settle = *turn;
            *turn = !settle;
            Some(if settle { settlement } else { ordinary })
        }
        [Some((_, index)), None] | [None, Some((_, index))] => Some(index),
        [None, None] => None,
    }
}

#[cfg(test)]
mod tests;
