//! Durable operations executed as continuation steps (AP-01, AP-07, AR-01).
//!
//! A resumable [`Operation`] is the owned state of one durable native
//! operation between the steps of its continuation job: its scope grant, its
//! identity and recorded intent, its private directory held open
//! ([`HeldDir`]) and its job's ownership of the operation ([`Authority`]). It
//! holds no store and no borrowed capability across a wait.
//!
//! **Database work** is typed ([`Command`]) and attempted by the session's
//! write owner through the job's continuation (`Continuation::write`), with
//! the transaction bodies the synchronous path uses (`record_preparation`,
//! `record_intent`, `decide_admission`, `record_outcomes`,
//! `record_completion`). Each recognizes its own committed effect from the
//! records, so the owner may attempt it again after a recoverable failure,
//! and a commit whose confirmation was lost is recognized rather than
//! repeated. Its typed decision comes only from the attempt that committed
//! or from the authoritative records a replay reads (`jobs::Decision`).
//!
//! **Physical effects** run synchronously within one step, with the
//! existing shared filesystem operations, and only once the write admitting
//! their items has committed: the operation issues nothing it was not
//! admitted for ([`Operation::admitted`]). Each call also needs its job's
//! issue permit (`crate::jobs::Execution::issue`) for exactly that call: its
//! operation, generation and admitted items ([`Operation::issue_scope`]),
//! under the job's ownership. The call consumes the permit and holds it for
//! its whole duration; the session's retirement refuses it in the same
//! transition that closes physical issue (AR-04): an admitted call refused there was
//! never issued, so its items are recorded as not applied
//! ([`Operation::withhold`]) rather than left possibly issued. The typed
//! outcomes of an issued call are kept by the operation until the write
//! recording them commits ([`Operation::recorded`]), however long the
//! database takes, a retirement's drain included; the call is never issued
//! again, and the next call is admitted only after that. A continuation
//! waiting for that write declares it (`Continuation::records_outcome`).
//! Through recoverable failures the write owner records it automatically;
//! once it hands the write back without a commit (a failure attempting
//! again does not address, invalid authority, the drain's end), the
//! operation halts and gives its outcomes up as a typed unresolved result
//! ([`Operation::unrecorded`], [`UnrecordedOutcome`]), the database
//! settlement kept apart from the physical outcome, and its job ends with
//! it (SET-01): its ownership and reservations are released, the records
//! keep the call pending and protected, and recovery acquires the operation
//! again from them.
//!
//! **Publication and replacement** of a staged output are such calls
//! ([`Operation::publish`], [`Operation::replace`]): one item for a free
//! destination, two (the incumbent's capture and its replacement) for an
//! authorized incumbent. Their candidate, a staging workspace of the
//! operation's area, is taken by the operation, retained, before the call
//! is admitted ([`Operation::hold_candidate`]), and given up only once the
//! call's outcome is recorded ([`Operation::release_candidate`]), so
//! nothing a stop, a drop or a lost job does in between removes what the
//! records may need recovery to find.
//!
//! **Reservation (AR-01).** Before its first command the job reserves at
//! once what the whole operation's settlement needs ([`needs`]):
//! one database request unit, carried by each command in turn and given back
//! with each completion, and outcome capacity for every member the
//! operation's calls can return, each bounded by what a recorded item can
//! hold ([`RECORDED_ITEM_BYTES`]), at most [`super::MAX_ITEMS_PER_PATH`]
//! per affected path. The recording path therefore needs no further
//! capacity, no new admission and no free worker. Each call also allocates
//! the storage of its members' outcomes before it is issued ([`Reserved`]),
//! and what it returns is written into that storage.
//!
//! An in-memory operation is not durable evidence: if the worker ends
//! first, recovery acts on the records and the operation directory's
//! evidence alone, as for the synchronous path ([`super`]).

use std::sync::Arc;

use super::{
    DurableError, HeldDir, ItemSpec, Kept, NOT_PREPARED, OperationSpec, Precondition,
    RECORDED_ITEM_BYTES, Reserved, not_applied, Scope, admission, check_intent, create_operation_dir,
    decide_admission, marker_text, next_phase, open_directory, record_completion,
    record_intent, record_outcomes, record_preparation, split,
};
use crate::filesystem::directory::{Exclusive, create_directories, create_exclusive};
use crate::filesystem::movement::{self, Checked, Hop, OrderedMoves};
use crate::filesystem::publish::{Publication, Unpublished};
use crate::filesystem::read::EntryKind;
use crate::filesystem::replacement::{self, Authority as Replacing, Replacement};
use crate::filesystem::workspace::{
    ContainedRoot, Flow, FsError, FsErrorKind, HeldWorkspace, Stage, Workspace, WorkspaceArea,
};
use crate::jobs::{Authority, Decision, Issue, IssueAction, IssueScope, Need, Resource, WriteClass};
use crate::persistence::PersistenceError;
use crate::persistence::records::{Effect, ItemOutcome, ItemState, OperationId, Phase, Write};
use crate::persistence::registration::RegistrationRequest;
use rustix::fs::Stat;

/// One database command of a resumable operation, attempted by the session's
/// write owner ([`Operation::write`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Records the operation in `preparing`.
    Prepare,
    /// Settles a preparation whose directory was never attempted as
    /// `not_prepared`.
    Unprepared,
    /// Records the complete intent and moves the operation to `executing`.
    Begin,
    /// Admits the next `count` items, the call about to be issued; decides
    /// [`Admission`].
    Admit(usize),
    /// Records the outcomes of the call just issued.
    Record,
    /// Completes the execution; decides [`Completed`].
    Finish,
}

impl Command {
    /// The write class it is attempted in: settlement of what is under way,
    /// or ordinary work before anything was issued.
    pub fn class(self) -> WriteClass {
        match self {
            Command::Prepare | Command::Unprepared | Command::Begin | Command::Admit(_) => {
                WriteClass::Ordinary
            }
            Command::Record | Command::Finish => WriteClass::Settlement,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Command::Prepare => "prepare",
            Command::Unprepared => "unprepared",
            Command::Begin => "begin",
            Command::Admit(_) => "admit",
            Command::Record => "record",
            Command::Finish => "finish",
        }
    }
}

