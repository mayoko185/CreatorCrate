//! Restart recovery of durable native operations: one repeatable pass that
//! reconciles the unsettled records of one granted scope with what its
//! storage now shows, completes the ordinary authorized recovery and cleanup
//! they allow through the shared filesystem operations, and reports what
//! stays unresolved ([`recover`]), plus the few explicit dispositions the
//! records can safely support ([`keep_in`], [`retry_registration`],
//! [`dispose`], [`acknowledge_in`]). [`projection`] presents them for Recovery
//! Details, and [`job`] carries both over the private protocol in the
//! recovery qualification composition.
//!
//! **Coordination.** A pass works under the composition's [`Scope`] grant,
//! and only operations of that scope's project change its paths. Recovery
//! acts on one operation only while it owns it (`crate::jobs::Ownership`):
//! a pass takes each operation's ownership before it reads the record it
//! decides from, and gives it up before moving to the next, so an
//! enumeration is never authority. An operation another job owns, a live
//! producer or an outstanding request, is reported as in progress
//! ([`Condition::InProgress`]) and left exactly as it is, while the pass
//! goes on with the others. The composition also runs the pass in the first
//! step of a job of that project, whose project grant keeps out every other
//! job that may act on the project's storage; ownership does not rely on that.
//!
//! **Records decide.** Every action follows from the durable record alone;
//! the filesystem is observed only to carry out what the record already
//! authorizes and to tell an absent entry from storage that does not answer.
//! A present entry never establishes that a mutation took effect, an absent
//! receipt never establishes that it did not, and an interrupted call's items
//! are classified by their admission and the execution order
//! (`durable::statuses`): an admitted call that may have been in flight is
//! recorded `uncertain` and keeps its paths protected, and the rest of the
//! plan, never admitted, `not_applied`. A restoration is admitted against
//! the other operations' pending effects like any creation
//! (`durable::restoration_conflict`); an incompatible one is refused and
//! stays for a later pass or a decision. Nothing is replayed,
//! reversed or compensated, and unrecorded private data is never adopted.
//!
//! **What settles automatically.** A preparation that left nothing, only an
//! empty directory, or private staging in a directory its marker binds to it
//! (`durable::clear_preparation`); the registration of recorded completed effects and a
//! round whose receipt exists; the restoration of an original captured for a
//! replacement that definitely did not publish, and then the removal of that
//! replacement's unneeded candidate stage; the restoration of the entries a
//! closed removal round captured (`Write::close_registration`: a removal
//! whose registration definitively did not commit is reversed, never
//! retried, and a removal round still awaiting its decision after a
//! definitive refusal is closed first); the disposal of a retained
//! original whose registration committed and whose disposal the composition
//! authorizes; empty-only removal of withdrawn slots, candidate workspaces
//! and finally the operation directory. An operation with nothing
//! consequential left settles, also when nonessential private residue
//! remains, which it reports instead of failing.
//!
//! **What stays for a decision.** Uncertain items, with their data and
//! protection; a preparation whose directory holds data that nothing binds to
//! it; a restoration that
//! is refused, such as by an occupied destination; a retained original no
//! disposal authority covers; a refused registration round other than a
//! removal round; recorded private
//! data that is missing; anything on storage that does not answer; and every
//! record of another database generation, which is only observed.
//!
//! **Representation.** The item records need no state beyond the physical
//! outcome of the original effect. A retained entry exists while its item
//! records both a slot and its kind (`ItemOutcome::retained_kind`). A
//! restoration clears both; a captured original whose replacement was not
//! applied and that records no kind has therefore been restored, and its
//! replacement's candidate stage is no longer needed. A disposal first
//! withdraws the kind, before the removal is issued, so an interrupted or
//! partial disposal can never be retried: its slot is only ever removed
//! while empty. The unneeded candidate stage of a restored original is
//! withdrawn the same way: its recorded length is cleared before its removal
//! is issued, so a stage recorded without a length is never removed again,
//! only its workspace while empty, and its location stays recorded until
//! that removal is confirmed. A restoration needs no such step: it is a
//! no-replace move out of the recorded slot, so repeating it after an
//! unrecorded completion finds nothing to move, and that missing original,
//! whether its slot is gone or empty, is recorded as uncertain, never as
//! restored.
//!
//! **Pending protection** is per item ([`Store::pending`]): it is kept for
//! an uncertain item, for the path of a captured original awaiting
//! restoration, for a kept stage of an unresolved item and for an
//! unregistered completed effect, and released for everything else, so a
//! settled item never stays blocked behind an unresolved one, and an
//! operation without pending items restricts nothing. Once an original is
//! restored, its replacement's candidate is private cleanup only and
//! protects nothing.
//!
//! **Adopted legacy records** ([`legacy`]) are never acted on by this pass:
//! their private data is in the legacy staging directories, never in a native
//! workspace, and their authority comes from validated historical evidence.
//! "Check again" recovers each in turn (`legacy::settling`), under that
//! operation's ownership and the project's grant, holding no worker while its
//! writes wait for the session's write owner.
//!
//! **Records of another database generation**, native or adopted, are only
//! observed by the pass. A historical native record whose items still protect
//! paths is settled only by "Accept current situation", through the covering
//! scanner reconciliation [`legacy`] shares for both origins; Keep, which
//! releases protection without a scan, applies to it only once nothing of it
//! is pending other than the standalone capture of a positively identified
//! category deletion (`crate::persistence::category::identify`). That capture protects a
//! vacated directory, which no scan covers; its operation can never register
//! or restore in this generation, and Keep leaves whatever it retained in its
//! slot, so Keep is its resolution. A generic standalone capture keeps the
//! generic policy, and malformed category evidence is left unresolved.
//!
//! **Category deletions** of the current generation are never acted on by
//! this synchronous pass: "Check again" enters each as a child job of the
//! writer-owned category settlement (`crate::category::Settling`), which
//! checks its original binding, completes its eligibility, registers its
//! round and hands it to the shared resumable cleanup. This pass reports
//! malformed category evidence and leaves it exactly as it is.

use rustix::fs::Stat;

use crate::durable::{
    ABANDONED, Cleared, DurableError, OperationDir, Scope, Status, clear_preparation, reattach,
    reopen_operation, restoration_conflict, settle,
};
use crate::filesystem::movement::{Disposal, DisposalMode, Moved, Restoration, Unmoved};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, classify};
use crate::jobs::{Owners, Ownership, OwnershipRefused, Settler};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, OperationId, OperationRecord, Origin, Phase, Write,
};
use crate::persistence::registration::{RegistrationRequest, RoundSettlement, Standings};
use crate::persistence::{PersistenceError, Store};

pub(crate) mod automatic;
mod decision;
pub mod generated;
pub mod job;
pub mod legacy;
pub mod projection;

/// Settled outcomes recorded here.
pub(crate) const RESOLVED: &str = "resolved";
pub(crate) const RESOLVED_WITH_RESIDUE: &str = "resolved_with_residue";
const KEPT: &str = "kept";

pub(crate) const RESTORED_CANDIDATE_REMOVED: &str = "its original was restored; the candidate was removed";

/// The records a recovery decision is made from: a store's connection where
/// it is presented (`projection`), and the write owner's transaction where it
/// is taken (`decision`), so what is offered and what is recorded are decided
/// by the same functions.
pub trait Records {
    /// The database generation the records are read under.
    fn generation(&self) -> &str;
    fn operation(&self, id: &OperationId) -> Result<Option<OperationRecord>, PersistenceError>;
    fn items(&self, id: &OperationId) -> Result<Vec<ItemRecord>, PersistenceError>;
    fn standings(&self, id: &OperationId) -> Result<Standings, PersistenceError>;
}

impl Records for Store {
    fn generation(&self) -> &str {
        Store::generation(self)
    }

    fn operation(&self, id: &OperationId) -> Result<Option<OperationRecord>, PersistenceError> {
        Store::operation(self, id)
    }

    fn items(&self, id: &OperationId) -> Result<Vec<ItemRecord>, PersistenceError> {
        Store::items(self, id)
    }

    fn standings(&self, id: &OperationId) -> Result<Standings, PersistenceError> {
        Store::standings(self, id)
    }
}

impl Records for Write<'_> {
    fn generation(&self) -> &str {
        Write::generation(self)
    }

    fn operation(&self, id: &OperationId) -> Result<Option<OperationRecord>, PersistenceError> {
        Write::operation(self, id)
    }

    fn items(&self, id: &OperationId) -> Result<Vec<ItemRecord>, PersistenceError> {
        Write::items(self, id)
    }

    fn standings(&self, id: &OperationId) -> Result<Standings, PersistenceError> {
        Write::standings(self, id)
    }
}

/// A decision made inside a write transaction, with its refusal as a value,
/// so that refusing never fails (and never repeats) the attempt that decided
/// it; only a database failure does.
pub(crate) fn decided<T>(result: Result<T, DurableError>) -> Result<Result<T, DurableError>, PersistenceError> {
    match result {
        Err(DurableError::Persistence(error)) => Err(error),
        other => Ok(other),
    }
}

