//! Restart recovery of durable native operations: one repeatable pass that
//! reconciles the unsettled records of one granted scope with what its
//! storage now shows, completes the ordinary authorized recovery and cleanup
//! they allow through the shared filesystem operations, and reports what
//! stays unresolved ([`recover`]), plus the few explicit dispositions the
//! records can safely support ([`keep`], [`retry_registration`],
//! [`dispose`], [`acknowledge`]). [`projection`] presents them for Recovery
//! Details, and [`job`] carries both over the private protocol in the
//! recovery qualification composition.
//!
//! **Coordination.** A pass works under the composition's [`Scope`] grant,
//! and only operations of that scope's project change its paths. The
//! composition runs the pass as the body of a job of that project, so the job
//! engine's project grant keeps every other CreatorCrate operation of the
//! project out of it for the whole pass; nothing here coordinates on its
//! own.
//!
//! **Records decide.** Every action follows from the durable record alone;
//! the filesystem is observed only to carry out what the record already
//! authorizes and to tell an absent entry from storage that does not answer.
//! A present entry never establishes that a mutation took effect, an absent
//! receipt never establishes that it did not, and an interrupted call's items
//! are classified by the execution order (`durable::statuses`): a call that
//! may have been in flight is recorded `uncertain` and keeps its paths
//! protected, and the rest of the plan `not_applied`. Nothing is replayed,
//! reversed or compensated, and unrecorded private data is never adopted.
//!
//! **What settles automatically.** A preparation that left nothing, only an
//! empty directory, or private staging in a directory its marker binds to it
//! (`durable::clear_preparation`); the registration of recorded completed effects and a
//! round whose receipt exists; the restoration of an original captured for a
//! replacement that definitely did not publish, and then the removal of that
//! replacement's unneeded candidate stage; the disposal of a retained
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
//! disposal authority covers; a refused registration round; recorded private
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
//! **Adopted legacy records** ([`legacy`]) are reconciled by the same pass,
//! through their own entry point, because their authority differs: their
//! private data is in the legacy staging directories, never in a native
//! workspace, and their authority comes from validated historical evidence.
//! The consequential decisions are the same functions for both: what a
//! restoration attempt establishes (`Pass::settle_restoration`), the
//! single-issue removal of a recorded stage (`Pass::remove_stage_once`) and
//! the record of a stage that is gone (`stage_cleared`).
//!
//! **Records of another database generation**, native or adopted, are only
//! observed by the pass. A historical native record whose items still protect
//! paths is settled only by "Accept current situation", through the covering
//! scanner reconciliation [`legacy`] shares for both origins; Keep, which
//! releases protection without a scan, applies to it only once nothing of it
//! is pending.

use rustix::fs::Stat;

use crate::durable::{
    ABANDONED, Cleared, DurableError, OperationDir, Scope, Status, clear_preparation, reattach,
    reopen_operation, statuses,
};
use crate::filesystem::movement::{Disposal, DisposalMode, Moved, Restoration, Unmoved};
use crate::filesystem::removal::{self, Outcome};
use crate::filesystem::workspace::{ContainedRoot, Flow, FsError, FsErrorKind, classify};
use crate::persistence::records::{
    Effect, ItemOutcome, ItemRecord, ItemState, OperationId, OperationRecord, Origin, Phase,
};
use crate::persistence::registration::{RegistrationRequest, RoundSettlement};
use crate::persistence::{PersistenceError, Store};

pub mod job;
pub mod legacy;
pub mod projection;

/// Settled outcomes recorded here.
const RESOLVED: &str = "resolved";
const RESOLVED_WITH_RESIDUE: &str = "resolved_with_residue";
const KEPT: &str = "kept";

const RESTORED_CANDIDATE_REMOVED: &str = "its original was restored; the candidate was removed";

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
    /// the operation. It was never adopted or removed: only [`keep`] settles
    /// it, leaving the data in place.
    UnadoptedDirectory,
    /// The registration round must be requested, again if it was before,
    /// unchanged under its permit.
    RegistrationDue(RegistrationRequest),
    /// The current round was definitively refused: [`retry_registration`]
    /// requests it again unchanged.
    RegistrationRefused { round: u32 },
    /// The item's outcome is unknown: its paths stay protected and its data
    /// is kept.
    Uncertain { ordinal: u32, path: String },
    /// A captured original is retained: awaiting restoration if its
    /// replacement was not applied, otherwise a disposition that no
    /// authority covered ([`dispose`] or [`keep`]).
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
    /// own staging, which stays unsettled for a later pass to remove.
    Residue(String),
    /// The records refused the action.
    Refused(String),
    /// Adopted legacy public paths await the existing scanner's
    /// reconciliation (`legacy::settle_reconciled`).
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
/// The caller holds the project grant of the scope's project for the whole
/// pass. A persistence failure ends the pass: nothing further is safe to
/// decide without the records.
pub fn recover(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
) -> Result<Vec<Report>, PersistenceError> {
    pass_over(store, scope, workspace_bytes, dispositions, decide, None)
}