/// The decision of [`Command::Admit`]: `None` once the items are admitted,
/// otherwise the refusal recorded for them.
#[derive(Debug, PartialEq, Eq)]
pub struct Admission(pub Option<String>);

/// The decision of [`Command::Finish`]: the registration round to request,
/// if an applied item was eligible.
#[derive(Debug, PartialEq, Eq)]
pub struct Completed(pub Option<RegistrationRequest>);

/// What a preparation's directory creation established ([`Operation::prepared`]).
pub enum Prepared {
    /// The directory exists and is bound to the operation; the intent may
    /// be recorded.
    Ready,
    /// It was not created. With `settle`, nothing of it was attempted, so
    /// the record may be settled `not_prepared` ([`Command::Unprepared`]);
    /// otherwise the record stays in `preparing` for recovery.
    Failed { error: FsError, settle: bool },
}

/// What an admission decided ([`Operation::admitted`]).
pub enum Admitted {
    /// The items are pending: the call may be issued now.
    Issue,
    /// Nothing of the call was attempted; its items are `not_applied` with
    /// the recorded reason.
    Refused(FsError),
}

/// What one publication or replacement call established for the output it
/// publishes ([`Operation::publish`], [`Operation::replace`]), beside the
/// outcomes it records for its items: a copied classification, so reading
/// it after the call allocates nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Returned {
    /// The candidate is public, in place of the captured incumbent for a
    /// replacement.
    Applied,
    /// A stop was decided before the publication was attempted; `captured`
    /// once a replacement's capture of the incumbent was applied.
    Stopped { captured: bool },
    /// Definitely not published, for the reason `kind`; `captured` as for a
    /// stop.
    Refused { kind: FsErrorKind, captured: bool },
    /// The outcome of the call is unknown.
    Uncertain(FsErrorKind),
}

impl Returned {
    fn of_publication(published: &Result<Publication, Unpublished>) -> Returned {
        match published {
            Ok(Publication::Published(_)) => Returned::Applied,
            Ok(Publication::Stopped(_)) => Returned::Stopped { captured: false },
            Err(Unpublished { error, stage: None }) => Returned::Uncertain(error.kind),
            Err(Unpublished { error, .. }) => Returned::Refused {
                kind: error.kind,
                captured: false,
            },
        }
    }

    fn of_replacement(replaced: &Replacement<'_>) -> Returned {
        match replaced {
            Replacement::Published { .. } => Returned::Applied,
            Replacement::Unchanged { error: None, .. } => Returned::Stopped { captured: false },
            Replacement::Unchanged { error: Some(error), .. } => Returned::Refused {
                kind: error.kind,
                captured: false,
            },
            Replacement::CapturedUnpublished { error: None, .. } => Returned::Stopped { captured: true },
            Replacement::CapturedUnpublished { error: Some(error), .. } => Returned::Refused {
                kind: error.kind,
                captured: true,
            },
            Replacement::Uncertain { error, .. } => Returned::Uncertain(error.kind),
        }
    }
}

/// What one exclusive directory creation established
/// ([`Operation::create_directory`]), beside the outcome it records: a
/// copied classification, so reading it after the call allocates nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Made {
    /// This call's own `mkdir` created the directory.
    Created,
    /// An existing entry already took the name; nothing was created.
    Occupied(FsErrorKind),
    /// Definitely not created, for the reason given.
    Refused(FsErrorKind),
    /// Stopped before the `mkdir` was issued.
    Stopped,
    /// The `mkdir` was issued with an outcome that is not known.
    Uncertain(FsErrorKind),
}

impl Made {
    fn of(created: &Exclusive) -> Made {
        match created {
            Exclusive::Created => Made::Created,
            Exclusive::Occupied(error) => Made::Occupied(error.kind),
            Exclusive::Refused(error) => Made::Refused(error.kind),
            Exclusive::Stopped => Made::Stopped,
            Exclusive::Uncertain(error) => Made::Uncertain(error.kind),
        }
    }
}

/// The staged candidate of the operation's next publication or replacement
/// ([`Operation::hold_candidate`]): its workspace of the operation's area,
/// retained, so neither dropping it nor losing the job removes what may be
/// the only copy of data whose publication the records take as possibly
/// issued from its admission on; its stage, while the workspace keeps it;
/// and where that stage is, as an outcome records it.
struct Candidate {
    workspace: HeldWorkspace,
    stage: Option<Stage>,
    kept: Kept,
    /// The publication's outcome is unknown: the workspace is kept whole.
    unsettled: bool,
}

/// The owned state of one durable operation between continuation steps.
pub struct Operation {
    scope: Arc<Scope>,
    generation: String,
    spec: OperationSpec,
    items: Vec<ItemSpec>,
    /// Each item's state as this execution established it: `Planned`
    /// exactly while it was never admitted (EA-12), whatever was executed
    /// around it.
    states: Vec<ItemState>,
    /// The first item of the current call: by default the item after the
    /// last call, or where [`Operation::at`] placed it.
    next: usize,
    /// The number of items from `next` whose admission committed and that
    /// are not issued yet.
    admitted: Option<usize>,
    /// The outcomes of the call issued from `next`, not yet recorded.
    issued: Option<Vec<ItemOutcome>>,
    /// Set once something could not be recorded or was refused by the
    /// durable layer: nothing further is issued.
    halted: bool,
    dir: Option<HeldDir>,
    /// The candidate of the next publication or replacement, from just
    /// before its admission until its call's outcome is recorded.
    candidate: Option<Candidate>,
    workspace_bytes: u64,
    /// The job's ownership of the operation, kept across every wait.
    authority: Authority,
}