/// What a pass established about one operation, as of its end.
#[derive(Debug)]
pub struct Report {
    pub operation_id: OperationId,
    pub phase: Phase,
    pub outcome: Option<String>,
    pub conditions: Vec<Condition>,
    /// Whether the storage holding the operation's data answered an
    /// observation of this pass, its private directory found present or
    /// absent. A pass that concluded from the records alone observed nothing.
    pub observed: bool,
}

/// An unresolved condition, and what can be done about it.
#[derive(Debug, PartialEq, Eq)]
pub enum Condition {
    /// The storage holding the operation's data did not answer, or its
    /// directory could not be observed: nothing was concluded from it, and a
    /// later pass reconciles again.
    Unavailable(String),
    /// A preparation's directory exists and holds data that nothing binds to
    /// the operation. It was never adopted or removed: only [`keep_in`] settles
    /// it, leaving the data in place.
    UnadoptedDirectory,
    /// The registration round must be requested, again if it was before,
    /// unchanged under its permit.
    RegistrationDue(RegistrationRequest),
    /// The current round waits in `attention` without a receipt:
    /// [`retry_registration`] requests it again unchanged. It covers both a
    /// recorded refusal and a round historical registration left there
    /// without one (REG-03), which the records tell apart
    /// (`Write::reattempt_standing`) but this condition does not yet.
    RegistrationRefused { round: u32 },
    /// The registration of the current round was attempted and failed for a
    /// database reason, never a business refusal (REG-01): its outcome is
    /// established only by its receipt, so the round stays `registering`,
    /// its effects and their protection stay as they are, and a later pass
    /// attempts it again under the same permit. `failure` is the class of
    /// the attempt's failure (`persistence::Failure::name`), `recoverable`
    /// whether attempting again may pass without anyone acting, and
    /// `uncertain` whether its commit may have taken effect, which only the
    /// receipt a later attempt reads establishes.
    RegistrationUnresolved {
        round: u32,
        failure: &'static str,
        recoverable: bool,
        uncertain: bool,
        detail: String,
    },
    /// The item's outcome is unknown: its paths stay protected and its data
    /// is kept.
    Uncertain { ordinal: u32, path: String },
    /// A captured original is retained: awaiting restoration if its
    /// replacement was not applied, otherwise a disposition that no
    /// authority covered ([`dispose`] or [`keep_in`]).
    Retained { ordinal: u32, path: String },
    /// The original could not be restored, such as to an occupied
    /// destination; everything is kept, and a later pass tries again.
    RestorationRefused {
        ordinal: u32,
        path: String,
        error: String,
    },
    /// A private stage is kept for an item that is not resolved.
    KeptStage { ordinal: u32, path: String },
    /// The directory an exclusive creation made is kept, protected, after
    /// its registration round was definitively refused and closed: its
    /// empty-only compensation (L3-D1) is still due, or did not succeed
    /// (not empty, refused or not answering), so nothing of it is removed.
    CompensationDue { ordinal: u32, path: String },
    /// The candidate stage of a replacement whose original was restored is
    /// still to be removed, by a later pass if this one did not; nothing
    /// public is protected for it. `stage` is its recorded location.
    CandidateDue { ordinal: u32, stage: String },
    /// The operation's directory no longer exists, so the private data the
    /// records name in it is gone.
    PrivateDataMissing,
    /// A record of another database generation: observed only.
    OtherGeneration(Presence),
    /// Nonessential private residue that could not be removed. It never
    /// keeps an operation from settling, except an interrupted preparation's
    /// own staging and the private directory of an asset batch, which stay
    /// unsettled for a later pass to remove.
    Residue(String),
    /// The records refused the action.
    Refused(String),
    /// Adopted legacy public paths await the existing scanner's
    /// reconciliation (`legacy::settle_reconciled_in`).
    ReconciliationDue(legacy::ReconciliationRequest),
    /// An adopted legacy checkpoint with no known affected path: only the
    /// "Accept current files" reconciliation settles it.
    AcceptanceRequired,
    /// Legacy data no verified historical authority covers: an entry the
    /// catalogue does not recognize, malformed metadata, or recovery-critical
    /// data whose recorded identity is missing or does not match the current
    /// occupant. It is preserved and never acted on.
    Unauthorized { ordinal: u32, path: String },
    /// Mutations and scans are withheld while the project is archived.
    Archived,
    /// Job `job` owns the operation: its producer is still running, or it
    /// carries an outstanding request. Nothing was observed or changed.
    InProgress { job: u64 },
    /// A database failure of this operation's own reconciliation ended it
    /// before it completed: what was recorded before stands, nothing was
    /// concluded from the failure, and a later pass reconciles again. The
    /// pass went on with the other operations ([`shared_failure`]).
    DatabaseFailure {
        failure: &'static str,
        recoverable: bool,
        detail: String,
    },
    /// The recovery of a generated operation was not entered: the capacity
    /// it needs was in use when the check ended, so a later check enters it,
    /// or (`never`) more than the protected share could ever hold. Nothing
    /// of it was changed, and its protection stands (`job`'s generated
    /// recovery, R7).
    Deferred { detail: String, never: bool },
}

/// Whether a database failure invalidates the pass's shared store, session
/// or generation, so that nothing further may be decided through it: a
/// retired or invalid generation, corruption, a database that cannot be
/// written, a configuration or schema native writes cannot use, or a
/// connection whose own state is in the way. Any other failure (contention
/// outlasting the connection's wait, a recoverable storage failure, a record
/// in an unexpected state, a constraint) concerns the operation being
/// reconciled, whose records stay as they were, so the pass goes on with
/// the independent others.
pub(crate) fn shared_failure(error: &PersistenceError) -> bool {
    error.class().invalidates_store()
}

/// Whether a failure to open something says only that its storage does not
/// answer now, or denies access to it now: nothing is concluded from it about
/// what is there. Absence counts for a project's own directory alone, whose
/// storage may not be mounted; an entry of it is confirmed absent only
/// beneath a directory that answers.
pub(crate) fn unanswered(kind: crate::filesystem::workspace::FsErrorKind) -> bool {
    use crate::filesystem::workspace::FsErrorKind;
    kind == FsErrorKind::Missing || not_answering(kind)
}

/// As [`unanswered`], for an entry beneath a directory that is open.
pub(crate) fn not_answering(kind: crate::filesystem::workspace::FsErrorKind) -> bool {
    use crate::filesystem::workspace::FsErrorKind;
    matches!(kind, FsErrorKind::Unavailable | FsErrorKind::Denied | FsErrorKind::Io)
}

/// What an observation found at a recorded private directory name.
#[derive(Debug, PartialEq, Eq)]
pub enum Presence {
    Present,
    /// Absent on storage that answers.
    Absent,
    Unobservable(String),
}

/// The composition's disposal authority: for an applied capture whose
/// registration has committed, the removal of the retained original that its
/// business disposition authorizes, if any. Nothing else is ever disposed of.
pub type Dispositions<'f> = &'f dyn Fn(&OperationRecord, &ItemRecord) -> Option<DisposalMode>;

/// Reconciles every unsettled operation recorded under `scope`, in creation
/// order, and reports each. Repeatable: a pass over records that an earlier
/// pass, interrupted or not, already reconciled changes nothing it settled.
/// `decide` is consulted before each operation and before each mutation; a
/// stop ends the pass with every record as accurate as before.
///
/// Each operation is reconciled only under its ownership, taken from
/// `owners` and with its record read again under it ([`acquire`]), so an
/// enumeration is never authority; one that another job owns is reported in
/// progress and left alone. A persistence failure of one operation's own
/// reconciliation is reported on it ([`Condition::DatabaseFailure`]) and the
/// pass goes on with the others; only a failure that invalidates the shared
/// store, session or generation ([`shared_failure`]) ends the pass, as
/// nothing further is safe to decide through it.
pub fn recover(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    owners: &dyn Owners,
) -> Result<Vec<Report>, PersistenceError> {
    pass_over(store, scope, workspace_bytes, dispositions, decide, Ownerships::Each(owners), false)
}

/// [`recover`] over every unsettled native operation of `scope` except this
/// database generation's generated operations (Archive, Watermark and Convert,
/// `persistence::generated::registers_natively`), which "Check again"
/// recovers through the shared registration and cleanup continuations
/// instead (`job`'s native generated recovery): this pass never mutates
/// them, nor reports a registration of theirs due. A generated record of
/// another generation is still only observed here.
pub fn recover_excluding_generated(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    owners: &dyn Owners,
) -> Result<Vec<Report>, PersistenceError> {
    pass_over(store, scope, workspace_bytes, dispositions, decide, Ownerships::Each(owners), true)
}

/// Whether `record` is one of this generation's native generated operations,
/// category operations (any operation labelled one, so malformed category
/// evidence is reported by the settlement that withholds it) or changes of an
/// asset's file, which
/// [`recover_excluding_generated`] leaves to the shared continuations.
pub(crate) fn recovered_by_continuation(record: &OperationRecord, generation: &str) -> bool {
    record.origin == Origin::Native
        && record.generation == generation
        && (crate::persistence::generated::registers_natively(&record.label)
            || record.label == crate::category::LABEL
            || record.label == crate::category::creation::LABEL
            || record.label == crate::persistence::assets::LABEL)
}