/// The pass of [`recover`] over the one native operation `id`, if it is
/// unsettled under `scope`, and over nothing else: an explicit decision about
/// one operation, such as [`retry_registration`], must not act on the other
/// operations of the project.
pub fn recover_operation(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    id: &OperationId,
) -> Result<Vec<Report>, PersistenceError> {
    pass_over(store, scope, workspace_bytes, dispositions, decide, Some(id))
}

fn pass_over(
    store: &mut Store,
    scope: &Scope,
    workspace_bytes: u64,
    dispositions: Dispositions<'_>,
    decide: &mut dyn FnMut() -> Flow,
    only: Option<&OperationId>,
) -> Result<Vec<Report>, PersistenceError> {
    // Adopted legacy records name legacy staging directories, not native
    // ones: only `legacy::recover_legacy` reconciles them.
    let records = store.unsettled(scope.project_id(), scope.root_label())?;
    let mut reports = Vec::with_capacity(records.len());
    for record in records.into_iter().filter(|record| {
        record.origin == Origin::Native && only.is_none_or(|id| record.id == *id)
    }) {
        if decide() == Flow::Stop {
            break;
        }
        let mut pass = Pass::new(store, scope, workspace_bytes, decide, record.id.clone());
        pass.operation(record, dispositions)?;
        let stopped = pass.stopped;
        reports.push(pass.report()?);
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
/// `preparing`), have no unconfirmed registration round, and have no
/// completed effect awaiting registration. A record of another generation,
/// which can never be registered or recovered here, is kept only once none
/// of its items is pending: its protected paths are released only by the
/// covering scan of `legacy::accept_current_situation`.
/// An adopted legacy record is kept only through `legacy::keep`, which names
/// the obligations it relinquishes.
pub fn keep(store: &mut Store, id: &OperationId) -> Result<(), DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    let record = store
        .operation(id)?
        .ok_or_else(|| refused("no such operation"))?;
    if record.origin != Origin::Native {
        return Err(refused(
            "an adopted legacy record is kept only with the obligations it relinquishes",
        ));
    }
    let items = store.items(id)?;
    if let Some(why) = keep_refusal(store, &record, &items)? {
        return Err(refused(why));
    }
    store.write(|w| {
        for item in items.iter().filter(|item| item.pending) {
            w.record_item(id, item.ordinal, &facts(item).released())?;
        }
        w.settle(id, record.phase, KEPT)
    })?;
    Ok(())
}

/// Why the native operation `record` cannot be kept now, if it cannot: the
/// one decision [`keep`] and the Recovery Details projection share.
fn keep_refusal(
    store: &Store,
    record: &OperationRecord,
    items: &[ItemRecord],
) -> Result<Option<&'static str>, PersistenceError> {
    if record.phase == Phase::Settled {
        return Ok(Some("the operation is already settled"));
    }
    if record.generation != store.generation() {
        return Ok(items.iter().any(|item| item.pending).then_some(
            "its protected paths await reconciliation by a scan; accept the current situation instead",
        ));
    }
    if !matches!(record.phase, Phase::Preparing | Phase::Attention) {
        return Ok(Some(
            "only an operation that needs attention, or an unfinished preparation, can be kept; reconcile it first",
        ));
    }
    let round = record.registration_round;
    if round > 0 && !store.committed_rounds(&record.id)?.contains(&round) {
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
/// disposed of. The disposal is recorded exactly as a pass records it, and
/// `Retained::dispose` enforces the recorded kind.
pub fn dispose(
    store: &mut Store,
    scope: &Scope,
    id: &OperationId,
    ordinal: u32,
    mode: DisposalMode,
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
    let items = store.items(id)?;
    let committed = store.committed_rounds(id)?;
    let index = items
        .iter()
        .position(|item| item.ordinal == ordinal)
        .ok_or_else(|| refused("no such item"))?;
    if !disposable(&items[index], &committed) {
        return Err(refused(
            "only a retained original whose registration committed can be disposed of",
        ));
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

/// One operation's reconciliation within a pass, native or adopted legacy.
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
    /// The project is archived: nothing is mutated and no scan is requested.
    archived: bool,
}

enum Next {
    Again,
    Done,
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
            archived: false,
        }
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

    fn record(&mut self, item: &ItemRecord, outcome: &ItemOutcome) -> Result<(), PersistenceError> {
        self.store
            .write(|w| w.record_item(&item.operation_id, item.ordinal, outcome))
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

    /// An `executing` record is an interrupted operation: the call that may
    /// have been in flight becomes `uncertain` and stays protected, the
    /// never-attempted rest `not_applied`, and the recorded completed
    /// effects are registered, exactly as `Executing::finish` would have, in
    /// one transaction.
    fn interrupted(&mut self, id: &OperationId) -> Result<Next, PersistenceError> {
        let items = self.store.items(id)?;
        let classified = statuses(Phase::Executing, &items);
        self.store.write(|w| {
            for (item, status) in items.iter().zip(&classified) {
                let outcome = match status {
                    Status::PossiblyIssued => ItemOutcome {
                        state: ItemState::Uncertain,
                        pending: true,
                        detail: Some(
                            "interrupted: the call may have been issued, with unknown outcome"
                                .to_owned(),
                        ),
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
            if w.issue_registration(id)?.is_none() {
                w.advance(id, Phase::Executing, Phase::Attention)?;
            }
            Ok(())
        })?;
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
        let committed = self.store.committed_rounds(id)?;
        let round = record.registration_round;
        if round > 0 && !committed.contains(&round) {
            // Outside `registering`, only a definite refusal leaves the
            // current round unconfirmed. Its members' physical effects stand
            // and stay protected until the round is retried and commits.
            self.condition(Condition::RegistrationRefused { round });
            return Ok(Next::Done);
        }
        if record.phase == Phase::Attention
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
        match &observed {
            Observed::Present(dir) => self.act(record, dir, &committed, dispositions)?,
            Observed::Absent => self.clear_absent_candidates(id)?,
            Observed::Unobservable => {}
        }
        let items = self.store.items(id)?;
        let unresolved = self.protect(&items, &committed, matches!(observed, Observed::Absent))?;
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
    fn act(
        &mut self,
        record: &OperationRecord,
        dir: &OperationDir<'_>,
        committed: &[u32],
        dispositions: Dispositions<'_>,
    ) -> Result<(), PersistenceError> {
        for step in 0..4 {
            let items = self.store.items(&record.id)?;
            for (index, item) in items.iter().enumerate() {
                if self.stopped || self.unavailable {
                    return Ok(());
                }
                match step {
                    0 if restorable(&items, index) => self.restore(dir, item)?,
                    1 if unneeded_candidate(&items, index) => self.remove_candidate(dir, item)?,
                    2 if disposable(item, committed) => match dispositions(record, item) {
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
    /// publish to its own path, never replacing anything there.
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
                return self.settle_restoration(item, false, Attempt::Absent(error), facts(item));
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
        self.settle_restoration(item, false, attempt, restored)
    }

    /// Records what a restoration attempt of `item`'s original established:
    /// on success `restored`, the actual effect; on a stop or a definite
    /// refusal the item's prior obligation, rewritten only if the attempt was
    /// `planned`, that is, recorded as possibly issued before it was made;
    /// and otherwise an uncertain outcome that keeps its data's recorded
    /// location and its path protected. Neither an absent original nor an
    /// occupied destination shows that a restoration took place, and nothing
    /// is retried or reversed.
    fn settle_restoration(
        &mut self,
        item: &ItemRecord,
        planned: bool,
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
        if planned {
            self.record(item, &facts(item))?;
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
        committed: &[u32],
        dir_absent: bool,
    ) -> Result<bool, PersistenceError> {
        let mut unresolved = false;
        let mut changes = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let (ordinal, path) = (item.ordinal, item.path.clone());
            let retains = holds_entry(item);
            // The candidate of a restored original is private and protects
            // nothing: the restored original holds the path. Until its
            // removal is issued it is still due; afterwards it is residue.
            let candidate = unneeded_candidate(items, index);
            let kept_stage = item.stage_name.is_some() && !(candidate && item.stage_length.is_none());
            let pending = match item.state {
                ItemState::NotApplied if candidate => {
                    let stage = item.stage_name.clone().unwrap_or_default();
                    if kept_stage {
                        self.condition(Condition::CandidateDue { ordinal, stage });
                    } else {
                        self.condition(Condition::Residue(format!(
                            "candidate stage {stage}: its removal was issued and is not issued again"
                        )));
                    }
                    false
                }
                ItemState::Uncertain | ItemState::Planned => {
                    self.condition(Condition::Uncertain { ordinal, path });
                    true
                }
                ItemState::Applied if retains => {
                    self.condition(Condition::Retained { ordinal, path });
                    // The path of an original awaiting restoration stays
                    // protected; after a committed replacement it holds the
                    // registered replacement, and the original is private.
                    withheld(items, index)
                }
                ItemState::NotApplied if item.stage_name.is_some() => {
                    self.condition(Condition::KeptStage { ordinal, path });
                    true
                }
                ItemState::Applied => item
                    .registered_round
                    .is_some_and(|round| !committed.contains(&round)),
                ItemState::NotApplied => false,
            };
            unresolved |= pending || retains || kept_stage;
            if item.retained_slot.is_some() && !retains {
                let slot = item.retained_slot.clone().unwrap_or_default();
                self.condition(Condition::Residue(format!(
                    "withdrawn retention slot {slot}"
                )));
            }
            if dir_absent && (retains || kept_stage) {
                self.condition(Condition::PrivateDataMissing);
            }
            if pending != item.pending {
                changes.push((item, pending));
            }
        }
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

/// Observes, without acquiring it, the directory a record names.
fn observe(scope: &Scope, private_dir: &str) -> Presence {
    match scope.native().reopen_recorded(private_dir) {
        Ok(_) => Presence::Present,
        Err(error) if error.kind == FsErrorKind::Missing => Presence::Absent,
        Err(error) => Presence::Unobservable(error.to_string()),
    }
}

fn none() -> ItemOutcome {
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
fn facts(item: &ItemRecord) -> ItemOutcome {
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
    fn released(mut self) -> ItemOutcome {
        self.pending = false;
        self
    }

    /// An unknown outcome of a movement of the retained entry: it keeps its
    /// slot and kind, and its path stays protected.
    fn uncertain(mut self, detail: String) -> ItemOutcome {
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
fn stage_cleared(item: &ItemRecord, detail: &str) -> ItemOutcome {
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
/// and `root_label`, deciding and writing in one transaction. Records only:
/// nothing is observed or mutated, no obligation is released, and an
/// archived project's history may be acknowledged like any other.
pub fn acknowledge(
    store: &mut Store,
    project_id: Option<i64>,
    root_label: &str,
    id: &OperationId,
) -> Result<(), DurableError> {
    let refused = |why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
    store.write(|w| {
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
    })?
}

/// Whether the item records a retained entry: a slot and its kind.
fn holds_entry(item: &ItemRecord) -> bool {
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
fn withheld(items: &[ItemRecord], index: usize) -> bool {
    items[index].state == ItemState::Applied
        && replacement_of(items, index).is_some_and(|replace| replace.state != ItemState::Applied)
}

/// A retained original whose replacement definitely did not publish.
fn restorable(items: &[ItemRecord], index: usize) -> bool {
    withheld(items, index)
        && holds_entry(&items[index])
        && items[index].registered_round.is_none()
        && replacement_of(items, index)
            .is_some_and(|replace| replace.state == ItemState::NotApplied)
}

/// The recorded candidate stage of a replacement whose original was
/// restored, whether its removal is still due or already issued.
fn unneeded_candidate(items: &[ItemRecord], index: usize) -> bool {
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

/// A retained, settled original of a capture whose registration committed.
fn disposable(item: &ItemRecord, committed: &[u32]) -> bool {
    item.state == ItemState::Applied
        && holds_entry(item)
        && item
            .registered_round
            .is_some_and(|round| committed.contains(&round))
}

/// A slot recorded without a kind: it holds no authorized entry.
fn withdrawn(item: &ItemRecord) -> bool {
    item.effect == Effect::Capture && item.retained_slot.is_some() && item.retained_kind.is_none()
}

#[cfg(test)]
mod tests;