impl Operation {
    /// An operation of `spec` under `scope` with the intent `items`, owned
    /// by the job through `authority`, which must be its ownership of
    /// exactly this operation of `generation`.
    pub fn new(
        scope: Arc<Scope>,
        generation: String,
        spec: OperationSpec,
        items: Vec<ItemSpec>,
        workspace_bytes: u64,
        authority: Authority,
    ) -> Result<Operation, DurableError> {
        if !authority.covers(&generation, spec.id.as_str()) {
            return Err(DurableError::Refused(format!(
                "{}: the job does not own this operation",
                spec.id.as_str()
            )));
        }
        check_intent(&items)?;
        Ok(Operation {
            states: vec![ItemState::Planned; items.len()],
            scope,
            generation,
            spec,
            items,
            next: 0,
            admitted: None,
            issued: None,
            halted: false,
            dir: None,
            candidate: None,
            workspace_bytes,
            authority,
        })
    }

    /// An operation of `spec` under `scope` whose intent is decided only by
    /// what its preparation stages: it is recorded and its private directory
    /// created as [`Operation::new`]'s, and its intent is given before it
    /// begins ([`Operation::intend`]).
    pub fn preparing(
        scope: Arc<Scope>,
        generation: String,
        spec: OperationSpec,
        workspace_bytes: u64,
        authority: Authority,
    ) -> Result<Operation, DurableError> {
        if !authority.covers(&generation, spec.id.as_str()) {
            return Err(DurableError::Refused(format!(
                "{}: the job does not own this operation",
                spec.id.as_str()
            )));
        }
        Ok(Operation {
            states: Vec::new(),
            scope,
            generation,
            spec,
            items: Vec::new(),
            next: 0,
            admitted: None,
            issued: None,
            halted: false,
            dir: None,
            candidate: None,
            workspace_bytes,
            authority,
        })
    }

    /// Gives the intent of an operation made by [`Operation::preparing`],
    /// before [`Command::Begin`] records it: refused for an operation that
    /// already has one, and for an intent the durable layer refuses.
    pub fn intend(&mut self, items: Vec<ItemSpec>) -> Result<(), DurableError> {
        if !self.items.is_empty() {
            return Err(DurableError::Refused(format!(
                "{}: the operation's intent is already given",
                self.spec.id.as_str()
            )));
        }
        check_intent(&items)?;
        self.states = vec![ItemState::Planned; items.len()];
        self.items = items;
        Ok(())
    }

    pub fn id(&self) -> &OperationId {
        &self.spec.id
    }

    /// The generation of the database that records the operation.
    pub fn generation(&self) -> &str {
        &self.generation
    }

    /// The area inside the operation's held private directory, once
    /// [`Operation::prepared`] created it: where its private staging is
    /// created and to which a held staging workspace is attached again.
    pub fn area(&self) -> Option<&WorkspaceArea> {
        self.dir.as_ref().map(HeldDir::area)
    }

    /// Whether the job still owns the operation of `generation`, `id`.
    pub fn owns(&self, generation: &str, id: &str) -> bool {
        self.authority.covers(generation, id)
    }

    /// The first item of the current or next call.
    pub fn next(&self) -> usize {
        self.next
    }

    /// Moves the call position past items an execution passes over without
    /// a call (EA-11: a deferred output), so its next call is looked for
    /// after them; nothing of them is recorded or changed. Refused while a
    /// call is admitted, issued or unrecorded.
    pub fn pass(&mut self, to: usize) -> Result<(), DurableError> {
        if self.admitted.is_some() || self.issued.is_some() {
            return Err(DurableError::Refused(format!(
                "{}: a call is admitted and not recorded yet",
                self.spec.id.as_str()
            )));
        }
        self.next = to.min(self.items.len());
        Ok(())
    }

    /// The first item at or after `from` that this execution never admitted.
    pub fn next_planned(&self, from: usize) -> Option<usize> {
        let found = self.states.get(from..)?.iter().position(|state| *state == ItemState::Planned)?;
        Some(from + found)
    }

    /// Places the next call at item `first` (EA-12): an independent item may
    /// be admitted while an earlier one is deferred, without renumbering
    /// anything of the recorded intent. Refused while a call is admitted,
    /// issued or unrecorded, and for an item this execution already admitted
    /// or settled; whether every item of the call is still a plan never
    /// admitted is decided again by its admission's transaction.
    pub fn at(&mut self, first: usize) -> Result<(), DurableError> {
        let refused = |why: &str| DurableError::Refused(format!("{}: {why}", self.spec.id.as_str()));
        if self.admitted.is_some() || self.issued.is_some() {
            return Err(refused("a call is admitted and not recorded yet"));
        }
        if self.states.get(first) != Some(&ItemState::Planned) {
            return Err(refused("the item is not a plan never admitted"));
        }
        self.next = first;
        Ok(())
    }

    /// Whether nothing further is issued ([`Operation::halt`]).
    pub fn halted(&self) -> bool {
        self.halted
    }

    /// The scope grant the operation executes under.
    pub(crate) fn scope(&self) -> &Scope {
        &self.scope
    }

    /// The captures whose incumbent the operation may retain, as recorded:
    /// applied or uncertain. The restoration or disposal of each records
    /// one further outcome.
    pub fn retained_captures(&self) -> usize {
        self.items
            .iter()
            .zip(&self.states)
            .filter(|(item, state)| {
                item.effect == Effect::Capture && matches!(state, ItemState::Applied | ItemState::Uncertain)
            })
            .count()
    }

    /// Where the operation goes once its registration rounds are
    /// committed, as its completion decides it (`Finished::after_registration`):
    /// `attention` while an item is uncertain or a captured incumbent was
    /// not replaced, otherwise `cleanup`.
    pub fn after_registration(&self) -> Phase {
        self.completion().0
    }