/// The pass of [`recover`] over the one native operation `owned` names, if
/// it is unsettled under `scope`, and over nothing else: an explicit
/// decision about one operation, such as [`retry_registration`], or a
/// producer's own cleanup, must not act on the other operations of the
/// project. The caller already owns it.
pub fn recover_operation(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    owned: &Ownership<'_>,
) -> Result<Vec<Report>, PersistenceError> {
    pass_over(store, scope, workspace_bytes, dispositions, decide, Ownerships::Only(owned), false)
}

/// Where a pass's ownership comes from.
enum Ownerships<'o, 'e> {
    /// Taken for each operation in turn.
    Each(&'o dyn Owners),
    /// Already held by the caller, for its one operation.
    Only(&'o Ownership<'e>),
}

/// Takes the ownership of the enumerated operation `id` and reads its record
/// again under it, so what is decided never comes from the enumeration's
/// snapshot: one settled or gone since is skipped, and one another job owns
/// is reported in progress and left alone. The ownership lasts as long as
/// the caller holds it.
pub(crate) fn acquire<'o>(
    store: &Store,
    owners: &'o dyn Owners,
    id: &OperationId,
) -> Result<Acquired<'o>, PersistenceError> {
    let owned = match owners.own(store.generation(), id.as_str()) {
        Ok(owned) => owned,
        Err(OwnershipRefused::Held { job, .. }) => return Ok(Acquired::InProgress(job)),
        Err(OwnershipRefused::Retired) => return Ok(Acquired::Retired),
    };
    Ok(match store.operation(id)? {
        Some(record) if record.phase != Phase::Settled => Acquired::Owned(owned, record),
        _ => Acquired::Settled,
    })
}

/// What [`acquire`] established about one enumerated operation.
pub(crate) enum Acquired<'o> {
    Owned(Ownership<'o>, OperationRecord),
    InProgress(u64),
    Settled,
    Retired,
}

/// The report of an operation that job `job` owns, as it was enumerated.
pub(crate) fn in_progress(record: &OperationRecord, job: u64) -> Report {
    Report {
        operation_id: record.id.clone(),
        phase: record.phase,
        outcome: None,
        conditions: vec![Condition::InProgress { job }],
        observed: false,
    }
}

fn pass_over(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    ownerships: Ownerships<'_, '_>,
    excluding_generated: bool,
) -> Result<Vec<Report>, PersistenceError> {
    // Adopted legacy records name legacy staging directories, not native
    // ones: only `legacy::settling` recovers them.
    let only = match &ownerships {
        Ownerships::Only(owned) if owned.generation() != store.generation() => {
            return Ok(Vec::new());
        }
        Ownerships::Only(owned) => Some(owned.operation()),
        Ownerships::Each(_) => None,
    };
    let records = store.unsettled(scope.project_id(), scope.root_label())?;
    let mut reports = Vec::with_capacity(records.len());
    let generation = store.generation().to_owned();
    for enumerated in records.into_iter().filter(|record| {
        record.origin == Origin::Native
            && only.is_none_or(|id| record.id.as_str() == id)
            && !(excluding_generated && recovered_by_continuation(record, &generation))
    }) {
        if decide() == Flow::Stop {
            break;
        }
        // Held until this operation's report is taken, and no longer.
        let (_owned, settler, record) = match &ownerships {
            Ownerships::Only(owned) => (None, owned.settler(), enumerated),
            Ownerships::Each(owners) => match acquire(store, *owners, &enumerated.id)? {
                Acquired::Owned(owned, record) => {
                    let settler = owned.settler();
                    (Some(owned), settler, record)
                }
                Acquired::InProgress(job) => {
                    reports.push(in_progress(&enumerated, job));
                    continue;
                }
                Acquired::Settled => continue,
                Acquired::Retired => break,
            },
        };
        let (id, phase) = (record.id.clone(), record.phase);
        let mut pass = Pass::new(store, scope, workspace_bytes, decide, id.clone())
            .settled_by(settler);
        let reconciled = pass.operation(record, dispositions);
        let stopped = pass.stopped;
        let report = match reconciled.and_then(|()| pass.report()) {
            Ok(report) => report,
            Err(error) if shared_failure(&error) => return Err(error),
            // This operation's failure alone: its records stay as they were,
            // and the independent operations after it are still reconciled.
            Err(error) => Report {
                operation_id: id,
                phase,
                outcome: None,
                conditions: vec![Condition::DatabaseFailure {
                    failure: error.class().name(),
                    recoverable: error.class().recoverable(),
                    detail: error.to_string(),
                }],
                observed: false,
            },
        };
        reports.push(report);
        if stopped {
            break;
        }
    }
    Ok(reports)
}

/// Settles an operation as `kept`, leaving every recorded fact and all of its
/// data where they are and releasing its pending protection: the explicit
/// decision to accept an unresolved operation as it stands. It never deletes
/// anything and never stands in for registration: an operation of this
/// generation must first be reconciled into `attention` (or still be
/// `preparing`), have no unconfirmed registration round other than a closed
/// one, and have no completed effect awaiting registration. A record of
/// another generation, which can never be registered or recovered here, is
/// kept only once none of its items is pending other than standalone
/// captures: its other protected paths are released only by the covering
/// scan of `legacy::accept_current_situation`, which never covers the
/// vacated directory a standalone capture protects.
/// An adopted legacy record is kept only through `legacy::keep_in`, which
/// names the obligations it relinquishes.
///
/// Decided and recorded in the caller's transaction `w`, from the records it
/// reads there; the inner `Err` is the refusal, which changes nothing.
pub fn keep_in(w: &Write<'_>, id: &OperationId) -> Result<Result<(), DurableError>, PersistenceError> {
    let refused = |why: &str| Ok(Err(DurableError::Refused(format!("{}: {why}", id.as_str()))));
    let Some(record) = w.operation(id)? else {
        return refused("no such operation");
    };
    if record.origin != Origin::Native {
        return refused("an adopted legacy record is kept only with the obligations it relinquishes");
    }
    let items = w.items(id)?;
    if let Some(why) = keep_refusal(w, &record, &items)? {
        return refused(why);
    }
    for item in items.iter().filter(|item| item.pending) {
        w.check_interrupted()?;
        w.record_item(id, item.ordinal, &facts(item).released())?;
    }
    w.settle(id, record.phase, KEPT)?;
    Ok(Ok(()))
}

/// [`keep_in`] in a transaction of its own, for the records' tests.
#[cfg(test)]
pub fn keep(store: &mut Store, id: &OperationId) -> Result<(), DurableError> {
    store.write(|w| keep_in(w, id))?
}

/// Why the native operation `record` cannot be kept now, if it cannot: the
/// one decision [`keep_in`] and the Recovery Details projection share.
fn keep_refusal(
    records: &impl Records,
    record: &OperationRecord,
    items: &[ItemRecord],
) -> Result<Option<&'static str>, PersistenceError> {
    if record.phase == Phase::Settled {
        return Ok(Some("the operation is already settled"));
    }
    if record.generation != records.generation() {
        // Only an identified category deletion's capture protects a vacated
        // directory no scan covers (RC-02 Finding 3); a generic standalone
        // capture awaits its scan like any other protected path.
        let category = crate::persistence::category::identify(record, items).category().is_some();
        let scanned = (0..items.len())
            .any(|index| items[index].pending && !(category && standalone_capture(items, index)));
        return Ok(scanned.then_some(
            "its protected paths await reconciliation by a scan; accept the current situation instead",
        ));
    }
    if !matches!(record.phase, Phase::Preparing | Phase::Attention) {
        return Ok(Some(
            "only an operation that needs attention, or an unfinished preparation, can be kept; reconcile it first",
        ));
    }
    let round = record.registration_round;
    let standings = records.standings(&record.id)?;
    if withholding(&standings).is_some() {
        return Ok(Some(
            "its registration evidence contradicts itself or its authority, so none of its protection is released",
        ));
    }
    if round > 0 && !record.registration_closed() && !standings.committed(round) {
        return Ok(Some(
            "its registration round is unconfirmed; retry the registration instead",
        ));
    }
    let unregistered = (0..items.len()).any(|index| {
        let item = &items[index];
        item.state == ItemState::Applied
            && item.registered_round.is_none()
            && !withheld(items, index)
    });
    Ok(unregistered.then_some("completed effects are not registered yet"))
}

/// Requests a definitively refused registration round again, unchanged under
/// its permit (`Write::retry_registration`). Only that operation is then
/// passed again ([`recover_operation`]).
pub fn retry_registration(
    store: &mut Store,
    id: &OperationId,
) -> Result<RegistrationRequest, DurableError> {
    Ok(store.write(|w| w.retry_registration(id))?)
}

/// Disposes, as `mode` authorizes, of the retained original of the capture
/// `ordinal`, on explicit direction. Only an applied capture whose
/// registration has committed and whose entry is retained and settled
/// qualifies; an original whose replacement was not applied is never
/// disposed of. Where the composition's business disposition covers the
/// item (`dispositions`), only that mode is accepted: a request can never
/// widen it, such as to a recursive removal of a category directory whose
/// deletion authorizes only an empty one. The disposal is recorded exactly
/// as a pass records it, and `Retained::dispose` enforces the recorded kind.
#[allow(clippy::too_many_arguments)]
pub fn dispose(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    ordinal: u32,
    mode: DisposalMode,
    dispositions: Dispositions<'_>,
    workspace_bytes: u64,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Vec<Condition>, DurableError> {
    let refused =
        |why: &str| DurableError::Refused(format!("{} item {ordinal}: {why}", id.as_str()));
    let record = store
        .operation(id)?
        .ok_or_else(|| refused("no such operation"))?;
    if record.origin != Origin::Native {
        return Err(refused(
            "an adopted legacy record holds no native retention",
        ));
    }
    // Malformed category evidence anywhere in the operation is never
    // disposed of, on any authority (RC-02 Finding 3); a bounded query
    // decides it before anything is read whole.
    if let Some(crate::persistence::category::Identified::Malformed(why)) = store.identified(id)? {
        return Err(refused(&why));
    }
    let items = store.items(id)?;
    let standings = store.standings(id)?;
    if let Some(why) = withholding(&standings) {
        return Err(refused(&why));
    }
    let index = items
        .iter()
        .position(|item| item.ordinal == ordinal)
        .ok_or_else(|| refused("no such item"))?;
    if !disposable_under(&items[index], &|round| standings.committed(round)) {
        return Err(refused(
            "only a retained original whose registration committed can be disposed of",
        ));
    }
    if let Some(authorized) = dispositions(&record, &items[index])
        && authorized != mode
    {
        return Err(refused(&format!(
            "its operation authorizes only {authorized:?} disposal, not {mode:?}"
        )));
    }
    let dir = reopen_operation(scope, store.generation(), &record, workspace_bytes)?;
    let mut pass = Pass::new(store, scope, workspace_bytes, decide, id.clone());
    pass.dispose(&dir, &items[index], mode)?;
    Ok(pass.report.conditions)
}

/// How a pass found the operation directory.
enum Observed<'a> {
    Present(OperationDir<'a>),
    /// Absent on storage that answers.
    Absent,
    Unobservable,
}

/// One native operation's reconciliation within a pass.
struct Pass<'p, 'a> {
    store: &'p mut Store,
    scope: &'a Scope,
    workspace_bytes: u64,
    decide: &'p mut dyn FnMut() -> Flow,
    report: Report,
    /// A stop was decided: nothing further is issued.
    stopped: bool,
    /// Storage did not answer: nothing further is concluded from it.
    unavailable: bool,
    /// The settlement waits of the job that owns the operation, where the
    /// pass holds its ownership: then contention only delays what it records
    /// ([`Pass::record`]).
    settler: Option<Settler>,
}

enum Next {
    Again,
    Done,
}

/// The category authority a pass found an operation under (`Pass::category`).
enum Category {
    Generic,
    Withheld,
}

/// What one restoration attempt established, whichever recorded location
/// the original was moved out of.
enum Attempt {
    Restored,
    /// Nothing was attempted.
    Stopped,
    /// Refused before or by the movement: nothing moved.
    Refused(FsError),
    /// The original's own lookup, where it is recorded, found nothing.
    Absent(FsError),
    Uncertain(FsError),
}

impl From<Result<Option<Moved>, Unmoved>> for Attempt {
    fn from(moved: Result<Option<Moved>, Unmoved>) -> Attempt {
        match moved {
            Ok(Some(_)) => Attempt::Restored,
            Ok(None) => Attempt::Stopped,
            Err(Unmoved {
                error,
                absent: true,
            }) => Attempt::Absent(error),
            Err(Unmoved { error, .. }) if error.kind == FsErrorKind::Uncertain => {
                Attempt::Uncertain(error)
            }
            Err(Unmoved { error, .. }) => Attempt::Refused(error),
        }
    }
}

impl<'p, 'a> Pass<'p, 'a> {
    fn new(
        store: &'p mut Store,
        scope: &'a Scope,
        workspace_bytes: u64,
        decide: &'p mut dyn FnMut() -> Flow,
        operation_id: OperationId,
    ) -> Pass<'p, 'a> {
        Pass {
            store,
            scope,
            workspace_bytes,
            decide,
            report: Report {
                operation_id,
                phase: Phase::Preparing,
                outcome: None,
                conditions: Vec::new(),
                observed: false,
            },
            stopped: false,
            unavailable: false,
            settler: None,
        }
    }

    /// The pass acts under the ownership `settler` came from, whose job
    /// settles what it records.
    fn settled_by(mut self, settler: Settler) -> Self {
        self.settler = Some(settler);
        self
    }

    fn condition(&mut self, condition: Condition) {
        if !self.report.conditions.contains(&condition) {
            self.report.conditions.push(condition);
        }
    }

    fn not_answering(&mut self, error: &FsError) {
        self.unavailable = true;
        self.condition(Condition::Unavailable(error.to_string()));
    }

    /// Storage answered an observation of the operation's private directory.
    fn answered(&mut self) {
        self.report.observed = true;
    }

    /// A record of another generation, whose private directory is only
    /// observed.
    fn other_generation(&mut self, presence: Presence) {
        if matches!(presence, Presence::Present | Presence::Absent) {
            self.answered();
        }
        self.condition(Condition::OtherGeneration(presence));
    }

    fn report(self) -> Result<Report, PersistenceError> {
        let mut report = self.report;
        if let Some(record) = self.store.operation(&report.operation_id)? {
            report.phase = record.phase;
            report.outcome = record.outcome;
        }
        Ok(report)
    }

    /// Records `outcome` of `item`, the complete state it is to have, such as
    /// what a restoration it just issued established. Writing the same state
    /// again changes nothing, so under the operation's ownership contention
    /// only delays it, with the job parked (`durable::settle`), and the
    /// effect is never issued again because its recording waited.
    fn record(&mut self, item: &ItemRecord, outcome: &ItemOutcome) -> Result<(), PersistenceError> {
        let write = |w: &Write<'_>| w.record_item(&item.operation_id, item.ordinal, outcome);
        match &self.settler {
            Some(settler) => settle(self.store, settler, write),
            None => self.store.write(write),
        }
    }

    fn operation(
        &mut self,
        record: OperationRecord,
        dispositions: Dispositions<'_>,
    ) -> Result<(), PersistenceError> {
        if record.generation != self.store.generation() {
            // An older snapshot's records are classified, never replayed:
            // nothing of theirs is reissued, restored, disposed of,
            // registered or restamped here.
            let presence = observe(self.scope, &record.private_dir);
            self.other_generation(presence);
            return Ok(());
        }
        let mut record = record;
        if let Category::Withheld = self.category(&record)? {
            return Ok(());
        }
        loop {
            let next = match record.phase {
                Phase::Preparing => self.preparation(&record)?,
                Phase::Executing => self.interrupted(&record.id)?,
                Phase::Registering => self.registration(&record)?,
                Phase::Attention | Phase::Cleanup => self.reconcile(&record, dispositions)?,
                Phase::Settled => Next::Done,
            };
            match (next, self.store.operation(&record.id)?) {
                (Next::Again, Some(current)) => record = current,
                _ => return Ok(()),
            }
        }
    }

    /// A record left in `preparing` names only where its directory would
    /// be, and changed nothing public. Its directory is removed when it is
    /// empty, or when its marker binds it to the operation, whose private
    /// staging it then holds (`durable::clear_preparation`); one holding data
    /// that nothing binds to it is left for a decision. The preparation
    /// settles once nothing of it remains. A recorded item would contradict
    /// the preparation, so then nothing is removed.
    fn preparation(&mut self, record: &OperationRecord) -> Result<Next, PersistenceError> {
        if !self.store.items(&record.id)?.is_empty() {
            self.condition(Condition::Refused(
                "a preparing operation records items, so its directory is left as it is".to_owned(),
            ));
            return Ok(Next::Done);
        }
        let reopened = self.scope.native().reopen_recorded(&record.private_dir);
        if reopened.as_ref().map_or_else(
            |error| matches!(error.kind, FsErrorKind::Missing | FsErrorKind::WrongType),
            |_| true,
        ) {
            self.answered();
        }
        let left = match reopened {
            Err(error) if error.kind == FsErrorKind::Missing => true,
            // Not a directory: this preparation cannot have created it.
            Err(error) if error.kind == FsErrorKind::WrongType => true,
            Err(error) => {
                self.not_answering(&error);
                false
            }
            Ok(workspace) => {
                match clear_preparation(self.scope, record, workspace, &mut *self.decide) {
                    Cleared::Removed => true,
                    Cleared::Unbound => {
                        self.condition(Condition::UnadoptedDirectory);
                        false
                    }
                    Cleared::Stopped => {
                        self.stopped = true;
                        false
                    }
                    Cleared::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                        self.not_answering(&error);
                        false
                    }
                    Cleared::Failed(error) => {
                        self.condition(Condition::Residue(error.to_string()));
                        false
                    }
                }
            }
        };
        if left {
            self.store
                .write(|w| w.settle(&record.id, Phase::Preparing, ABANDONED))?;
        }
        Ok(Next::Done)
    }

    /// What category authority the operation is under (RC-02 Finding 3):
    /// generic, which this pass recovers; or withheld, reported and left
    /// exactly as it is. A category deletion of this generation is recovered
    /// only by its writer-owned settlement (`crate::category::Settling`,
    /// entered by "Check again"), never mutated by this synchronous pass, and
    /// malformed category evidence is never acted on by anyone.
    fn category(&mut self, record: &OperationRecord) -> Result<Category, PersistenceError> {
        use crate::persistence::category::Identified;
        match self.store.identified(&record.id)? {
            None | Some(Identified::Generic) => Ok(Category::Generic),
            Some(Identified::Malformed(why)) => {
                self.condition(Condition::Refused(why));
                Ok(Category::Withheld)
            }
            Some(Identified::Category(_)) => {
                self.condition(Condition::Refused(
                    "a category deletion is recovered by its own settlement, entered by Check again".to_owned(),
                ));
                Ok(Category::Withheld)
            }
            Some(Identified::Creation(_)) => {
                self.condition(Condition::Refused(
                    "a category creation is recovered by its own settlement, entered by Check again".to_owned(),
                ));
                Ok(Category::Withheld)
            }
        }
    }

    /// An `executing` record is an interrupted operation: the call that may
    /// have been in flight becomes `uncertain` and stays protected, the
    /// never-attempted rest `not_applied`, and the recorded completed
    /// effects are registered, exactly as `Executing::finish` would have, in
    /// one transaction.
    fn interrupted(&mut self, id: &OperationId) -> Result<Next, PersistenceError> {
        self.store.write(|w| classify_interrupted(w, id))?;
        Ok(Next::Again)
    }

    /// Settles the open round from its receipt alone. A committed round
    /// whose reply was lost settles here once; then the next round is issued
    /// if completed effects are still unregistered. Without a receipt, the
    /// same round is requested again under its permit.
    fn registration(&mut self, record: &OperationRecord) -> Result<Next, PersistenceError> {
        let (id, round) = (&record.id, record.registration_round);
        let settled = self.store.write(|w| {
            match w.settle_registration(id, round, Phase::Attention, false)? {
                RoundSettlement::Uncommitted => Ok(None),
                RoundSettlement::Committed { .. } => Ok(Some(w.issue_registration(id)?)),
            }
        })?;
        match settled {
            None => {
                self.condition(Condition::RegistrationDue(RegistrationRequest {
                    operation_id: id.clone(),
                    generation: record.generation.clone(),
                    round,
                    permit_token: record.permit_token.clone().unwrap_or_default(),
                }));
                Ok(Next::Done)
            }
            Some(Some(request)) => {
                self.condition(Condition::RegistrationDue(request));
                Ok(Next::Done)
            }
            Some(None) => Ok(Next::Again),
        }
    }

    /// Reconciles an operation whose execution and registration are over:
    /// completes the authorized recovery and cleanup its records allow,
    /// updates each item's protection, and settles it once nothing
    /// consequential is left.
    fn reconcile(
        &mut self,
        record: &OperationRecord,
        dispositions: Dispositions<'_>,
    ) -> Result<Next, PersistenceError> {
        let id = &record.id;
        // The complete authoritative standing, never a receipt's presence
        // alone: evidence contradicting the registration anywhere withholds
        // every action, protection reconciliation included, as the shared
        // cleanup withholds it.
        let standings = self.store.standings(id)?;
        if let Some(why) = withholding(&standings) {
            self.condition(Condition::Refused(why));
            return Ok(Next::Done);
        }
        let committed = |round: u32| standings.committed(round);
        let round = record.registration_round;
        let closed = record.registration_closed();
        if round > 0 && !committed(round) && !closed {
            // Outside `registering`, the current round is unconfirmed only
            // after a refusal, recorded or reported historically. A removal
            // round is closed, and what it captured restored; any other
            // round's members' physical effects stand and stay protected
            // until it is requested again and commits.
            if self.store.write(|w| w.removal_round(id, round))? {
                self.store.write(|w| w.close_registration(id, round))?;
                return Ok(Next::Again);
            }
            self.condition(Condition::RegistrationRefused { round });
            return Ok(Next::Done);
        }
        if record.phase == Phase::Attention
            && !closed
            && let Some(request) = self.store.write(|w| w.issue_registration(id))?
        {
            self.condition(Condition::RegistrationDue(request));
            return Ok(Next::Done);
        }
        let generation = self.store.generation().to_owned();
        let observed = match reopen_operation(self.scope, &generation, record, self.workspace_bytes)
        {
            Ok(dir) => Observed::Present(dir),
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                Observed::Absent
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error);
                Observed::Unobservable
            }
            Err(DurableError::Persistence(error)) => return Err(error),
            Err(DurableError::Refused(why)) => {
                self.condition(Condition::Refused(why));
                Observed::Unobservable
            }
        };
        if !matches!(observed, Observed::Unobservable) {
            self.answered();
        }
        let reversed = closed.then_some(round);
        match &observed {
            Observed::Present(dir) => self.act(record, dir, &committed, reversed, dispositions)?,
            Observed::Absent => self.clear_absent_candidates(id)?,
            Observed::Unobservable => {}
        }
        let items = self.store.items(id)?;
        let unresolved = self.protect(
            &items,
            &committed,
            reversed,
            matches!(observed, Observed::Absent),
        )?;
        let mut phase = record.phase;
        if unresolved {
            if phase == Phase::Cleanup {
                self.store
                    .write(|w| w.advance(id, Phase::Cleanup, Phase::Attention))?;
            }
            return Ok(Next::Done);
        }
        if phase == Phase::Attention {
            self.store
                .write(|w| w.advance(id, Phase::Attention, Phase::Cleanup))?;
            phase = Phase::Cleanup;
        }
        if self.stopped || self.unavailable {
            return Ok(Next::Done);
        }
        let outcome = match observed {
            Observed::Present(dir) => match dir.remove_if_empty() {
                Ok(()) => RESOLVED,
                Err(error) if error.kind == FsErrorKind::Unavailable => {
                    self.not_answering(&error);
                    return Ok(Next::Done);
                }
                Err(error) => {
                    self.condition(Condition::Residue(error.to_string()));
                    RESOLVED_WITH_RESIDUE
                }
            },
            Observed::Absent => RESOLVED,
            Observed::Unobservable => return Ok(Next::Done),
        };
        let outcome = if self
            .report
            .conditions
            .iter()
            .any(|c| matches!(c, Condition::Residue(_)))
        {
            RESOLVED_WITH_RESIDUE
        } else {
            outcome
        };
        self.store.write(|w| w.settle(id, phase, outcome))?;
        Ok(Next::Done)
    }

    /// The authorized physical actions, in dependency order: restorations,
    /// then the candidate stages they make unneeded, then disposals, then
    /// withdrawn slots. Each acts on records reread after the previous one.
    /// `reversed` is the closed removal round, whose captures are restored.
    fn act(
        &mut self,
        record: &OperationRecord,
        dir: &OperationDir<'_>,
        committed: &dyn Fn(u32) -> bool,
        reversed: Option<u32>,
        dispositions: Dispositions<'_>,
    ) -> Result<(), PersistenceError> {
        for step in 0..4 {
            let items = self.store.items(&record.id)?;
            for (index, item) in items.iter().enumerate() {
                if self.stopped || self.unavailable {
                    return Ok(());
                }
                match step {
                    0 if restorable(&items, index) || returned(item, reversed) => {
                        self.restore(dir, item)?
                    }
                    1 if unneeded_candidate(&items, index) => self.remove_candidate(dir, item)?,
                    2 if disposable_under(item, committed) => match dispositions(record, item) {
                        Some(mode) => self.dispose(dir, item, mode)?,
                        None => {}
                    },
                    3 if withdrawn(item) => self.remove_slot(dir, item)?,
                    _ => {}
                }
            }
        }
        Ok(())
    }

    /// Restores a captured original whose replacement definitely did not
    /// publish, or whose removal round was closed, to its own path, never
    /// replacing anything there.
    fn restore(
        &mut self,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
    ) -> Result<(), PersistenceError> {
        let retained = match reattach(dir, item) {
            Ok(retained) => retained,
            // The recorded slot is gone, so the original is not where the
            // record says, and where it is now is not established: it may
            // have been restored by an earlier, interrupted pass.
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                return self.settle_restoration(item, Attempt::Absent(error), facts(item));
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error);
                return Ok(());
            }
            Err(error) => {
                self.condition(Condition::Refused(error.to_string()));
                return Ok(());
            }
        };
        // The restoration is admitted like any other creation: the capture's
        // own pending protection of its path is the authority it holds while
        // the move is issued, and no other operation's pending effect may be
        // incompatible with recreating the entry there.
        let scope = self.scope;
        let admitted = self.store.write(|w| {
            let conflict = restoration_conflict(w, scope, &item.operation_id, &item.path)?;
            if conflict.is_none() && !item.pending {
                let mut protected = facts(item);
                protected.pending = true;
                w.record_item(&item.operation_id, item.ordinal, &protected)?;
            }
            Ok(conflict)
        })?;
        if let Some(conflict) = admitted {
            let error = FsError::new(FsErrorKind::NotAdmitted, conflict.to_string());
            return self.settle_restoration(item, Attempt::Refused(error), facts(item));
        }
        let mut restored = facts(item).released();
        restored.retained_kind = None;
        restored.detail = Some("restored to its path".to_owned());
        let attempt = match retained.restore(self.scope.root(), &item.path, &mut *self.decide) {
            // The emptied slot could not be removed: kept as residue.
            Restoration::Restored {
                cleanup: Some(error),
                ..
            } => {
                restored.detail = Some(format!("restored to its path; {error}"));
                Attempt::Restored
            }
            Restoration::Restored { cleanup: None, .. } => {
                restored.retained_slot = None;
                Attempt::Restored
            }
            Restoration::Stopped(_) => Attempt::Stopped,
            Restoration::Refused { error, .. } => Attempt::Refused(error),
            Restoration::Absent { error, .. } => Attempt::Absent(error),
            Restoration::Uncertain { error, .. } => Attempt::Uncertain(error),
        };
        self.settle_restoration(item, attempt, restored)
    }

    /// Records what a restoration attempt of `item`'s original established:
    /// on success `restored`, the actual effect; on a stop or a definite
    /// refusal nothing, its prior obligation standing; and otherwise an
    /// uncertain outcome that keeps its data's recorded location and its path
    /// protected. Neither an absent original nor an occupied destination
    /// shows that a restoration took place, and nothing is retried or
    /// reversed.
    fn settle_restoration(
        &mut self,
        item: &ItemRecord,
        attempt: Attempt,
        restored: ItemOutcome,
    ) -> Result<(), PersistenceError> {
        match attempt {
            Attempt::Restored => return self.record(item, &restored),
            Attempt::Stopped => self.stopped = true,
            Attempt::Refused(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
            }
            Attempt::Refused(error) => self.condition(Condition::RestorationRefused {
                ordinal: item.ordinal,
                path: item.path.clone(),
                error: error.to_string(),
            }),
            Attempt::Absent(error) => {
                let detail = format!("the original is not in its recorded slot: {error}");
                return self.record(item, &facts(item).uncertain(detail));
            }
            Attempt::Uncertain(error) => {
                return self.record(item, &facts(item).uncertain(error.to_string()));
            }
        }
        Ok(())
    }

    /// Removes the recorded private stage `stage` of `item` beneath `root` at
    /// most once, through the checked removal, `check` authorizing the entry
    /// at its mutation boundary. Returns whether the stage is gone, removed
    /// or found absent by the removal's own lookup; the caller then records
    /// it cleared.
    ///
    /// The stage's length is withdrawn before the removal is issued, so a
    /// removal that is interrupted or has an unknown outcome is never issued
    /// again: a stage recorded without a length is never removed by
    /// recovery. A stop, or a refusal before anything was issued, restores
    /// the length, and the removal stays due.
    fn remove_stage_once(
        &mut self,
        item: &ItemRecord,
        root: &ContainedRoot,
        stage: &str,
        check: impl FnOnce(&Stat) -> Result<(), FsError>,
    ) -> Result<bool, PersistenceError> {
        let mut withdrawn = facts(item).released();
        withdrawn.stage_length = None;
        withdrawn.detail =
            Some("the stage's removal was issued and is not issued again".to_owned());
        self.record(item, &withdrawn)?;
        let removal = removal::remove_file_checked(root, stage, check, &mut *self.decide);
        let mut due = facts(item).released();
        match removal.outcome {
            Outcome::Complete | Outcome::Absent(_) => return Ok(true),
            Outcome::Stopped => self.stopped = true,
            Outcome::Failed(error) if error.kind == FsErrorKind::Uncertain => {
                withdrawn.detail = Some(format!(
                    "the stage's removal had an unknown outcome and is not issued again: {error}"
                ));
                self.record(item, &withdrawn)?;
                return Ok(false);
            }
            Outcome::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
            }
            // Nothing was removed: the stage stays recorded, kept and due.
            Outcome::Failed(error) => {
                due.detail = Some(format!("the stage's removal was refused: {error}"));
                self.condition(Condition::Refused(error.to_string()));
            }
        }
        self.record(item, &due)?;
        Ok(false)
    }

    /// Removes the unneeded candidate stage of a replacement whose original
    /// has been restored (`remove_stage_once`), then its workspace
    /// only if that leaves it empty. A withdrawn candidate's workspace is
    /// only ever removed while empty.
    fn remove_candidate(
        &mut self,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
    ) -> Result<(), PersistenceError> {
        let Some((workspace, stage)) = item.stage_name.as_deref().and_then(|s| s.split_once('/'))
        else {
            return Ok(());
        };
        // The candidate of a restored original is private and protects
        // nothing.
        let cleared = stage_cleared(item, RESTORED_CANDIDATE_REMOVED).released();
        let candidate = match dir.area().reopen_recorded(workspace) {
            Ok(candidate) => candidate,
            Err(error) if error.kind == FsErrorKind::Missing => {
                return self.record(item, &cleared);
            }
            Err(error) => {
                self.not_answering(&error);
                return Ok(());
            }
        };
        if item.stage_length.is_some() {
            let root = match candidate.dir().try_clone() {
                Ok(dir) => ContainedRoot::from_dir(dir),
                Err(error) => {
                    self.not_answering(&classify("open candidate workspace", error));
                    return Ok(());
                }
            };
            let gone = self.remove_stage_once(item, &root, stage, |_| Ok(()))?;
            drop(root);
            if !gone {
                return Ok(());
            }
        }
        let removed_now = item.stage_length.is_some();
        match candidate.remove_empty() {
            Ok(()) => self.record(item, &cleared),
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
                if !removed_now {
                    return Ok(());
                }
                // The stage is gone; the empty-only removal of its workspace
                // stays due.
                let mut withdrawn = facts(item).released();
                withdrawn.stage_length = None;
                withdrawn.detail = Some(format!(
                    "the candidate was removed, its workspace not yet: {error}"
                ));
                self.record(item, &withdrawn)
            }
            // Whatever the workspace still holds stays recorded.
            Err(error) if !removed_now => {
                self.condition(Condition::Residue(error.to_string()));
                Ok(())
            }
            Err(error) => {
                self.condition(Condition::Residue(error.to_string()));
                self.record(item, &cleared)
            }
        }
    }

    /// Settles the candidates of restored originals once the operation
    /// directory, which holds every candidate workspace of its area, is
    /// confirmed absent: as when the candidate's own workspace is confirmed
    /// absent, there is nothing left to remove. Only candidates are cleared;
    /// every other private reference keeps its record.
    fn clear_absent_candidates(&mut self, id: &OperationId) -> Result<(), PersistenceError> {
        let items = self.store.items(id)?;
        for (index, item) in items.iter().enumerate() {
            if unneeded_candidate(&items, index) {
                let cleared = stage_cleared(item, RESTORED_CANDIDATE_REMOVED).released();
                self.record(item, &cleared)?;
            }
        }
        Ok(())
    }

    /// Disposes of a retained original. The kind is withdrawn before the
    /// removal is issued, so an interruption or a partial or uncertain
    /// removal leaves a slot that is only ever removed while empty, never a
    /// retried disposal. A refusal that removed nothing restores the kind.
    fn dispose(
        &mut self,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
        mode: DisposalMode,
    ) -> Result<(), PersistenceError> {
        let retained = match reattach(dir, item) {
            Ok(retained) => retained,
            Err(DurableError::Filesystem(error)) if error.kind == FsErrorKind::Missing => {
                // An authorized disposal is satisfied by absence: nothing is
                // removed, and nothing retained remains.
                let mut outcome = facts(item).released();
                outcome.retained_slot = None;
                outcome.retained_kind = None;
                outcome.detail = Some(format!("nothing left to dispose of: {error}"));
                return self.record(item, &outcome);
            }
            Err(DurableError::Filesystem(error)) => {
                self.not_answering(&error);
                return Ok(());
            }
            Err(error) => {
                self.condition(Condition::Refused(error.to_string()));
                return Ok(());
            }
        };
        let mut withdrawn = facts(item).released();
        withdrawn.retained_kind = None;
        withdrawn.detail = Some("disposal issued".to_owned());
        self.record(item, &withdrawn)?;
        match retained.dispose(mode, &mut *self.decide) {
            Disposal::Disposed { cleanup, .. } | Disposal::Absent { cleanup, .. } => {
                withdrawn.detail = Some("disposed of".to_owned());
                if let Some(error) = cleanup {
                    withdrawn.detail = Some(format!("disposed of; {error}"));
                } else {
                    withdrawn.retained_slot = None;
                }
                self.record(item, &withdrawn)
            }
            Disposal::Kept { removal, retained } => {
                let outcome = if retained.settled() {
                    // Nothing was removed: still the authorized original.
                    facts(item).released()
                } else {
                    withdrawn
                };
                match removal.outcome {
                    Outcome::Stopped => self.stopped = true,
                    Outcome::Failed(error) if error.kind == FsErrorKind::Unavailable => {
                        self.not_answering(&error);
                    }
                    Outcome::Failed(error) => self.condition(Condition::Refused(error.to_string())),
                    Outcome::Complete | Outcome::Absent(_) => {}
                }
                self.record(item, &outcome)
            }
        }
    }

    /// Removes a slot that holds no authorized entry, only while empty.
    fn remove_slot(
        &mut self,
        dir: &OperationDir<'_>,
        item: &ItemRecord,
    ) -> Result<(), PersistenceError> {
        let Some(slot) = &item.retained_slot else {
            return Ok(());
        };
        let removed = match dir.area().reopen_recorded(slot) {
            Ok(workspace) => workspace.remove_empty(),
            Err(error) if error.kind == FsErrorKind::Missing => Ok(()),
            Err(error) => Err(error),
        };
        match removed {
            Ok(()) => {
                let mut outcome = facts(item);
                outcome.retained_slot = None;
                self.record(item, &outcome)
            }
            Err(error) if error.kind == FsErrorKind::Unavailable => {
                self.not_answering(&error);
                Ok(())
            }
            Err(error) => {
                self.condition(Condition::Residue(error.to_string()));
                Ok(())
            }
        }
    }

    /// Updates each item's pending protection from its record, and reports
    /// what is unresolved: whether anything keeps the operation from
    /// settling. `dir_absent` is a confirmed absence of the operation
    /// directory.
    fn protect(
        &mut self,
        items: &[ItemRecord],
        committed: &dyn Fn(u32) -> bool,
        reversed: Option<u32>,
        dir_absent: bool,
    ) -> Result<bool, PersistenceError> {
        let (unresolved, changes) = protection(
            items,
            committed,
            reversed,
            dir_absent,
            &mut |condition| self.condition(condition),
        );
        if !changes.is_empty() {
            self.store.write(|w| {
                for (item, pending) in &changes {
                    let mut outcome = facts(item);
                    outcome.pending = *pending;
                    w.record_item(&item.operation_id, item.ordinal, &outcome)?;
                }
                Ok(())
            })?;
        }
        Ok(unresolved)
    }
}