    /// The database command `command`, attempted in one transaction:
    /// returns its typed decision. `precondition` is the business
    /// precondition of an admission (`Precondition`). It changes nothing of
    /// the operation, so an attempt that rolls back leaves nothing behind.
    pub fn write(
        &self,
        command: Command,
        precondition: Option<Precondition<'_>>,
        w: &Write<'_>,
    ) -> Result<Decision, PersistenceError> {
        let id = &self.spec.id;
        match command {
            Command::Prepare => record_preparation(w, &self.scope, &self.spec).map(|()| Decision::none()),
            Command::Unprepared => match w.operation(id)? {
                Some(record)
                    if record.phase == Phase::Settled
                        && record.outcome.as_deref() == Some(NOT_PREPARED) =>
                {
                    Ok(Decision::none())
                }
                _ => w
                    .settle(id, Phase::Preparing, NOT_PREPARED)
                    .map(|()| Decision::none()),
            },
            // An operation made by `preparing` begins only once its intent
            // is given.
            Command::Begin if self.items.is_empty() => Err(PersistenceError::Conflict(format!(
                "{}: the operation has no intent to record",
                id.as_str()
            ))),
            Command::Begin => record_intent(w, id, &self.items).map(|()| Decision::none()),
            Command::Admit(count) => {
                let intended = self.items.get(self.next..self.next + count).ok_or_else(|| {
                    PersistenceError::Conflict(format!("{}: no such items to admit", id.as_str()))
                })?;
                let footprint: Vec<_> = intended
                    .iter()
                    .flat_map(|item| {
                        admission::footprint(item.effect, &item.path, item.source_path.as_deref())
                    })
                    .collect();
                decide_admission(w, &self.scope, id, self.next, &footprint, count, precondition)
                    .map(|decided| Decision::new(Admission(decided)))
            }
            Command::Record => {
                let outcomes = self.issued.as_deref().ok_or_else(|| {
                    PersistenceError::Conflict(format!("{}: no issued call to record", id.as_str()))
                })?;
                record_outcomes(w, id, self.next, outcomes).map(|()| Decision::none())
            }
            // An admitted call may have been issued, and an issued one's
            // outcome is not recorded yet: completing now would record its
            // items as never attempted and release their protection.
            // `record_completion` refuses that from the records as well.
            Command::Finish if self.admitted.is_some() || self.issued.is_some() => {
                Err(PersistenceError::Conflict(format!(
                    "{}: an admitted or issued call is not settled, so the execution cannot complete",
                    id.as_str()
                )))
            }
            Command::Finish => {
                let (after, unattempted) = self.completion();
                record_completion(w, id, after, unattempted)
                    .map(|request| Decision::new(Completed(request)))
            }
        }
    }

    /// The phase after execution and the items never attempted: every run
    /// of items this execution never admitted, wherever they lie (EA-12);
    /// the transaction checks each run against the records before recording
    /// it (`record_completion`).
    fn completion(&self) -> (Phase, Unattempted<'_>) {
        let facts = self.items.iter().zip(&self.states).map(|(item, state)| {
            let state = match state {
                ItemState::Planned => ItemState::NotApplied,
                state => *state,
            };
            (item.effect, item.path.as_str(), state)
        });
        (next_phase(facts), Unattempted { states: &self.states, at: 0 })
    }

    /// Once the preparation is recorded ([`Command::Prepare`]): creates the
    /// operation's private directory in the scope's native area, bound to it
    /// with its marker, and holds it open. A physical step, outside any
    /// transaction.
    ///
    /// The operation's registration context is given up first: the record
    /// holds it, a committed preparation is never recorded again, and
    /// nothing after it reads the context, so the operation does not keep a
    /// copy of it for its whole execution.
    pub fn prepared(&mut self) -> Prepared {
        self.spec.registration_context = None;
        let marker = marker_text(&self.generation, &self.spec.id);
        match create_operation_dir(&self.scope, &self.spec.id, &marker, self.workspace_bytes)
            .map_err(DurableError::Filesystem)
            .and_then(|dir| dir.hold())
        {
            Ok(dir) => {
                self.dir = Some(dir);
                Prepared::Ready
            }
            Err(DurableError::Filesystem(error)) => {
                // A failed `mkdir` on network storage does not establish that
                // nothing was created; only a refusal before any attempt does.
                let settle = matches!(error.kind, FsErrorKind::Residue | FsErrorKind::InvalidPath);
                Prepared::Failed { error, settle }
            }
            Err(error) => Prepared::Failed {
                error: FsError::new(FsErrorKind::Io, error.to_string()),
                settle: false,
            },
        }
    }

    /// Once the intent is recorded ([`Command::Begin`]). The items'
    /// registration contexts are given up: the records hold them, and
    /// nothing of the execution reads them, so an operation does not keep a
    /// copy of every output's context for its whole execution. A committed
    /// intent is never recorded again.
    pub fn begun(&mut self) {
        self.states.fill(ItemState::Planned);
        self.next = 0;
        for item in &mut self.items {
            item.registration_context = None;
        }
    }

    /// What the committed admission of the next `count` items decided
    /// ([`Command::Admit`]).
    pub fn admitted(&mut self, count: usize, admission: Admission) -> Admitted {
        match admission.0 {
            None => {
                self.admitted = Some(count);
                Admitted::Issue
            }
            Some(refusal) => {
                for state in &mut self.states[self.next..self.next + count] {
                    *state = ItemState::NotApplied;
                }
                self.next += count;
                Admitted::Refused(FsError::new(FsErrorKind::NotAdmitted, refusal))
            }
        }
    }

    /// What the issue permit of the admitted call must authorize
    /// (`crate::jobs::Execution::issue`): exactly the admitted items of this
    /// operation of its generation. `None` while no call is admitted or
    /// once nothing further may be issued.
    pub fn issue_scope(&self) -> Option<IssueScope> {
        let count = self.admitted.filter(|_| !self.halted && self.issued.is_none())?;
        Some(IssueScope {
            generation: self.generation.clone(),
            operation: self.spec.id.as_str().to_owned(),
            first: self.next,
            count,
            action: IssueAction::Effect,
        })
    }