/// The pending protection each item's record calls for, and whether
/// anything keeps the operation from settling: the one rule of the
/// synchronous pass ([`Pass::protect`]) and of the shared cleanup
/// continuation (`crate::generated::cleanup`). `committed` says whether a
/// round's registration authorizes its members as registered; `reversed` is
/// the closed removal round; `dir_absent` a confirmed absence of the
/// operation directory. Returns the items whose protection changes, with
/// the protection each is to have; each unresolved fact is reported through
/// `condition`.
pub(crate) fn protection<'i>(
    items: &'i [ItemRecord],
    committed: &dyn Fn(u32) -> bool,
    reversed: Option<u32>,
    dir_absent: bool,
    condition: &mut dyn FnMut(Condition),
) -> (bool, Vec<(&'i ItemRecord, bool)>) {
    let mut unresolved = false;
    let mut changes = Vec::new();
    for index in 0..items.len() {
        let (keeps, pending) = protect_one(items, index, committed, reversed, dir_absent, condition);
        unresolved |= keeps;
        if let Some(pending) = pending {
            changes.push((&items[index], pending));
        }
    }
    (unresolved, changes)
}

/// [`protection`] of the item at `index` alone, which reads of `items` only
/// that item and its neighbours (`index - 1`, `index + 1`): whether it keeps
/// the operation from settling, and the protection it is to have where that
/// changes. A walk over an operation's items with a window of three applies
/// it item by item (`crate::generated::cleanup`, D2-READ01).
pub(crate) fn protect_one(
    items: &[ItemRecord],
    index: usize,
    committed: &dyn Fn(u32) -> bool,
    reversed: Option<u32>,
    dir_absent: bool,
    condition: &mut dyn FnMut(Condition),
) -> (bool, Option<bool>) {
    {
        let item = &items[index];
        let (ordinal, path) = (item.ordinal, item.path.clone());
        let retains = holds_entry(item);
        // The candidate of a restored original is private and protects
        // nothing: the restored original holds the path. Until its removal
        // is issued it is still due; afterwards it is residue.
        let candidate = unneeded_candidate(items, index);
        let kept_stage = item.stage_name.is_some() && !(candidate && item.stage_length.is_none());
        let pending = match item.state {
            ItemState::NotApplied if candidate => {
                let stage = item.stage_name.clone().unwrap_or_default();
                if kept_stage {
                    condition(Condition::CandidateDue { ordinal, stage });
                } else {
                    condition(Condition::Residue(format!(
                        "candidate stage {stage}: its removal was issued and is not issued again"
                    )));
                }
                false
            }
            ItemState::Uncertain | ItemState::Planned => {
                condition(Condition::Uncertain { ordinal, path });
                true
            }
            ItemState::Applied if retains => {
                condition(Condition::Retained { ordinal, path });
                // The path of an original awaiting restoration stays
                // protected; after a committed replacement it holds the
                // registered replacement, and the original is private.
                withheld(items, index) || returned(item, reversed)
            }
            ItemState::NotApplied if item.stage_name.is_some() => {
                condition(Condition::KeptStage { ordinal, path });
                true
            }
            // A created directory of a closed round keeps its protection
            // until its compensation is recorded, which alone releases it.
            ItemState::Applied if created_in_closed(item, reversed) => {
                if item.pending {
                    condition(Condition::CompensationDue { ordinal, path });
                }
                item.pending
            }
            // A closed round's member registers nothing any more: once its
            // entry is restored it protects nothing.
            ItemState::Applied => item
                .registered_round
                .is_some_and(|round| !committed(round) && Some(round) != reversed),
            ItemState::NotApplied => false,
        };
        let keeps = pending || retains || kept_stage;
        if item.retained_slot.is_some() && !retains {
            let slot = item.retained_slot.clone().unwrap_or_default();
            condition(Condition::Residue(format!("withdrawn retention slot {slot}")));
        }
        if dir_absent && (retains || kept_stage) {
            condition(Condition::PrivateDataMissing);
        }
        (keeps, (pending != item.pending).then_some(pending))
    }
}

/// Observes, without acquiring it, the directory a record names.
fn observe(scope: &Scope, private_dir: &str) -> Presence {
    match scope.native().reopen_recorded(private_dir) {
        Ok(_) => Presence::Present,
        Err(error) if error.kind == FsErrorKind::Missing => Presence::Absent,
        Err(error) => Presence::Unobservable(error.to_string()),
    }
}

/// Classifies the operation `id`, interrupted in `executing`, in the
/// transaction `w`, as `Executing::finish` would have ended it: the call
/// that may have been in flight becomes `uncertain` and stays protected, the
/// never-attempted rest `not_applied` (`durable::statuses`), and the
/// recorded completed effects' round is issued, or the operation moves to
/// `attention`. Returns whether a round was issued. The one rule of the
/// synchronous pass and of the shared cleanup of a recovered operation
/// (`crate::generated::cleanup`).
///
/// The items are read one at a time in ordinal order, as neighbours
/// (`Kept::Neighbour`: no texts beside their paths), and classified as they
/// are read ([`crate::durable::Classifier`]): what it holds does not grow
/// with the operation's size (D2-READ01).
pub(crate) fn classify_interrupted(w: &Write<'_>, id: &OperationId) -> Result<bool, PersistenceError> {
    classify_items(w, id)?;
    if w.issue_registration(id)?.is_some() {
        return Ok(true);
    }
    w.advance(id, Phase::Executing, Phase::Attention)?;
    Ok(false)
}

/// The classification of [`classify_interrupted`] alone, in the transaction
/// `w`, the operation staying `executing`: for a category deletion governed
/// by the eligibility contract, whose round only its eligibility transition
/// issues (`Pass::eligibility`).
pub(crate) fn classify_items(w: &Write<'_>, id: &OperationId) -> Result<(), PersistenceError> {
    use crate::persistence::records::{At, Kept};
    let mut classifier = crate::durable::Classifier::new(Phase::Executing);
    let mut at = At::From(0);
    // Any recorded path is read here: the synchronous pass classifies
    // every operation it may meet, and one row at a time is bounded by the
    // column's limit.
    while let Some(item) = w.planning_item(id, at, Kept::Neighbour, "", usize::MAX)? {
        at = At::After(item.ordinal);
        let status = classifier.next(&item);
        let outcome = match status {
            Status::PossiblyIssued => ItemOutcome {
                state: ItemState::Uncertain,
                pending: true,
                detail: Some("interrupted: the call may have been issued, with unknown outcome".to_owned()),
                ..none()
            },
            Status::NotAttempted => ItemOutcome {
                state: ItemState::NotApplied,
                pending: false,
                detail: Some("interrupted before it was attempted".to_owned()),
                ..none()
            },
            _ => continue,
        };
        w.record_item(id, item.ordinal, &outcome)?;
    }
    Ok(())
}

pub(crate) fn none() -> ItemOutcome {
    ItemOutcome {
        state: ItemState::Planned,
        stage_name: None,
        stage_length: None,
        retained_slot: None,
        retained_kind: None,
        pending: true,
        detail: None,
    }
}

/// The item's recorded facts, to be written back with some changed.
pub(crate) fn facts(item: &ItemRecord) -> ItemOutcome {
    ItemOutcome {
        state: item.state,
        stage_name: item.stage_name.clone(),
        stage_length: item.stage_length,
        retained_slot: item.retained_slot.clone(),
        retained_kind: item.retained_kind,
        pending: item.pending,
        detail: item.detail.clone(),
    }
}

impl ItemOutcome {
    pub(crate) fn released(mut self) -> ItemOutcome {
        self.pending = false;
        self
    }

    /// An unknown outcome of a movement of the retained entry: it keeps its
    /// slot and kind, and its path stays protected.
    pub(crate) fn uncertain(mut self, detail: String) -> ItemOutcome {
        self.state = ItemState::Uncertain;
        self.pending = true;
        self.detail = Some(detail);
        self
    }
}

/// A recorded private stage once nothing of it remains to remove: removed,
/// or confirmed absent, which settles a cleanup obligation. Never used for
/// data whose absence is itself a loss, such as a missing original.
///
/// Only the private obligation settles: the item's path protection is
/// kept, because it may guard a public path whose reconciliation is
/// independent of the stage. A caller whose stage alone was protected
/// releases it.
pub(crate) fn stage_cleared(item: &ItemRecord, detail: &str) -> ItemOutcome {
    let mut cleared = facts(item);
    cleared.stage_name = None;
    cleared.stage_length = None;
    cleared.detail = Some(detail.to_owned());
    cleared
}

/// Native outcomes that are Recovery Details notices whatever the items
/// record: an explicit decision, or private residue recovery could not remove.
const NOTABLE: [&str; 3] = [KEPT, legacy::ACCEPTED_UNRESOLVED, RESOLVED_WITH_RESIDUE];

/// Whether a settled record is an unacknowledged Recovery Details notice,
/// which may be acknowledged: acknowledgement records only that it was seen,
/// never mutates its data and releases nothing.
///
/// Every adopted legacy record is one. A native record is one when it was
/// kept, accepted as it stood after a Restore, settled with residue, or
/// resolved after its records show that a captured original was withheld
/// from a replacement that was not applied, that is, restored by recovery. Anything else, such as an ordinary
/// completed operation or an abandoned preparation, records no notice.
pub fn acknowledgeable(record: &OperationRecord, items: &[ItemRecord]) -> bool {
    let notice = match record.origin {
        Origin::Legacy => true,
        Origin::Native => match record.outcome.as_deref() {
            Some(outcome) if NOTABLE.contains(&outcome) => true,
            Some(RESOLVED) => (0..items.len()).any(|index| withheld(items, index)),
            _ => false,
        },
    };
    notice && record.phase == Phase::Settled && record.acknowledged_at.is_none()
}

/// Acknowledges the resolved notice `id` of the recorded scope `project_id`
/// and `root_label`, deciding and writing in the caller's transaction `w`;
/// the inner `Err` is the refusal, decided from the records `w` reads.
/// Records only: nothing is observed or mutated, no obligation is released,
/// and an archived project's history may be acknowledged like any other. The
/// live acknowledgement attempts this through the session's write owner
/// (`decision::Deciding`).
pub fn acknowledge_in(
    w: &crate::persistence::records::Write<'_>,
    project_id: Option<i64>,
    root_label: &str,
    id: &OperationId,
) -> Result<Result<(), DurableError>, PersistenceError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let Some(record) = w.operation(id)? else {
        return Ok(Err(refused("no such operation")));
    };
    if record.project_id != project_id || record.root_label != root_label {
        return Ok(Err(refused(
            "the record does not belong to the requested project root",
        )));
    }
    if !acknowledgeable(&record, &w.items(id)?) {
        return Ok(Err(refused("it is not an unacknowledged resolved notice")));
    }
    w.acknowledge(id)?;
    Ok(Ok(()))
}