    /// The admitted call of `effects`, if exactly those were admitted from
    /// the next item, nothing is issued and unrecorded, and `issue` is the
    /// permit of exactly that call of this job.
    fn take_admitted(&mut self, issue: &Issue<'_>, effects: &[Effect]) -> Result<usize, DurableError> {
        let refused = |why: &str| DurableError::Refused(format!("{}: {why}", self.spec.id.as_str()));
        if self.halted {
            return Err(refused("nothing further is issued: an earlier outcome could not be recorded or its directory held"));
        }
        if self.issued.is_some() {
            return Err(refused("the issued call's outcome is not recorded yet"));
        }
        if self.admitted != Some(effects.len()) {
            return Err(refused("the call was not admitted"));
        }
        let authorized = self
            .issue_scope()
            .is_some_and(|scope| issue.authorizes(&self.authority, &scope));
        if !authorized {
            return Err(refused("the issue permit is not this call's"));
        }
        let matches = self
            .items
            .get(self.next..self.next + effects.len())
            .is_some_and(|items| items.iter().zip(effects).all(|(item, effect)| item.effect == *effect));
        if !matches {
            return Err(refused("the admitted items are not this call's"));
        }
        self.admitted = None;
        Ok(self.next)
    }

    /// Captures the `kind` entry at the admitted next item's path beneath
    /// the operation's root into a slot of the operation's area, with the
    /// operation-time authorization `check` (`movement::capture_checked`),
    /// and keeps its recorded outcome for [`Command::Record`]. `interpret`
    /// reads the typed result while its retained capability is open and
    /// returns what the caller keeps; the slot stays retained after that, and
    /// recovery reattaches it from the records. `issue` is the job's permit
    /// for exactly this call ([`Operation::issue_scope`]), consumed by it and
    /// held until it returns.
    ///
    /// Everything that can refuse the call does so before it is issued.
    /// Once it was issued, its outcome is kept whatever follows: if the
    /// private directory cannot then be held again, nothing further is
    /// issued, but the call still returns its result, never an error that
    /// would present an issued effect as never issued.
    pub fn capture_checked<R>(
        &mut self,
        issue: Issue<'_>,
        kind: EntryKind,
        check: impl FnOnce(&ContainedRoot, &str, &Stat) -> Result<(), FsError>,
        decide: impl FnOnce() -> Flow,
        interpret: impl FnOnce(&Checked<'_>) -> R,
    ) -> Result<R, DurableError> {
        let start = self.take_admitted(&issue, &[Effect::Capture])?;
        // Everything recording the outcome needs is allocated now, before
        // the call is issued.
        let reserved = Reserved::new(1);
        let path = self.items[start].path.clone();
        let held = self.dir.take().ok_or_else(|| {
            DurableError::Refused(format!("{}: no private directory is held", self.spec.id.as_str()))
        })?;
        let scope = Arc::clone(&self.scope);
        let dir = match held.attach(&scope) {
            Ok(dir) => dir,
            Err(held) => {
                self.dir = Some(held);
                self.halted = true;
                return Err(DurableError::Refused(format!(
                    "{}: the private directory belongs to another scope grant",
                    self.spec.id.as_str()
                )));
            }
        };
        let (kept, interpreted) = {
            let checked = movement::capture_checked(
                &scope.root,
                &path,
                kind,
                dir.area(),
                |found| check(&scope.root, &path, found),
                decide,
            );
            (reserved.capture(&checked), interpret(&checked))
        };
        self.issued = Some(kept);
        drop(issue);
        self.rehold(dir, &path);
        Ok(interpreted)
    }

    /// Exclusively creates the directory at the admitted next item's path, its
    /// last component in the directory above it, which must be there
    /// (`directory::create_exclusive`, L3-D1), and keeps its recorded
    /// outcome for [`Command::Record`]. With `folded`, an existing entry
    /// whose name differs only by case collides first, as the business
    /// caller's preflight decides. `issue` is the job's permit for exactly
    /// this call ([`Operation::issue_scope`]), consumed by it and held until
    /// it returns. The outcome's storage is allocated before the call, so
    /// recording what it returns allocates nothing; a database retry of the
    /// recording never issues the `mkdir` again, as nothing issues a call
    /// twice.
    pub fn create_directory(
        &mut self,
        issue: Issue<'_>,
        folded: bool,
        decide: impl FnOnce() -> Flow,
    ) -> Result<Made, DurableError> {
        let start = self.take_admitted(&issue, &[Effect::CreateDirectory])?;
        let reserved = Reserved::new(1);
        let created = match self.items[start].path.rsplit_once('/') {
            None => create_exclusive(&self.scope.root, &self.items[start].path, folded, decide),
            Some((above, name)) => match self.scope.root.open_directory_nofollow(above) {
                Ok(above) => create_exclusive(&above, name, folded, decide),
                Err(error) => Exclusive::Refused(error),
            },
        };
        let made = Made::of(&created);
        self.issued = Some(reserved.directory(&created));
        drop(issue);
        Ok(made)
    }

    /// Executes `hops`, the admitted next items, beneath the operation's root
    /// (`movement::move_ordered`), keeping one recorded outcome per hop for
    /// [`Command::Record`]: one call, several members. `issue` is the job's
    /// permit for exactly this call ([`Operation::issue_scope`]), consumed
    /// by it and held until it returns.
    pub fn move_ordered(
        &mut self,
        issue: Issue<'_>,
        hops: &[Hop],
        decide: impl FnMut() -> Flow,
    ) -> Result<Result<OrderedMoves, FsError>, DurableError> {
        let effects = vec![Effect::Move; hops.len()];
        let start = self.take_admitted(&issue, &effects)?;
        let mismatch = self.items[start..start + hops.len()]
            .iter()
            .zip(hops)
            .any(|(item, hop)| {
                item.path != hop.destination || item.source_path.as_deref() != Some(hop.source.as_str())
            });
        if hops.is_empty() || mismatch {
            // Admitted but not issued: it stays pending, and so protected,
            // until recovery reconciles it.
            self.halted = true;
            return Err(DurableError::Refused(format!(
                "{}: the plan does not match the admitted movement items",
                self.spec.id.as_str()
            )));
        }
        // Allocated before the call is issued: recording what it returns
        // allocates nothing.
        let reserved = Reserved::new(hops.len());
        let moved = movement::move_ordered(&self.scope.root, hops, decide);
        self.issued = Some(reserved.movement(&moved, hops.len()));
        drop(issue);
        Ok(moved)
    }

    /// Takes `workspace`, a staging workspace of the operation's area held
    /// between steps, with its completed `stage`, as the candidate of the
    /// operation's next publication or replacement, before that call is
    /// admitted (F10): the workspace is retained from here on, as the
    /// shared replacement retains its candidate
    /// (`replacement::retain_candidate`), because from its admission the
    /// records take the call as possibly issued, and the candidate may then
    /// be the only copy of data whose publication's outcome recovery must
    /// establish. Until then it is expendable staging, which a stop or a
    /// lost job removes. The stage's location is checked to fit its record
    /// before anything is admitted. Refused, with the workspace and stage
    /// handed back as they were where they still can be, for a workspace of
    /// another area, a stage of another workspace, a location that does not
    /// fit, and while another candidate or call is held.
    pub fn hold_candidate(
        &mut self,
        workspace: HeldWorkspace,
        stage: Stage,
    ) -> Result<(), (DurableError, Option<HeldWorkspace>, Stage)> {
        let refused = |id: &OperationId, why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
        if self.candidate.is_some() || self.admitted.is_some() || self.issued.is_some() {
            return Err((refused(&self.spec.id, "another call's candidate is held"), Some(workspace), stage));
        }
        let Some(area) = self.dir.as_ref().map(HeldDir::area) else {
            return Err((refused(&self.spec.id, "no private directory is held"), Some(workspace), stage));
        };
        let attached = match workspace.attach(area) {
            Ok(attached) => attached,
            Err(held) => {
                return Err((
                    refused(&self.spec.id, "the candidate is not a workspace of the operation's area"),
                    Some(held),
                    stage,
                ));
            }
        };
        let kept = attached
            .check_owns(&stage)
            .map_err(|e| e.to_string())
            .and_then(|()| Kept::new(format!("{}/{}", attached.name(), stage.name()), stage.len()));
        let kept = match kept {
            Ok(kept) => kept,
            Err(why) => {
                let held = attached.hold_expendable().or_else(Workspace::hold).ok();
                return Err((refused(&self.spec.id, why.as_str()), held, stage));
            }
        };
        replacement::retain_candidate(&attached);
        match attached.hold() {
            Ok(workspace) => {
                self.candidate = Some(Candidate {
                    workspace,
                    stage: Some(stage),
                    kept,
                    unsettled: false,
                });
                Ok(())
            }
            // Retained, so dropping it removes nothing.
            Err(_) => Err((refused(&self.spec.id, "the candidate is no longer open"), None, stage)),
        }
    }

    /// Gives up the held candidate once nothing needs it: its stage, if the
    /// workspace still keeps one, is removed, then the workspace if that
    /// leaves it empty, so nothing else in it is ever removed
    /// (`replacement::refuse` settles a refused candidate so). For a
    /// candidate whose call was never issued (its admission refused or
    /// never committed, or its issue withheld), or whose publication
    /// settled and was recorded. One whose publication's outcome is unknown
    /// is kept whole for recovery, as its record locates it. A failure is
    /// nonessential: what stays is private data of the operation directory,
    /// which its recovery accounts for.
    pub fn release_candidate(&mut self) -> Result<(), FsError> {
        let Some(Candidate {
            workspace,
            stage,
            unsettled,
            ..
        }) = self.candidate.take()
        else {
            return Ok(());
        };
        if unsettled {
            return Ok(());
        }
        let Some(area) = self.dir.as_ref().map(HeldDir::area) else {
            return Ok(());
        };
        let Ok(attached) = workspace.attach(area) else {
            return Ok(());
        };
        if let Some(stage) = stage {
            attached.discard(stage)?;
        }
        attached.remove_empty()
    }

    /// Takes the admitted call of `effects` and the candidate it publishes,
    /// with the private directory attached under the operation's scope.
    /// Nothing is issued; a refusal leaves the call admitted and halts the
    /// operation, so the records keep its items protected for recovery.
    fn take_publication<'s>(
        &mut self,
        issue: &Issue<'_>,
        effects: &[Effect],
        scope: &'s Scope,
    ) -> Result<(usize, Candidate, Stage, super::OperationDir<'s>), DurableError> {
        // Checked before the admitted call is taken, so that a refusal here
        // leaves it admitted for a withholding.
        let held = self.candidate.as_ref().zip(self.dir.as_ref()).is_some_and(|(candidate, dir)| {
            candidate.stage.is_some() && candidate.workspace.belongs_to(dir.area())
        });
        if !held {
            return Err(DurableError::Refused(format!(
                "{}: no candidate of the operation's area is held for the call",
                self.spec.id.as_str()
            )));
        }
        let start = self.take_admitted(issue, effects)?;
        let refused = |id: &OperationId, why: &str| DurableError::Refused(format!("{}: {why}", id.as_str()));
        let Some(held) = self.dir.take() else {
            self.halted = true;
            return Err(refused(&self.spec.id, "no private directory is held"));
        };
        let dir = match held.attach(scope) {
            Ok(dir) => dir,
            Err(held) => {
                self.dir = Some(held);
                self.halted = true;
                return Err(refused(&self.spec.id, "the private directory belongs to another scope grant"));
            }
        };
        let Some(mut candidate) = self.candidate.take() else {
            unreachable!("checked above");
        };
        let Some(stage) = candidate.stage.take() else {
            unreachable!("checked above");
        };
        Ok((start, candidate, stage, dir))
    }