/// [`acknowledge_in`] in a transaction of its own, for the records' tests.
#[cfg(test)]
pub fn acknowledge(
    store: &mut Store,
    project_id: Option<i64>,
    root_label: &str,
    id: &OperationId,
) -> Result<(), DurableError> {
    store.write(|w| acknowledge_in(w, project_id, root_label, id))?
}

/// Whether the item records a retained entry: a slot and its kind.
pub(crate) fn holds_entry(item: &ItemRecord) -> bool {
    item.effect == Effect::Capture && item.retained_slot.is_some() && item.retained_kind.is_some()
}

/// The replacement item paired with the capture at `index`, if any.
fn replacement_of(items: &[ItemRecord], index: usize) -> Option<&ItemRecord> {
    let capture = &items[index];
    items.get(index + 1).filter(|replace| {
        capture.effect == Effect::Capture
            && replace.effect == Effect::Replace
            && replace.path == capture.path
    })
}

/// An applied capture whose replacement was not applied: never registered.
pub(crate) fn withheld(items: &[ItemRecord], index: usize) -> bool {
    items[index].state == ItemState::Applied
        && replacement_of(items, index).is_some_and(|replace| replace.state != ItemState::Applied)
}

/// A retained original whose replacement definitely did not publish.
pub(crate) fn restorable(items: &[ItemRecord], index: usize) -> bool {
    withheld(items, index)
        && holds_entry(&items[index])
        && items[index].registered_round.is_none()
        && replacement_of(items, index)
            .is_some_and(|replace| replace.state == ItemState::NotApplied)
}