    /// Holds the private directory again once a call returned; if it cannot
    /// be, nothing further is issued, but the call's outcome stands.
    fn rehold(&mut self, dir: super::OperationDir<'_>, path: &str) {
        let held = dir.held();
        #[cfg(test)]
        let held = match held {
            Ok(_) if refuse_hold(path) => Err(None),
            held => held.map_err(Some),
        };
        #[cfg(not(test))]
        let _ = path;
        match held {
            Ok(dir) => self.dir = Some(dir),
            Err(_) => self.halted = true,
        }
    }

    /// Publishes the held candidate's stage at the admitted next item's
    /// path, a free destination, beneath the operation's root, as the
    /// synchronous execution does (`Executing::publish_if`): its missing
    /// directories are created only now that it is admitted, and the shared
    /// no-replace publication (`Workspace::publish_unless_stopped`) takes
    /// its final stop decision from `decide`, so an occupant that appeared
    /// since the destination was found free is refused, never replaced.
    /// `issue` is the job's permit for exactly this call
    /// ([`Operation::issue_scope`]), consumed by it and held until it
    /// returns.
    ///
    /// Everything recording the outcome needs is allocated before the call
    /// is issued ([`Reserved`]), and the candidate is kept, retained, until
    /// the outcome is recorded ([`Operation::release_candidate`]), so
    /// nothing between the effect and its recording removes or allocates
    /// anything for it. Once issued, the call returns its result whatever
    /// follows, never an error that would present an issued effect as never
    /// issued.
    pub fn publish(&mut self, issue: Issue<'_>, mut decide: impl FnMut() -> Flow) -> Result<Returned, DurableError> {
        let scope = Arc::clone(&self.scope);
        let (start, candidate, stage, dir) = self.take_publication(&issue, &[Effect::Publish], &scope)?;
        let reserved = Reserved::new(1);
        let path = self.items[start].path.clone();
        let Candidate { workspace, kept, .. } = candidate;
        let Ok(workspace) = workspace.attach(dir.area()) else {
            unreachable!("the candidate was found of the directory's area when the call was taken");
        };
        let root = &scope.root;
        let (directory, name) = split(&path);
        let created = directory
            .map(|directory| create_directories(root, directory, &mut decide))
            .transpose();
        let published = match created {
            Ok(Some(Some(opened))) => workspace.publish_unless_stopped(stage, &opened, name, &mut decide),
            Ok(Some(None)) => Ok(Publication::Stopped(stage)),
            Ok(None) => workspace.publish_unless_stopped(stage, root, name, &mut decide),
            Err(error) => Err(Unpublished {
                error,
                stage: Some(stage),
            }),
        };
        self.issued = Some(reserved.publication(&published, &kept));
        let returned = Returned::of_publication(&published);
        let left = match published {
            Ok(Publication::Published(_)) => None,
            Ok(Publication::Stopped(stage)) => Some(stage),
            Err(Unpublished { stage, .. }) => stage,
        };
        drop(issue);
        // Retained since `hold_candidate`, so holding it never fails while
        // it is open, and dropping it would remove nothing.
        if let Ok(workspace) = workspace.hold() {
            self.candidate = Some(Candidate {
                workspace,
                stage: left,
                kept,
                unsettled: matches!(returned, Returned::Uncertain(_)),
            });
        }
        self.rehold(dir, &path);
        Ok(returned)
    }

    /// Replaces the generated output at the path of the admitted next two
    /// items, a capture and its replacement, with the held candidate's
    /// stage (`replacement::replace`), as the synchronous execution does
    /// (`Executing::replace_if`): the incumbent is captured into a slot of
    /// the operation's area only if `authority` accepts it where the capture
    /// finds it, then the candidate is published under the freed name. One
    /// call, two items, each with its own recorded outcome: a captured
    /// incumbent whose replacement was not published stays captured, with
    /// the candidate kept. Nothing here restores or disposes of the
    /// incumbent. `issue` is the job's permit for exactly this call, as for
    /// [`Operation::publish`], and the outcome storage is allocated before
    /// it is issued.
    pub fn replace(
        &mut self,
        issue: Issue<'_>,
        authority: Replacing<'_>,
        decide: impl FnMut() -> Flow,
    ) -> Result<Returned, DurableError> {
        let scope = Arc::clone(&self.scope);
        let (start, candidate, stage, dir) =
            self.take_publication(&issue, &[Effect::Capture, Effect::Replace], &scope)?;
        let reserved = Reserved::new(2);
        let path = self.items[start].path.clone();
        let Candidate { workspace, kept, .. } = candidate;
        let Ok(candidate) = workspace.attach(dir.area()) else {
            unreachable!("the candidate was found of the directory's area when the call was taken");
        };
        let returned = {
            let (root, retention) = (&scope.root, dir.area());
            let (directory, name) = split(&path);
            let replaced = match open_directory(root, directory) {
                Ok(Some(opened)) => {
                    replacement::replace(candidate, stage, &opened, name, authority, retention, decide)
                }
                Ok(None) => replacement::replace(candidate, stage, root, name, authority, retention, decide),
                Err(error) => replacement::refuse(candidate, stage, &authority, error),
            };
            self.issued = Some(reserved.replacement(&replaced, &kept));
            Returned::of_replacement(&replaced)
            // The candidate, the slot and every retained workspace are
            // dropped here: kept, without allocating.
        };
        drop(issue);
        self.rehold(dir, &path);
        Ok(returned)
    }

    /// The admitted call was not issued because its issue permit was refused
    /// (the session is retiring): its items are known not applied, kept like
    /// an issued call's outcomes for [`Command::Record`], so the records stop
    /// taking them as possibly issued. Nothing further is issued.
    pub fn withhold(&mut self, reason: &str) -> Result<(), DurableError> {
        let refused = |why: &str| DurableError::Refused(format!("{}: {why}", self.spec.id.as_str()));
        if self.issued.is_some() {
            return Err(refused("the issued call's outcome is not recorded yet"));
        }
        let Some(count) = self.admitted.take() else {
            return Err(refused("no call is admitted"));
        };
        self.issued = Some((0..count).map(|_| not_applied(format!("not issued: {reason}"))).collect());
        self.halted = true;
        Ok(())
    }

    /// The outcomes of the issued call, kept until they are recorded.
    pub fn issued(&self) -> Option<&[ItemOutcome]> {
        self.issued.as_deref()
    }

    /// Once the issued call's outcomes are recorded ([`Command::Record`]):
    /// the next call may be admitted.
    pub fn recorded(&mut self) {
        if let Some(outcomes) = self.issued.take() {
            for (state, outcome) in self.states[self.next..].iter_mut().zip(&outcomes) {
                *state = outcome.state;
            }
            self.next += outcomes.len();
        }
    }