/// The recorded candidate stage of a replacement whose original was
/// restored, whether its removal is still due or already issued.
pub(crate) fn unneeded_candidate(items: &[ItemRecord], index: usize) -> bool {
    let item = &items[index];
    let Some(capture) = index.checked_sub(1) else {
        return false;
    };
    item.effect == Effect::Replace
        && item.state == ItemState::NotApplied
        && item.stage_name.is_some()
        && withheld(items, capture)
        && items[capture].retained_kind.is_none()
}

/// A capture with no replacement taking its path: a removal of its entry,
/// such as a category deletion's.
fn standalone_capture(items: &[ItemRecord], index: usize) -> bool {
    items[index].effect == Effect::Capture && replacement_of(items, index).is_none()
}

/// A retained entry of an applied capture in the closed removal round
/// `reversed`: restored, never disposed of.
pub(crate) fn returned(item: &ItemRecord, reversed: Option<u32>) -> bool {
    item.state == ItemState::Applied
        && holds_entry(item)
        && reversed.is_some()
        && item.registered_round == reversed
}

/// Why the complete authoritative standing of an operation's registration
/// withholds every action on its members' effects, if it does: the
/// operation is not the records' authority, or its registration evidence
/// contradicts itself anywhere (`Standings::unauthorized`,
/// `Standings::contradiction`). The one withholding rule of the synchronous
/// pass, its explicit decisions, the Recovery Details eligibility and the
/// shared cleanup continuation (`crate::generated::cleanup`).
pub(crate) fn withholding(standings: &Standings) -> Option<String> {
    if let Some(why) = standings.unauthorized() {
        return Some(format!("unauthorized: {why}"));
    }
    standings.contradiction().map(|why| format!("contradicted: {why}"))
}