    /// Nothing further is issued: something could not be recorded, so the
    /// records keep the call admitted and unrecorded for recovery, which
    /// takes it as possibly issued.
    pub fn halt(&mut self) {
        self.halted = true;
    }

    /// The write recording the issued (or withheld) call's outcomes was
    /// handed back without a commit, as `recording` says: the operation
    /// halts and gives those outcomes up, moved, never copied, with the
    /// recording's settlement beside them (SET-01). `None` if no call's
    /// outcomes are held. What its candidate and captures left on storage
    /// stays retained in the private directory, which the records locate
    /// for recovery.
    pub fn unrecorded(&mut self, recording: crate::jobs::Unrecorded) -> Option<UnrecordedOutcome> {
        self.halted = true;
        let outcomes = self.issued.take()?;
        Some(UnrecordedOutcome {
            operation: self.spec.id.as_str().to_owned(),
            first: self.next,
            outcomes,
            recording,
        })
    }

    /// Ends the operation's execution in memory, once [`Command::Finish`]
    /// committed: its directory and its ownership are given up, which ends
    /// nothing recorded; what is left to do is recovery's from the records.
    pub fn close(self) -> Authority {
        let Operation { dir, authority, .. } = self;
        drop(dir);
        authority
    }

    /// Ends the operation's execution in memory for the cleanup of what its
    /// records hold (`crate::generated::cleanup`): its scope grant, the bytes
    /// a workspace of its area may stage, its private directory where it is
    /// still held, and its ownership. Nothing recorded ends, and nothing of
    /// the execution's issue history goes with it.
    pub(crate) fn into_cleanup(self) -> (Arc<Scope>, u64, Option<super::HeldDir>, Authority) {
        let Operation {
            scope,
            dir,
            workspace_bytes,
            authority,
            ..
        } = self;
        (scope, workspace_bytes, dir, authority)
    }
}

/// The runs of items an execution never admitted, in ordinal order, read
/// from its states without allocating ([`Operation::completion`]).
#[derive(Clone)]
pub(crate) struct Unattempted<'s> {
    states: &'s [ItemState],
    at: usize,
}

impl Iterator for Unattempted<'_> {
    type Item = std::ops::Range<usize>;

    fn next(&mut self) -> Option<std::ops::Range<usize>> {
        let start = self.at + self.states.get(self.at..)?.iter().position(|state| *state == ItemState::Planned)?;
        let end = self.states[start..]
            .iter()
            .position(|state| *state != ItemState::Planned)
            .map_or(self.states.len(), |length| start + length);
        self.at = end;
        Some(start..end)
    }
}

/// A call's known physical outcome whose recording did not commit, as the
/// job that issued (or withheld) it hands it back (SET-01): the call's items
/// from ordinal `first`, each with its actual outcome and the evidence it
/// holds (a kept stage of its candidate, the retention slot of a captured
/// incumbent, the physical error's detail), and the recording's database
/// settlement, kept apart from it. Retained only in the job's terminal
/// record, in memory: it survives neither the record's expiry nor the
/// process, and authorizes no restoration, disposal or release of
/// protection, which follow from the records alone.
pub struct UnrecordedOutcome {
    pub operation: String,
    pub first: usize,
    pub outcomes: Vec<ItemOutcome>,
    pub recording: crate::jobs::Unrecorded,
}

impl std::fmt::Debug for UnrecordedOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let states: Vec<&str> = self.outcomes.iter().map(|outcome| outcome.state.as_str()).collect();
        f.debug_struct("UnrecordedOutcome")
            .field("operation", &self.operation)
            .field("first", &self.first)
            .field("states", &states)
            .field("recording", &self.recording)
            .finish()
    }
}

/// The most text of one detail an [`UnrecordedOutcome`]'s summary carries.
const SUMMARY_DETAIL_BYTES: usize = 256;

impl UnrecordedOutcome {
    /// The bounded summary a job reply carries: at most the call's members
    /// (two for a replacement), each detail within [`SUMMARY_DETAIL_BYTES`].
    pub fn summary(&self) -> serde_json::Value {
        let items: Vec<serde_json::Value> = self
            .outcomes
            .iter()
            .enumerate()
            .map(|(offset, outcome)| {
                serde_json::json!({
                    "ordinal": self.first + offset,
                    "state": outcome.state.as_str(),
                    "pending": outcome.pending,
                    "stage": outcome.stage_name,
                    "stage_length": outcome.stage_length,
                    "retained_slot": outcome.retained_slot,
                    "retained_kind": outcome.retained_kind.map(|kind| kind.as_str()),
                    "detail": outcome.detail.as_deref().map(within),
                })
            })
            .collect();
        let recording = &self.recording;
        serde_json::json!({
            "operation_id": self.operation,
            "items": items,
            "recording": {
                "state": "unresolved",
                "disposition": recording.disposition.name(),
                "unresolved": recording.unresolved.name(),
                "failure": recording.failure.map(|class| class.name()),
                "uncertain": recording.uncertain,
                "detail": within(&recording.detail),
            },
        })
    }
}

fn within(text: &str) -> &str {
    if text.len() <= SUMMARY_DETAIL_BYTES {
        return text;
    }
    let mut end = SUMMARY_DETAIL_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The capacity the settlement of an operation of `items` items needs (see
/// the module documentation).
pub fn needs(items: usize) -> Vec<(Resource, Need)> {
    vec![
        (Resource::DatabaseRequests, Need::count(1)),
        (
            Resource::Outcomes,
            Need::new(items, (items as u64).saturating_mul(RECORDED_ITEM_BYTES)),
        ),
    ]
}

/// A fresh operation identifier, decided in a transaction that changes
/// nothing, so any attempt's decision is as good as another's.
pub fn identify(w: &Write<'_>) -> Result<Decision, PersistenceError> {
    w.random_operation_id().map(Decision::new)
}

/// The capture paths whose private directory a test makes impossible to
/// hold again once their capture was issued.
#[cfg(test)]
pub(crate) static REFUSED_HOLDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn refuse_hold(path: &str) -> bool {
    REFUSED_HOLDS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|refused| refused == path)
}

#[cfg(test)]
mod tests;