/// A retained, settled original of a capture whose registration
/// authorizes its members as registered, `committed` saying whether a
/// round's does (`Standings::committed`).
pub(crate) fn disposable_under(item: &ItemRecord, committed: &dyn Fn(u32) -> bool) -> bool {
    item.state == ItemState::Applied && holds_entry(item) && item.registered_round.is_some_and(committed)
}

/// The directory an exclusive creation made (an applied `create_directory`)
/// that is a member of the closed round `reversed`: its registration was
/// definitively refused, and no receipt can commit it any more.
pub(crate) fn created_in_closed(item: &ItemRecord, reversed: Option<u32>) -> bool {
    item.effect == Effect::CreateDirectory
        && item.state == ItemState::Applied
        && reversed.is_some()
        && item.registered_round == reversed
}

/// A created directory of a closed round whose empty-only compensation is
/// still due (L3-D1): it is still protected, which only the recorded
/// compensation releases. Its removal is repeatable while protected: the
/// exclusive admission keeps every other effect off the entry, so the
/// directory at the path is the one the operation created, or nothing.
pub(crate) fn compensable(item: &ItemRecord, reversed: Option<u32>) -> bool {
    created_in_closed(item, reversed) && item.pending
}

/// A slot recorded without a kind: it holds no authorized entry.
pub(crate) fn withdrawn(item: &ItemRecord) -> bool {
    item.effect == Effect::Capture && item.retained_slot.is_some() && item.retained_kind.is_none()
}

#[cfg(test)]
mod tests;
